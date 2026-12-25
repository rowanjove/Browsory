//! Regression suite covering all P0 & P1 findings fixed during the deep code review:
//! - Remote backup staging must NOT pollute the local `backups` table or trigger health false alarms.
//! - Vault replacement / restore advances `session_generation`, invalidating pre-restore tokens.
//! - Exact-URL forget tombstones sharing a `normalized_url` do NOT overwrite each other on conflict.
//! - Post-restore carryover respects `visit_exclusions.epoch`, cleans 0-visit orphan URLs while
//!   keeping retention intent, and purges detached variant documents (`url_id IS NULL`).
//! - Hidden privacy rules enforced across `list_tags`, `toggle_favorite`, `add_tag_to_url`,
//!   `remove_tag_from_url`, `save_offline_archive`, `delete_offline_archive`,
//!   `save_document_version`, `list_document_versions` (before LIMIT 100), `delete_document_version`,
//!   `add_workspace_item` (pinned version URL), `list_workspace_items`, `split_workspace`,
//!   and `generate_topic_suggestions` / `list_topic_suggestions` (before LIMIT).
//! - `export_history_to_file` preserves `filter.ai_scope` when `visit_ids` is set.
//! - `is_safe_public_url` blocks trailing-dot localhost/local, single-label hosts, internal suffixes,
//!   and embedded URL credentials.
//! - `sanitize_offline_html` preserves safe HTML after `<script>` quotes and `<!-->`/`<!--->` comments,
//!   and normalizes entity-encoded `#` anchors and `assets/` paths.
//! - `preview_ai_outbound_payload` redacts PII/tokens in titles and excerpts for cloud endpoints.
//! - `search_v2` cursor binds `browsers`, `profiles`, `deep_search`, and `index_generation`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use app_lib::ai::grounded_qa::issue_bound_ai_preview;
use app_lib::ai::knowledge::{generate_topic_suggestions, list_topic_suggestions};
use app_lib::archive::versions::{
    delete_document_version, list_document_versions, sanitize_offline_html, save_document_version,
    SaveDocumentVersionPayload,
};
use app_lib::archive::{delete_offline_archive, save_offline_archive, SaveArchivePayload};
use app_lib::database::migrations::run_migrations;
use app_lib::database::models::HistoryFilter;
use app_lib::database::repository::deletion::{
    commit_forget_page_with_options, preview_forget_page, preview_forget_page_with_options,
};
use app_lib::database::repository::workspaces::{
    add_workspace_item, create_workspace, list_workspace_items, list_workspaces, split_workspace,
    WorkspaceItemInput,
};
use app_lib::database::repository::{
    add_privacy_rule, add_tag_to_url, get_or_create_source, list_tags, remove_tag_from_url,
    toggle_favorite,
};
use app_lib::database::sqlcipher::open_encrypted_database;
use app_lib::export::{export_history_to_file, ExportOptions};
use app_lib::history::health::is_safe_public_url;
use app_lib::search::{search_v2, SearchV2Request};
use app_lib::security::backup::{
    capture_post_restore_carryover, execute_encrypted_backup, inspect_backup_health,
    restore_encrypted_backup_flow_with_live_capture, stage_encrypted_backup_bundle_with_operation,
    verify_backup_copy, BackupVaultContext,
};
use app_lib::security::vault::VaultManager;
use rusqlite::{params, Connection};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "browsory_review_{}_{}",
        label,
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn memory_db() -> Connection {
    let mut conn = Connection::open_in_memory().expect("in-memory db");
    run_migrations(&mut conn).expect("run migrations");
    conn
}

