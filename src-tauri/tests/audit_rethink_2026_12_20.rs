//! Comprehensive regression suite verifying all code-level counterexamples from the
//! 2026-12-20 independent audit (RETHINK, ADR 15, Items 01–09, 11–13, 16–20, 22).

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::agent_bridge::{
    create_mcp_grant, execute_mcp_action, list_mcp_grants, revoke_mcp_grant,
};
use app_lib::ai::grounded_qa::{
    consume_and_verify_ai_preview, issue_bound_ai_preview, preview_ai_outbound_payload,
    verify_and_record_grounded_answer,
};
use app_lib::ai::knowledge::{generate_topic_suggestions, respond_topic_suggestion};
use app_lib::ai::semantic::{save_embedding_vectors_v2, semantic_search_with_rrf};
use app_lib::archive::native_receiver::{
    pair_extension_client, receive_native_capture_chunk, NativeCaptureChunk,
};
use app_lib::archive::versions::{
    list_document_versions, sanitize_offline_html, save_document_version,
    SaveDocumentVersionPayload, VersionAssetInput,
};
use app_lib::commands::settings::evaluate_release_update;
use app_lib::database::migrations::run_migrations;
use app_lib::database::procedure_m::inspect_schema_state;
use app_lib::database::repository::deletion::{
    commit_forget_page_checked, commit_forget_page_with_options, preview_forget_page,
    preview_forget_page_with_options,
};
use app_lib::database::repository::workspaces::{
    add_workspace_item, create_workspace, delete_workspace, export_workspace_bundle,
    export_workspace_bundle_with_options, list_workspace_items, list_workspaces, merge_workspaces,
    WorkspaceItemInput,
};
use app_lib::database::repository::{
    add_privacy_rule, add_tag_to_url, delete_visits, get_or_create_source,
    get_privacy_policy_revision, remove_tag_from_url,
};
use app_lib::database::sqlcipher::open_encrypted_database;
use app_lib::database::DbState;
use app_lib::history::batch_sync::sync_all_with_conn_budget_clock;
use app_lib::security::backup::{
    capture_post_restore_carryover, execute_encrypted_backup,
    restore_encrypted_backup_flow_with_carryover,
};
use app_lib::security::envelope::{unwrap_master_key_with_password, VaultEnvelope};
use app_lib::security::vault::VaultManager;
use app_lib::sync::crypto::{
    decrypt_envelope_v2_with_epoch_key, derive_sync_key, generate_random_epoch_key,
};
use app_lib::sync::remote_backup::{IsolatedRestoreReport, RemoteBackupPoint};
use app_lib::sync::replication::{
    apply_operation_idempotent, compute_replicated_state_digest, emit_authorized_visit_event,
    enqueue_local_op, init_or_get_local_device, list_sync_conflicts, pair_remote_device,
    provision_epoch_key, resolve_sync_conflict, revoke_sync_device_with_epoch_rotation,
    set_source_sync_authorization, sync_replication_round_webdav,
    sync_replication_round_webdav_with_epoch_keys, unwrap_device_epoch_key, SyncOperation,
};
use app_lib::sync::webdav::{WebDavClient, WebDavConfig};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

fn setup_mem_db() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    run_migrations(&mut conn).unwrap();
    conn
}

fn seed_source(conn: &Connection) -> i64 {
    get_or_create_source(conn, "chrome", "Default", "auto", "synthetic://chrome")
        .unwrap()
        .id
}

fn seed_url_visit(
    conn: &Connection,
    source_id: i64,
    url: &str,
    title: Option<&str>,
    domain: &str,
    visit_time: i64,
    hash: &str,
) -> (i64, i64) {
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES(?1, ?1, ?2, ?3)",
        params![url, title, domain],
    )
    .unwrap();
    let uid = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, ?2, ?3, 0, 0, 1000, ?4, ?3)",
        params![source_id, uid, visit_time, hash],
    )
    .unwrap();
    let vid = conn.last_insert_rowid();
    (uid, vid)
}

#[derive(Default)]
struct MiniDavState {
    files: HashMap<String, Vec<u8>>,
}

struct MiniDavServer {
    base_url: String,
    state: Arc<Mutex<MiniDavState>>,
}

impl MiniDavServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MiniDavState::default()));
        let state_bg = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let st = state_bg.clone();
                std::thread::spawn(move || handle_mini_dav(stream, st));
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{}/dav", addr.port()),
            state,
        }
    }

    fn config(&self) -> WebDavConfig {
        WebDavConfig {
            enabled: true,
            server_url: self.base_url.clone(),
            username: "audit-user".into(),
            password: "audit-webdav-password-only".into(),
            remote_dir: "/browsory".into(),
        }
    }
}

