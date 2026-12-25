//! G4 Integration Suite (T40-T43):
//! - T40/T41: Immutable document versions, content-addressed blob dedup & GC, strict offline HTML
//!   sanitization (0 scripts/iframes/forms/external fetches), version diff, tamper detection, and forget cascade.
//! - T42: Extension Native Messaging pairing, chunked capture with SHA-256 verification, revocation,
//!   incognito/internal URL rejection, nonce replay rejection.
//! - T43: Research workspaces, pinned version survival after URL deletion, missing-reference detection,
//!   hidden URL filtering, merge/split, and readable bundle export.

use app_lib::archive::native_receiver::{
    list_extension_clients, pair_extension_client, receive_native_capture_chunk,
    revoke_extension_client, NativeCaptureChunk,
};
use app_lib::archive::versions::{
    delete_document_version, diff_document_versions, get_document_version, list_document_versions,
    sanitize_offline_html, save_document_version, SaveDocumentVersionPayload, VersionAssetInput,
};
use app_lib::database::migrations;
use app_lib::database::repository::deletion::{commit_forget_page_checked, preview_forget_page};
use app_lib::database::repository::workspaces::{
    add_workspace_item, create_workspace, delete_workspace, export_workspace_bundle,
    list_workspace_items, list_workspaces, merge_workspaces, split_workspace, WorkspaceItemInput,
};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

fn setup_conn() -> Connection {
    let mut conn = Connection::open_in_memory().expect("in-memory sqlite");
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    migrations::run_migrations(&mut conn).expect("migrations v1..v21");
    conn
}

fn insert_url(conn: &Connection, url: &str, title: &str, domain: &str) -> i64 {
    conn.execute(
        "INSERT INTO urls(url, title, domain) VALUES(?1, ?2, ?3)",
        params![url, title, domain],
    )
    .unwrap();
    conn.last_insert_rowid()
}