fn seed_visit(
    conn: &Connection,
    source_id: i64,
    url: &str,
    domain: &str,
    title: &str,
    visit_time: i64,
    event_hash: &str,
) -> (i64, i64) {
    let norm = app_lib::history::normalize::normalize_url(url).normalized_url;
    conn.execute(
        "INSERT OR IGNORE INTO urls(url, normalized_url, title, domain) VALUES(?1, ?2, ?3, ?4)",
        params![url, norm, title, domain],
    )
    .expect("insert url");
    let url_id: i64 = conn
        .query_row("SELECT id FROM urls WHERE url = ?1", [url], |r| r.get(0))
        .expect("select url_id");
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, event_hash, imported_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?4)",
        params![source_id, url_id, visit_time, visit_time, event_hash],
    )
    .expect("insert visit");
    let visit_id = conn.last_insert_rowid();
    (url_id, visit_id)
}

#[test]
fn p0_remote_backup_staging_does_not_pollute_local_backups_table() {
    let root = temp_dir("remote_stage");
    let vault = VaultManager::new(root.clone());
    let rec_key = vault
        .create_vault("ReviewPass-1234!")
        .expect("create vault");
    vault
        .confirm_recovery_key(&rec_key)
        .expect("confirm recovery key");

    let op = vault.begin_operation().expect("begin operation");
    let key = vault.master_key().expect("master key");
    let env = vault.envelope().expect("envelope");
    let stage_dir = root.join("temp").join("ephemeral-stage");
    fs::create_dir_all(&stage_dir).unwrap();

    let bundle_bytes = stage_encrypted_backup_bundle_with_operation(
        &op,
        BackupVaultContext {
            app_dir: &root,
            backups_dir: &stage_dir,
            key: &key,
            envelope: &env,
        },
        "remote_g6a",
    )
    .expect("stage bundle");
    assert!(
        bundle_bytes.len() > 1024,
        "bundle must contain full encrypted backup zip"
    );

    // Verify the returned bundle bytes are a real verifiable backup copy
    let check_zip = root.join("temp").join("verify.browsory-backup");
    fs::write(&check_zip, &bundle_bytes).unwrap();
    let report = verify_backup_copy(&check_zip, None, None, Some(&key), Some(&env))
        .expect("verify staged bundle");
    assert!(report.valid);

    // Local `backups` table MUST remain completely clean and health check MUST report 0 corrupted files
    op.with_read_conn(|conn| {
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM backups", [], |r| r.get(0))?;
        assert_eq!(
            count, 0,
            "remote staging must not register ephemeral paths in local backups"
        );
        let health = inspect_backup_health(conn, &root)?;
        assert_eq!(health.missing_or_corrupt_count, 0);
        Ok(())
    })
    .expect("inspect health");

    drop(op);
    vault.lock().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn p0_restore_advances_session_generation_and_preserves_distinct_exact_url_tombstones() {
    let root = temp_dir("restore_gen_tomb");
    let backups_dir = root.join("backups");
    fs::create_dir_all(&backups_dir).unwrap();
    let vault = VaultManager::new(root.clone());
    let rec_key = vault
        .create_vault("RestorePass-9876!")
        .expect("create vault");
    vault
        .confirm_recovery_key(&rec_key)
        .expect("confirm recovery key");

    let op1 = vault.begin_operation().expect("op1");
    let gen_before = op1.session_generation();

    // Seed two distinct exact URLs that share the same normalized_url, plus a detached variant doc
    // and two visits across different source epochs with the same native_id.
    let (src_id, url_a, url_b, keep_url_id, orphan_url_id) = op1
        .with_conn(|conn| {
            let src = get_or_create_source(conn, "chrome", "Default", "manual", "/tmp/h")?.id;
            let (ua, _va) = seed_visit(
                conn,
                src,
                "https://example.org/article#section-a",
                "example.org",
                "Article Alpha",
                1_700_000_001_000,
                "ev-alpha",
            );
            let (ub, _vb) = seed_visit(
                conn,
                src,
                "https://example.org/article#section-b",
                "example.org",
                "Article Beta",
                1_700_000_002_000,
                "ev-beta",
            );
            let (u_keep, v_keep_e1) = seed_visit(
                conn,
                src,
                "https://keep.example.org/doc",
                "keep.example.org",
                "Keep Doc",
                1_700_000_003_000,
                "ev-keep-e1",
            );
            let (_u_keep2, v_keep_e2) = seed_visit(
                conn,
                src,
                "https://keep.example.org/doc",
                "keep.example.org",
                "Keep Doc",
                1_700_000_004_000,
                "ev-keep-e2",
            );
            conn.execute(
                "INSERT INTO visit_event_keys(visit_id, source_uuid, epoch, native_id, legacy_event_hash)
                 VALUES(?1, 'src-u1', 1, 777, 'ev-keep-e1')",
                params![v_keep_e1],
            )?;
            conn.execute(
                "INSERT INTO visit_event_keys(visit_id, source_uuid, epoch, native_id, legacy_event_hash)
                 VALUES(?1, 'src-u1', 2, 777, 'ev-keep-e2')",
                params![v_keep_e2],
            )?;

            let (u_orphan, _v_orphan) = seed_visit(
                conn,
                src,
                "https://orphan.example.org/gone",
                "orphan.example.org",
                "Orphan",
                1_700_000_005_000,
                "ev-orphan",
            );
            conn.execute(
                "INSERT INTO link_health(url_id, status_code, is_alive, last_checked_at) VALUES(?1, 200, 1, 1700000005000)",
                params![u_orphan],
            )?;

            // Detached document (`url_id IS NULL`) sharing normalized_url with a variant forget target
            let (_u_var, _v_var) = seed_visit(
                conn,
                src,
                "https://variant.example.org/post#part-1",
                "variant.example.org",
                "Variant Post",
                1_700_000_006_000,
                "ev-variant",
            );
            Ok((src, ua, ub, u_keep, u_orphan))
        })
        .expect("seed data");

    op1.with_conn_mut(|conn| {
        save_document_version(
            conn,
            SaveDocumentVersionPayload {
                url_id: None,
                canonical_url: "https://variant.example.org/post#detached".into(),
                title: Some("Detached Variant".into()),
                domain: Some("variant.example.org".into()),
                markdown: Some("secret variant body".into()),
                raw_html: None,
                capture_method: "manual".into(),
                extractor_version: None,
                assets: vec![],
            },
        )?;
        Ok(())
    })
    .expect("save detached variant doc");

    // Take backup BEFORE forgetting
    let backup = op1
        .with_conn(|conn| {
            execute_encrypted_backup(
                conn,
                &root,
                &backups_dir,
                "pre_forget",
                None,
                &vault.master_key().unwrap(),
                &vault.envelope().unwrap(),
            )
            .map_err(app_lib::error::AppError::System)
        })
        .expect("backup before forget");

    // Now forget BOTH exact URLs separately (include_variants = false), forget variant URL with include_variants = true,
    // record epoch-1 exclusion for native_id=777, and record exclusion for ev-orphan.
    let stale_preview = op1
        .with_conn_mut(|conn| {
            let p_a = preview_forget_page(conn, url_a, false, gen_before)?;
            commit_forget_page_with_options(
                conn,
                &p_a.preview_token,
                gen_before,
                Some(url_a),
                Some(false),
                Some(true),
            )?;
            let p_b = preview_forget_page(conn, url_b, false, gen_before)?;
            commit_forget_page_with_options(
                conn,
                &p_b.preview_token,
                gen_before,
                Some(url_b),
                Some(false),
                Some(true),
            )?;

            // Verify BOTH exact tombstones coexist in page_forget_tombstones
            let tomb_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM page_forget_tombstones WHERE include_variants = 0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(tomb_count, 2, "two distinct exact URLs sharing normalized_url must keep two tombstones");

            // Forget variant URL with include_variants = true
            let var_uid: i64 = conn.query_row(
                "SELECT id FROM urls WHERE url = 'https://variant.example.org/post#part-1'",
                [],
                |r| r.get(0),
            )?;
            let p_var = preview_forget_page(conn, var_uid, true, gen_before)?;
            commit_forget_page_with_options(
                conn,
                &p_var.preview_token,
                gen_before,
                Some(var_uid),
                Some(true),
                Some(true),
            )?;

            // Add epoch-1 exclusion for src-u1/native_id=777 (with distinct event_hash to exercise visit_event_keys path)
            // and exclusion for ev-orphan.
            conn.execute(
                "INSERT INTO visit_exclusions(event_hash, source_id, source_visit_id, deleted_at, source_uuid, epoch, native_id)
                 VALUES('ev-keep-e1-key-path', ?1, 777, 1700000010000, 'src-u1', 1, 777)",
                params![src_id],
            )?;
            conn.execute(
                "INSERT INTO visit_exclusions(event_hash, source_id, source_visit_id, deleted_at)
                 VALUES('ev-orphan', ?1, 1700000005000, 1700000010000)",
                params![src_id],
            )?;

            // Issue a preview token BEFORE restore to verify it becomes invalid AFTER restore
            preview_forget_page_with_options(conn, keep_url_id, false, false, gen_before)
        })
        .expect("forgets & pre-restore preview");

    // Restore the pre-forget backup with atomic live carryover capture (mirrors production flow)
    let current_key = vault.master_key();
    let current_env = vault.envelope();
    let mut replacement_slot = None;
    let (restored_key, restored_env) = restore_encrypted_backup_flow_with_live_capture(
        &PathBuf::from(&backup.file_path),
        &root,
        Some("RestorePass-9876!"),
        None,
        current_key.as_ref(),
        current_env.as_ref(),
        || {
            let (rep, carryover) = vault
                .begin_replacement_with_capture(op1, capture_post_restore_carryover)
                .map_err(|e| e.to_string())?;
            replacement_slot = Some(rep);
            Ok(Some(carryover))
        },
    )
    .expect("restore with live capture");
    let replacement = replacement_slot.expect("replacement acquired");
    let restored_conn =
        open_encrypted_database(&root.join("archive.db"), restored_key.as_bytes(), false)
            .expect("open restored encrypted db");
    replacement
        .install(restored_conn, restored_key, restored_env)
        .expect("install restored vault");

    let op2 = vault.begin_operation().expect("op2 after restore");
    let gen_after = op2.session_generation();
    assert_ne!(
        gen_after, gen_before,
        "restoring a backup must advance session_generation to invalidate pre-restore tokens"
    );

    op2.with_conn_mut(|conn| {
        // 1. Pre-restore forget token must be rejected under the new session generation
        let err = commit_forget_page_with_options(
            conn,
            &stale_preview.preview_token,
            gen_after,
            Some(keep_url_id),
            Some(false),
            Some(false),
        )
        .unwrap_err();
        assert!(err.to_string().contains("会话"));

        // 2. Both exact forgotten URLs sharing normalized_url must stay purged (no resurrection of alpha or beta)
        let alpha_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE url LIKE 'https://example.org/article#section-%'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(alpha_left, 0, "neither exact forgotten URL may resurrect");

        // 3. Detached variant document (url_id IS NULL) must also be purged by include_variants tombstone
        let detached_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM documents WHERE canonical_url = 'https://variant.example.org/post#detached'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(detached_left, 0, "detached variant doc must be purged on restore");

        // 4. Epoch-1 visit purged, epoch-2 visit with same (source_uuid, native_id) PRESERVED
        let e1_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM visits WHERE event_hash = 'ev-keep-e1'",
            [],
            |r| r.get(0),
        )?;
        let e2_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM visits WHERE event_hash = 'ev-keep-e2'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(e1_left, 0);
        assert_eq!(e2_left, 1, "epoch-2 visit must NOT be deleted by epoch-1 exclusion");

        // 5. Orphan URL purged along with its derived link_health row
        let orphan_url_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM urls WHERE id = ?1",
            [orphan_url_id],
            |r| r.get(0),
        )?;
        let orphan_health_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM link_health WHERE url_id = ?1",
            [orphan_url_id],
            |r| r.get(0),
        )?;
        assert_eq!(orphan_url_left, 0);
        assert_eq!(orphan_health_left, 0);
        Ok(())
    })
    .expect("post-restore assertions");

    drop(op2);
    vault.lock().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn p1_hidden_rules_enforced_across_tags_favorites_archives_versions_workspaces_and_knowledge() {
    let mut conn = memory_db();
    let src = get_or_create_source(&conn, "chrome", "Default", "manual", "/tmp/h")
        .unwrap()
        .id;
    let (pub_uid, _pub_vid) = seed_visit(
        &conn,
        src,
        "https://docs.rust-lang.org/book/ch01.html",
        "docs.rust-lang.org",
        "Rust Programming Language Book",
        1_700_000_001_000,
        "ev-pub",
    );
    let (hid_uid, _hid_vid) = seed_visit(
        &conn,
        src,
        "https://secret.example.org/notes",
        "secret.example.org",
        "Rust Secret Notes",
        1_700_000_002_000,
        "ev-hid",
    );

    // Tag & archive & version BEFORE adding hidden rule so we can test read/delete/list boundaries
    add_tag_to_url(&conn, pub_uid, "shared-tag").unwrap();
    add_tag_to_url(&conn, hid_uid, "shared-tag").unwrap();
    add_tag_to_url(&conn, hid_uid, "secret-only-tag").unwrap();
    let app_dir = temp_dir("hidden_boundary");
    let hid_arch = save_offline_archive(
        &app_dir,
        &conn,
        SaveArchivePayload {
            url_id: hid_uid,
            title: Some("Secret".into()),
            author: None,
            markdown: Some("secret body".into()),
            html: None,
            archive_level: "markdown".into(),
        },
    )
    .unwrap();
    let hid_ver = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(hid_uid),
            canonical_url: "https://secret.example.org/notes".into(),
            title: Some("Secret Ver".into()),
            domain: Some("secret.example.org".into()),
            markdown: Some("secret version".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    )
    .unwrap();

    // Also save 105 hidden versions + 1 older public version to test SQL LIMIT 100 ordering
    let pub_ver = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(pub_uid),
            canonical_url: "https://docs.rust-lang.org/book/ch01.html".into(),
            title: Some("Public Rust".into()),
            domain: Some("docs.rust-lang.org".into()),
            markdown: Some("public rust doc".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    )
    .unwrap();
    for i in 0..105 {
        save_document_version(
            &mut conn,
            SaveDocumentVersionPayload {
                url_id: None,
                canonical_url: format!("https://secret.example.org/bulk/{i}"),
                title: Some(format!("Hidden Bulk {i}")),
                domain: Some("secret.example.org".into()),
                markdown: Some(format!("bulk hidden {i}")),
                raw_html: None,
                capture_method: "manual".into(),
                extractor_version: None,
                assets: vec![],
            },
        )
        .unwrap();
    }

    // Create workspace with 1 public + 1 hidden item BEFORE adding hidden rule
    let ws = create_workspace(&conn, "Research", None).unwrap();
    let pub_item = add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: Some(pub_uid),
            doc_uuid: None,
            pinned_version_id: None,
            quote_anchor: None,
            quote_text: None,
            note: None,
            tags: vec![],
        },
    )
    .unwrap();
    let hid_item = add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: Some(hid_uid),
            doc_uuid: None,
            pinned_version_id: None,
            quote_anchor: None,
            quote_text: None,
            note: None,
            tags: vec![],
        },
    )
    .unwrap();

    // Activate hidden rule for secret.example.org
    add_privacy_rule(&conn, "secret.example.org", "hidden").unwrap();

    // 1. list_tags must exclude hidden URL counts
    let tags = list_tags(&conn).unwrap();
    let shared = tags.iter().find(|t| t.name == "shared-tag").unwrap();
    assert_eq!(shared.count, 1, "shared-tag must count only non-hidden URL");
    let secret_only = tags.iter().find(|t| t.name == "secret-only-tag").unwrap();
    assert_eq!(secret_only.count, 0, "hidden-only tag count must be 0");

    // 2. Mutation endpoints must reject hidden URLs
    assert!(toggle_favorite(&conn, hid_uid).is_err());
    assert!(add_tag_to_url(&conn, hid_uid, "new-tag").is_err());
    assert!(remove_tag_from_url(&conn, hid_uid, "shared-tag").is_err());
    assert!(save_offline_archive(
        &app_dir,
        &conn,
        SaveArchivePayload {
            url_id: hid_uid,
            title: None,
            author: None,
            markdown: Some("update".into()),
            html: None,
            archive_level: "markdown".into(),
        }
    )
    .is_err());
    assert!(delete_offline_archive(&app_dir, &conn, &hid_arch.page_uuid).is_err());
    assert!(delete_document_version(&mut conn, hid_ver.id).is_err());

    // 3. save_document_version must reject hidden url_id with spoofed public canonical_url,
    // and reject mismatched url_id/canonical_url ownership
    assert!(save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(hid_uid),
            canonical_url: "https://public.example.org/spoofed".into(),
            title: None,
            domain: Some("public.example.org".into()),
            markdown: Some("spoof".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        }
    )
    .is_err());
    assert!(save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(pub_uid),
            canonical_url: "https://other.example.org/different".into(),
            title: None,
            domain: Some("other.example.org".into()),
            markdown: Some("mismatch".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        }
    )
    .is_err());

    // 4. list_document_versions(None, None) must still find the public version even after 105 newer hidden versions
    let visible_versions = list_document_versions(&conn, None, None).unwrap();
    assert_eq!(visible_versions.len(), 1);
    assert_eq!(visible_versions[0].id, pub_ver.id);

    // 5. Workspace pinned_version_id hidden check & split_workspace validation
    assert!(add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws.id,
            url_id: None,
            doc_uuid: None,
            pinned_version_id: Some(hid_ver.id),
            quote_anchor: None,
            quote_text: None,
            note: None,
            tags: vec![],
        }
    )
    .is_err());

    // split_workspace with nonexistent ID or hidden item must fail AND leave NO empty workspace behind
    let ws_count_before = list_workspaces(&conn).unwrap().len();
    assert!(split_workspace(&mut conn, "Invalid Split", &[999_999]).is_err());
    assert!(split_workspace(&mut conn, "Hidden Split", &[hid_item.id]).is_err());
    assert_eq!(list_workspaces(&conn).unwrap().len(), ws_count_before);

    // Valid split with duplicate IDs deduplicates cleanly and reports exact moved count
    let split_ws = split_workspace(&mut conn, "Clean Split", &[pub_item.id, pub_item.id]).unwrap();
    assert_eq!(split_ws.item_count, 1);
    assert_eq!(list_workspace_items(&conn, split_ws.id).unwrap().len(), 1);

    // 6. Topic suggestions SQL filtering happens BEFORE LIMIT
    for i in 0..5 {
        seed_visit(
            &conn,
            src,
            &format!("https://secret.example.org/github/rust/{i}"),
            "secret.example.org",
            "Rust GitHub Hidden",
            1_700_000_100_000 + i,
            &format!("ev-hid-topic-{i}"),
        );
    }
    let generated = generate_topic_suggestions(&mut conn, 1).unwrap();
    assert_eq!(
        generated.len(),
        1,
        "LIMIT 1 must apply AFTER excluding hidden URLs"
    );
    assert_eq!(generated[0].url_id, pub_uid);
    let listed = list_topic_suggestions(&conn, Some("pending"), 1).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].url_id, pub_uid);

    let _ = fs::remove_dir_all(&app_dir);
}