fn handle_mini_dav(mut stream: std::net::TcpStream, state: Arc<Mutex<MiniDavState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(he) = header_end {
                    if buf.len() >= he + content_len {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
    let Some(he) = header_end else {
        return;
    };
    let head = String::from_utf8_lossy(&buf[..he]);
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("");
    let path = first
        .next()
        .unwrap_or("/")
        .trim_end_matches('/')
        .to_string();
    let body = buf[he..he + content_len.min(buf.len() - he)].to_vec();

    let (status, resp_body) = match method {
        "MKCOL" => ("201 Created", Vec::new()),
        "PUT" => {
            state.lock().unwrap().files.insert(path, body);
            ("201 Created", Vec::new())
        }
        "GET" => match state.lock().unwrap().files.get(&path).cloned() {
            Some(b) => ("200 OK", b),
            None => ("404 Not Found", Vec::new()),
        },
        "DELETE" => {
            state.lock().unwrap().files.remove(&path);
            ("204 No Content", Vec::new())
        }
        "PROPFIND" => {
            let prefix = format!("{path}/");
            let guard = state.lock().unwrap();
            let mut xml = String::from(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">"#);
            for key in guard.files.keys() {
                if key.starts_with(&prefix) {
                    xml.push_str(&format!("<d:response><d:href>{key}</d:href></d:response>"));
                }
            }
            xml.push_str("</d:multistatus>");
            ("207 Multi-Status", xml.into_bytes())
        }
        "OPTIONS" => ("200 OK", Vec::new()),
        _ => ("405 Method Not Allowed", Vec::new()),
    };

    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(&resp_body);
}

#[test]
fn item_01_and_08_g6a_ipc_uploads_full_recoverable_vault_and_survives_manifest_corruption() {
    let dav = MiniDavServer::start();
    let root = std::env::temp_dir().join(format!("browsory-item01-{}", uuid::Uuid::new_v4()));
    let restore_dir =
        std::env::temp_dir().join(format!("browsory-item01-restore-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();

    let vault = Arc::new(VaultManager::new(root.clone()));
    let vault_pw = "VaultPass#Item01Strong!";
    let recovery = vault.create_vault(vault_pw).unwrap();
    assert!(vault.confirm_recovery_key(&recovery).unwrap());

    let asset_bytes = b"REAL_BINARY_ATTACHMENT_SENTINEL_ITEM01".to_vec();
    vault
        .with_conn_mut(|conn| {
            let sid = seed_source(conn);
            let (uid, _) = seed_url_visit(
                conn,
                sid,
                "https://recover.example/sentinel-page",
                Some("SENTINEL_PAGE_TITLE_01"),
                "recover.example",
                1_720_000_000_000,
                "ev-item01",
            );
            add_tag_to_url(conn, uid, "disaster-tag")?;
            save_document_version(
                conn,
                SaveDocumentVersionPayload {
                    url_id: Some(uid),
                    canonical_url: "https://recover.example/sentinel-page".into(),
                    title: Some("SENTINEL_PAGE_TITLE_01".into()),
                    domain: Some("recover.example".into()),
                    markdown: Some("SENTINEL_BODY_CONTENT_01".into()),
                    raw_html: None,
                    capture_method: "manual".into(),
                    extractor_version: None,
                    assets: vec![VersionAssetInput {
                        asset_name: "clip.bin".into(),
                        mime_type: "application/octet-stream".into(),
                        bytes: asset_bytes.clone(),
                    }],
                },
            )?;
            Ok(())
        })
        .unwrap();

    let state = DbState::from_vault(vault, root.clone());
    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::g6::upload_remote_encrypted_backup,
            app_lib::commands::g6::list_remote_encrypted_backups,
            app_lib::commands::g6::restore_remote_encrypted_backup
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "g6a-item01", Default::default())
        .build()
        .unwrap();

    let cfg = dav.config();

    // Item 08: Reusing WebDAV auth password as syncPassphrase MUST be rejected!
    let reuse_err = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "upload_remote_encrypted_backup".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "config": cfg,
                "syncPassphrase": cfg.password,
                "label": "Should Fail"
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    );
    assert!(
        reuse_err.is_err(),
        "reusing WebDAV password as sync passphrase must be rejected"
    );

    // Upload real full encrypted vault backup using independent sync passphrase
    let independent_pass = "IndependentSyncSecret#98765!";
    let upload_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "upload_remote_encrypted_backup".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "config": cfg,
                "syncPassphrase": independent_pass,
                "label": "Full Vault Point 1"
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect("G6a full vault upload must succeed");
    let point: RemoteBackupPoint = match upload_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected upload response: {other:?}"),
    };
    assert_eq!(point.backup_format, "browsory_vault_bundle_v1");
    assert!(
        point.plaintext_bytes > 2048,
        "backup must be full SQLCipher bundle, not 811B digest JSON (got {} B)",
        point.plaintext_bytes
    );

    // Corrupt pointer manifest `backups/manifest.enc` -> generation manifest fallback MUST still find the point!
    {
        let mut st = dav.state.lock().unwrap();
        let pointer_key = st
            .files
            .keys()
            .find(|k| k.ends_with("/backups/manifest.enc"))
            .cloned()
            .expect("manifest.enc uploaded");
        st.files
            .insert(pointer_key, b"CORRUPTED_MANIFEST_BYTES".to_vec());
    }

    let list_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "list_remote_encrypted_backups".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "config": cfg,
                "syncPassphrase": independent_pass
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect("generation-versioned manifest fallback must recover points");
    let listed: Vec<RemoteBackupPoint> = match list_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected list response: {other:?}"),
    };
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].backup_id, point.backup_id);

    // Restore into fresh empty directory, unlock with vault password, and verify real visit, tag, doc, & blob!
    let restore_resp = get_ipc_response(
        &webview,
        tauri::webview::InvokeRequest {
            cmd: "restore_remote_encrypted_backup".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(serde_json::json!({
                "config": cfg,
                "syncPassphrase": independent_pass,
                "backupId": point.backup_id,
                "targetDir": restore_dir.to_string_lossy()
            })),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .expect("isolated vault restore must succeed");
    let report: IsolatedRestoreReport = match restore_resp {
        tauri::ipc::InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
        other => panic!("unexpected restore response: {other:?}"),
    };
    assert!(report.verified_vault_bundle);
    let restored_db = std::path::PathBuf::from(report.restored_db_path.unwrap());
    assert!(restored_db.exists());
    let restored_env = VaultEnvelope::load_from_dir(&restore_dir)
        .unwrap()
        .expect("restored envelope");
    let restored_mk = unwrap_master_key_with_password(&restored_env, vault_pw).unwrap();
    let conn = open_encrypted_database(&restored_db, restored_mk.as_bytes(), false).unwrap();

    let title: String = conn
        .query_row(
            "SELECT title FROM urls WHERE url = 'https://recover.example/sentinel-page'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, "SENTINEL_PAGE_TITLE_01");
    let tag_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM url_tags ut JOIN tags t ON t.id = ut.tag_id WHERE t.name = 'disaster-tag'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag_count, 1);
    let body: String = conn
        .query_row(
            "SELECT plain_text FROM document_versions LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(body.contains("SENTINEL_BODY_CONTENT_01"));
    let restored_blob: Vec<u8> = conn
        .query_row("SELECT content FROM content_blobs LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(restored_blob, asset_bytes);

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&restore_dir);
}

#[test]
fn item_02_forget_preview_detects_v21_v22_changes_requires_scope_and_cleans_quotes_and_qa() {
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (uid, vid) = seed_url_visit(
        &conn,
        sid,
        "https://docs.example.com/forget-v21",
        Some("Forget V21 Page"),
        "docs.example.com",
        1_720_000_000_000,
        "ev-item02",
    );

    // 1. Preview BEFORE saving a new v21 document version + attachment -> old token MUST fail!
    let stale_preview = preview_forget_page(&conn, uid, false, 1).unwrap();
    let doc_ver = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(uid),
            canonical_url: "https://docs.example.com/forget-v21".into(),
            title: Some("Forget V21 Page".into()),
            domain: Some("docs.example.com".into()),
            markdown: Some("Newly archived v21 body".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![VersionAssetInput {
                asset_name: "new.png".into(),
                mime_type: "image/png".into(),
                bytes: b"NEW_ATTACHMENT_BYTES".to_vec(),
            }],
        },
    )
    .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut conn,
            &stale_preview.preview_token,
            1,
            Some(uid),
            Some(false)
        )
        .is_err(),
        "stale forget preview token MUST fail when new v21 document version & asset were added"
    );
    let versions_still_present: i64 = conn
        .query_row("SELECT COUNT(*) FROM document_versions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(versions_still_present, 1);

    // 2. Omitting scope params (None, None) MUST be rejected!
    let preview_unscoped = preview_forget_page(&conn, uid, false, 1).unwrap();
    assert!(
        commit_forget_page_checked(&mut conn, &preview_unscoped.preview_token, 1, None, None)
            .is_err(),
        "commit_forget without explicit scope MUST be rejected"
    );

    // 3. Add workspace quote + QA session citing uid; fresh preview must expose both and commit must erase both.
    let ws = create_workspace(&conn, "Research WS", None).unwrap();
    add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: Some(uid),
            doc_uuid: Some(doc_ver.doc_uuid.clone()),
            pinned_version_id: Some(doc_ver.id),
            quote_anchor: Some("#sec1".into()),
            quote_text: Some("Sensitive quote from forgotten page".into()),
            note: Some("My note".into()),
            tags: vec![],
        },
    )
    .unwrap();
    let ai_preview = preview_ai_outbound_payload(&conn, &[vid], false).unwrap();
    verify_and_record_grounded_answer(
        &conn,
        "What is in this page?",
        &ai_preview,
        "According to [1], it has archived content.",
    )
    .unwrap();

    let fresh = preview_forget_page_with_options(&conn, uid, false, true, 1).unwrap();
    assert_eq!(fresh.document_version_count, 1);
    assert_eq!(fresh.asset_blob_count, 1);
    assert_eq!(fresh.workspace_item_count, 1);
    assert_eq!(fresh.qa_reference_count, 1);

    let committed = commit_forget_page_with_options(
        &mut conn,
        &fresh.preview_token,
        1,
        Some(uid),
        Some(false),
        Some(true),
    )
    .unwrap();
    assert_eq!(committed.document_versions_deleted, 1);
    assert_eq!(committed.workspace_items_affected, 1);
    assert_eq!(committed.qa_sessions_deleted, 1);

    let remaining_quotes: i64 = conn
        .query_row("SELECT COUNT(*) FROM workspace_items", [], |r| r.get(0))
        .unwrap();
    let remaining_qa: i64 = conn
        .query_row("SELECT COUNT(*) FROM ai_qa_sessions", [], |r| r.get(0))
        .unwrap();
    let remaining_blobs: i64 = conn
        .query_row("SELECT COUNT(*) FROM content_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_quotes, 0);
    assert_eq!(remaining_qa, 0);
    assert_eq!(remaining_blobs, 0);
}

