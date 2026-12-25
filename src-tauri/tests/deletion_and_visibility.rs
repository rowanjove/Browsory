//! T14 acceptance & regression tests covering A03, A04, and Q5:
//! - Deleted unreferenced URLs are removed from FTS/hybrid/similar/indexing/topics/health
//! - Hidden archives and attachment readers fail closed (and isolate orphan attachments)
//! - Single visit delete, archive removal, and atomic Forget Page do not mis-delete each other
//! - Forget preview tokens invalidate on content change, privacy policy revision, or vault session change
//! - Outbound AI completion, embedding batch, and link health probes never leak deleted/hidden/private
//!   sentinels and discard in-flight results when privacy policy changes mid-request.

use app_lib::{
    ai::topics::auto_tag_unclassified_urls,
    archive::{
        attachments::{
            export_checked, list as list_archive_files, preview as preview_archive_file,
        },
        delete_offline_archive, get_offline_archive, list_offline_archives, save_offline_archive,
        SaveArchivePayload,
    },
    database::{
        migrations::run_migrations,
        repository::{
            add_privacy_rule, add_tag_to_url, commit_forget_page, commit_forget_page_checked,
            delete_visits, find_similar_pages, get_embedding_indexing_status, get_or_create_source,
            get_unindexed_urls, hybrid_search_history, preview_forget_page, save_page_embeddings,
            set_setting, toggle_favorite,
        },
        DbState,
    },
    security::vault::VaultManager,
};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

struct MemoryFixture {
    db: Connection,
    root: PathBuf,
}

impl MemoryFixture {
    fn new() -> Self {
        let mut db = Connection::open_in_memory().unwrap();
        run_migrations(&mut db).unwrap();
        let root = std::env::temp_dir().join(format!("browsory-t14-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        Self { db, root }
    }
}

impl Drop for MemoryFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_url_and_visit(
    conn: &Connection,
    source_id: i64,
    url: &str,
    normalized_url: &str,
    title: &str,
    domain: &str,
    visit_time: i64,
    source_visit_id: i64,
) -> (i64, i64) {
    conn.execute(
        "INSERT INTO urls(url, normalized_url, title, domain) VALUES(?1, ?2, ?3, ?4)",
        params![url, normalized_url, title, domain],
    )
    .unwrap();
    let url_id = conn.last_insert_rowid();
    let event_hash = format!("evt-{source_id}-{source_visit_id}-{url_id}");
    conn.execute(
        "INSERT INTO visits(source_id, url_id, source_visit_id, visit_time, transition, from_visit, visit_duration, event_hash, imported_at)
         VALUES(?1, ?2, ?3, ?4, 0, 0, 0, ?5, ?4)",
        params![source_id, url_id, source_visit_id, visit_time, event_hash],
    )
    .unwrap();
    let visit_id = conn.last_insert_rowid();
    (url_id, visit_id)
}

#[test]
fn a03_deleted_unreferenced_url_is_removed_from_search_indexing_topics_and_health() {
    let fixture = MemoryFixture::new();
    let source =
        get_or_create_source(&fixture.db, "chrome", "Default", "auto", "Synthetic").unwrap();
    let (url_id, visit_id) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://docs.example/rust-sentinel-t14",
        "https://docs.example/rust-sentinel-t14",
        "Rust Sentinel T14 Guide",
        "docs.example",
        1_700_000_000_000,
        101,
    );
    let (other_url_id, _other_visit_id) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://docs.example/rust-keep-t14",
        "https://docs.example/rust-keep-t14",
        "Rust Keep T14 Guide",
        "docs.example",
        1_700_000_010_000,
        102,
    );

    save_page_embeddings(
        &fixture.db,
        &[
            (
                url_id,
                "Rust Sentinel T14 Guide".to_string(),
                vec![1.0, 0.0, 0.0],
                "test-model",
            ),
            (
                other_url_id,
                "Rust Keep T14 Guide".to_string(),
                vec![0.99, 0.01, 0.0],
                "test-model",
            ),
        ],
    )
    .unwrap();
    auto_tag_unclassified_urls(&fixture.db, 50).unwrap();
    fixture
        .db
        .execute(
            "INSERT INTO link_health(url_id, status_code, is_alive, last_checked_at) VALUES(?1, 200, 1, 1700000000000)",
            params![url_id],
        )
        .unwrap();
    fixture
        .db
        .execute(
            "INSERT INTO page_contents(url_id, plain_text, extracted_at) VALUES(?1, 'Unarchived body', 1700000000000)",
            params![url_id],
        )
        .unwrap();

