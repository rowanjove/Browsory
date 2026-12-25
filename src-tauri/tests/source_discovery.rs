//! T12 uses a child process so Windows browser discovery only sees synthetic profiles.
#![cfg(windows)]

use app_lib::{
    browser::DiscoveredProfile,
    database::{connection::init_database, models::SyncResult, repository::list_sources},
};
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

const FIXTURE_ENV: &str = "BROWSORY_DISCOVERY_TEST_ROOT";
const TEST_NAME: &str = "discovering_browsers_does_not_grant_collection_consent";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Failed to clean up the isolated source fixture: {error}");
        }
    }
}

#[test]
fn discovering_browsers_does_not_grant_collection_consent() {
    if let Some(root) = std::env::var_os(FIXTURE_ENV) {
        verify_discovery(&PathBuf::from(root));
        return;
    }
    let fixture =
        Fixture(std::env::temp_dir().join(format!("browsory-discovery-{}", uuid::Uuid::new_v4())));
    fs::create_dir(&fixture.0).unwrap();
    fs::write(
        fixture.0.join("portable.txt"),
        b"isolated discovery acceptance fixture",
    )
    .unwrap();
    let local = fixture.0.join("local");
    let roaming = fixture.0.join("roaming");
    let chrome = local.join("Google/Chrome/User Data/Default");
    let firefox = roaming.join("Mozilla/Firefox/Profiles/synthetic.default");
    fs::create_dir_all(&chrome).unwrap();
    fs::create_dir_all(&firefox).unwrap();
    let now = jiff::Timestamp::now().as_millisecond();
    let chromium = Connection::open(chrome.join("History")).unwrap();
    chromium.execute_batch(
        "CREATE TABLE urls(id INTEGER PRIMARY KEY,url TEXT,title TEXT);
         CREATE TABLE visits(id INTEGER PRIMARY KEY,url INTEGER,visit_time INTEGER,from_visit INTEGER,
                             transition INTEGER,visit_duration INTEGER);
         INSERT INTO urls VALUES(1,'https://chromium-source.test/','Synthetic Chromium');",
    ).unwrap();
    chromium
        .execute(
            "INSERT INTO visits VALUES(1,1,?1,0,1,0)",
            [app_lib::history::unix_millis_to_webkit_micros(now)],
        )
        .unwrap();
    let gecko = Connection::open(firefox.join("places.sqlite")).unwrap();
    gecko
        .execute_batch(
            "CREATE TABLE moz_places(id INTEGER PRIMARY KEY,url TEXT,title TEXT);
         CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY,place_id INTEGER,visit_date INTEGER,
                                        from_visit INTEGER,visit_type INTEGER);
         INSERT INTO moz_places VALUES(1,'https://firefox-source.test/','Synthetic Firefox');",
        )
        .unwrap();
    gecko
        .execute(
            "INSERT INTO moz_historyvisits VALUES(1,1,?1,0,1)",
            [now * 1000],
        )
        .unwrap();
    drop((chromium, gecko));
    let child = fixture.0.join("discovery-probe.exe");
    fs::copy(std::env::current_exe().unwrap(), &child).unwrap();
    let output = Command::new(child)
        .arg("--exact")
        .arg(TEST_NAME)
        .current_dir(&fixture.0)
        .env(FIXTURE_ENV, &fixture.0)
        .env("LOCALAPPDATA", &local)
        .env("APPDATA", &roaming)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated probe failed:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn verify_discovery(root: &Path) {
    assert_eq!(std::env::current_exe().unwrap().parent(), Some(root));
    assert_eq!(
        fs::read(root.join("portable.txt")).unwrap(),
        b"isolated discovery acceptance fixture"
    );
    assert_eq!(
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        Some(root.join("local"))
    );
    assert_eq!(
        std::env::var_os("APPDATA").map(PathBuf::from),
        Some(root.join("roaming"))
    );
    let state = init_database().unwrap();
    assert_eq!(state.app_dir, root.join("data"));
    let vault = state.vault.clone();
    let recovery = zeroize::Zeroizing::new(
        vault
            .regenerate_unconfirmed_recovery_key_from_session()
            .unwrap(),
    );
    vault.confirm_recovery_key(&recovery).unwrap();
    let count_sources = || {
        vault
            .with_read_conn(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM sources", [], |row| {
                    row.get::<_, i64>(0)
                })?)
            })
            .unwrap()
    };
    assert_eq!(count_sources(), 0);

    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::browser::scan_browsers,
            app_lib::commands::browser::import_discovered_history
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "g1-discovery", Default::default())
        .build()
        .unwrap();
    let invoke = |command: &str, body| {
        get_ipc_response(
            &webview,
            tauri::webview::InvokeRequest {
                cmd: command.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
    };
    let profiles = invoke("scan_browsers", serde_json::json!({}))
        .unwrap()
        .deserialize::<Vec<DiscoveredProfile>>()
        .unwrap();
    let mut browsers: Vec<_> = profiles
        .iter()
        .map(|profile| profile.browser.as_str())
        .collect();
    browsers.sort_unstable();
    assert_eq!(
        browsers,
        ["chrome", "firefox"],
        "only synthetic sources may be discovered"
    );
    assert_eq!(
        count_sources(),
        0,
        "discovery registered a source without explicit consent"
    );
    assert!(profiles.iter().all(|profile| profile.source_id.is_none()));
    let forged_path = root.join("unknown-file.sqlite");
    let valid_but_unrecognized = Connection::open(&forged_path).unwrap();
    drop(valid_but_unrecognized);
    assert!(invoke(
        "import_discovered_history",
        serde_json::json!({
            "browser": profiles[0].browser,
            "profileId": profiles[0].profile_id,
            "historyPath": forged_path,
        })
    )
    .is_err());
    assert_eq!(count_sources(), 0);
    for profile in &profiles {
        let imported = invoke(
            "import_discovered_history",
            serde_json::json!({
                "browser": profile.browser,
                "profileId": profile.profile_id,
                "historyPath": profile.history_path,
            }),
        )
        .unwrap()
        .deserialize::<SyncResult>()
        .unwrap();
        assert_eq!(imported.inserted_count, 1);
    }
    let again = invoke("scan_browsers", serde_json::json!({}))
        .unwrap()
        .deserialize::<Vec<DiscoveredProfile>>()
        .unwrap();
    assert!(again.iter().all(|profile| profile.source_id.is_some()));
    assert_eq!(count_sources(), 2);
    assert!(vault
        .with_read_conn(list_sources)
        .unwrap()
        .iter()
        .all(|source| source.source_type == "manual"));
    vault.lock().unwrap();
}