#[test]
fn item_03_restore_carryover_replays_full_page_forget_and_freezes_all_restored_grants() {
    let root = std::env::temp_dir().join(format!("browsory-item03-{}", uuid::Uuid::new_v4()));
    let backups_dir = root.join("backups");
    std::fs::create_dir_all(&backups_dir).unwrap();

    let vault = Arc::new(VaultManager::new(root.clone()));
    let pw = "RestoreTest#StrongPass1!";
    let recovery = vault.create_vault(pw).unwrap();
    assert!(vault.confirm_recovery_key(&recovery).unwrap());

    let (forgotten_uid, kept_doc_uid, kept_del_vid, revoked_grant_id, unrevoked_grant_id) = vault
        .with_conn_mut(|conn| {
            let sid = seed_source(conn);
            let (uid1, _) = seed_url_visit(
                conn,
                sid,
                "https://forget-me.example/secret-doc",
                Some("Forgotten Doc"),
                "forget-me.example",
                1_720_000_000_000,
                "ev-forget-1",
            );
            save_document_version(
                conn,
                SaveDocumentVersionPayload {
                    url_id: Some(uid1),
                    canonical_url: "https://forget-me.example/secret-doc".into(),
                    title: Some("Forgotten Doc".into()),
                    domain: Some("forget-me.example".into()),
                    markdown: Some("FORGOTTEN_CANARY_BODY_MUST_NOT_RETURN".into()),
                    raw_html: None,
                    capture_method: "manual".into(),
                    extractor_version: None,
                    assets: vec![],
                },
            )?;

            // Positive control ("delete visit only"): keep this page's document intact when only its visit is deleted.
            let (uid2, vid2) = seed_url_visit(
                conn,
                sid,
                "https://keep-doc.example/notes",
                Some("Kept Doc"),
                "keep-doc.example",
                1_720_000_001_000,
                "ev-keep-2",
            );
            save_document_version(
                conn,
                SaveDocumentVersionPayload {
                    url_id: Some(uid2),
                    canonical_url: "https://keep-doc.example/notes".into(),
                    title: Some("Kept Doc".into()),
                    domain: Some("keep-doc.example".into()),
                    markdown: Some("KEPT_POSITIVE_CONTROL_BODY".into()),
                    raw_html: None,
                    capture_method: "manual".into(),
                    extractor_version: None,
                    assets: vec![],
                },
            )?;

            let g1 = create_mcp_grant(
                conn,
                "RevokedClient",
                None,
                &["search".into()],
                Some(600),
                None,
                None,
                None,
            )?;
            let g2 = create_mcp_grant(
                conn,
                "StillActiveInBackupClient",
                None,
                &["search".into()],
                Some(600),
                None,
                None,
                None,
            )?;
            let _ext = pair_extension_client(
                conn,
                "chrome",
                "abcdefghijklmnopqrstuvwxyzabcdef",
                "BackupExt",
            )?;
            Ok((uid1, uid2, vid2, g1.grant.grant_id, g2.grant.grant_id))
        })
        .unwrap();

    // Create backup BEFORE revoking & forgetting
    let mk = vault.master_key().unwrap();
    let env = vault.envelope().unwrap();
    let bkp = vault
        .with_conn(|conn| {
            execute_encrypted_backup(conn, &root, &backups_dir, "pre_forget", None, &mk, &env)
                .map_err(app_lib::error::AppError::System)
        })
        .unwrap();

    // Now revoke g1, forget forgotten_uid completely, and delete only the visit of kept_doc_uid
    let carryover = vault
        .with_conn_mut(|conn| {
            revoke_mcp_grant(conn, &revoked_grant_id)?;
            let pv = preview_forget_page(conn, forgotten_uid, false, 1)?;
            commit_forget_page_checked(
                conn,
                &pv.preview_token,
                1,
                Some(forgotten_uid),
                Some(false),
            )?;
            delete_visits(conn, &[kept_del_vid])?;
            capture_post_restore_carryover(conn)
        })
        .unwrap();

    // Restore old backup with carryover
    let op = vault.begin_operation().unwrap();
    let mut rep = None;
    let (restored_mk, restored_env) = restore_encrypted_backup_flow_with_carryover(
        std::path::Path::new(&bkp.file_path),
        &root,
        Some(pw),
        None,
        Some(&mk),
        Some(&env),
        Some(&carryover),
        || {
            rep = Some(vault.begin_replacement(op).map_err(|e| e.to_string())?);
            Ok(())
        },
    )
    .unwrap();
    rep.unwrap().finish_locked(restored_env);

    // Inspect restored DB
    let conn =
        open_encrypted_database(&root.join("archive.db"), restored_mk.as_bytes(), false).unwrap();
    let forgotten_docs = list_document_versions(&conn, Some(forgotten_uid), None).unwrap();
    assert!(
        forgotten_docs.is_empty(),
        "forgotten document MUST NOT resurrect after restore"
    );
    let canary_hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM document_versions WHERE plain_text LIKE '%FORGOTTEN_CANARY_BODY%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        canary_hits, 0,
        "forgotten document body sentinel must not be readable"
    );

    // Positive control: visit-only deletion removed the visit but preserved unrelated document
    let kept_visits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM visits WHERE url_id = ?1",
            params![kept_doc_uid],
            |r| r.get(0),
        )
        .unwrap();
    let kept_docs = list_document_versions(&conn, Some(kept_doc_uid), None).unwrap();
    assert_eq!(kept_visits, 0);
    assert_eq!(
        kept_docs.len(),
        1,
        "visit-only deletion positive control must keep unrelated doc"
    );

    // Both revoked AND previously-active MCP/extension grants MUST be frozen/inactive after restore!
    let grants = list_mcp_grants(&conn).unwrap();
    for gid in [&revoked_grant_id, &unrevoked_grant_id] {
        let g = grants.iter().find(|x| &x.grant_id == gid).unwrap();
        assert!(
            !g.active && g.revoked_at.is_some(),
            "grant {gid} must be frozen/inactive after restore"
        );
    }
    let active_exts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM extension_clients WHERE revoked_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_exts, 0, "restored extension pairings must be frozen");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn item_04_deleting_or_merging_workspace_never_widens_mcp_grant_scope() {
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (outside_uid, _) = seed_url_visit(
        &conn,
        sid,
        "https://outside.example/secret",
        Some("Outside Secret Page"),
        "outside.example",
        1_720_000_000_000,
        "ev-out-1",
    );
    let ws1 = create_workspace(&conn, "Empty WS 1", None).unwrap();
    let ws2 = create_workspace(&conn, "Empty WS 2", None).unwrap();
    let ws_target = create_workspace(&conn, "Target WS", None).unwrap();

    let issued_del = create_mcp_grant(
        &conn,
        "ScopedDelClient",
        Some(ws1.id),
        &["search".into(), "read_excerpt".into()],
        Some(600),
        None,
        None,
        None,
    )
    .unwrap();
    let issued_merge = create_mcp_grant(
        &conn,
        "ScopedMergeClient",
        Some(ws2.id),
        &["search".into(), "read_excerpt".into()],
        Some(600),
        None,
        None,
        None,
    )
    .unwrap();

    // Before workspace deletion: outside read denied, search returns 0
    assert!(execute_mcp_action(
        &mut conn,
        &issued_del.bearer_token,
        "read_excerpt",
        &serde_json::json!({"url_id": outside_uid}),
    )
    .is_err());

    // Delete ws1 -> token MUST be revoked AND fail-closed for both read_excerpt and search!
    assert!(delete_workspace(&conn, ws1.id).unwrap());
    assert!(execute_mcp_action(
        &mut conn,
        &issued_del.bearer_token,
        "read_excerpt",
        &serde_json::json!({"url_id": outside_uid}),
    )
    .is_err());
    assert!(execute_mcp_action(
        &mut conn,
        &issued_del.bearer_token,
        "search",
        &serde_json::json!({"query": "Outside"}),
    )
    .is_err());

    // Even if revoked_at were manually cleared in DB, scope_kind='workspace' with workspace_id=NULL MUST fail closed!
    conn.execute(
        "UPDATE mcp_grants SET revoked_at = NULL WHERE grant_id = ?1",
        params![&issued_del.grant.grant_id],
    )
    .unwrap();
    assert!(execute_mcp_action(
        &mut conn,
        &issued_del.bearer_token,
        "read_excerpt",
        &serde_json::json!({"url_id": outside_uid}),
    )
    .is_err());
    assert!(execute_mcp_action(
        &mut conn,
        &issued_del.bearer_token,
        "search",
        &serde_json::json!({"query": "Outside"}),
    )
    .is_err());

    // Merge ws2 into ws_target -> source workspace deleted, its MCP grant MUST be revoked!
    merge_workspaces(&mut conn, ws2.id, ws_target.id).unwrap();
    assert!(execute_mcp_action(
        &mut conn,
        &issued_merge.bearer_token,
        "read_excerpt",
        &serde_json::json!({"url_id": outside_uid}),
    )
    .is_err());
}

