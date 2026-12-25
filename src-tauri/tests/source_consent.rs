//! End-to-end isolated verification of T12 per-source authorization:
//! - Legacy v17 implicit sources migrate to paused/needs_reconsent while preserving archive & exclusions
//! - Separate one_time, in_app, headless, and paused modes across Chromium & Firefox engines
//! - Pre-read & pre-commit source identity + consent_rev verification (zero inserts on revoked/re-enabled stale tasks)
//! - Persistence across process restart
#![cfg(windows)]

use app_lib::{
    auto_sync::runner::{execute_auto_sync_headless, HeadlessRunOutcome},
    browser::DiscoveredProfile,
    database::{
        connection::init_database,
        migrations::{run_migrations, run_migrations_up_to},
        models::{CollectionPurpose, Source, SourceCollectionMode, SyncResult, SyncTriggerType},
        repository,
    },
    history::{
        sync::{commit_source_records_with_guard, prepare_source_records},
        unix_millis_to_webkit_micros,
    },
};
use rusqlite::{params, Connection};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

const FIXTURE_ENV: &str = "BROWSORY_SOURCE_CONSENT_FIXTURE";
const PHASE_ENV: &str = "BROWSORY_SOURCE_CONSENT_PHASE";
const TEST_NAME: &str = "per_source_consent_enforces_modes_revisions_and_restart";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Failed to clean up source consent fixture: {error}");
        }
    }
}

fn invoke_ipc(
    window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> Result<tauri::ipc::InvokeResponseBody, serde_json::Value> {
    get_ipc_response(
        window,
        tauri::webview::InvokeRequest {
            cmd: cmd.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
}

fn build_app(
    state: app_lib::database::DbState,
    label: &str,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::WebviewWindow<tauri::test::MockRuntime>,
) {
    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::browser::scan_browsers,
            app_lib::commands::browser::list_bound_sources,
            app_lib::commands::browser::bind_discovered_source,
            app_lib::commands::browser::set_source_consent,
            app_lib::commands::browser::import_discovered_history,
            app_lib::commands::browser::import_history_file,
            app_lib::commands::sync::sync_source,
            app_lib::commands::sync::sync_all,
            app_lib::commands::history::list_history_filter_sources,
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .unwrap();
    (app, window)
}

fn create_chromium_db(path: &Path, url: &str, title: &str, visit_id: i64, ts_ms: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
         CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                             from_visit INTEGER, transition INTEGER, visit_duration INTEGER);",
    )
    .unwrap();
    conn.execute("INSERT INTO urls VALUES(1, ?1, ?2)", params![url, title])
        .unwrap();
    conn.execute(
        "INSERT INTO visits VALUES(?1, 1, ?2, 0, 1, 0)",
        params![visit_id, unix_millis_to_webkit_micros(ts_ms)],
    )
    .unwrap();
}

fn append_chromium_visit(
    path: &Path,
    url_id: i64,
    url: &str,
    title: &str,
    visit_id: i64,
    ts_ms: i64,
) {
    let conn = Connection::open(path).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO urls VALUES(?1, ?2, ?3)",
        params![url_id, url, title],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO visits VALUES(?1, ?2, ?3, 0, 1, 0)",
        params![visit_id, url_id, unix_millis_to_webkit_micros(ts_ms)],
    )
    .unwrap();
    drop(conn);
    bump_mtime(path);
}

fn create_firefox_db(path: &Path, url: &str, title: &str, visit_id: i64, ts_ms: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
         CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY, place_id INTEGER, visit_date INTEGER,
                                        from_visit INTEGER, visit_type INTEGER);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_places VALUES(1, ?1, ?2)",
        params![url, title],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_historyvisits VALUES(?1, 1, ?2, 0, 1)",
        params![visit_id, ts_ms * 1000],
    )
    .unwrap();
}

fn append_firefox_visit(
    path: &Path,
    place_id: i64,
    url: &str,
    title: &str,
    visit_id: i64,
    ts_ms: i64,
) {
    let conn = Connection::open(path).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO moz_places VALUES(?1, ?2, ?3)",
        params![place_id, url, title],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_historyvisits VALUES(?1, ?2, ?3, 0, 1)",
        params![visit_id, place_id, ts_ms * 1000],
    )
    .unwrap();
    drop(conn);
    bump_mtime(path);
}

fn bump_mtime(path: &Path) {
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    let _ = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.set_times(fs::FileTimes::new().set_modified(future)));
}