#[test]
fn t40_t41_versions_blob_dedup_sanitization_diff_tamper_and_forget_gc() {
    let mut conn = setup_conn();
    let url_id = insert_url(
        &conn,
        "https://docs.example.com/guide",
        "Offline Guide",
        "docs.example.com",
    );

    let shared_png = b"FAKE_PNG_BYTES_CONTENT_ADDRESSED_DEDUP_TEST_1234567890".to_vec();
    let v1 = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(url_id),
            canonical_url: "https://docs.example.com/guide".into(),
            title: Some("Offline Guide v1".into()),
            domain: Some("docs.example.com".into()),
            markdown: Some("# Guide\nLine A\nLine B\n".into()),
            raw_html: Some(
                r#"<html><head><script>alert(1)</script><link rel="stylesheet" href="https://evil.test/x.css"></head>
                <body><h1 onclick="steal()">Guide</h1><iframe src="https://evil.test/f"></iframe>
                <form action="https://evil.test/post"><input name="pw"/></form>
                <img src="https://tracker.test/pixel.png" alt="px"/><p>Line A</p></body></html>"#
                    .into(),
            ),
            capture_method: "manual".into(),
            extractor_version: Some("test-v1".into()),
            assets: vec![VersionAssetInput {
                asset_name: "diagram.png".into(),
                mime_type: "image/png".into(),
                bytes: shared_png.clone(),
            }],
        },
    )
    .expect("save v1");
    assert_eq!(v1.version_number, 1);
    assert_eq!(v1.asset_count, 1);

    // Save v2 reusing identical asset bytes -> blob must be deduplicated with ref_count = 2
    let v2 = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(url_id),
            canonical_url: "https://docs.example.com/guide".into(),
            title: Some("Offline Guide v2".into()),
            domain: Some("docs.example.com".into()),
            markdown: Some("# Guide\nLine A\nLine C\n".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: Some("test-v1".into()),
            assets: vec![VersionAssetInput {
                asset_name: "diagram-copy.png".into(),
                mime_type: "image/png".into(),
                bytes: shared_png.clone(),
            }],
        },
    )
    .expect("save v2");
    assert_eq!(v2.version_number, 2);
    assert_eq!(v2.doc_uuid, v1.doc_uuid);

    let (blob_rows, ref_count): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(MAX(ref_count), 0) FROM content_blobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(blob_rows, 1, "identical assets must deduplicate to 1 blob");
    assert_eq!(
        ref_count, 2,
        "two versions referencing 1 blob must yield ref_count=2"
    );

    // Verify strict HTML sanitization (0 scripts/iframes/forms/external fetches)
    let detail_v1 = get_document_version(&conn, v1.id)
        .unwrap()
        .expect("v1 detail");
    assert!(detail_v1.integrity_verified);
    let html = detail_v1.sanitized_html.as_deref().unwrap();
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("<script"), "script tag leaked: {html}");
    assert!(!lower.contains("<iframe"), "iframe tag leaked: {html}");
    assert!(!lower.contains("<form"), "form tag leaked: {html}");
    assert!(
        !lower.contains("https://tracker.test"),
        "external img src leaked: {html}"
    );
    assert!(!lower.contains("onclick"), "event handler leaked: {html}");

    // Pure sanitizer check for javascript: URLs
    let clean = sanitize_offline_html(r#"<a href="javascript:alert(1)">click</a>"#);
    assert!(!clean.to_ascii_lowercase().contains("javascript:"));

    // Verify line-level diff between v1 and v2
    let diff = diff_document_versions(&conn, v1.id, v2.id).expect("diff");
    assert!(diff.added_lines >= 1 && diff.removed_lines >= 1);

    // Tamper content_sha256 -> integrity_verified must flip to false (explicit detection)
    conn.execute(
        "UPDATE document_versions SET content_sha256 = '0000tampered' WHERE id = ?1",
        params![v2.id],
    )
    .unwrap();
    let tampered = get_document_version(&conn, v2.id).unwrap().unwrap();
    assert!(
        !tampered.integrity_verified,
        "tampered version must be flagged"
    );

    // Delete v1 -> blob ref_count drops to 1 and blob stays alive for v2
    assert!(delete_document_version(&mut conn, v1.id).unwrap());
    let ref_after_v1: i64 = conn
        .query_row("SELECT ref_count FROM content_blobs LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(ref_after_v1, 1);

    // Hidden URL must fail-closed on save_document_version
    conn.execute(
        "INSERT INTO privacy_rules(pattern, rule_type, enabled, created_at) VALUES('secret.internal', 'hidden', 1, 0)",
        [],
    )
    .unwrap();
    let hidden_err = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: None,
            canonical_url: "https://secret.internal/memo".into(),
            title: Some("Secret".into()),
            domain: Some("secret.internal".into()),
            markdown: Some("classified".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    );
    assert!(
        hidden_err.is_err(),
        "hidden URL must be denied from archiving"
    );

    // Commit forget on url_id -> documents, document_versions, and content_blobs must be 100% erased
    let preview = preview_forget_page(&conn, url_id, false, 1).expect("preview");
    commit_forget_page_checked(
        &mut conn,
        &preview.preview_token,
        1,
        Some(url_id),
        Some(false),
    )
    .expect("commit forget");

    assert!(list_document_versions(&conn, Some(url_id), None)
        .unwrap()
        .is_empty());
    let remaining_blobs: i64 = conn
        .query_row("SELECT COUNT(*) FROM content_blobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        remaining_blobs, 0,
        "forgetting URL must GC its encrypted blobs"
    );
}

#[test]
fn t42_extension_pairing_chunked_capture_and_security_rejections() {
    let mut conn = setup_conn();

    // Unsupported browser family rejected
    assert!(pair_extension_client(&conn, "safari", "abcdefghijklmnop", "Bad").is_err());

    let issued = pair_extension_client(
        &conn,
        "chrome",
        "abcdefghijklmnopabcdefghijklmnop",
        "Chrome Work",
    )
    .expect("pair chrome");
    let clients = list_extension_clients(&conn).unwrap();
    assert_eq!(clients.len(), 1);
    assert!(clients[0].active);

    // Valid 2-chunk capture with SHA-256 verification
    let part1 = "# Native Captured Article\n\nParagraph one ";
    let part2 = "and paragraph two with verifiable digest.";
    let full = format!("{part1}{part2}");
    let sha = hex::encode(Sha256::digest(full.as_bytes()));
    let nonce = format!("nonce-valid-{}", uuid::Uuid::new_v4());

    let c0 = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token.clone(),
            session_nonce: nonce.clone(),
            chunk_index: 0,
            total_chunks: 2,
            payload_sha256: sha.clone(),
            url: "https://research.example.org/paper-1".into(),
            title: Some("Paper One".into()),
            is_incognito: false,
            chunk_data: part1.into(),
        },
    )
    .expect("chunk 0 accepted");
    assert!(c0.is_none());

    let c1 = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token.clone(),
            session_nonce: nonce.clone(),
            chunk_index: 1,
            total_chunks: 2,
            payload_sha256: sha.clone(),
            url: "https://research.example.org/paper-1".into(),
            title: Some("Paper One".into()),
            is_incognito: false,
            chunk_data: part2.into(),
        },
    )
    .expect("chunk 1 assembled")
    .expect("version summary returned");
    assert_eq!(c1.capture_method, "extension_active_tab");

    // Replaying same nonce must fail
    let replay = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token.clone(),
            session_nonce: nonce,
            chunk_index: 0,
            total_chunks: 1,
            payload_sha256: sha.clone(),
            url: "https://research.example.org/paper-1".into(),
            title: Some("Replay".into()),
            is_incognito: false,
            chunk_data: full.clone(),
        },
    );
    assert!(replay.is_err(), "replayed nonce must be rejected");

    // Incognito capture must fail
    let incog = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token.clone(),
            session_nonce: format!("nonce-incog-{}", uuid::Uuid::new_v4()),
            chunk_index: 0,
            total_chunks: 1,
            payload_sha256: sha.clone(),
            url: "https://research.example.org/private".into(),
            title: None,
            is_incognito: true,
            chunk_data: full.clone(),
        },
    );
    assert!(incog.is_err(), "incognito tab must be rejected");

    // Internal URL (chrome://, file://) must fail
    for bad_url in ["chrome://settings", "edge://flags", "file:///C:/secret.txt"] {
        let res = receive_native_capture_chunk(
            &mut conn,
            NativeCaptureChunk {
                client_id: issued.client.client_id.clone(),
                extension_id: issued.client.extension_id.clone(),
                pairing_token: issued.pairing_token.clone(),
                session_nonce: format!("nonce-bad-{}", uuid::Uuid::new_v4()),
                chunk_index: 0,
                total_chunks: 1,
                payload_sha256: sha.clone(),
                url: bad_url.into(),
                title: None,
                is_incognito: false,
                chunk_data: full.clone(),
            },
        );
        assert!(res.is_err(), "internal URL {bad_url} must be rejected");
    }

    // Revoke client -> subsequent captures must fail immediately
    assert!(revoke_extension_client(&conn, &issued.client.client_id).unwrap());
    let after_revoke = receive_native_capture_chunk(
        &mut conn,
        NativeCaptureChunk {
            client_id: issued.client.client_id.clone(),
            extension_id: issued.client.extension_id.clone(),
            pairing_token: issued.pairing_token,
            session_nonce: format!("nonce-revoked-{}", uuid::Uuid::new_v4()),
            chunk_index: 0,
            total_chunks: 1,
            payload_sha256: sha,
            url: "https://research.example.org/after-revoke".into(),
            title: None,
            is_incognito: false,
            chunk_data: full,
        },
    );
    assert!(after_revoke.is_err(), "revoked extension must be rejected");
}