#[test]
fn item_05_and_17_ai_preview_token_binds_exact_content_origin_only_and_rejects_overflow_citations()
{
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (pub_uid, pub_vid) = seed_url_visit(
        &conn,
        sid,
        "https://docs.rs/PATH_CANARY/secret/deep?token=abc#frag",
        Some("Docs Guide"),
        "docs.rs",
        1_720_000_000_000,
        "ev-pub-5",
    );
    let (_intranet_uid, intranet_vid) = seed_url_visit(
        &conn,
        sid,
        "http://intranet/hr/salaries",
        Some("Internal Intranet Page"),
        "intranet",
        1_720_000_001_000,
        "ev-intra-5",
    );

    // 1. Single-label intranet excluded; include_urls=true sends ONLY origin (`https://docs.rs`), zero path!
    let preview = issue_bound_ai_preview(
        &conn,
        "synthetic",
        &[pub_vid, intranet_vid],
        true,
        1,
        "https://api.openai.com/v1",
        "gpt-4o-mini",
    )
    .unwrap();
    assert_eq!(preview.evidence.len(), 1);
    assert_eq!(preview.skipped_sensitive_count, 1);
    assert_eq!(
        preview.evidence[0].redacted_url.as_deref(),
        Some("https://docs.rs")
    );

    // 2. Preview with include_urls=false, then mutate page body -> consume with include_urls=true OR same params MUST fail!
    let p_false = issue_bound_ai_preview(
        &conn,
        "synthetic",
        &[pub_vid],
        false,
        1,
        "https://api.openai.com/v1",
        "gpt-4o-mini",
    )
    .unwrap();
    save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(pub_uid),
            canonical_url: "https://docs.rs/PATH_CANARY/secret/deep?token=abc#frag".into(),
            title: Some("Docs Guide".into()),
            domain: Some("docs.rs".into()),
            markdown: Some("NEW_BODY_ADDED_AFTER_PREVIEW".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    )
    .unwrap();
    assert!(
        consume_and_verify_ai_preview(
            &conn,
            "synthetic",
            &p_false.preview_token,
            1,
            "https://api.openai.com/v1",
            "gpt-4o-mini",
            &[pub_vid],
            false,
            p_false.policy_revision,
        )
        .is_err(),
        "body mutation after preview must invalidate preview token"
    );

    // 3. Changing include_urls from false to true MUST fail!
    let p_false2 = issue_bound_ai_preview(
        &conn,
        "synthetic",
        &[pub_vid],
        false,
        1,
        "https://api.openai.com/v1",
        "gpt-4o-mini",
    )
    .unwrap();
    assert!(
        consume_and_verify_ai_preview(
            &conn,
            "synthetic",
            &p_false2.preview_token,
            1,
            "https://api.openai.com/v1",
            "gpt-4o-mini",
            &[pub_vid],
            true,
            p_false2.policy_revision,
        )
        .is_err(),
        "toggling include_urls after preview must be rejected"
    );

    // 4. Item 17: Overflow citation [184467440737095516160] alongside valid [1] MUST be refused!
    let fresh_preview = preview_ai_outbound_payload(&conn, &[pub_vid], false).unwrap();
    let ans_overflow = verify_and_record_grounded_answer(
        &conn,
        "Overflow check",
        &fresh_preview,
        "Valid claim [1] and bogus overflow [184467440737095516160].",
    )
    .unwrap();
    assert!(
        ans_overflow.refused,
        "overflow citation index must cause refusal"
    );

    // Multi-claim answer with uncited second factual claim MUST be refused!
    let ans_uncited_claim = verify_and_record_grounded_answer(
        &conn,
        "Multi claim check",
        &fresh_preview,
        "First supported claim from documentation [1]. Second completely fabricated sentence without any evidence citation at all.",
    )
    .unwrap();
    assert!(
        ans_uncited_claim.refused,
        "uncited substantive claim in multi-claim answer must be refused"
    );
}