#[test]
fn legacy_v17_implicit_sources_require_reconsent_while_preserving_archive_and_exclusions() {
    let root =
        Fixture(std::env::temp_dir().join(format!("browsory-legacy-v17-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    let now = jiff::Timestamp::now().as_millisecond();
    let chrome_path = root.0.join("chrome/History");
    let firefox_path = root.0.join("firefox/places.sqlite");
    create_chromium_db(
        &chrome_path,
        "https://legacy-chrome-new.test/",
        "Legacy Chrome New",
        10,
        now,
    );
    create_firefox_db(
        &firefox_path,
        "https://legacy-firefox-new.test/",
        "Legacy Firefox New",
        20,
        now,
    );

    let mut conn = Connection::open_in_memory().unwrap();
    // Initialize a true v17 schema directly (before v18 source_consents and v19+ migrations),
    // inserting legacy v17 sources (enabled=1, auto/sqlite/manual), archived visits, and an exclusion.
    run_migrations_up_to(&mut conn, 17).unwrap();
    conn.execute(
        "INSERT INTO sources(id, browser, profile, source_type, history_path, enabled) VALUES
         (1, 'chrome', 'Default', 'auto', ?1, 1),
         (2, 'firefox', 'legacy.default', 'sqlite', ?2, 1),
         (3, 'custom', 'export.sqlite', 'manual', 'synthetic-manual', 1)",
        params![
            chrome_path.to_string_lossy().as_ref(),
            firefox_path.to_string_lossy().as_ref()
        ],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO urls(id, url, title, domain, normalized_url) VALUES
         (1, 'https://archived-chrome.test/', 'Archived Chrome', 'archived-chrome.test', 'https://archived-chrome.test/'),
         (2, 'https://archived-firefox.test/', 'Archived Firefox', 'archived-firefox.test', 'https://archived-firefox.test/');
         INSERT INTO visits(id, source_id, url_id, source_visit_id, visit_time, event_hash, imported_at) VALUES
         (1, 1, 1, 1, 1700000000000, 'legacy-ev-1', 1700000000000),
         (2, 2, 2, 1, 1700000001000, 'legacy-ev-2', 1700000001000);
         INSERT INTO visit_exclusions(event_hash, source_id, source_visit_id, deleted_at) VALUES
         ('legacy-deleted-1', 1, 99, 1700000002000);",
    )
    .unwrap();

    // Upgrade from v17 -> v18
    run_migrations(&mut conn).unwrap();

    // Existing archived visits and exclusions must be 100% preserved.
    let visit_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))
        .unwrap();
    let exclusion_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM visit_exclusions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(visit_count, 2);
    assert_eq!(exclusion_count, 1);

    // Legacy implicit browser sources must be paused & flagged needs_reconsent, with snapshot saved.
    let chrome = repository::get_source_by_id(&conn, 1).unwrap().unwrap();
    assert!(!chrome.enabled);
    assert_eq!(chrome.collection_mode, SourceCollectionMode::Paused);
    assert!(chrome.needs_reconsent);
    assert_eq!(chrome.consent_rev, 1);
    assert!(!chrome.allows(CollectionPurpose::SingleSource));
    assert!(!chrome.allows(CollectionPurpose::InAppAuto));
    assert!(!chrome.allows(CollectionPurpose::HeadlessScheduled));

    let firefox = repository::get_source_by_id(&conn, 2).unwrap().unwrap();
    assert!(!firefox.enabled);
    assert_eq!(firefox.collection_mode, SourceCollectionMode::Paused);
    assert!(firefox.needs_reconsent);

    let snapshot: String = conn
        .query_row(
            "SELECT legacy_snapshot_json FROM source_consents WHERE source_id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(snapshot.contains("\"source_type\":\"auto\""));
    assert!(snapshot.contains("\"enabled\":1"));

    // Manual source stays one_time without needing re-consent.
    let manual = repository::get_source_by_id(&conn, 3).unwrap().unwrap();
    assert_eq!(manual.collection_mode, SourceCollectionMode::OneTime);
    assert!(!manual.needs_reconsent);

    // Archived visits from paused legacy sources remain filterable in history.
    let filters = repository::list_history_filter_sources(&conn).unwrap();
    assert_eq!(filters.len(), 2);

    // Headless collection (even forced with auto_sync enabled) collects ZERO visits.
    repository::set_auto_sync_config(&conn, true, 30, None).unwrap();
    assert_eq!(repository::count_bound_enabled_sources(&conn).unwrap(), 0);
    let headless = execute_auto_sync_headless(
        &mut conn,
        &root.0,
        &root.0.join("temp"),
        Path::new(""),
        true,
        SyncTriggerType::Scheduled,
        true,
    )
    .unwrap();
    assert!(matches!(headless, HeadlessRunOutcome::SkippedNoSources));
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );

    // Explicitly re-authorizing Firefox for headless clears needs_reconsent and bumps consent_rev.
    let reconsented =
        repository::set_source_consent(&conn, 2, SourceCollectionMode::Headless, false).unwrap();
    assert!(!reconsented.needs_reconsent);
    assert_eq!(reconsented.collection_mode, SourceCollectionMode::Headless);
    assert_eq!(reconsented.consent_rev, 2);
    assert_eq!(repository::count_bound_enabled_sources(&conn).unwrap(), 1);
}