    assert_eq!(delete_visits(&fixture.db, &[visit_id]).unwrap(), 1);

    // Unreferenced URL and all derived rows must be cleaned up.
    let url_exists: i64 = fixture
        .db
        .query_row("SELECT COUNT(*) FROM urls WHERE id = ?1", [url_id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(url_exists, 0);

    let fts_hits: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM urls_fts WHERE urls_fts MATCH 'sentinel'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fts_hits, 0);

    let emb_exists: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM page_embeddings WHERE url_id = ?1",
            [url_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(emb_exists, 0);

    let topic_exists: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM url_topics WHERE url_id = ?1",
            [url_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(topic_exists, 0);

    let health_exists: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM link_health WHERE url_id = ?1",
            [url_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(health_exists, 0);

    let content_exists: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM page_contents WHERE url_id = ?1",
            [url_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(content_exists, 0);

    let hybrid = hybrid_search_history(
        &fixture.db,
        "sentinel",
        Some(&[1.0, 0.0, 0.0]),
        "test-model",
        10,
    )
    .unwrap();
    assert!(hybrid.iter().all(|h| h.url_id != url_id));

    let similar = find_similar_pages(&fixture.db, other_url_id, "test-model", 10).unwrap();
    assert!(similar.iter().all(|s| s.url_id != url_id));

    let status = get_embedding_indexing_status(&fixture.db, "test-model").unwrap();
    assert_eq!(status.total_urls, 1);
    assert_eq!(status.indexed_urls, 1);

    let unindexed = get_unindexed_urls(&fixture.db, "test-model", 50).unwrap();
    assert!(unindexed.is_empty());

    let exclusions: i64 = fixture
        .db
        .query_row("SELECT COUNT(*) FROM visit_exclusions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(exclusions, 1);
}

#[test]
fn a04_hidden_archive_and_orphan_attachments_are_denied_across_readers() {
    let fixture = MemoryFixture::new();
    let source =
        get_or_create_source(&fixture.db, "chrome", "Default", "auto", "Synthetic").unwrap();
    let (hidden_url_id, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://secret.example/board-memo",
        "https://secret.example/board-memo",
        "Board Memo",
        "secret.example",
        1_700_000_000_000,
        201,
    );
    let (public_url_id, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://public.example/handbook",
        "https://public.example/handbook",
        "Public Handbook",
        "public.example",
        1_700_000_010_000,
        202,
    );

    let hidden_archive = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: hidden_url_id,
            archive_level: "full".into(),
            markdown: Some("SECRET_ARCHIVE_SENTINEL".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();
    let public_archive = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: public_url_id,
            archive_level: "full".into(),
            markdown: Some("Public content".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();

    // Seed PNG attachment under the hidden archive and an orphan attachment with valid UUID but unknown owner.
    let png_bytes = b"\x89PNG\r\n\x1a\nSYNTHETIC_SECRET_PNG";
    let png_hash = format!("{:x}", Sha256::digest(png_bytes));
    let orphan_uuid = uuid::Uuid::new_v4().to_string();
    fixture
        .db
        .execute(
            "INSERT INTO legacy_archive_files(page_uuid, relative_name, size_bytes, sha256, content)
             VALUES(?1, 'memo.png', ?2, ?3, ?4)",
            params![
                hidden_archive.page_uuid,
                png_bytes.len() as i64,
                png_hash,
                png_bytes.as_slice()
            ],
        )
        .unwrap();
    fixture
        .db
        .execute(
            "INSERT INTO legacy_archive_files(page_uuid, relative_name, size_bytes, sha256, content)
             VALUES(?1, 'orphan.png', ?2, ?3, ?4)",
            params![
                orphan_uuid,
                png_bytes.len() as i64,
                png_hash,
                png_bytes.as_slice()
            ],
        )
        .unwrap();

    // Before hiding, the archive attachment is accessible.
    assert_eq!(
        list_archive_files(&fixture.db, &hidden_archive.page_uuid)
            .unwrap()
            .len(),
        1
    );

    // Add hidden rule for secret.example.
    add_privacy_rule(&fixture.db, "secret.example", "hidden").unwrap();

    // Direct archive reader must deny hidden URL.
    assert!(
        get_offline_archive(&fixture.root, &fixture.db, hidden_url_id)
            .unwrap()
            .is_none()
    );
    assert!(
        get_offline_archive(&fixture.root, &fixture.db, public_url_id)
            .unwrap()
            .is_some()
    );

    // Archive listing must filter hidden URLs BEFORE pagination.
    let listed = list_offline_archives(&fixture.db, 1, 0).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].page_uuid, public_archive.page_uuid);

    // Attachment list/preview/export must fail closed for hidden archive and orphan rows.
    let export_target = fixture.root.join("out.png");
    assert!(list_archive_files(&fixture.db, &hidden_archive.page_uuid).is_err());
    assert!(preview_archive_file(&fixture.db, &hidden_archive.page_uuid, "memo.png").is_err());
    assert!(export_checked(
        &fixture.db,
        &hidden_archive.page_uuid,
        "memo.png",
        &export_target,
        || Ok(())
    )
    .is_err());
    assert!(!export_target.exists());

    assert!(list_archive_files(&fixture.db, &orphan_uuid).is_err());
    assert!(preview_archive_file(&fixture.db, &orphan_uuid, "orphan.png").is_err());
}

#[test]
fn single_delete_archive_delete_and_forget_page_preserve_boundaries_and_invalidate_stale_tokens() {
    let mut fixture = MemoryFixture::new();
    let source =
        get_or_create_source(&fixture.db, "chrome", "Default", "auto", "Synthetic").unwrap();

    // URL A: visit + favorite + archive; deleting only visits must keep favorite & archive
    // while removing URL A from search/indexing/topics.
    let (url_a, visit_a) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://keep-fav.example/page",
        "https://keep-fav.example/page",
        "Keep Favorite Rust Page",
        "keep-fav.example",
        1_700_000_000_000,
        301,
    );
    toggle_favorite(&fixture.db, url_a).unwrap();
    let archive_a = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: url_a,
            archive_level: "full".into(),
            markdown: Some("Saved offline copy".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();
    delete_visits(&fixture.db, &[visit_a]).unwrap();
    assert!(get_offline_archive(&fixture.root, &fixture.db, url_a)
        .unwrap()
        .is_some());
    let fav_a: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM favorites WHERE url_id = ?1",
            [url_a],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fav_a, 1);
    assert!(get_unindexed_urls(&fixture.db, "m1", 50)
        .unwrap()
        .is_empty());
    assert_eq!(auto_tag_unclassified_urls(&fixture.db, 50).unwrap(), 0);

    // URL B: visit + favorite + archive; deleting offline archive removes archive & page_contents
    // without touching visits or favorites.
    let (url_b, _visit_b) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://keep-visit.example/page",
        "https://keep-visit.example/page",
        "Keep Visit Page",
        "keep-visit.example",
        1_700_000_010_000,
        302,
    );
    toggle_favorite(&fixture.db, url_b).unwrap();
    let archive_b = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: url_b,
            archive_level: "full".into(),
            markdown: Some("Temp offline copy".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();
    delete_offline_archive(&fixture.root, &fixture.db, &archive_b.page_uuid).unwrap();
    let content_b: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM page_contents WHERE url_id = ?1",
            [url_b],
            |r| r.get(0),
        )
        .unwrap();
    let visits_b: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM visits WHERE url_id = ?1",
            [url_b],
            |r| r.get(0),
        )
        .unwrap();
    let fav_b: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM favorites WHERE url_id = ?1",
            [url_b],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(content_b, 0);
    assert_eq!(visits_b, 1);
    assert_eq!(fav_b, 1);
    assert!(archive_a.page_uuid != archive_b.page_uuid);

    // URL C + normalized variant C2: full Forget Page lifecycle & stale token rejection.
    let (url_c, _visit_c1) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://forget.example/doc?utm_source=a",
        "https://forget.example/doc",
        "Forget Doc A",
        "forget.example",
        1_700_000_020_000,
        303,
    );
    let (url_c2, _visit_c2) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://forget.example/doc?utm_source=b",
        "https://forget.example/doc",
        "Forget Doc B",
        "forget.example",
        1_700_000_030_000,
        304,
    );
    toggle_favorite(&fixture.db, url_c).unwrap();
    add_tag_to_url(&fixture.db, url_c, "work").unwrap();
    save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: url_c,
            archive_level: "full".into(),
            markdown: Some("Forget me completely".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();
    save_page_embeddings(
        &fixture.db,
        &[(url_c, "Forget Doc A".into(), vec![0.5, 0.5], "m1")],
    )
    .unwrap();

    // 1. Stale token due to session_generation mismatch.
    let preview_sess = preview_forget_page(&fixture.db, url_c, true, 10).unwrap();
    assert_eq!(preview_sess.url_count, 2);
    assert_eq!(preview_sess.visit_count, 2);
    assert_eq!(preview_sess.favorite_count, 1);
    assert_eq!(preview_sess.tag_link_count, 1);
    assert_eq!(preview_sess.archive_count, 1);
    assert_eq!(preview_sess.embedding_count, 1);
    assert!(commit_forget_page_checked(
        &mut fixture.db,
        &preview_sess.preview_token,
        11,
        Some(url_c),
        Some(true),
    )
    .is_err());

    // 2. Stale token due to content change (tag added after preview).
    let preview_content = preview_forget_page(&fixture.db, url_c, true, 11).unwrap();
    add_tag_to_url(&fixture.db, url_c2, "new-tag").unwrap();
    assert!(commit_forget_page_checked(
        &mut fixture.db,
        &preview_content.preview_token,
        11,
        Some(url_c),
        Some(true),
    )
    .is_err());

    // 3. Stale token due to privacy policy revision change.
    let preview_policy = preview_forget_page(&fixture.db, url_c, true, 11).unwrap();
    add_privacy_rule(&fixture.db, "unrelated.example", "hidden").unwrap();
    assert!(commit_forget_page_checked(
        &mut fixture.db,
        &preview_policy.preview_token,
        11,
        Some(url_c),
        Some(true),
    )
    .is_err());

    // 3b. Omitting explicit scope parameters MUST be rejected (ADR 15, Item 02).
    let preview_unscoped = preview_forget_page(&fixture.db, url_c, true, 11).unwrap();
    assert!(commit_forget_page(&mut fixture.db, &preview_unscoped.preview_token, 11).is_err());

    // 4. Fresh preview commits cleanly with explicit scope and removes all traces + writes visit_exclusions.
    let preview_fresh = preview_forget_page(&fixture.db, url_c, true, 11).unwrap();
    let committed = commit_forget_page_checked(
        &mut fixture.db,
        &preview_fresh.preview_token,
        11,
        Some(url_c),
        Some(true),
    )
    .unwrap();
    assert_eq!(committed.urls_deleted, 2);
    assert_eq!(committed.visits_deleted, 2);
    assert_eq!(committed.exclusions_recorded, 2);
    assert_eq!(committed.archives_deleted, 1);
    assert_eq!(committed.embeddings_deleted, 1);

    // Token cannot be replayed.
    assert!(commit_forget_page_checked(
        &mut fixture.db,
        &preview_fresh.preview_token,
        11,
        Some(url_c),
        Some(true),
    )
    .is_err());

    for uid in [url_c, url_c2] {
        let count: i64 = fixture
            .db
            .query_row("SELECT COUNT(*) FROM urls WHERE id = ?1", [uid], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn forget_preview_fingerprint_invalidates_on_archive_body_update_new_variant_and_derived_changes() {
    let mut fixture = MemoryFixture::new();
    let source =
        get_or_create_source(&fixture.db, "chrome", "Default", "auto", "Synthetic").unwrap();
    let (url_id, _vid) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://fp-test.example/article?ref=1",
        "https://fp-test.example/article",
        "Original Title",
        "fp-test.example",
        1_700_000_000_000,
        701,
    );
    let archive = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id,
            archive_level: "full".into(),
            markdown: Some("Original markdown body v1".into()),
            html: Some("<html><body>v1</body></html>".into()),
            title: Some("Original Archive Title".into()),
            author: None,
        },
    )
    .unwrap();

    // 1. Updating offline archive body in-place (same page_uuid!) MUST invalidate old token.
    let preview_archive = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id,
            archive_level: "full".into(),
            markdown: Some("Updated markdown body v2 with new notes".into()),
            html: Some("<html><body>v2</body></html>".into()),
            title: Some("Original Archive Title".into()),
            author: None,
        },
    )
    .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_archive.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "in-place offline_archives body update must invalidate forget preview token"
    );

    // 2. Updating page_contents directly MUST invalidate old token.
    let preview_pc = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    fixture
        .db
        .execute(
            "UPDATE page_contents SET plain_text = 'Mutated extracted text' WHERE url_id = ?1",
            params![url_id],
        )
        .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_pc.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "page_contents mutation must invalidate forget preview token"
    );

    // 3. Adding a legacy_archive_files attachment under the archive MUST invalidate old token.
    let preview_att = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    let png_bytes = b"\x89PNG\r\n\x1a\nNEW_ATT";
    let png_hash = format!("{:x}", Sha256::digest(png_bytes));
    fixture
        .db
        .execute(
            "INSERT INTO legacy_archive_files(page_uuid, relative_name, sha256, size_bytes, content)
             VALUES(?1, 'shot.png', ?2, ?3, ?4)",
            params![
                archive.page_uuid,
                png_hash,
                png_bytes.len() as i64,
                png_bytes.as_slice()
            ],
        )
        .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_att.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "attachment addition must invalidate forget preview token"
    );

    // 4. Adding a new normalized URL variant when include_variants=true MUST invalidate old token.
    let preview_var = preview_forget_page(&fixture.db, url_id, true, 1).unwrap();
    assert_eq!(preview_var.url_count, 1);
    let (_url_id_2, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://fp-test.example/article?ref=2",
        "https://fp-test.example/article",
        "Variant Two",
        "fp-test.example",
        1_700_000_010_000,
        702,
    );
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_var.preview_token,
            1,
            Some(url_id),
            Some(true),
        )
        .is_err(),
        "newly inserted normalized URL variant must invalidate include_variants=true preview token"
    );

    // 5. Updating embedding or link_health MUST invalidate old token.
    let preview_emb = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    save_page_embeddings(
        &fixture.db,
        &[(url_id, "sample".into(), vec![0.2, 0.8], "m1")],
    )
    .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_emb.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "embedding addition must invalidate forget preview token"
    );

    let preview_health = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    fixture
        .db
        .execute(
            "INSERT INTO link_health(url_id, status_code, is_alive, last_checked_at) VALUES(?1, 200, 1, 1700000020000)",
            params![url_id],
        )
        .unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_health.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "link_health mutation must invalidate forget preview token"
    );

    // 6. Backend commit_forget_page_checked MUST reject mismatched expected_include_variants or expected_url_id.
    let preview_mismatch_variants = preview_forget_page(&fixture.db, url_id, true, 1).unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_mismatch_variants.preview_token,
            1,
            Some(url_id),
            Some(false),
        )
        .is_err(),
        "mismatched expected_include_variants must be rejected by backend"
    );

    let preview_mismatch_url = preview_forget_page(&fixture.db, url_id, false, 1).unwrap();
    assert!(
        commit_forget_page_checked(
            &mut fixture.db,
            &preview_mismatch_url.preview_token,
            1,
            Some(url_id + 999),
            Some(false),
        )
        .is_err(),
        "mismatched expected_url_id must be rejected by backend"
    );

    // Verify neither failed check deleted any URLs.
    let remaining: i64 = fixture
        .db
        .query_row("SELECT COUNT(*) FROM urls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining, 2);
}