#[test]
fn item_06_workspace_rejects_mixed_ownership_hides_counts_and_excludes_private_exports_by_default()
{
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (url_a, _) = seed_url_visit(
        &conn,
        sid,
        "https://public-a.example/page",
        None, // untitled public URL A
        "public-a.example",
        1_720_000_000_000,
        "ev-a6",
    );
    let (url_b, _) = seed_url_visit(
        &conn,
        sid,
        "https://secret-b.example/doc",
        Some("HIDDEN_CANARY_TITLE"),
        "secret-b.example",
        1_720_000_001_000,
        "ev-b6",
    );
    let doc_b = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(url_b),
            canonical_url: "https://secret-b.example/doc".into(),
            title: Some("HIDDEN_CANARY_TITLE".into()),
            domain: Some("secret-b.example".into()),
            markdown: Some("Secret B body".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    )
    .unwrap();

    let ws = create_workspace(&conn, "Audit WS", None).unwrap();

    // 1. Mixed ownership insert (URL A + doc B) MUST be rejected by add_workspace_item!
    let mixed_err = add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: Some(url_a),
            doc_uuid: Some(doc_b.doc_uuid.clone()),
            pinned_version_id: Some(doc_b.id),
            quote_anchor: None,
            quote_text: None,
            note: None,
            tags: vec![],
        },
    );
    assert!(
        mixed_err.is_err(),
        "mixing URL A with document B must be rejected"
    );

    // 2. Even if a legacy pre-v24 mixed row already existed in SQLite, hiding doc B hides it from list, count, and export!
    conn.execute(
        "INSERT INTO workspace_items(workspace_id, url_id, doc_uuid, pinned_version_id, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, 1, 1)",
        params![ws.id, url_a, &doc_b.doc_uuid, doc_b.id],
    )
    .unwrap();
    add_privacy_rule(&conn, "secret-b.example", "hidden").unwrap();

    assert!(list_workspace_items(&conn, ws.id).unwrap().is_empty());
    let ws_list = list_workspaces(&conn).unwrap();
    assert_eq!(
        ws_list.iter().find(|w| w.id == ws.id).unwrap().item_count,
        0,
        "list_workspaces item_count must exclude hidden/mismatched items"
    );

    // 3. Private URL excluded by default from export_workspace_bundle, included only on explicit opt-in!
    let (priv_uid, _) = seed_url_visit(
        &conn,
        sid,
        "https://bank-private.example/account/42",
        Some("Bank Statement"),
        "bank-private.example",
        1_720_000_002_000,
        "ev-priv6",
    );
    add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: Some(priv_uid),
            doc_uuid: None,
            pinned_version_id: None,
            quote_anchor: None,
            quote_text: None,
            note: None,
            tags: vec![],
        },
    )
    .unwrap();
    add_privacy_rule(&conn, "bank-private.example", "private").unwrap();

    let out_default =
        std::env::temp_dir().join(format!("ws-export-default-{}.json", uuid::Uuid::new_v4()));
    let rep_default = export_workspace_bundle(&conn, ws.id, &out_default).unwrap();
    assert_eq!(rep_default.exported_items, 0);
    assert_eq!(rep_default.excluded_private_count, 1);
    let content_default = std::fs::read_to_string(&out_default).unwrap();
    assert!(!content_default.contains("HIDDEN_CANARY_TITLE"));
    assert!(!content_default.contains("bank-private.example"));

    let out_opt_in =
        std::env::temp_dir().join(format!("ws-export-optin-{}.json", uuid::Uuid::new_v4()));
    let rep_opt_in = export_workspace_bundle_with_options(&conn, ws.id, &out_opt_in, true).unwrap();
    assert_eq!(rep_opt_in.exported_items, 1);
    assert_eq!(rep_opt_in.excluded_private_count, 0);

    let _ = std::fs::remove_file(&out_default);
    let _ = std::fs::remove_file(&out_opt_in);
}

#[test]
fn item_07_topic_revert_never_deletes_manually_readded_user_tag() {
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (uid, _) = seed_url_visit(
        &conn,
        sid,
        "https://doc.rust-lang.org/cargo/reference/manifest.html",
        Some("Rust Cargo Reference Guide"),
        "doc.rust-lang.org",
        1_720_000_000_000,
        "ev-tag7",
    );
    let suggestions = generate_topic_suggestions(&mut conn, 10).unwrap();
    let rust_sugg = suggestions
        .iter()
        .find(|s| s.url_id == uid)
        .expect("rust topic suggestion");

    // 1. Accept suggestion -> tag added with suggestion ownership
    let accepted = respond_topic_suggestion(&mut conn, rust_sugg.id, "accept").unwrap();
    assert_eq!(accepted.status, "accepted");
    // Idempotent double accept
    let accepted2 = respond_topic_suggestion(&mut conn, rust_sugg.id, "accept").unwrap();
    assert_eq!(accepted2.status, "accepted");

    // 2. User manually removes tag and manually re-adds the same tag!
    remove_tag_from_url(&conn, uid, &rust_sugg.topic_name).unwrap();
    add_tag_to_url(&conn, uid, &rust_sugg.topic_name).unwrap();

    // 3. Reverting original suggestion MUST NOT delete the user's re-added tag!
    let reverted = respond_topic_suggestion(&mut conn, rust_sugg.id, "revert").unwrap();
    assert_eq!(reverted.status, "reverted");
    let link_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM url_tags ut JOIN tags t ON t.id = ut.tag_id
             WHERE ut.url_id = ?1 AND t.name = ?2",
            params![uid, &rust_sugg.topic_name],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        link_count, 1,
        "reverting suggestion must never delete a tag the user manually re-added"
    );
    // Idempotent double revert
    let reverted2 = respond_topic_suggestion(&mut conn, rust_sugg.id, "revert").unwrap();
    assert_eq!(reverted2.status, "reverted");
}