#[test]
fn p1_export_preserves_ai_scope_with_visit_ids() {
    let conn = memory_db();
    let src = get_or_create_source(&conn, "chrome", "Default", "manual", "/tmp/h")
        .unwrap()
        .id;
    let (_, pub_vid) = seed_visit(
        &conn,
        src,
        "https://public.example.org/a",
        "public.example.org",
        "Public",
        1_700_000_001_000,
        "exp-pub",
    );
    let (_, priv_vid) = seed_visit(
        &conn,
        src,
        "https://bank.example.org/account",
        "bank.example.org",
        "Private Bank",
        1_700_000_002_000,
        "exp-priv",
    );
    add_privacy_rule(&conn, "bank.example.org", "private").unwrap();

    let out_dir = temp_dir("export_ai_scope");
    let out_file = out_dir.join("selected.json");
    let filter = HistoryFilter {
        ai_scope: true,
        ..Default::default()
    };
    let exported = export_history_to_file(
        &conn,
        &ExportOptions {
            format: "json".into(),
            file_path: out_file.to_string_lossy().into_owned(),
            filter: Some(filter),
            visit_ids: Some(vec![pub_vid, priv_vid]),
            columns: Some(vec!["url".into()]),
        },
    )
    .expect("export selected with ai_scope");
    assert_eq!(exported, 1);
    let content = fs::read_to_string(&out_file).unwrap();
    assert!(content.contains("public.example.org"));
    assert!(!content.contains("bank.example.org"));
    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn p1_ssrf_url_validation_rejects_trailing_dot_single_label_internal_and_credentials() {
    for blocked in [
        "http://localhost./admin",
        "http://printer.local./status",
        "http://intranet/secret",
        "http://router.lan/",
        "http://box.home.arpa/",
        "http://corp.internal./",
        "https://user:pass@example.com/path",
        "https://user@example.com/path",
    ] {
        assert!(
            is_safe_public_url(blocked).is_err(),
            "SSRF guard must reject {blocked}"
        );
    }
    assert!(is_safe_public_url("https://example.com/docs").is_ok());
}

#[test]
fn p1_sanitize_offline_html_handles_rawtext_quotes_abrupt_comments_and_entity_attrs() {
    let raw_script = "<script>var s = '<a href=\"x\">';</script><p>Safe Content</p>";
    let clean_script = sanitize_offline_html(raw_script);
    assert!(
        clean_script.contains("<p>Safe Content</p>"),
        "got: {clean_script}"
    );
    assert!(!clean_script.contains("var s"));

    let raw_abrupt = "<!--><p>After Short 1</p><!---><p>After Short 2</p>";
    let clean_abrupt = sanitize_offline_html(raw_abrupt);
    assert!(
        clean_abrupt.contains("<p>After Short 1</p>"),
        "got: {clean_abrupt}"
    );
    assert!(
        clean_abrupt.contains("<p>After Short 2</p>"),
        "got: {clean_abrupt}"
    );

    let raw_attrs = r#"<a href="&#35;section-1">Jump</a><img src="&#97;ssets/pic.png" alt="ok" /><img src="assets/a\..\b.png" />"#;
    let clean_attrs = sanitize_offline_html(raw_attrs);
    assert!(
        clean_attrs.contains(r##"href="#section-1""##),
        "got: {clean_attrs}"
    );
    assert!(!clean_attrs.contains("&amp;#35;"), "got: {clean_attrs}");
    assert!(
        clean_attrs.contains(r#"src="assets/pic.png""#),
        "got: {clean_attrs}"
    );
    assert!(!clean_attrs.contains("b.png"), "got: {clean_attrs}");
}

#[test]
fn p1_cloud_grounded_qa_preview_redacts_pii_and_tokens() {
    let conn = memory_db();
    let src = get_or_create_source(&conn, "chrome", "Default", "manual", "/tmp/h")
        .unwrap()
        .id;
    let (_, vid) = seed_visit(
        &conn,
        src,
        "https://docs.example.org/guide",
        "docs.example.org",
        "Contact alice@example.com with Bearer fixture-token-1234567890abcdef",
        1_700_000_001_000,
        "qa-pii",
    );

    let cloud_preview = issue_bound_ai_preview(
        &conn,
        "Summarize the guide",
        &[vid],
        false,
        1,
        "https://api.openai.com/v1",
        "gpt-4o-mini",
    )
    .expect("cloud preview");
    assert_eq!(cloud_preview.evidence.len(), 1);
    assert!(!cloud_preview.evidence[0]
        .title
        .contains("alice@example.com"));
    assert!(!cloud_preview.evidence[0]
        .title
        .contains("fixture-token-1234567890abcdef"));
    assert!(cloud_preview
        .stripped_fields
        .iter()
        .any(|f| f == "pii_and_tokens_redacted"));

    let local_preview = issue_bound_ai_preview(
        &conn,
        "Summarize the guide",
        &[vid],
        false,
        1,
        "http://127.0.0.1:11434/v1",
        "llama3",
    )
    .expect("local preview");
    assert_eq!(local_preview.evidence.len(), 1);
    assert!(!local_preview
        .stripped_fields
        .iter()
        .any(|f| f == "pii_and_tokens_redacted"));
}

#[test]
fn p1_search_v2_cursor_binds_browsers_profiles_deep_search_and_index_generation() {
    let conn = memory_db();
    let s1 = get_or_create_source(&conn, "chrome", "Default", "manual", "/tmp/c1")
        .unwrap()
        .id;
    let s2 = get_or_create_source(&conn, "edge", "Work", "manual", "/tmp/e1")
        .unwrap()
        .id;
    for i in 0..4 {
        seed_visit(
            &conn,
            s1,
            &format!("https://rust.example.org/p/{i}"),
            "rust.example.org",
            &format!("Rust Guide {i}"),
            1_700_000_000_000 + i * 1000,
            &format!("s1-{i}"),
        );
        seed_visit(
            &conn,
            s2,
            &format!("https://rust.example.org/w/{i}"),
            "rust.example.org",
            &format!("Rust Work {i}"),
            1_700_000_010_000 + i * 1000,
            &format!("s2-{i}"),
        );
    }

    let never_cancel = Arc::new(|| false);
    let base_req = SearchV2Request {
        query: "Rust".into(),
        browsers: Some(vec!["chrome".into()]),
        profiles: Some(vec!["Default".into()]),
        page_size: Some(2),
        deep_search: false,
        ..Default::default()
    };
    let page1 = search_v2(&conn, &base_req, never_cancel.clone()).expect("page 1");
    let cursor = page1.next_cursor.expect("must return next_cursor");

    // Changing browsers invalidates cursor
    let mut bad_browser = base_req.clone();
    bad_browser.browsers = Some(vec!["edge".into()]);
    bad_browser.cursor = Some(cursor.clone());
    assert!(search_v2(&conn, &bad_browser, never_cancel.clone())
        .unwrap_err()
        .to_string()
        .contains("STALE_CURSOR"));

    // Changing profiles invalidates cursor
    let mut bad_profile = base_req.clone();
    bad_profile.profiles = Some(vec!["Work".into()]);
    bad_profile.cursor = Some(cursor.clone());
    assert!(search_v2(&conn, &bad_profile, never_cancel.clone())
        .unwrap_err()
        .to_string()
        .contains("STALE_CURSOR"));

    // Changing deep_search invalidates cursor
    let mut bad_deep = base_req.clone();
    bad_deep.deep_search = true;
    bad_deep.cursor = Some(cursor.clone());
    assert!(search_v2(&conn, &bad_deep, never_cancel.clone())
        .unwrap_err()
        .to_string()
        .contains("STALE_CURSOR"));

    // Same query with cursor succeeds
    let mut page2_req = base_req.clone();
    page2_req.cursor = Some(cursor.clone());
    assert!(search_v2(&conn, &page2_req, never_cancel.clone()).is_ok());

    // Bumping index_generation invalidates cursor
    conn.execute(
        "INSERT INTO search_meta(key, value) VALUES('index_generation', '2')
         ON CONFLICT(key) DO UPDATE SET value = '2'",
        [],
    )
    .unwrap();
    assert!(search_v2(&conn, &page2_req, never_cancel)
        .unwrap_err()
        .to_string()
        .contains("STALE_CURSOR"));
}