#[test]
fn forget_preview_denies_hidden_urls_and_commit_erases_migrated_attachments() {
    let mut fixture = MemoryFixture::new();
    let source =
        get_or_create_source(&fixture.db, "chrome", "Default", "auto", "Synthetic").unwrap();

    let (hidden_uid, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://hidden-forget.example/secret-doc",
        "https://hidden-forget.example/secret-doc",
        "Hidden Forget Target",
        "hidden-forget.example",
        1_700_000_000_000,
        801,
    );
    add_privacy_rule(&fixture.db, "hidden-forget.example", "hidden").unwrap();

    // Direct preview_forget on a hidden URL must fail closed (no URL/count oracle).
    assert!(
        preview_forget_page(&fixture.db, hidden_uid, false, 1).is_err(),
        "preview_forget must deny hidden URLs"
    );

    // Visible URL with an offline archive and migrated legacy_archive_files attachment.
    let (visible_uid, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://erase-att.example/report?v=1",
        "https://erase-att.example/report",
        "Erase Attachment Report",
        "erase-att.example",
        1_700_000_010_000,
        802,
    );
    let (_hidden_variant_uid, _) = insert_url_and_visit(
        &fixture.db,
        source.id,
        "https://erase-att.example/report?secret_variant=1",
        "https://erase-att.example/report",
        "Hidden Variant",
        "erase-att.example",
        1_700_000_020_000,
        803,
    );
    add_privacy_rule(&fixture.db, "secret_variant=1", "hidden").unwrap();

    let archive = save_offline_archive(
        &fixture.root,
        &fixture.db,
        SaveArchivePayload {
            url_id: visible_uid,
            archive_level: "full".into(),
            markdown: Some("Report body".into()),
            html: None,
            title: None,
            author: None,
        },
    )
    .unwrap();
    let png_bytes = b"\x89PNG\r\n\x1a\nFORGET_ATT_SENTINEL";
    let png_hash = format!("{:x}", Sha256::digest(png_bytes));
    fixture
        .db
        .execute(
            "INSERT INTO legacy_archive_files(page_uuid, relative_name, sha256, size_bytes, content)
             VALUES(?1, 'chart.png', ?2, ?3, ?4)",
            params![
                archive.page_uuid,
                png_hash,
                png_bytes.len() as i64,
                png_bytes.as_slice()
            ],
        )
        .unwrap();

    // include_variants=true must NOT expose or delete the hidden variant.
    let preview = preview_forget_page(&fixture.db, visible_uid, true, 1).unwrap();
    assert_eq!(
        preview.url_count, 1,
        "hidden normalized variant must be excluded from forget preview"
    );

    let committed = commit_forget_page_checked(
        &mut fixture.db,
        &preview.preview_token,
        1,
        Some(visible_uid),
        Some(true),
    )
    .unwrap();
    assert_eq!(committed.urls_deleted, 1);
    assert_eq!(committed.archives_deleted, 1);

    // Migrated encrypted attachment rows for the forgotten archive must be erased from SQLCipher.
    let remaining_att: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM legacy_archive_files WHERE page_uuid = ?1",
            params![archive.page_uuid],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining_att, 0,
        "commit_forget must erase legacy_archive_files owned by forgotten archives"
    );
}