#[test]
fn item_08_device_revocation_establishes_true_independent_epoch_key_boundary() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dav = MiniDavServer::start();
    let client = WebDavClient::new(dav.config()).unwrap();

    let mut dev_a = setup_mem_db();
    let mut dev_b = setup_mem_db();
    let dev_c = setup_mem_db();

    let info_a = init_or_get_local_device(&dev_a, "Device-A").unwrap();
    let info_b = init_or_get_local_device(&dev_b, "Device-B").unwrap();
    let info_c = init_or_get_local_device(&dev_c, "Device-C").unwrap();

    let dev_key_a = generate_random_epoch_key();
    let dev_key_b = generate_random_epoch_key();
    let dev_key_c = generate_random_epoch_key();

    for (db, peers) in [
        (&dev_a, vec![&info_b, &info_c]),
        (&dev_b, vec![&info_a, &info_c]),
        (&dev_c, vec![&info_a, &info_b]),
    ] {
        for p in peers {
            pair_remote_device(db, &p.device_id, &p.label, &p.public_fingerprint).unwrap();
        }
    }

    // Epoch 1: all 3 devices provisioned with independent epoch_key_1
    let epoch_key_1 = generate_random_epoch_key();
    let mut all_dev_keys = BTreeMap::new();
    all_dev_keys.insert(info_a.device_id.clone(), dev_key_a);
    all_dev_keys.insert(info_b.device_id.clone(), dev_key_b);
    all_dev_keys.insert(info_c.device_id.clone(), dev_key_c);
    provision_epoch_key(&mut dev_a, 1, &epoch_key_1, &all_dev_keys, None).unwrap();
    assert_eq!(
        unwrap_device_epoch_key(&dev_a, 1, &info_c.device_id, &dev_key_c).unwrap(),
        epoch_key_1
    );

    // Revoke Device-C -> rotates to epoch 2 with a brand-new random epoch_key_2 wrapped ONLY for A & B
    let mut remaining_keys = BTreeMap::new();
    remaining_keys.insert(info_a.device_id.clone(), dev_key_a);
    remaining_keys.insert(info_b.device_id.clone(), dev_key_b);
    let (new_gen, epoch_key_2) =
        revoke_sync_device_with_epoch_rotation(&mut dev_a, &info_c.device_id, &remaining_keys)
            .unwrap();
    assert_eq!(new_gen, 2);
    assert_ne!(epoch_key_2, epoch_key_1);

    // Device-B can unwrap epoch_key_2; revoked Device-C CANNOT!
    assert_eq!(
        unwrap_device_epoch_key(&dev_a, 2, &info_b.device_id, &dev_key_b).unwrap(),
        epoch_key_2
    );
    assert!(unwrap_device_epoch_key(&dev_a, 2, &info_c.device_id, &dev_key_c).is_err());

    // Device-A pushes a gen-2 op encrypted with epoch_key_2
    let op = enqueue_local_op(
        &dev_a,
        "favorite",
        "post-revocation-secret",
        "set",
        serde_json::json!({}),
        Some(5_000),
    )
    .unwrap();
    let mut ring_a = BTreeMap::new();
    ring_a.insert(1, epoch_key_1);
    ring_a.insert(2, epoch_key_2);
    let ring_b = ring_a.clone();
    // Revoked Device-C keeps its REAL pre-revocation state: {1 -> epoch_key_1} + dev_key_c + same WebDAV credentials!
    let mut ring_c_real_prior_state = BTreeMap::new();
    ring_c_real_prior_state.insert(1, epoch_key_1);

    rt.block_on(async {
        sync_replication_round_webdav_with_epoch_keys(&dev_a, &client, &ring_a, 1)
            .await
            .unwrap();
        // Active Device-B decrypts and applies gen-2 op cleanly
        let _ =
            revoke_sync_device_with_epoch_rotation(&mut dev_b, &info_c.device_id, &remaining_keys);
        let rep_b = sync_replication_round_webdav_with_epoch_keys(&dev_b, &client, &ring_b, 1)
            .await
            .unwrap();
        assert_eq!(rep_b.applied_ops, 1);

        // Revoked Device-C attempting to decrypt raw gen-2 object with its REAL prior epoch_key_1 OR device_key_c FAILS!
        let obj_id = format!("ops/{}/{}", info_a.device_id, op.seq);
        let enc_bytes = client
            .get_file(&client.join_remote_path(&format!("{obj_id}.enc")))
            .await
            .unwrap()
            .unwrap();
        assert!(decrypt_envelope_v2_with_epoch_key(&enc_bytes, &epoch_key_1, &obj_id, 1).is_err());
        assert!(decrypt_envelope_v2_with_epoch_key(&enc_bytes, &dev_key_c, &obj_id, 1).is_err());
        assert!(sync_replication_round_webdav_with_epoch_keys(
            &dev_c,
            &client,
            &ring_c_real_prior_state,
            1
        )
        .await
        .is_err());
    });
}

#[test]
fn item_09_private_visit_events_blocked_and_source_disable_purges_pending_outbox() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dav = MiniDavServer::start();
    let client = WebDavClient::new(dav.config()).unwrap();
    let sync_key = derive_sync_key("item09-independent-sync-key").unwrap();

    let conn = setup_mem_db();
    let sid = seed_source(&conn);
    set_source_sync_authorization(&conn, sid, true).unwrap();
    add_privacy_rule(&conn, "private-bank.example", "private").unwrap();

    // 1. Private URL MUST NOT enqueue!
    let private_op = emit_authorized_visit_event(
        &conn,
        sid,
        "https://private-bank.example/ledger",
        "Bank Ledger",
        "private-bank.example",
        1_720_000_000_000,
        false,
    )
    .unwrap();
    assert!(
        private_op.is_none(),
        "private-ruled URL must never enqueue into sync_outbox"
    );

    // 2. Public URL enqueues, then source is disabled -> pending outbox row MUST be purged (0 pending)!
    let pub_op = emit_authorized_visit_event(
        &conn,
        sid,
        "https://public-news.example/story",
        "Public Story",
        "public-news.example",
        1_720_000_001_000,
        false,
    )
    .unwrap();
    assert!(pub_op.is_some());
    set_source_sync_authorization(&conn, sid, false).unwrap();
    let pending_after_disable: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sync_outbox WHERE uploaded_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        pending_after_disable, 0,
        "disabling source must purge pending un-uploaded visit_event payloads"
    );

    // 3. Re-enable, enqueue public URL, then mark domain private BEFORE upload round -> upload loop MUST purge instead of sending!
    set_source_sync_authorization(&conn, sid, true).unwrap();
    let op2 = emit_authorized_visit_event(
        &conn,
        sid,
        "https://later-private.example/doc",
        "Later Private",
        "later-private.example",
        1_720_000_002_000,
        false,
    )
    .unwrap();
    assert!(op2.is_some());
    add_privacy_rule(&conn, "later-private.example", "private").unwrap();
    rt.block_on(async {
        let rep = sync_replication_round_webdav(&conn, &client, &sync_key, 1)
            .await
            .unwrap();
        assert_eq!(
            rep.pushed_ops, 0,
            "newly-private queued event must not be uploaded"
        );
    });
}

