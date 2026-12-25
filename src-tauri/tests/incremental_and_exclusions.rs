//! T13 acceptance & regression tests covering A01, A02, and Q1 invariants:
//! - Dual-cursor union (72h late high-ID arrival) for both Chromium & Firefox
//! - Cleared/rebuilt source with older timestamps and empty rebuild dual-watermark reset
//! - Future-timestamp isolation from source time watermark
//! - Conflict duplicates, title replay, and invalid vs excluded count separation
//! - Rollback retry leaving cursors unchanged on failure
//! - Takeout exclusion check BEFORE URL write and idempotent re-import
use app_lib::{
    database::{
        migrations::run_migrations,
        repository::{delete_visits, get_or_create_source, get_source_by_id},
    },
    history::{
        parser::unix_millis_to_webkit_micros, sync::sync_source_history,
        takeout::import_google_takeout_file,
    },
};
use rusqlite::{params, Connection};
use std::{fs, path::PathBuf};

struct Fixture {
    db: Connection,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let mut db = Connection::open_in_memory().unwrap();
        run_migrations(&mut db).unwrap();
        let root = std::env::temp_dir().join(format!("browsory-t13-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self { db, root }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("Failed to clean up T13 fixture: {error}");
        }
    }
}

#[test]
fn late_72h_event_with_new_source_id_is_collected_on_chromium_and_firefox() {
    for is_firefox in [false, true] {
        let mut fixture = Fixture::new();
        let filename = fixture.root.join(if is_firefox {
            "places.sqlite"
        } else {
            "History"
        });
        let browser_name = if is_firefox { "firefox" } else { "chrome" };
        let source = get_or_create_source(
            &fixture.db,
            browser_name,
            "Synthetic",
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
                     INSERT INTO moz_places VALUES(1, 'https://research.example/item', 'Synthetic Library');",
                )
                .unwrap();
        } else {
            browser
                .execute_batch(
                    "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
                     CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                        from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
                     INSERT INTO urls VALUES(1, 'https://research.example/item', 'Synthetic Library');",
                )
                .unwrap();
        }

        let add = |id: i64, time_ms: i64| {
            if is_firefox {
                browser
                    .execute(
                        "INSERT INTO moz_historyvisits VALUES(?1, 1, ?2, 0, 1)",
                        [id, time_ms * 1000],
                    )
                    .unwrap();
            } else {
                browser
                    .execute(
                        "INSERT INTO visits VALUES(?1, 1, ?2, 0, 1, 1000)",
                        [id, unix_millis_to_webkit_micros(time_ms)],
                    )
                    .unwrap();
            }
        };
        let sync = |db: &mut Connection| {
            let checkpoint = get_source_by_id(db, source.id).unwrap().unwrap();
            sync_source_history(
                db,
                source.id,
                browser_name,
                "Synthetic",
                &filename,
                checkpoint.last_visit_time,
                &fixture.root,
            )
            .unwrap()
        };

        let time_ms = jiff::Timestamp::now().as_millisecond() - 60_000;
        add(1, time_ms);
        let first = sync(&mut fixture.db);
        assert_eq!(first.inserted_count, 1);

        // Late arrival 72h earlier with higher native visit ID (outside 48h overlap window).
        add(2, time_ms - 72 * 60 * 60 * 1000);
        let second = sync(&mut fixture.db);
        assert_eq!(
            second.inserted_count, 1,
            "{browser_name}: newly observed 72h-late high-ID event must be collected"
        );
        assert_eq!(
            second.read_count,
            second.inserted_count + second.duplicate_count + second.failed_count
        );

        let third = sync(&mut fixture.db);
        assert_eq!(
            third.inserted_count, 0,
            "{browser_name}: subsequent sync must be idempotent"
        );
    }
}