struct LoopbackAiServer {
    addr: std::net::SocketAddr,
    base_url: String,
    request_count: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackAiServer {
    fn start(
        expected_requests: usize,
        response_json: String,
        gate: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(false).unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}/v1", addr.port());
        let request_count = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let req_counter = request_count.clone();
        let req_bodies = bodies.clone();
        let stop_flag = stop.clone();

        let handle = std::thread::spawn(move || {
            for idx in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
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
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let body = header_end
                    .map(|end| String::from_utf8_lossy(&buf[end..]).to_string())
                    .unwrap_or_default();
                req_counter.fetch_add(1, Ordering::SeqCst);
                req_bodies.lock().unwrap().push(body);

                if idx == 0 {
                    if let Some((ref hit_tx, ref release_rx)) = gate {
                        let _ = hit_tx.send(());
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    }
                }

                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_json.len(),
                    response_json
                );
                let _ = stream.write_all(http.as_bytes());
                let _ = stream.flush();
            }
        });

        Self {
            addr,
            base_url,
            request_count,
            bodies,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for LoopbackAiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn build_mock_ipc_app(state: DbState) -> tauri::App<tauri::test::MockRuntime> {
    mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::settings::call_ai_completion,
            app_lib::commands::ai::generate_embeddings_batch,
            app_lib::commands::history::check_link_health,
            app_lib::commands::history::get_link_health,
            app_lib::commands::history::preview_forget,
            app_lib::commands::history::commit_forget,
            app_lib::commands::security::add_privacy_rule,
        ])
        .build(mock_context(noop_assets()))
        .unwrap()
}