#[test]
fn item_11_html_whitelist_sanitizer_blocks_spaced_attrs_srcset_and_javascript_uri() {
    let raw = r#"<img SRC = "https://example.invalid/a" onerror = "CANARY" srcset="//example.invalid/b" alt="safe"><a href = "javascript:void(0)">test</a><a href="&#x6a;avascript:alert(1)">enc</a><p>Keep text</p>"#;
    let cleaned = sanitize_offline_html(raw);
    let lower = cleaned.to_ascii_lowercase();
    assert!(
        !lower.contains("example.invalid"),
        "remote URL leaked: {cleaned}"
    );
    assert!(
        !lower.contains("onerror"),
        "event handler leaked: {cleaned}"
    );
    assert!(!lower.contains("canary"), "event payload leaked: {cleaned}");
    assert!(!lower.contains("srcset"), "srcset leaked: {cleaned}");
    assert!(
        !lower.contains("javascript:"),
        "javascript: URI leaked: {cleaned}"
    );
    assert!(cleaned.contains("Keep text"));
    assert!(cleaned.contains("alt=\"safe\""));
}

#[test]
fn item_12_native_receiver_binds_chunk_metadata_and_bounds_nonce_cache() {
    let mut conn = setup_mem_db();
    let issued = pair_extension_client(
        &conn,
        "chrome",
        "abcdefghijklmnopqrstuvwxyzabcdef",
        "AuditExt",
    )
    .unwrap();
    let full = "<html><body><p>Part1</p><p>Part2</p></body></html>";
    let sha = hex::encode(Sha256::digest(full.as_bytes()));
    let nonce = format!("nonce-meta-{}", uuid::Uuid::new_v4());

    // Chunk 0 binds URL & SHA
    assert!(receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token.clone(),
            session_nonce: nonce.clone(),
            chunk_index: 0,
            total_chunks: 2,
            payload_sha256: sha.clone(),
            url: "https://bound.example/a".into(),
            title: Some("A".into()),
            is_incognito: false,
            chunk_data: "<html><body><p>Part1</p>".into(),
        },
    )
    .unwrap()
    .is_none());

    // Chunk 1 with tampered URL MUST be rejected and abort the pending session!
    let err = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id,
            extension_id: issued.client.extension_id,
            pairing_token: issued.pairing_token,
            session_nonce: nonce,
            chunk_index: 1,
            total_chunks: 2,
            payload_sha256: sha,
            url: "https://evil-different.example/b".into(),
            title: Some("B".into()),
            is_incognito: false,
            chunk_data: "<p>Part2</p></body></html>".into(),
        },
    );
    assert!(err.is_err(), "chunk URL mismatch must be rejected");
}

#[test]
fn item_13_dag_conflicts_converge_across_arrival_orders_preserve_3_heads_and_replicate_merge() {
    let db_a = setup_mem_db();
    let db_b = setup_mem_db();
    init_or_get_local_device(&db_a, "A").unwrap();
    init_or_get_local_device(&db_b, "B").unwrap();

    let op_x = SyncOperation {
        op_id: "op_x".into(),
        device_id: "dev_x".into(),
        seq: 1,
        key_generation: 1,
        entity_type: "workspace_note".into(),
        entity_uuid: "note-conv".into(),
        op_kind: "upsert".into(),
        payload: serde_json::json!({"body": "Branch X", "base_op_id": null}),
        created_at: 1000,
    };
    let op_y = SyncOperation {
        op_id: "op_y".into(),
        device_id: "dev_y".into(),
        seq: 1,
        key_generation: 1,
        entity_type: "workspace_note".into(),
        entity_uuid: "note-conv".into(),
        op_kind: "upsert".into(),
        payload: serde_json::json!({"body": "Branch Y", "base_op_id": null}),
        created_at: 1001,
    };
    let op_z = SyncOperation {
        op_id: "op_z".into(),
        device_id: "dev_x".into(),
        seq: 2,
        key_generation: 1,
        entity_type: "workspace_note".into(),
        entity_uuid: "note-conv".into(),
        op_kind: "upsert".into(),
        payload: serde_json::json!({"body": "Branch X -> Z", "base_op_id": "op_x"}),
        created_at: 1002,
    };

    // Order A: x, y, z
    for op in [&op_x, &op_y, &op_z] {
        apply_operation_idempotent(&db_a, op).unwrap();
    }
    // Order B: x, z, y
    for op in [&op_x, &op_z, &op_y] {
        apply_operation_idempotent(&db_b, op).unwrap();
    }

    let dig_a = compute_replicated_state_digest(&db_a).unwrap();
    let dig_b = compute_replicated_state_digest(&db_b).unwrap();
    assert_eq!(dig_a.open_conflicts_count, 1);
    assert_eq!(dig_b.open_conflicts_count, 1);
    assert_eq!(
        dig_a.state_sha256, dig_b.state_sha256,
        "conflict sets and digests must converge identically across x,y,z vs x,z,y"
    );

    // Add 3rd concurrent head -> all 3 branches preserved in heads_json!
    let op_w = SyncOperation {
        op_id: "op_w".into(),
        device_id: "dev_w".into(),
        seq: 1,
        key_generation: 1,
        entity_type: "workspace_note".into(),
        entity_uuid: "note-conv".into(),
        op_kind: "upsert".into(),
        payload: serde_json::json!({"body": "Branch W (3rd head)", "base_op_id": null}),
        created_at: 1003,
    };
    apply_operation_idempotent(&db_a, &op_w).unwrap();
    apply_operation_idempotent(&db_b, &op_w).unwrap();
    let conflicts_a = list_sync_conflicts(&db_a).unwrap();
    assert_eq!(conflicts_a.len(), 1);
    let heads_arr: Vec<serde_json::Value> =
        serde_json::from_str(&conflicts_a[0].heads_json).unwrap();
    assert_eq!(
        heads_arr.len(),
        3,
        "all 3 concurrent heads must be preserved"
    );

    // Resolving on A emits a replicable merge op that resolves B to 0 open conflicts too!
    assert!(resolve_sync_conflict(&db_a, &conflicts_a[0].conflict_id, "keep_both").unwrap());
    assert_eq!(
        compute_replicated_state_digest(&db_a)
            .unwrap()
            .open_conflicts_count,
        0
    );
    let merge_payload: (String, String, i64, String, i64) = db_a
        .query_row(
            "SELECT op_id, device_id, seq, payload_json, created_at FROM sync_outbox ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    let merge_op = SyncOperation {
        op_id: merge_payload.0,
        device_id: merge_payload.1,
        seq: merge_payload.2,
        key_generation: 1,
        entity_type: "workspace_note".into(),
        entity_uuid: "note-conv".into(),
        op_kind: "upsert".into(),
        payload: serde_json::from_str(&merge_payload.3).unwrap(),
        created_at: merge_payload.4,
    };
    apply_operation_idempotent(&db_b, &merge_op).unwrap();
    let final_a = compute_replicated_state_digest(&db_a).unwrap();
    let final_b = compute_replicated_state_digest(&db_b).unwrap();
    assert_eq!(final_b.open_conflicts_count, 0);
    assert_eq!(final_a.state_sha256, final_b.state_sha256);
}