#[test]
fn t43_workspaces_pinned_versions_broken_refs_merge_split_and_export() {
    let mut conn = setup_conn();
    let u1 = insert_url(
        &conn,
        "https://rust-lang.org/learn",
        "Learn Rust",
        "rust-lang.org",
    );
    let u2 = insert_url(
        &conn,
        "https://hidden.example/doc",
        "Hidden Doc",
        "hidden.example",
    );

    let doc_v1 = save_document_version(
        &mut conn,
        SaveDocumentVersionPayload {
            url_id: Some(u1),
            canonical_url: "https://rust-lang.org/learn".into(),
            title: Some("Learn Rust Snapshot".into()),
            domain: Some("rust-lang.org".into()),
            markdown: Some("Ownership and borrowing rules".into()),
            raw_html: None,
            capture_method: "manual".into(),
            extractor_version: None,
            assets: vec![],
        },
    )
    .expect("save doc");

    let ws_a = create_workspace(&conn, "Rust Study", Some("Core notes")).unwrap();
    let ws_b = create_workspace(&conn, "Scratchpad", None).unwrap();

    let item1 = add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws_a.id,
            url_id: Some(u1),
            doc_uuid: Some(doc_v1.doc_uuid.clone()),
            pinned_version_id: Some(doc_v1.id),
            quote_anchor: Some("sec-1".into()),
            quote_text: Some("Ownership rules".into()),
            note: Some("Key insight".into()),
            tags: vec!["rust".into()],
        },
    )
    .expect("item1");
    assert_eq!(item1.reference_status, "valid");

    let item2 = add_workspace_item(
        &conn,
        WorkspaceItemInput {
            workspace_id: ws_b.id,
            url_id: Some(u2),
            doc_uuid: None,
            pinned_version_id: None,
            quote_anchor: None,
            quote_text: None,
            note: Some("Sensitive source".into()),
            tags: vec![],
        },
    )
    .expect("item2");

    // Merge ws_b into ws_a
    let moved = merge_workspaces(&mut conn, ws_b.id, ws_a.id).expect("merge");
    assert_eq!(moved, 1);
    assert_eq!(list_workspaces(&conn).unwrap().len(), 1);

    // Hide u2 -> item2 must be filtered out of list_workspace_items and exported bundle
    conn.execute(
        "INSERT INTO privacy_rules(pattern, rule_type, enabled, created_at) VALUES('hidden.example', 'hidden', 1, 0)",
        [],
    )
    .unwrap();
    let visible = list_workspace_items(&conn, ws_a.id).unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, item1.id);

    // Simulate URL deletion (while keeping doc_v1 unattached) -> url_deleted_version_pinned
    conn.execute(
        "UPDATE documents SET url_id = NULL WHERE doc_uuid = ?1",
        params![&doc_v1.doc_uuid],
    )
    .unwrap();
    conn.execute("DELETE FROM urls WHERE id = ?1", params![u1])
        .unwrap();
    let after_url_del = list_workspace_items(&conn, ws_a.id).unwrap();
    assert_eq!(
        after_url_del[0].reference_status,
        "url_deleted_version_pinned"
    );

    // Delete pinned version -> reference_missing
    delete_document_version(&mut conn, doc_v1.id).unwrap();
    let after_ver_del = list_workspace_items(&conn, ws_a.id).unwrap();
    assert_eq!(after_ver_del[0].reference_status, "reference_missing");

    // Split item1 into a new workspace and export bundle
    let ws_c = split_workspace(&mut conn, "Split Target", &[item1.id]).expect("split");
    assert_eq!(ws_c.item_count, 1);
    assert_ne!(item2.id, item1.id);

    let tmp_dir = std::env::temp_dir().join(format!("browsory-g4-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let out_file = tmp_dir.join("research_bundle.json");
    let report = export_workspace_bundle(&conn, ws_c.id, &out_file).expect("export bundle");
    assert_eq!(report.exported_items, 1);
    assert_eq!(report.broken_references, 1);
    let content = std::fs::read_to_string(&out_file).unwrap();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(
        !content.contains("hidden.example"),
        "hidden URL leaked into bundle"
    );
    assert!(content.contains("reference_missing"));
}

#[test]
fn t43_merge_rejects_missing_workspaces_without_losing_empty_source() {
    let mut conn = setup_conn();
    let source = create_workspace(&conn, "Research", Some("Keep this description")).unwrap();
    let target = create_workspace(&conn, "Temporary", None).unwrap();
    assert!(delete_workspace(&conn, target.id).unwrap());

    assert!(merge_workspaces(&mut conn, source.id, target.id).is_err());
    assert!(merge_workspaces(&mut conn, target.id, source.id).is_err());
    let remaining = list_workspaces(&conn).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].workspace_uuid, source.workspace_uuid);
    assert_eq!(remaining[0].description, source.description);
    assert_eq!(remaining[0].updated_at, source.updated_at);

    let valid = create_workspace(&conn, "Destination", None).unwrap();
    assert_eq!(merge_workspaces(&mut conn, source.id, valid.id).unwrap(), 0);
    assert_eq!(list_workspaces(&conn).unwrap()[0].id, valid.id);
}

#[test]
fn t43_merge_rolls_back_if_source_delete_is_skipped() {
    let mut conn = setup_conn();
    let source = create_workspace(&conn, "Source", None).unwrap();
    let target = create_workspace(&conn, "Target", None).unwrap();
    conn.execute_batch(
        "UPDATE workspaces SET updated_at = 0;
         CREATE TRIGGER skip_source_delete BEFORE DELETE ON workspaces
         BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    assert!(merge_workspaces(&mut conn, source.id, target.id).is_err());
    let remaining = list_workspaces(&conn).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|workspace| workspace.updated_at == 0));
}