#[test]
fn per_source_consent_enforces_modes_revisions_and_restart() {
    if let Some(root) = std::env::var_os(FIXTURE_ENV) {
        let phase = std::env::var(PHASE_ENV).unwrap_or_else(|_| "phase1".into());
        let root = Path::new(&root);
        match phase.as_str() {
            "phase1" => run_phase1(root),
            "phase2_restart" => run_phase2_restart(root),
            other => panic!("unexpected phase: {other}"),
        }
        return;
    }

    let fixture = Fixture(
        std::env::temp_dir().join(format!("browsory-source-consent-{}", uuid::Uuid::new_v4())),
    );
    let root = &fixture.0;
    fs::create_dir(root).unwrap();
    fs::write(root.join("portable.txt"), b"isolated consent fixture").unwrap();
    let local = root.join("local");
    let roaming = root.join("roaming");
    let chrome_history = local.join("Google/Chrome/User Data/Default/History");
    let firefox_history = roaming.join("Mozilla/Firefox/Profiles/synthetic.default/places.sqlite");
    let manual_file = root.join("handpicked.sqlite");
    let now = jiff::Timestamp::now().as_millisecond() - 10_000;
    create_chromium_db(
        &chrome_history,
        "https://chrome-consent-1.test/",
        "Chrome Consent 1",
        1,
        now,
    );
    create_firefox_db(
        &firefox_history,
        "https://firefox-consent-1.test/",
        "Firefox Consent 1",
        1,
        now,
    );
    create_chromium_db(
        &manual_file,
        "https://handpicked-once.test/",
        "Handpicked Once",
        1,
        now,
    );

    let child = root.join("consent-probe.exe");
    fs::copy(std::env::current_exe().unwrap(), &child).unwrap();
    for phase in ["phase1", "phase2_restart"] {
        let output = Command::new(&child)
            .args(["--exact", TEST_NAME])
            .current_dir(root)
            .env(FIXTURE_ENV, root)
            .env(PHASE_ENV, phase)
            .env("LOCALAPPDATA", &local)
            .env("APPDATA", &roaming)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "source consent phase `{phase}` failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn run_phase1(root: &Path) {
    assert_eq!(std::env::current_exe().unwrap().parent(), Some(root));
    let state = init_database().unwrap();
    let vault = state.vault.clone();
    let app_dir = state.app_dir.clone();
    let temp_dir = state.temp_dir.clone();
    let recovery = zeroize::Zeroizing::new(
        vault
            .regenerate_unconfirmed_recovery_key_from_session()
            .unwrap(),
    );
    vault.confirm_recovery_key(&recovery).unwrap();

    let (_app, window) = build_app(state, "g1-consent-p1");

    // 1. Discovery is read-only and returns no consent/source_id.
    let profiles: Vec<DiscoveredProfile> = invoke_ipc(&window, "scan_browsers", json!({}))
        .unwrap()
        .deserialize()
        .unwrap();
    assert_eq!(profiles.len(), 2);
    assert!(profiles
        .iter()
        .all(|p| p.source_id.is_none() && p.collection_mode.is_none()));
    let chrome_profile = profiles.iter().find(|p| p.browser == "chrome").unwrap();
    let firefox_profile = profiles.iter().find(|p| p.browser == "firefox").unwrap();

    // 2. Forged path cannot be bound.
    assert!(invoke_ipc(
        &window,
        "bind_discovered_source",
        json!({
            "browser": "chrome",
            "profileId": "Default",
            "historyPath": root.join("forged.sqlite"),
            "mode": "in_app"
        })
    )
    .is_err());

    // 3. Hand-picked file import stays one_time and cannot be promoted to in_app or headless.
    let manual_res: SyncResult = invoke_ipc(
        &window,
        "import_history_file",
        json!({
            "filePath": root.join("handpicked.sqlite"),
            "browserName": "custom",
            "profileName": "Handpicked"
        }),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(manual_res.inserted_count, 1);
    assert!(invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": manual_res.source_id, "mode": "in_app"})
    )
    .is_err());
    assert!(invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": manual_res.source_id, "mode": "headless"})
    )
    .is_err());

    // 4. Bind Chrome as in_app and Firefox as headless.
    let chrome_src: Source = invoke_ipc(
        &window,
        "bind_discovered_source",
        json!({
            "browser": chrome_profile.browser,
            "profileId": chrome_profile.profile_id,
            "historyPath": chrome_profile.history_path,
            "mode": "in_app"
        }),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    let firefox_src: Source = invoke_ipc(
        &window,
        "bind_discovered_source",
        json!({
            "browser": firefox_profile.browser,
            "profileId": firefox_profile.profile_id,
            "historyPath": firefox_profile.history_path,
            "mode": "headless"
        }),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(chrome_src.collection_mode, SourceCollectionMode::InApp);
    assert_eq!(firefox_src.collection_mode, SourceCollectionMode::Headless);

    // 5. Headless run (with auto_sync enabled) collects ONLY Firefox, NEVER Chrome (in_app).
    vault
        .with_conn(|conn| repository::set_auto_sync_config(conn, true, 30, None))
        .unwrap();
    vault
        .with_conn_mut(|conn| {
            assert_eq!(repository::count_bound_enabled_sources(conn)?, 1);
            let outcome = execute_auto_sync_headless(
                conn,
                &app_dir,
                &temp_dir,
                Path::new(""),
                true,
                SyncTriggerType::Scheduled,
                true,
            )?;
            match outcome {
                HeadlessRunOutcome::Completed { run, .. } => {
                    assert_eq!(run.total_inserted, 1);
                    let chrome_summary = run
                        .details
                        .iter()
                        .find(|d| d.source_id == chrome_src.id)
                        .unwrap();
                    assert_eq!(chrome_summary.read_count, 0);
                    assert_eq!(chrome_summary.inserted_count, 0);
                    let ff_summary = run
                        .details
                        .iter()
                        .find(|d| d.source_id == firefox_src.id)
                        .unwrap();
                    assert_eq!(ff_summary.inserted_count, 1);
                }
                _ => panic!("expected headless run to collect firefox only"),
            }
            Ok(())
        })
        .unwrap();

    // 6. In-app sync_all collects Chrome (in_app) and skips manual file.
    let batch: Vec<SyncResult> = invoke_ipc(&window, "sync_all", json!({}))
        .unwrap()
        .deserialize()
        .unwrap();
    let chrome_batch = batch.iter().find(|r| r.source_id == chrome_src.id).unwrap();
    assert_eq!(chrome_batch.inserted_count, 1);

    // 7. Pause -> re-enable while an older task holds stale consent_rev -> ZERO inserts from stale task!
    let chrome_path = PathBuf::from(&chrome_src.history_path);
    let t2 = jiff::Timestamp::now().as_millisecond();
    append_chromium_visit(
        &chrome_path,
        2,
        "https://chrome-stale-rev.test/",
        "Chrome Stale Rev",
        2,
        t2,
    );
    let stale_snapshot = vault
        .with_read_conn(|conn| repository::get_source_by_id(conn, chrome_src.id))
        .unwrap()
        .unwrap();
    let prepared = prepare_source_records(
        stale_snapshot.id,
        &stale_snapshot.browser,
        &chrome_path,
        stale_snapshot.last_visit_time,
        stale_snapshot.db_fingerprint.as_deref(),
        &temp_dir,
    )
    .unwrap();

    // Pause (bumps rev) then re-enable (bumps rev again)
    let paused: Source = invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": chrome_src.id, "mode": "paused"}),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(paused.collection_mode, SourceCollectionMode::Paused);
    assert!(paused.consent_rev > stale_snapshot.consent_rev);

    let resumed: Source = invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": chrome_src.id, "mode": "in_app"}),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(resumed.collection_mode, SourceCollectionMode::InApp);
    assert!(resumed.consent_rev > paused.consent_rev);

    // Stale task captured before pause MUST fail pre-commit with ZERO inserts!
    let before_visits: i64 = vault
        .with_read_conn(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))?))
        .unwrap();
    let stale_commit = vault.with_conn_mut(|conn| {
        commit_source_records_with_guard(
            conn,
            stale_snapshot.id,
            &stale_snapshot.browser,
            &stale_snapshot.profile,
            stale_snapshot.last_visit_time,
            prepared,
            Instant::now(),
            "manual",
            None,
            |tx| {
                repository::verify_source_consent_for_purpose(
                    tx,
                    &stale_snapshot,
                    CollectionPurpose::InAppAuto,
                )
                .map(|_| ())
            },
        )
    });
    assert!(stale_commit.is_err());
    let after_visits: i64 = vault
        .with_read_conn(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(
        before_visits, after_visits,
        "revoked stale task must insert 0 rows"
    );

    // Fresh sync_source using new consent_rev succeeds.
    let fresh_sync: SyncResult =
        invoke_ipc(&window, "sync_source", json!({"sourceId": chrome_src.id}))
            .unwrap()
            .deserialize()
            .unwrap();
    assert_eq!(fresh_sync.inserted_count, 1);

    // 8. Downgrade Chrome to one_time -> sync_source & sync_all reject/skip; explicit import still works.
    let one_time: Source = invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": chrome_src.id, "mode": "one_time"}),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(one_time.collection_mode, SourceCollectionMode::OneTime);
    append_chromium_visit(
        &chrome_path,
        3,
        "https://chrome-onetime-only.test/",
        "Chrome OneTime Only",
        3,
        t2 + 10_000,
    );
    assert!(invoke_ipc(&window, "sync_source", json!({"sourceId": chrome_src.id})).is_err());
    let batch_after_onetime: Vec<SyncResult> = invoke_ipc(&window, "sync_all", json!({}))
        .unwrap()
        .deserialize()
        .unwrap();
    let chrome_skipped = batch_after_onetime
        .iter()
        .find(|r| r.source_id == chrome_src.id)
        .unwrap();
    assert_eq!(chrome_skipped.read_count, 0);
    assert_eq!(chrome_skipped.inserted_count, 0);

    let explicit_once: SyncResult = invoke_ipc(
        &window,
        "import_discovered_history",
        json!({
            "browser": chrome_profile.browser,
            "profileId": chrome_profile.profile_id,
            "historyPath": chrome_profile.history_path,
        }),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(explicit_once.inserted_count, 1);

    vault.lock().unwrap();
}

fn run_phase2_restart(root: &Path) {
    assert_eq!(std::env::current_exe().unwrap().parent(), Some(root));
    let state = init_database().unwrap();
    let vault = state.vault.clone();
    let app_dir = state.app_dir.clone();
    let temp_dir = state.temp_dir.clone();
    let (_app, window) = build_app(state, "g1-consent-p2");

    // Modes and consent revisions persist across restart.
    let bound: Vec<Source> = invoke_ipc(&window, "list_bound_sources", json!({}))
        .unwrap()
        .deserialize()
        .unwrap();
    let chrome = bound.iter().find(|s| s.browser == "chrome").unwrap();
    let firefox = bound.iter().find(|s| s.browser == "firefox").unwrap();
    assert_eq!(chrome.collection_mode, SourceCollectionMode::OneTime);
    assert_eq!(firefox.collection_mode, SourceCollectionMode::Headless);
    assert!(!chrome.needs_reconsent);
    assert!(!firefox.needs_reconsent);

    // Pause Firefox after restart, append a visit to Firefox, verify headless collects 0.
    let paused_ff: Source = invoke_ipc(
        &window,
        "set_source_consent",
        json!({"sourceId": firefox.id, "mode": "paused"}),
    )
    .unwrap()
    .deserialize()
    .unwrap();
    assert_eq!(paused_ff.collection_mode, SourceCollectionMode::Paused);
    assert!(paused_ff.consent_rev > firefox.consent_rev);

    append_firefox_visit(
        Path::new(&firefox.history_path),
        2,
        "https://firefox-paused-after-restart.test/",
        "Firefox Must Not Collect",
        2,
        jiff::Timestamp::now().as_millisecond(),
    );
    vault
        .with_conn_mut(|conn| {
            let before: i64 = conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))?;
            let outcome = execute_auto_sync_headless(
                conn,
                &app_dir,
                &temp_dir,
                Path::new(""),
                true,
                SyncTriggerType::Scheduled,
                true,
            )?;
            assert!(matches!(outcome, HeadlessRunOutcome::SkippedNoSources));
            let after: i64 = conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))?;
            assert_eq!(before, after);
            Ok(())
        })
        .unwrap();

    vault.lock().unwrap();
}
