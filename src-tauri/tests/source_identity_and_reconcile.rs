//! T21 (Q1) source identity, path migration, epoch bump, low-ID backfill reconciliation,
//! and cross-migration exclusion persistence integration tests.

use app_lib::{
    database::{
        migrations::run_migrations,
        repository::{
            delete_visits, ensure_source_state, find_relocated_source_by_fingerprint,
            get_or_create_source, get_source_by_id, list_source_health_items, migrate_source_path,
        },
    },
    history::{
        parser::unix_millis_to_webkit_micros,
        sync::{reconcile_source_id_segment, sync_source_history},
    },
};
use rusqlite::{params, Connection};
use std::{fs, path::PathBuf, sync::Arc};
use uuid::Uuid;

struct Fixture {
    db: Connection,
    root: PathBuf,
}

impl Fixture {
    fn new(prefix: &str) -> Self {
        let mut db = Connection::open_in_memory().unwrap();
        run_migrations(&mut db).unwrap();
        let root = std::env::temp_dir().join(format!("browsory-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self { db, root }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn segmented_reconciliation_catches_low_id_old_timestamp_backfill_on_chromium_and_firefox() {
    for is_firefox in [false, true] {
        let mut fixture = Fixture::new("t21-reconcile");
        let filename = fixture.root.join(if is_firefox {
            "places.sqlite"
        } else {
            "History"
        });
        let browser_name = if is_firefox { "firefox" } else { "chrome" };
        let source = get_or_create_source(
            &fixture.db,
            browser_name,
            "ReconcileProfile",
            "auto",
            filename.to_str().unwrap(),
        )
        .unwrap();

        let browser = Connection::open(&filename).unwrap();
        if is_firefox {
            browser
                .execute_batch(
                    "CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                     CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY, place_id INTEGER, visit_date INTEGER,
                        from_visit INTEGER, visit_type INTEGER);
                     INSERT INTO moz_places VALUES(1, 'https://high.example/a', 'High Visit');
                     INSERT INTO moz_places VALUES(2, 'https://backfill.example/old', 'Low-ID Backfill');",
                )
                .unwrap();
        } else {
            browser
                .execute_batch(
                    "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                     CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                        from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
                     INSERT INTO urls VALUES(1, 'https://high.example/a', 'High Visit');
                     INSERT INTO urls VALUES(2, 'https://backfill.example/old', 'Low-ID Backfill');",
                )
                .unwrap();
        }

        let now_ms = jiff::Timestamp::now().as_millisecond() - 30_000;
        let old_ms = now_ms - 10 * 24 * 60 * 60 * 1000; // 10 days ago (outside 48h window)

        let insert_visit = |id: i64, url_idx: i64, ts_ms: i64| {
            if is_firefox {
                browser
                    .execute(
                        "INSERT INTO moz_historyvisits VALUES(?1, ?2, ?3, 0, 1)",
                        params![id, url_idx, ts_ms * 1000],
                    )
                    .unwrap();
            } else {
                browser
                    .execute(
                        "INSERT INTO visits VALUES(?1, ?2, ?3, 0, 1, 1200)",
                        params![id, url_idx, unix_millis_to_webkit_micros(ts_ms)],
                    )
                    .unwrap();
            }
        };

        // First sync observes high ID = 250.
        insert_visit(250, 1, now_ms);
        let first = sync_source_history(
            &mut fixture.db,
            source.id,
            browser_name,
            "ReconcileProfile",
            &filename,
            0,
            &fixture.root,
        )
        .unwrap();
        assert_eq!(first.inserted_count, 1);

        // Simulate low-ID backfill with preserved 10-day-old timestamp (id=42 < high_id=250, ts < now-48h).
        insert_visit(42, 2, old_ms);
        let ckpt = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
        let incremental = sync_source_history(
            &mut fixture.db,
            source.id,
            browser_name,
            "ReconcileProfile",
            &filename,
            ckpt.last_visit_time,
            &fixture.root,
        )
        .unwrap();
        assert_eq!(
            incremental.inserted_count, 0,
            "regular incremental sync cannot see low-ID old-timestamp backfill"
        );

        // Segmented reconciliation (step=100) walks [0..100], [100..200], [200..250].
        let seg1 = reconcile_source_id_segment(
            &mut fixture.db,
            source.id,
            &filename,
            &fixture.root,
            100,
            Arc::new(|| false),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(seg1.segment_start_id, 0);
        assert_eq!(seg1.segment_end_id, 100);
        assert!(!seg1.completed_cycle);
        assert_eq!(
            seg1.inserted_count, 1,
            "{browser_name}: segmented reconcile must catch low-ID backfill (id=42)"
        );

        let seg2 = reconcile_source_id_segment(
            &mut fixture.db,
            source.id,
            &filename,
            &fixture.root,
            100,
            Arc::new(|| false),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!seg2.completed_cycle);

        let seg3 = reconcile_source_id_segment(
            &mut fixture.db,
            source.id,
            &filename,
            &fixture.root,
            100,
            Arc::new(|| false),
            |_| Ok(()),
        )
        .unwrap();
        assert!(seg3.completed_cycle);
        assert_eq!(seg3.inserted_count, 0);

        let state = ensure_source_state(&fixture.db, source.id).unwrap();
        assert_eq!(state.reconcile_cursor_id, 0);
        assert!(state.reconciled_at.is_some());
    }
}

#[test]
fn path_migration_and_epoch_rebuild_preserve_source_uuid_and_exclusions() {
    let mut fixture = Fixture::new("t21-migrate-path");
    let old_dir = fixture.root.join("old_profile");
    let new_dir = fixture.root.join("new_profile");
    fs::create_dir_all(&old_dir).unwrap();
    fs::create_dir_all(&new_dir).unwrap();

    let old_path = old_dir.join("History");
    let new_path = new_dir.join("History");

    let source = get_or_create_source(
        &fixture.db,
        "chrome",
        "Portable",
        "auto",
        old_path.to_str().unwrap(),
    )
    .unwrap();
    let initial_state = ensure_source_state(&fixture.db, source.id).unwrap();
    assert_eq!(initial_state.epoch, 1);

    let now_ms = jiff::Timestamp::now().as_millisecond() - 20_000;
    {
        let browser = Connection::open(&old_path).unwrap();
        browser
            .execute_batch(
                "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                 CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                    from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
                 INSERT INTO urls VALUES(1, 'https://deleted.example/secret', 'Deleted Page');
                 INSERT INTO urls VALUES(2, 'https://kept.example/doc', 'Kept Page');",
            )
            .unwrap();
        browser
            .execute(
                "INSERT INTO visits VALUES(10, 1, ?1, 0, 1, 500)",
                [unix_millis_to_webkit_micros(now_ms)],
            )
            .unwrap();
        browser
            .execute(
                "INSERT INTO visits VALUES(11, 2, ?1, 0, 1, 500)",
                [unix_millis_to_webkit_micros(now_ms + 1000)],
            )
            .unwrap();
    }

    let first = sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "Portable",
        &old_path,
        0,
        &fixture.root,
    )
    .unwrap();
    assert_eq!(first.inserted_count, 2);

    // Delete visit #10 -> writes both legacy event_hash and (source_uuid, native_id, normalized_url, visit_time) exclusion.
    let del_vid: i64 = fixture
        .db
        .query_row(
            "SELECT id FROM visits WHERE source_visit_id = 10",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(delete_visits(&fixture.db, &[del_vid]).unwrap(), 1);

    // Relocate History DB to a new path and migrate source path via fingerprint lookup.
    fs::copy(&old_path, &new_path).unwrap();
    let fp = get_source_by_id(&fixture.db, source.id)
        .unwrap()
        .unwrap()
        .db_fingerprint
        .unwrap();
    let relocated = find_relocated_source_by_fingerprint(&fixture.db, "chrome", "Portable", &fp)
        .unwrap()
        .unwrap();
    assert_eq!(relocated.id, source.id);
    migrate_source_path(&fixture.db, source.id, new_path.to_str().unwrap()).unwrap();

    // Verify source_uuid unchanged and re-sync from new path does NOT resurrect deleted visit #10.
    let state_after_move = ensure_source_state(&fixture.db, source.id).unwrap();
    assert_eq!(state_after_move.source_uuid, initial_state.source_uuid);

    // Now simulate a browser DB rebuild (ID regresses to 1, bumping epoch -> 2) with the SAME deleted URL + timestamp!
    {
        let browser = Connection::open(&new_path).unwrap();
        browser.execute("DELETE FROM visits", []).unwrap();
        browser
            .execute(
                "INSERT INTO visits VALUES(1, 1, ?1, 0, 1, 500)",
                [unix_millis_to_webkit_micros(now_ms)],
            )
            .unwrap();
        browser
            .execute(
                "INSERT INTO visits VALUES(2, 2, ?1, 0, 1, 900)",
                [unix_millis_to_webkit_micros(now_ms + 5000)],
            )
            .unwrap();
    }
    let ckpt = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    let after_rebuild = sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "Portable",
        &new_path,
        ckpt.last_visit_time,
        &fixture.root,
    )
    .unwrap();
    assert_eq!(
        after_rebuild.excluded_count, 1,
        "deleted event must remain excluded across path migration AND epoch rebuild"
    );
    assert_eq!(
        after_rebuild.inserted_count, 1,
        "genuinely new visit after rebuild must still import"
    );

    let final_state = ensure_source_state(&fixture.db, source.id).unwrap();
    assert_eq!(final_state.epoch, 2);
    assert_eq!(final_state.source_uuid, initial_state.source_uuid);

    // Health report reflects source identity, exclusions, and visit coverage.
    let health = list_source_health_items(&fixture.db).unwrap();
    assert_eq!(health.len(), 1);
    assert_eq!(health[0].source_uuid, initial_state.source_uuid);
    assert_eq!(health[0].epoch, 2);
    assert_eq!(health[0].total_exclusions, 1);
    assert_eq!(health[0].total_visits, 2);
}