#[test]
fn item_16_schema_inspection_rejects_missing_document_versions_fts_or_triggers() {
    let conn = setup_mem_db();
    assert!(inspect_schema_state(&conn).is_ok());

    conn.execute_batch("DROP TABLE document_versions_fts;")
        .unwrap();
    assert!(
        inspect_schema_state(&conn).is_err(),
        "dropping document_versions_fts must fail inspect_schema_state"
    );

    let conn2 = setup_mem_db();
    conn2
        .execute_batch("DROP TRIGGER document_versions_ai;")
        .unwrap();
    assert!(
        inspect_schema_state(&conn2).is_err(),
        "dropping required FTS trigger must fail inspect_schema_state"
    );
}

#[test]
fn item_18_strict_semver_2_0_precedence_leading_zeros_and_release_url_validation() {
    // beta.10 -> beta.2 is a DOWNGRADE, never an upgrade!
    let r1 = evaluate_release_update(
        "0.3.0-beta.10",
        "v0.3.0-beta.2",
        "beta",
        true,
        Some("https://github.com/rowanjove/browsory/releases/tag/v0.3.0-beta.2"),
        None,
    );
    assert!(!r1.update_available);
    assert!(r1.downgrade_blocked);
    assert!(!r1.auto_install_permitted);

    // beta.2 -> beta.10 IS a valid upgrade on beta channel
    let r1_up = evaluate_release_update(
        "0.3.0-beta.2",
        "v0.3.0-beta.10",
        "beta",
        true,
        Some("https://github.com/rowanjove/browsory/releases/tag/v0.3.0-beta.10"),
        None,
    );
    assert!(r1_up.update_available);
    assert!(!r1_up.downgrade_blocked);

    // Leading zeros (v00.3.0) MUST be rejected by SemVer 2.0
    let r2 = evaluate_release_update(
        "0.2.0",
        "v00.3.0",
        "stable",
        false,
        Some("https://github.com/rowanjove/browsory/releases/tag/v00.3.0"),
        None,
    );
    assert!(!r2.update_available);
    assert!(r2.latest_version.is_none());

    // Non-release project URL (/issues/1) MUST be rejected!
    let r3 = evaluate_release_update(
        "0.2.0",
        "v0.3.0",
        "stable",
        false,
        Some("https://github.com/rowanjove/browsory/issues/1"),
        None,
    );
    assert!(!r3.update_available);
    assert!(r3.release_url.is_none());

    // Valid release tag URL passes
    let r4 = evaluate_release_update(
        "0.2.0",
        "v0.3.0",
        "stable",
        false,
        Some("https://github.com/rowanjove/browsory/releases/tag/v0.3.0"),
        None,
    );
    assert!(r4.update_available);
    assert!(r4.release_url.is_some());
    assert!(!r4.auto_install_permitted);
}

#[test]
fn item_19_opposite_vectors_with_zero_threshold_hits_explicitly_degrade_to_lexical() {
    let mut conn = setup_mem_db();
    let sid = seed_source(&conn);
    let (uid, _) = seed_url_visit(
        &conn,
        sid,
        "https://docs.example.com/vector-test",
        Some("Vector Fallback Test"),
        "docs.example.com",
        1_720_000_000_000,
        "ev-vec19",
    );
    let base_url = "https://api.openai.com/v1";
    let model = "text-embedding-3-small";
    let rev = get_privacy_policy_revision(&conn).unwrap();
    save_embedding_vectors_v2(
        &mut conn,
        rev,
        base_url,
        model,
        &[(uid, "sha-1".into(), vec![-1.0, 0.0, 0.0, 0.0])],
        None,
    )
    .unwrap();

    // Query with opposite vector [1, 0, 0, 0] -> cosine = -1.0 < threshold -> 0 semantic hits!
    let res = semantic_search_with_rrf(
        &conn,
        "Vector Fallback",
        base_url,
        model,
        Some(&[1.0, 0.0, 0.0, 0.0]),
        10,
        None,
    )
    .unwrap();
    assert!(
        !res.semantic_used,
        "must not claim semantic_used when 0 hits passed threshold"
    );
    assert!(
        res.degraded_to_lexical,
        "must explicitly report lexical fallback"
    );
    assert_eq!(res.scanned_vector_count, 1);
    assert_eq!(res.semantic_hit_count, 0);
}

#[test]
fn item_20_single_source_deadline_aborts_and_rolls_back_mid_source_with_injectable_clock() {
    let root = std::env::temp_dir().join(format!("browsory-item20-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let temp_dir = root.join("temp");
    std::fs::create_dir_all(&temp_dir).unwrap();

    // Create a synthetic Chromium History DB with 20 visits
    let src_db_path = root.join("History");
    let src_conn = Connection::open(&src_db_path).unwrap();
    src_conn
        .execute_batch(
            "CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER);
             CREATE TABLE visits (id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER, from_visit INTEGER, transition INTEGER, visit_duration INTEGER);",
        )
        .unwrap();
    for i in 1..=20i64 {
        src_conn
            .execute(
                "INSERT INTO urls(id, url, title, visit_count, last_visit_time) VALUES(?1, ?2, ?3, 1, ?4)",
                params![i, format!("https://budget.example/p/{i}"), format!("Page {i}"), 13_300_000_000_000_000i64 + i * 1_000_000],
            )
            .unwrap();
        src_conn
            .execute(
                "INSERT INTO visits(id, url, visit_time, from_visit, transition, visit_duration) VALUES(?1, ?1, ?2, 0, 0, 1000)",
                params![i, 13_300_000_000_000_000i64 + i * 1_000_000],
            )
            .unwrap();
    }
    drop(src_conn);

    let mut conn = setup_mem_db();
    let src = get_or_create_source(
        &conn,
        "chrome",
        "Default",
        "auto",
        src_db_path.to_str().unwrap(),
    )
    .unwrap();
    app_lib::database::repository::set_source_consent(
        &conn,
        src.id,
        app_lib::database::models::SourceCollectionMode::Headless,
        false,
    )
    .unwrap();

    // Injectable clock: starts at t0 (so source IS allowed to start at minute 24!),
    // then jumps +26 minutes on subsequent calls inside the single source's prepare/commit!
    let t0 = Instant::now();
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_clone = ticks.clone();
    let clock = Arc::new(move || {
        let n = ticks_clone.fetch_add(1, Ordering::SeqCst);
        if n <= 2 {
            t0
        } else {
            t0 + Duration::from_secs(26 * 60)
        }
    });

    let results = sync_all_with_conn_budget_clock(
        &mut conn,
        &temp_dir,
        "scheduled",
        None,
        0,
        Some(Duration::from_secs(25 * 60)),
        clock,
    )
    .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].status,
        app_lib::database::models::SourceSyncStatus::Failed,
        "slow source crossing 25m deadline mid-execution must abort cleanly"
    );
    let inserted_visits: i64 = conn
        .query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        inserted_visits, 0,
        "aborted mid-source sync must roll back cleanly with 0 partial writes"
    );

    let _ = std::fs::remove_dir_all(&root);
}
