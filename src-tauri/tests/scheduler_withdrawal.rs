//! Isolate scheduler failure injection and stubbed recovery so the test cannot
//! invoke real Windows Task Scheduler tasks.
#![cfg(windows)]

use app_lib::{
    auto_sync::runner::{
        execute_auto_sync_headless, reconcile_and_check_due_on_startup, HeadlessRunOutcome,
    },
    database::{
        connection::init_database,
        models::{AutoSyncStatus, SchedulerHealthStatus, SyncTriggerType},
        repository,
    },
    history::unix_millis_to_webkit_micros,
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

const FIXTURE_ENV: &str = "BROWSORY_SCHEDULER_WITHDRAWAL_FIXTURE";
const PHASE_ENV: &str = "BROWSORY_SCHEDULER_WITHDRAWAL_PHASE";
const STUB_LOG_ENV: &str = "BROWSORY_STUB_SCHTASKS_LOG";
const TEST_NAME: &str = "disabling_stays_effective_when_windows_task_cleanup_fails";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Failed to clean up scheduler withdrawal fixture: {error}");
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

fn build_stub_schtasks(dest: &Path) {
    let src = dest.with_extension("rs");
    fs::write(
        &src,
        r#"
use std::io::Write;
fn main() {
    let log = std::env::var("BROWSORY_STUB_SCHTASKS_LOG").expect("stub log env");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .expect("open stub log");
    writeln!(file, "{}", args.join(" ")).expect("write stub log");
}
"#,
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(rustc)
        .arg("--edition=2021")
        .arg(&src)
        .arg("-o")
        .arg(dest)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "failed to build synthetic schtasks stub:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_file(&src);
}

fn run_child_phase(child: &Path, root: &Path, phase: &str, stub_log: &Path) {
    let output = Command::new(child)
        .args(["--exact", TEST_NAME])
        .env(FIXTURE_ENV, root)
        .env(PHASE_ENV, phase)
        .env(STUB_LOG_ENV, stub_log)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated probe phase `{phase}` failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn disabling_stays_effective_when_windows_task_cleanup_fails() {
    if let Some(root) = std::env::var_os(FIXTURE_ENV) {
        let phase = std::env::var(PHASE_ENV).unwrap_or_else(|_| "disable_and_fail".into());
        let root = Path::new(&root);
        match phase.as_str() {
            "disable_and_fail" => phase_disable_and_fail(root),
            "restart_still_pending" => phase_restart_still_pending(root),
            "retry_cleanup_success" => phase_retry_cleanup_success(root),
            "restart_clean_and_startup_reconcile" => {
                phase_restart_clean_and_startup_reconcile(root)
            }
            other => panic!("unexpected phase: {other}"),
        }
        return;
    }

    let fixture =
        Fixture(std::env::temp_dir().join(format!("browsory-withdrawal-{}", uuid::Uuid::new_v4())));
    let root = &fixture.0;
    fs::create_dir(root).unwrap();
    let windows = root.join("fixture-windows");
    fs::create_dir_all(windows.join("System32")).unwrap();
    fs::write(root.join("portable.txt"), b"isolated scheduler fixture").unwrap();

    // Synthetic Chromium source to verify forced headless collection still writes 0 rows.
    let history_path = root.join("synthetic-history.sqlite");
    let browser = Connection::open(&history_path).unwrap();
    let now = jiff::Timestamp::now().as_millisecond();
    browser
        .execute_batch(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                                 from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
             INSERT INTO urls VALUES(1, 'https://withdrawn-scheduler.test/', 'Must Not Collect');",
        )
        .unwrap();
    browser
        .execute(
            "INSERT INTO visits VALUES(1, 1, ?1, 0, 1, 0)",
            [unix_millis_to_webkit_micros(now)],
        )
        .unwrap();
    drop(browser);

    let child = root.join("withdrawal-probe.exe");
    fs::copy(std::env::current_exe().unwrap(), &child).unwrap();
    let stub_log = windows.join("schtasks-calls.log");

    // Phase 1: disable fails task cleanup -> disabled persisted, headless blocked, set_setting blocked.
    run_child_phase(&child, root, "disable_and_fail", &stub_log);

    // Phase 2: restart process while schtasks still unavailable -> pending state survives restart.
    run_child_phase(&child, root, "restart_still_pending", &stub_log);

    // Phase 3: install synthetic schtasks stub (never touches real OS scheduler) and retry via IPC.
    build_stub_schtasks(&windows.join("System32/schtasks.exe"));
    run_child_phase(&child, root, "retry_cleanup_success", &stub_log);

    // Phase 4: restart after clean state stays disabled, and startup reconcile clears pending flag.
    run_child_phase(
        &child,
        root,
        "restart_clean_and_startup_reconcile",
        &stub_log,
    );
}

fn assert_isolated_root(root: &Path) {
    assert!(root.is_absolute());
    assert_eq!(std::env::current_exe().unwrap().parent(), Some(root));
    assert_eq!(
        fs::read(root.join("portable.txt")).unwrap(),
        b"isolated scheduler fixture"
    );
}

fn redirect_system_root(root: &Path) -> PathBuf {
    let windows = root.join("fixture-windows");
    // Initialize DPAPI and SQLCipher with the genuine Windows libraries first,
    // then redirect SystemRoot so scheduler commands never invoke the real OS binary.
    std::env::set_var("SystemRoot", &windows);
    assert_eq!(
        std::env::var_os("SystemRoot").as_deref(),
        Some(windows.as_os_str())
    );
    windows
}

fn build_test_app(
    state: app_lib::database::DbState,
    label: &str,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::WebviewWindow<tauri::test::MockRuntime>,
) {
    let app = mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            app_lib::commands::auto_sync::update_auto_sync_config,
            app_lib::commands::auto_sync::get_auto_sync_status,
            app_lib::commands::auto_sync::repair_auto_sync_task,
            app_lib::commands::settings::set_setting,
        ])
        .build(mock_context(noop_assets()))
        .unwrap();
    let window = tauri::WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .unwrap();
    (app, window)
}

fn assert_pending(status: AutoSyncStatus) {
    assert!(!status.enabled);
    assert_eq!(status.next_run_at, None);
    assert_eq!(
        status.scheduler_status,
        SchedulerHealthStatus::CleanupPending
    );
}

fn assert_disabled(status: AutoSyncStatus) {
    assert!(!status.enabled);
    assert_eq!(status.next_run_at, None);
    assert_eq!(status.scheduler_status, SchedulerHealthStatus::Disabled);
}

fn phase_disable_and_fail(root: &Path) {
    assert_isolated_root(root);
    let windows = root.join("fixture-windows");
    assert!(!windows.join("System32/schtasks.exe").exists());

    let state = init_database().unwrap();
    assert_eq!(state.app_dir, root.join("data"));
    let vault = state.vault.clone();
    let recovery = zeroize::Zeroizing::new(
        vault
            .regenerate_unconfirmed_recovery_key_from_session()
            .unwrap(),
    );
    vault.confirm_recovery_key(&recovery).unwrap();

    let history_path = root.join("synthetic-history.sqlite");
    vault
        .with_conn(|conn| {
            repository::get_or_create_source(
                conn,
                "chrome",
                "Default",
                "auto",
                &history_path.to_string_lossy(),
            )?;
            repository::set_auto_sync_config(conn, true, 30, Some(1_900_000_000_000))
        })
        .unwrap();

    let app_dir = state.app_dir.clone();
    let temp_dir = state.temp_dir.clone();
    let (_app, window) = build_test_app(state, "g1-scheduler-p1");
    redirect_system_root(root);

    let disabled = invoke_ipc(
        &window,
        "update_auto_sync_config",
        json!({"enabled":false,"intervalDays":30}),
    );
    let (stored, cleanup_pending) = vault
        .with_read_conn(|conn| {
            Ok((
                repository::get_auto_sync_config(conn)?,
                repository::auto_sync_cleanup_pending(conn)?,
            ))
        })
        .unwrap();
    assert!(
        !stored.enabled,
        "failed task removal left collection enabled"
    );
    assert_eq!(stored.next_run_at, None);
    assert!(cleanup_pending);

    assert_pending(disabled.unwrap().deserialize::<AutoSyncStatus>().unwrap());
    assert_pending(
        invoke_ipc(&window, "get_auto_sync_status", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );
    assert_pending(
        invoke_ipc(&window, "repair_auto_sync_task", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );

    // Even forced headless collection must remain forbidden after failed task cleanup.
    vault
        .with_conn_mut(|conn| {
            let outcome = execute_auto_sync_headless(
                conn,
                &app_dir,
                &temp_dir,
                Path::new(""),
                true,
                SyncTriggerType::Scheduled,
                true,
            )?;
            assert!(matches!(outcome, HeadlessRunOutcome::SkippedDisabled));
            let visits: i64 = conn.query_row("SELECT COUNT(*) FROM visits", [], |r| r.get(0))?;
            assert_eq!(visits, 0);
            assert!(repository::list_auto_sync_runs(conn, 5)?.is_empty());
            Ok(())
        })
        .unwrap();

    // Generic settings IPC must not rewrite any auto_sync_* keys.
    for (key, value) in [
        ("auto_sync_enabled", "1"),
        ("auto_sync_cleanup_pending", "0"),
        ("auto_sync_interval_days", "1"),
        ("auto_sync_next_run_at", "1900000000000"),
        ("AUTO_SYNC_ENABLED", "1"),
    ] {
        assert!(
            invoke_ipc(&window, "set_setting", json!({"key": key, "value": value})).is_err(),
            "set_setting must reject `{key}`"
        );
    }
    let (after_cfg, after_pending) = vault
        .with_read_conn(|conn| {
            Ok((
                repository::get_auto_sync_config(conn)?,
                repository::auto_sync_cleanup_pending(conn)?,
            ))
        })
        .unwrap();
    assert!(!after_cfg.enabled);
    assert!(after_pending);
    vault.lock().unwrap();
}

fn phase_restart_still_pending(root: &Path) {
    assert_isolated_root(root);
    let state = init_database().unwrap();
    assert_eq!(state.app_dir, root.join("data"));
    let vault = state.vault.clone();
    let state_for_reconcile = state.clone();
    let (_app, window) = build_test_app(state, "g1-scheduler-p2");
    redirect_system_root(root);

    assert_pending(
        invoke_ipc(&window, "get_auto_sync_status", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );

    let due = {
        let op = state_for_reconcile.begin_operation().unwrap();
        reconcile_and_check_due_on_startup(&state_for_reconcile, &op).unwrap()
    };
    assert!(!due);
    assert!(vault
        .with_read_conn(repository::auto_sync_cleanup_pending)
        .unwrap());
    assert_pending(
        invoke_ipc(&window, "get_auto_sync_status", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );
    vault.lock().unwrap();
}

fn phase_retry_cleanup_success(root: &Path) {
    assert_isolated_root(root);
    let state = init_database().unwrap();
    let vault = state.vault.clone();
    let (_app, window) = build_test_app(state, "g1-scheduler-p3");
    let windows = redirect_system_root(root);
    assert!(windows.join("System32/schtasks.exe").is_file());

    let before = invoke_ipc(&window, "get_auto_sync_status", json!({}))
        .unwrap()
        .deserialize::<AutoSyncStatus>()
        .unwrap();
    let expected_task_name = before.task_name.clone();
    assert_pending(before);

    let repaired = invoke_ipc(&window, "repair_auto_sync_task", json!({}))
        .unwrap()
        .deserialize::<AutoSyncStatus>()
        .unwrap();
    assert_disabled(repaired);
    assert!(!vault
        .with_read_conn(repository::auto_sync_cleanup_pending)
        .unwrap());
    assert_disabled(
        invoke_ipc(&window, "get_auto_sync_status", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );

    let log_path = PathBuf::from(std::env::var(STUB_LOG_ENV).unwrap());
    let calls = fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0], format!("/Delete /TN {expected_task_name} /F"));
    vault.lock().unwrap();
}

fn phase_restart_clean_and_startup_reconcile(root: &Path) {
    assert_isolated_root(root);
    let state = init_database().unwrap();
    let vault = state.vault.clone();
    let state_for_reconcile = state.clone();
    let (_app, window) = build_test_app(state, "g1-scheduler-p4");
    redirect_system_root(root);

    let clean = invoke_ipc(&window, "get_auto_sync_status", json!({}))
        .unwrap()
        .deserialize::<AutoSyncStatus>()
        .unwrap();
    let expected_task_name = clean.task_name.clone();
    assert_disabled(clean);

    // Startup reconcile on a pending flag should also clear it once schtasks succeeds.
    vault
        .with_conn(|conn| {
            repository::set_setting(conn, repository::KEY_AUTO_SYNC_CLEANUP_PENDING, "1")
        })
        .unwrap();
    let due = {
        let op = state_for_reconcile.begin_operation().unwrap();
        reconcile_and_check_due_on_startup(&state_for_reconcile, &op).unwrap()
    };
    assert!(!due);
    assert!(!vault
        .with_read_conn(repository::auto_sync_cleanup_pending)
        .unwrap());
    assert_disabled(
        invoke_ipc(&window, "get_auto_sync_status", json!({}))
            .unwrap()
            .deserialize::<AutoSyncStatus>()
            .unwrap(),
    );

    let log_path = PathBuf::from(std::env::var(STUB_LOG_ENV).unwrap());
    let calls = fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1], format!("/Delete /TN {expected_task_name} /F"));
    vault.lock().unwrap();
}