#[test]
fn rebuild_with_older_timestamps_and_empty_rebuild_recompute_both_watermarks() {
    let mut fixture = Fixture::new();
    let filename = fixture.root.join("History");
    let source = get_or_create_source(
        &fixture.db,
        "chrome",
        "Rebuild",
        "auto",
        filename.to_str().unwrap(),
    )
    .unwrap();
    let browser = Connection::open(&filename).unwrap();
    browser
        .execute_batch(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
             INSERT INTO urls VALUES(1, 'https://before-clear.test/', 'Before Clear');
             INSERT INTO urls VALUES(2, 'https://after-clear-older.test/', 'Older After Clear');",
        )
        .unwrap();

    let now_ms = jiff::Timestamp::now().as_millisecond() - 60_000;
    browser
        .execute(
            "INSERT INTO visits VALUES(10, 1, ?1, 0, 1, 1000)",
            [unix_millis_to_webkit_micros(now_ms)],
        )
        .unwrap();

    let sync = |db: &mut Connection| {
        let checkpoint = get_source_by_id(db, source.id).unwrap().unwrap();
        sync_source_history(
            db,
            source.id,
            "chrome",
            "Rebuild",
            &filename,
            checkpoint.last_visit_time,
            &fixture.root,
        )
        .unwrap()
    };

    assert_eq!(sync(&mut fixture.db).inserted_count, 1);
    let after_first = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    assert_eq!(after_first.last_visit_id, 10);
    assert_eq!(after_first.last_visit_time, now_ms);

    // 1. Cleared DB with an older timestamp and lower ID -> both watermarks must recompute down.
    let older_ms = now_ms - 10 * 24 * 60 * 60 * 1000;
    browser.execute("DELETE FROM visits", []).unwrap();
    browser
        .execute(
            "INSERT INTO visits VALUES(1, 2, ?1, 0, 1, 500)",
            [unix_millis_to_webkit_micros(older_ms)],
        )
        .unwrap();
    let rebuilt = sync(&mut fixture.db);
    assert_eq!(rebuilt.inserted_count, 1);
    let after_rebuild = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    assert_eq!(after_rebuild.last_visit_id, 1);
    assert_eq!(after_rebuild.last_visit_time, older_ms);

    // 2. Empty rebuild -> preserves existing archived visits and resets both watermarks to 0.
    browser.execute("DELETE FROM visits", []).unwrap();
    let empty_rebuild = sync(&mut fixture.db);
    assert_eq!(empty_rebuild.inserted_count, 0);
    let after_empty = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    assert_eq!(after_empty.last_visit_id, 0);
    assert_eq!(after_empty.last_visit_time, 0);
    let archived: i64 = fixture
        .db
        .query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))
        .unwrap();
    assert_eq!(archived, 2);
}

#[test]
fn future_timestamp_is_archived_but_isolated_from_source_time_watermark() {
    let mut fixture = Fixture::new();
    let filename = fixture.root.join("History");
    let source = get_or_create_source(
        &fixture.db,
        "chrome",
        "FutureSkew",
        "auto",
        filename.to_str().unwrap(),
    )
    .unwrap();
    let browser = Connection::open(&filename).unwrap();
    browser
        .execute_batch(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
             INSERT INTO urls VALUES(1, 'https://normal-clock.test/', 'Normal');
             INSERT INTO urls VALUES(2, 'https://future-clock.test/', 'Future');",
        )
        .unwrap();

    let now_ms = jiff::Timestamp::now().as_millisecond() - 10_000;
    let future_ms = now_ms + 365 * 24 * 60 * 60 * 1000;
    browser
        .execute(
            "INSERT INTO visits VALUES(1, 1, ?1, 0, 1, 0)",
            [unix_millis_to_webkit_micros(now_ms)],
        )
        .unwrap();
    browser
        .execute(
            "INSERT INTO visits VALUES(2, 2, ?1, 0, 1, 0)",
            [unix_millis_to_webkit_micros(future_ms)],
        )
        .unwrap();

    let res = sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "FutureSkew",
        &filename,
        0,
        &fixture.root,
    )
    .unwrap();
    assert_eq!(res.inserted_count, 2);

    let updated = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    assert_eq!(updated.last_visit_id, 2);
    assert_eq!(
        updated.last_visit_time, now_ms,
        "abnormal future timestamp must not poison last_visit_time watermark"
    );
}

