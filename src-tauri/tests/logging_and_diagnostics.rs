//! T15 acceptance & regression tests covering logging bounds, sanitized support bundles,
//! setting key allowlists, WebView CSP tightening, and removal of dangerous process kill controls.

use app_lib::{
    database::{migrations::run_migrations, repository::get_or_create_source, DbState},
    diagnostics::{
        build_diagnostics_bundle_preview, collect_diagnostics_info_fast,
        export_diagnostics_bundle_with_options, sanitize_log_text, MAX_DIAGNOSTICS_BUNDLE_BYTES,
    },
    logging::prune_logs_dir_with_limits,
    security::vault::VaultManager,
};
use rusqlite::Connection;
use std::{
    fs::{self, File},
    io::Read,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn logging_prune_enforces_file_count_and_total_byte_caps() {
    let dir = TempDirGuard::new("browsory-t15-logs");
    // Create 6 log files of 100 bytes each with distinct modification ordering.
    for idx in 0..6 {
        let path = dir.0.join(format!("browsory.log.2026-12-1{idx}"));
        fs::write(&path, vec![b'a' + idx as u8; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
    }

    // Cap at max 4 files and 250 bytes -> should keep at most 2 files (200 bytes <= 250).
    let summary = prune_logs_dir_with_limits(&dir.0, Duration::from_secs(7 * 86400), 4, 250);
    assert_eq!(summary.remaining_files, 2);
    assert_eq!(summary.remaining_bytes, 200);
    assert_eq!(summary.removed_files, 4);
    assert_eq!(summary.removed_bytes, 400);
}

#[test]
fn diagnostics_bundle_excludes_raw_logs_by_default_and_redacts_sentinels_when_opted_in() {
    let dir = TempDirGuard::new("browsory-t15-diag");
    let logs_dir = dir.0.join("logs");
    fs::create_dir_all(&logs_dir).unwrap();

    // Seed synthetic log containing every sensitive category required by T15 / Q5:
    // Windows path, POSIX path, profile name, 4-digit PIN, non-HTTP URIs, email, and bearer token.
    let raw_log = "\
2026-12-19T12:00:00Z INFO Opening C:\\Users\\AliceSensitive\\AppData\\Local\\Chrome\\User Data\\Profile_CEO\\History\n\
2026-12-19T12:00:01Z INFO Mirror /Users/AliceSensitive/Library/Application Support/Firefox/Profiles/abc\n\
2026-12-19T12:00:02Z WARN Check failed for file:///C:/Users/AliceSensitive/secret.pdf and chrome://settings/passwords and about:profiles\n\
2026-12-19T12:00:03Z WARN Auth pin=0429 passcode: 987654 bearer=tok_secret_9999 email alice.ceo@corp.example\n";
    fs::write(logs_dir.join("browsory.log.2026-12-19"), raw_log).unwrap();

    // Also test sanitize_log_text directly.
    let scrubbed = sanitize_log_text(raw_log);
    for sentinel in [
        "AliceSensitive",
        "Profile_CEO",
        "file:///C:/",
        "chrome://settings",
        "about:profiles",
        "0429",
        "987654",
        "tok_secret_9999",
        "alice.ceo@corp.example",
    ] {
        assert!(
            !scrubbed.contains(sentinel),
            "sanitize_log_text leaked sentinel `{sentinel}` in:\n{scrubbed}"
        );
    }

    // Build synthetic DB with a sensitive profile name and db path.
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn).unwrap();
    get_or_create_source(
        &conn,
        "chrome",
        "AliceSensitive_Personal_Profile",
        "auto",
        "C:\\Users\\AliceSensitive\\AppData\\Local\\Google\\Chrome\\User Data\\Profile 9\\History",
    )
    .unwrap();

    let fake_db_path = dir.0.join("AliceSensitive_Vault").join("archive.db");
    let info = collect_diagnostics_info_fast(&conn, &fake_db_path).unwrap();

    // 1. Default bundle (include_logs = false) MUST NOT include sanitized.log or any sentinel.
    let default_preview = build_diagnostics_bundle_preview(&info, &logs_dir, false).unwrap();
    assert!(!default_preview.includes_logs);
    assert!(default_preview.estimated_bytes <= MAX_DIAGNOSTICS_BUNDLE_BYTES);
    assert!(default_preview
        .files
        .iter()
        .all(|f| f.name != "sanitized.log"));
    let default_zip = dir.0.join("default-diag.zip");
    export_diagnostics_bundle_with_options(&info, &logs_dir, &default_zip, false).unwrap();
    assert!(fs::metadata(&default_zip).unwrap().len() <= MAX_DIAGNOSTICS_BUNDLE_BYTES);

    let mut archive = zip::ZipArchive::new(File::open(&default_zip).unwrap()).unwrap();
    let mut default_names = Vec::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let entry_name = file.name().unwrap().to_string();
        default_names.push(entry_name.clone());
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        for sentinel in [
            "AliceSensitive",
            "Personal_Profile",
            "0429",
            "chrome://",
            "file://",
        ] {
            assert!(
                !text.contains(sentinel),
                "default bundle entry {} leaked `{sentinel}`",
                entry_name
            );
        }
    }
    assert!(!default_names.contains(&"sanitized.log".to_string()));
    assert!(default_names.contains(&"system.json".to_string()));
    assert!(default_names.contains(&"database.json".to_string()));
    assert!(default_names.contains(&"sources.json".to_string()));

    // 2. Opt-in logs bundle (include_logs = true) includes sanitized.log with zero sentinel leakage.
    let optin_zip = dir.0.join("with-logs-diag.zip");
    export_diagnostics_bundle_with_options(&info, &logs_dir, &optin_zip, true).unwrap();
    let mut archive2 = zip::ZipArchive::new(File::open(&optin_zip).unwrap()).unwrap();
    let mut log_entry = archive2.by_name("sanitized.log").unwrap();
    let mut log_text = String::new();
    log_entry.read_to_string(&mut log_text).unwrap();
    assert!(log_text.contains("[PATH_REDACTED]"));
    assert!(log_text.contains("[URL_REDACTED]"));
    assert!(log_text.contains("[EMAIL_REDACTED]"));
    assert!(log_text.contains("[REDACTED]"));
    for sentinel in [
        "AliceSensitive",
        "Profile_CEO",
        "0429",
        "987654",
        "tok_secret_9999",
        "chrome://",
        "file://",
        "about:profiles",
    ] {
        assert!(
            !log_text.contains(sentinel),
            "opt-in sanitized.log leaked `{sentinel}`"
        );
    }
}

#[test]
fn set_setting_enforces_explicit_allowlist_and_blocks_arbitrary_keys() {
    let dir = TempDirGuard::new("browsory-t15-settings");
    let vault = Arc::new(VaultManager::new(dir.0.clone()));
    let recovery =
        zeroize::Zeroizing::new(vault.create_vault("Synthetic-fixture-password").unwrap());
    vault.confirm_recovery_key(&recovery).unwrap();
    let state = DbState::from_vault(vault.clone(), dir.0.clone());

    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::settings::set_setting,
            app_lib::commands::settings::get_setting,
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = tauri::WebviewWindowBuilder::new(&app, "t15-settings", Default::default())
        .build()
        .unwrap();

    let call = |cmd: &str, body: serde_json::Value| {
        get_ipc_response(
            &webview,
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
    };

    // Allowed user preference key succeeds.
    assert!(call(
        "set_setting",
        serde_json::json!({ "key": "close_behavior", "value": "tray" })
    )
    .is_ok());

    // Arbitrary, system, and policy keys are rejected.
    for blocked_key in [
        "arbitrary_unknown_key",
        "auto_sync_enabled",
        "auto_sync_cleanup_pending",
        "privacy_policy_revision",
        "security_pin_hash",
        "ai_credential_../../escape",
    ] {
        assert!(
            call(
                "set_setting",
                serde_json::json!({ "key": blocked_key, "value": "1" })
            )
            .is_err(),
            "unexpectedly allowed set_setting for `{blocked_key}`"
        );
    }
}

#[test]
fn production_registry_removes_kill_browser_and_csp_blocks_direct_webview_http() {
    let lib_src = include_str!("../src/lib.rs");
    assert!(
        !lib_src.contains("kill_browser"),
        "kill_browser must not be registered in production lib.rs"
    );

    let conf_raw = include_str!("../tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(conf_raw).unwrap();
    let csp = conf["app"]["security"]["csp"].as_str().unwrap();
    assert!(
        !csp.contains("connect-src 'self' https:") && !csp.contains(" http:;"),
        "CSP must not allow unrestricted WebView direct http/https connections: {csp}"
    );
    assert!(
        !csp.contains("img-src 'self' data: blob: https:"),
        "CSP must not allow remote https image tracking pixels: {csp}"
    );
}