fn invoke_ipc(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let resp = get_ipc_response(
        webview,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )?;
    let parsed = match resp {
        tauri::ipc::InvokeResponseBody::Json(text) => serde_json::from_str(&text).unwrap(),
        tauri::ipc::InvokeResponseBody::Raw(bytes) => serde_json::json!(bytes),
    };
    Ok(parsed)
}

fn unlocked_vault_state(root: PathBuf) -> (Arc<VaultManager>, DbState) {
    let vault = Arc::new(VaultManager::new(root.clone()));
    let recovery =
        zeroize::Zeroizing::new(vault.create_vault("Synthetic-fixture-password").unwrap());
    vault.confirm_recovery_key(&recovery).unwrap();
    let state = DbState::from_vault(vault.clone(), root);
    (vault, state)
}

#[test]
fn outbound_ai_completion_rejects_free_prompt_and_strips_hidden_private_deleted_records() {
    let root = std::env::temp_dir().join(format!("browsory-t14-ai-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (vault, state) = unlocked_vault_state(root.clone());

    let chat_resp = serde_json::json!({
        "choices": [{ "message": { "content": "OK_SYNTHETIC_SUMMARY" } }]
    })
    .to_string();
    let server = LoopbackAiServer::start(1, chat_resp, None);

    let (allowed_vid, private_vid, hidden_vid, deleted_vid, private_uid, hidden_uid, orphan_uid) = {
        let conn_arc = state.get_connection().unwrap();
        let conn = conn_arc.lock().unwrap();
        set_setting(&conn, "ai_base_url", &server.base_url).unwrap();
        set_setting(&conn, "ai_model", "local-test").unwrap();
        add_privacy_rule(&conn, "private.example", "private").unwrap();
        add_privacy_rule(&conn, "hidden.example", "hidden").unwrap();

        let source = get_or_create_source(&conn, "chrome", "Default", "auto", "Synthetic").unwrap();
        let (_, allowed_vid) = insert_url_and_visit(
            &conn,
            source.id,
            "https://public.example/allowed",
            "https://public.example/allowed",
            "ALLOWED_SENTINEL_TITLE",
            "public.example",
            1_700_000_000_000,
            401,
        );
        let (private_uid, private_vid) = insert_url_and_visit(
            &conn,
            source.id,
            "https://private.example/secret",
            "https://private.example/secret",
            "PRIVATE_SENTINEL_TITLE",
            "private.example",
            1_700_000_001_000,
            402,
        );
        let (hidden_uid, hidden_vid) = insert_url_and_visit(
            &conn,
            source.id,
            "https://hidden.example/secret",
            "https://hidden.example/secret",
            "HIDDEN_SENTINEL_TITLE",
            "hidden.example",
            1_700_000_002_000,
            403,
        );
        let (_, deleted_vid) = insert_url_and_visit(
            &conn,
            source.id,
            "https://deleted.example/gone",
            "https://deleted.example/gone",
            "DELETED_SENTINEL_TITLE",
            "deleted.example",
            1_700_000_003_000,
            404,
        );
        delete_visits(&conn, &[deleted_vid]).unwrap();

        let (orphan_uid, orphan_vid) = insert_url_and_visit(
            &conn,
            source.id,
            "https://orphan.example/fav-only",
            "https://orphan.example/fav-only",
            "Orphan Fav Only",
            "orphan.example",
            1_700_000_004_000,
            405,
        );
        toggle_favorite(&conn, orphan_uid).unwrap();
        delete_visits(&conn, &[orphan_vid]).unwrap();

        (
            allowed_vid,
            private_vid,
            hidden_vid,
            deleted_vid,
            private_uid,
            hidden_uid,
            orphan_uid,
        )
    };

    let app = build_mock_ipc_app(state);
    let webview = tauri::WebviewWindowBuilder::new(&app, "t14-ai", Default::default())
        .build()
        .unwrap();

    // 1. Free-form prompt without evidence_visit_ids MUST be rejected with 0 outbound HTTP calls.
    let rejected = invoke_ipc(
        &webview,
        "call_ai_completion",
        serde_json::json!({ "payload": { "prompt": "LEAK_FREE_PROMPT_SENTINEL" } }),
    );
    assert!(rejected.is_err());
    assert_eq!(server.request_count.load(Ordering::SeqCst), 0);

    // 2. Evidence list containing private/hidden/deleted + allowed sends ONLY allowed record.
    let ok = invoke_ipc(
        &webview,
        "call_ai_completion",
        serde_json::json!({
            "payload": {
                "evidence_visit_ids": [allowed_vid, private_vid, hidden_vid, deleted_vid],
                "include_urls": true,
                "language": "en-US"
            }
        }),
    )
    .unwrap();
    assert_eq!(ok.as_str(), Some("OK_SYNTHETIC_SUMMARY"));
    assert_eq!(server.request_count.load(Ordering::SeqCst), 1);

    let sent_body = server.bodies.lock().unwrap()[0].clone();
    assert!(sent_body.contains("ALLOWED_SENTINEL_TITLE"));
    assert!(!sent_body.contains("PRIVATE_SENTINEL_TITLE"));
    assert!(!sent_body.contains("HIDDEN_SENTINEL_TITLE"));
    assert!(!sent_body.contains("DELETED_SENTINEL_TITLE"));

    // 3. check_link_health must refuse private, hidden, and 0-visit URLs before any probe.
    for blocked_uid in [private_uid, hidden_uid, orphan_uid] {
        let probe = invoke_ipc(
            &webview,
            "check_link_health",
            serde_json::json!({ "urlId": blocked_uid }),
        );
        assert!(
            probe.is_err(),
            "url_id {blocked_uid} must be blocked from link health probe"
        );
    }

    // 4. get_link_health must return null for hidden and 0-visit URLs.
    let hidden_health = invoke_ipc(
        &webview,
        "get_link_health",
        serde_json::json!({ "urlId": hidden_uid }),
    )
    .unwrap();
    assert!(hidden_health.is_null());
    let orphan_health = invoke_ipc(
        &webview,
        "get_link_health",
        serde_json::json!({ "urlId": orphan_uid }),
    )
    .unwrap();
    assert!(orphan_health.is_null());

    drop(server);
    drop(app);
    drop(vault);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn inflight_embedding_batch_discards_results_when_privacy_rule_changes_mid_request() {
    let root = std::env::temp_dir().join(format!("browsory-t14-emb-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (vault, state) = unlocked_vault_state(root.clone());

    let (hit_tx, hit_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let emb_resp = serde_json::json!({
        "data": [{ "index": 0, "embedding": [0.1, 0.2, 0.3] }]
    })
    .to_string();
    let server = LoopbackAiServer::start(1, emb_resp, Some((hit_tx, release_rx)));

    {
        let conn_arc = state.get_connection().unwrap();
        let conn = conn_arc.lock().unwrap();
        set_setting(&conn, "ai_embedding_base_url", &server.base_url).unwrap();
        set_setting(&conn, "ai_embedding_model", "local-emb").unwrap();
        add_privacy_rule(&conn, "private-emb.example", "private").unwrap();

        let source = get_or_create_source(&conn, "chrome", "Default", "auto", "Synthetic").unwrap();
        insert_url_and_visit(
            &conn,
            source.id,
            "https://inflight.example/article",
            "https://inflight.example/article",
            "INFLIGHT_TARGET_SENTINEL",
            "inflight.example",
            1_700_000_000_000,
            501,
        );
        insert_url_and_visit(
            &conn,
            source.id,
            "https://private-emb.example/secret",
            "https://private-emb.example/secret",
            "PRIVATE_EMB_SENTINEL",
            "private-emb.example",
            1_700_000_001_000,
            502,
        );
    }

    let app = build_mock_ipc_app(state.clone());
    let webview = tauri::WebviewWindowBuilder::new(&app, "t14-emb", Default::default())
        .build()
        .unwrap();

    // Mutate privacy policy in background thread once the embedding HTTP request is in flight.
    let mutator_state = state.clone();
    let mutator = std::thread::spawn(move || {
        hit_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        {
            let conn_arc = mutator_state.get_connection().unwrap();
            let conn = conn_arc.lock().unwrap();
            add_privacy_rule(&conn, "inflight.example", "hidden").unwrap();
        }
        release_tx.send(()).unwrap();
    });

    let result = invoke_ipc(
        &webview,
        "generate_embeddings_batch",
        serde_json::json!({ "model": "local-emb", "batchSize": 10 }),
    );
    mutator.join().unwrap();

    // The in-flight embedding response must be rejected and NOT persisted.
    assert!(
        result.is_err(),
        "in-flight embedding should fail after privacy rule mutation"
    );

    let sent_body = server.bodies.lock().unwrap()[0].clone();
    assert!(sent_body.contains("INFLIGHT_TARGET_SENTINEL"));
    assert!(!sent_body.contains("PRIVATE_EMB_SENTINEL"));

    let persisted_count: i64 = {
        let conn_arc = state.get_connection().unwrap();
        let conn = conn_arc.lock().unwrap();
        conn.query_row("SELECT COUNT(*) FROM page_embeddings", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        persisted_count, 0,
        "stale in-flight embeddings must not be saved"
    );

    drop(server);
    drop(app);
    drop(vault);
    let _ = std::fs::remove_dir_all(&root);
}