#[test]
fn invalid_urls_vs_exclusions_conflict_duplicates_and_rollback_retry() {
    let mut fixture = Fixture::new();
    let filename = fixture.root.join("History");
    let source = get_or_create_source(
        &fixture.db,
        "chrome",
        "Counts",
        "auto",
        filename.to_str().unwrap(),
    )
    .unwrap();
    let browser = Connection::open(&filename).unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond() - 5_000;
    browser
        .execute_batch(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
             INSERT INTO urls VALUES(1, 'https://repeat-same-second.test/', '');
             INSERT INTO urls VALUES(2, 'javascript:alert(1)', 'Invalid JS');
             INSERT INTO urls VALUES(3, 'about:blank', 'Blank');",
        )
        .unwrap();
    // Same URL visited twice at the exact same millisecond with distinct native IDs.
    for id in [1i64, 2i64] {
        browser
            .execute(
                "INSERT INTO visits VALUES(?1, 1, ?2, 0, 1, 0)",
                [id, unix_millis_to_webkit_micros(now_ms)],
            )
            .unwrap();
    }
    browser
        .execute(
            "INSERT INTO visits VALUES(3, 2, ?1, 0, 1, 0)",
            [unix_millis_to_webkit_micros(now_ms)],
        )
        .unwrap();
    browser
        .execute(
            "INSERT INTO visits VALUES(4, 3, ?1, 0, 1, 0)",
            [unix_millis_to_webkit_micros(now_ms)],
        )
        .unwrap();

    // Inject commit failure -> verify rollback leaves cursors and visits at 0.
    fixture
        .db
        .execute_batch(
            "CREATE TRIGGER fail_t13_commit BEFORE INSERT ON visits
             BEGIN SELECT RAISE(ABORT, 'injected rollback'); END;",
        )
        .unwrap();
    assert!(sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "Counts",
        &filename,
        0,
        &fixture.root,
    )
    .is_err());
    let after_fail = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    assert_eq!(after_fail.last_visit_id, 0);
    assert_eq!(after_fail.last_visit_time, 0);

    // Drop trigger -> retry succeeds, keeping both same-second visits and counting 2 invalid URLs.
    fixture
        .db
        .execute_batch("DROP TRIGGER fail_t13_commit;")
        .unwrap();
    let res = sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "Counts",
        &filename,
        0,
        &fixture.root,
    )
    .unwrap();
    assert_eq!(res.read_count, 4);
    assert_eq!(res.inserted_count, 2);
    assert_eq!(res.duplicate_count, 0);
    assert_eq!(res.failed_count, 2);

    // Update title in browser and replay within 48h window -> title updates, visits stay 2.
    browser
        .execute("UPDATE urls SET title = 'Updated Title' WHERE id = 1", [])
        .unwrap();
    let checkpoint = get_source_by_id(&fixture.db, source.id).unwrap().unwrap();
    let replay = sync_source_history(
        &mut fixture.db,
        source.id,
        "chrome",
        "Counts",
        &filename,
        checkpoint.last_visit_time,
        &fixture.root,
    )
    .unwrap();
    assert_eq!(replay.inserted_count, 0);
    assert_eq!(replay.duplicate_count, 2);
    assert_eq!(replay.failed_count, 2);
    let title: String = fixture
        .db
        .query_row(
            "SELECT title FROM urls WHERE url = 'https://repeat-same-second.test/'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, "Updated Title");
}

#[test]
fn repeat_takeout_checks_exclusions_before_url_write_and_distinguishes_counts() {
    let mut fixture = Fixture::new();
    let takeout = fixture.root.join("synthetic-takeout.json");
    fs::write(
        &takeout,
        r#"{"Browser History":[
            {"url":"https://research.example/deleted-item","title":"Deleted Takeout","time_usec":1700000000000000},
            {"url":"https://research.example/kept-item","title":"Kept Takeout","time_usec":1700000005000000},
            {"url":"javascript:void(0)","title":"Bad Scheme","time_usec":1700000010000000}
        ]}"#,
    )
    .unwrap();

    let first = import_google_takeout_file(&mut fixture.db, &takeout).unwrap();
    assert_eq!(first.total_records_parsed, 3);
    assert_eq!(first.visits_inserted, 2);
    assert_eq!(first.duplicates_skipped, 0);
    assert_eq!(first.excluded_skipped, 0);
    assert_eq!(first.invalid_records_skipped, 1);

    let (deleted_visit_id, deleted_url_id): (i64, i64) = fixture
        .db
        .query_row(
            "SELECT v.id, v.url_id FROM visits v JOIN urls u ON v.url_id = u.id
             WHERE u.url = 'https://research.example/deleted-item'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(delete_visits(&fixture.db, &[deleted_visit_id]).unwrap(), 1);
    // Simulate a cleaned-up URL table to prove Takeout checks exclusions BEFORE inserting into urls.
    fixture
        .db
        .execute("DELETE FROM urls WHERE id = ?1", params![deleted_url_id])
        .unwrap();

    let second = import_google_takeout_file(&mut fixture.db, &takeout).unwrap();
    assert_eq!(second.visits_inserted, 0);
    assert_eq!(second.urls_inserted, 0);
    assert_eq!(second.excluded_skipped, 1);
    assert_eq!(second.duplicates_skipped, 1);
    assert_eq!(second.invalid_records_skipped, 1);
    assert_eq!(
        second.total_records_parsed,
        second.visits_inserted
            + second.duplicates_skipped
            + second.excluded_skipped
            + second.invalid_records_skipped
    );

    let recreated_url: i64 = fixture
        .db
        .query_row(
            "SELECT COUNT(*) FROM urls WHERE url = 'https://research.example/deleted-item'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        recreated_url, 0,
        "excluded Takeout record must not write back to urls table"
    );
}
