use rusqlite::Connection;
use std::path::Path;
use tauri::State;

use crate::database::models::{
    CollectionPurpose, Source, SourceHealthItem, SourceReconcileResult, SyncResult,
};
use crate::database::repository::{
    get_source_by_id, list_source_health_items, verify_source_consent_for_purpose,
};
use crate::database::DbState;
use crate::error::AppResult;
use crate::history::sync::{reconcile_source_id_segment, sync_registered_source_checked};

fn enabled_source(conn: &Connection, source_id: i64) -> AppResult<Source> {
    let source = get_source_by_id(conn, source_id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    source.require_purpose(CollectionPurpose::SingleSource)?;
    Ok(source)
}

fn verify_source_before_commit(conn: &Connection, source: &Source) -> AppResult<()> {
    verify_source_consent_for_purpose(conn, source, CollectionPurpose::SingleSource).map(|_| ())
}

#[tauri::command]
pub async fn sync_source(source_id: i64, db: State<'_, DbState>) -> AppResult<SyncResult> {
    let operation = db.begin_operation()?;
    let db = db.inner().clone();
    super::blocking::run(move || {
        operation.check()?;
        let _lease = crate::history::coordinator::global_sync_coordinator()
            .acquire_or_reject(crate::database::models::SyncTriggerType::Manual)?;

        let source = operation.with_read_conn(|conn| enabled_source(conn, source_id))?;
        let result = sync_registered_source_checked(
            &db,
            &operation,
            &source,
            Path::new(&source.history_path),
            |conn| verify_source_before_commit(conn, &source),
        );
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn sync_all(db: State<'_, DbState>) -> AppResult<Vec<SyncResult>> {
    let operation = db.begin_operation()?;
    let state = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _lease = crate::history::coordinator::global_sync_coordinator()
            .acquire_or_reject(crate::database::models::SyncTriggerType::Manual)?;
        crate::history::batch_sync::sync_all_registered(&state, &operation)
    })
    .await
    .map_err(|error| crate::error::AppError::System(format!("同步任务无法完成: {error}")))?
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ImportJobItem {
    pub id: i64,
    pub source_id: Option<i64>,
    pub browser: Option<String>,
    pub profile: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub read_count: u32,
    pub inserted_count: u32,
    pub duplicate_count: u32,
    pub failed_count: u32,
    pub status: String,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn get_recent_import_jobs(
    limit: Option<u32>,
    db: State<'_, DbState>,
) -> AppResult<Vec<ImportJobItem>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let conn_arc = operation.read_connection()?;
            let conn = conn_arc.lock()?;
            let l = limit.unwrap_or(10).min(50);
            let mut stmt = conn.prepare(
                r#"
        SELECT j.id, j.source_id, s.browser, s.profile, j.started_at, j.finished_at,
               j.read_count, j.inserted_count, j.duplicate_count, j.failed_count,
               j.status, j.error
        FROM import_jobs j
        LEFT JOIN sources s ON s.id = j.source_id
        ORDER BY j.started_at DESC
        LIMIT ?1
        "#,
            )?;

            let rows = stmt.query_map([l], |row| {
                Ok(ImportJobItem {
                    id: row.get(0)?,
                    source_id: row.get(1)?,
                    browser: row.get(2)?,
                    profile: row.get(3)?,
                    started_at: row.get(4)?,
                    finished_at: row.get(5)?,
                    read_count: row.get::<_, i64>(6)? as u32,
                    inserted_count: row.get::<_, i64>(7)? as u32,
                    duplicate_count: row.get::<_, i64>(8)? as u32,
                    failed_count: row.get::<_, i64>(9)? as u32,
                    status: row.get(10)?,
                    error: row.get(11)?,
                })
            })?;

            let mut jobs = Vec::new();
            for r in rows {
                jobs.push(r?);
            }
            Ok(jobs)
        })();
        operation.check()?;
        result
    })
    .await?
}

pub(crate) fn hydrate_webdav_password(
    mut config: crate::sync::webdav::WebDavConfig,
    app_dir: &std::path::Path,
) -> AppResult<crate::sync::webdav::WebDavConfig> {
    if config.password.trim().is_empty() {
        let key = super::settings::webdav_password_secret_key(&config);
        config.password = crate::security::secret_store::get_secret(&key, app_dir)
            .map_err(|e| crate::error::AppError::Security(format!("读取 WebDAV 密码失败: {}", e)))?
            .unwrap_or_default();
    }
    Ok(config)
}

#[tauri::command]
pub async fn test_webdav_sync(
    config: crate::sync::webdav::WebDavConfig,
    db: State<'_, DbState>,
) -> AppResult<()> {
    let operation = db.begin_operation()?;
    operation
        .run(async {
            let config = hydrate_webdav_password(config, &db.app_dir)?;
            let client = crate::sync::webdav::WebDavClient::new(config)?;
            client.test_connection().await
        })
        .await?
}

#[tauri::command]
pub async fn execute_webdav_sync(
    config: crate::sync::webdav::WebDavConfig,
    db: State<'_, DbState>,
) -> AppResult<crate::sync::SyncStatusReport> {
    let operation = db.begin_operation()?;
    operation.run(async {

    let config = hydrate_webdav_password(config, &db.app_dir)?;
    if config.enabled {
        return Err(crate::error::AppError::Sync(
            "双向 WebDAV 下载、冲突合并和落库尚未完成；为避免产生无法恢复的单向密文包，已拒绝执行同步。".into(),
        ));
    }
    let sync_secret = crate::sync::get_or_create_sync_secret(&db.app_dir)?;
    let local_items = {
        let conn_arc = operation.connection()?;
    let conn = conn_arc.lock()?;
        crate::sync::collect_local_sync_items(&conn)?
    };
    crate::sync::upload_and_sync(&db.app_dir, &config, &sync_secret, local_items).await

    }).await?
}

#[tauri::command]
pub async fn get_source_health_report(db: State<'_, DbState>) -> AppResult<Vec<SourceHealthItem>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(list_source_health_items);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn reconcile_source(
    source_id: i64,
    segment_size: Option<i64>,
    db: State<'_, DbState>,
) -> AppResult<SourceReconcileResult> {
    let operation = db.begin_operation()?;
    let db = db.inner().clone();
    super::blocking::run(move || {
        operation.check()?;
        let _lease = crate::history::coordinator::global_sync_coordinator()
            .acquire_or_reject(crate::database::models::SyncTriggerType::Manual)?;
        let source = operation.with_read_conn(|conn| enabled_source(conn, source_id))?;
        let cancelled = operation.cancellation_probe();
        let step = segment_size.unwrap_or(10_000).clamp(100, 50_000);
        let result = operation.with_conn_mut(|conn| {
            reconcile_source_id_segment(
                conn,
                source.id,
                Path::new(&source.history_path),
                &db.temp_dir,
                step,
                cancelled,
                |tx| verify_source_before_commit(tx, &source),
            )
        });
        operation.check()?;
        result
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::models::SourceCollectionMode;
    use crate::database::repository::{
        get_or_create_source, set_source_consent, toggle_source_enabled,
    };
    use std::sync::Arc;
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};

    #[test]
    fn single_source_ipc_does_not_read_a_paused_source() {
        let root =
            std::env::temp_dir().join(format!("browsory_paused_source_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let history = root.join("History");
        let fixture = rusqlite::Connection::open(&history).unwrap();
        fixture
            .execute_batch(
                "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
             CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER,
                                 from_visit INTEGER, transition INTEGER, visit_duration INTEGER);
             INSERT INTO urls VALUES(1,'https://paused-source.test/','Synthetic paused source');",
            )
            .unwrap();
        let time =
            crate::history::unix_millis_to_webkit_micros(jiff::Timestamp::now().as_millisecond());
        fixture
            .execute("INSERT INTO visits VALUES(1,1,?1,0,1,0)", [time])
            .unwrap();
        drop(fixture);
        let vault = Arc::new(crate::security::vault::VaultManager::unlocked_fixture(
            root.clone(),
        ));
        let source = vault
            .with_conn(|conn| {
                let source = get_or_create_source(
                    conn,
                    "chrome",
                    "Paused",
                    "auto",
                    &history.to_string_lossy(),
                )?;
                // Explicitly authorize first so we capture an in-flight authorized snapshot
                let authorized =
                    set_source_consent(conn, source.id, SourceCollectionMode::InApp, false)?;
                toggle_source_enabled(conn, authorized.id, false)?;
                Ok(authorized)
            })
            .unwrap();
        let state = DbState {
            _directory_lock: None,
            vault: vault.clone(),
            app_dir: root.clone(),
            temp_dir: root.join("temp"),
            logs_dir: root.join("logs"),
        };
        let app = mock_builder()
            .manage(state.clone())
            .invoke_handler(tauri::generate_handler![sync_source])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "paused-source", Default::default())
            .build()
            .unwrap();
        let invoke = || {
            get_ipc_response(
                &webview,
                tauri::webview::InvokeRequest {
                    cmd: "sync_source".into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: tauri::ipc::InvokeBody::Json(serde_json::json!({"sourceId":source.id})),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.into(),
                },
            )
        };

        assert!(invoke().unwrap_err().to_string().contains("该来源已暂停"));
        // A preceding read can still hold the authorized snapshot after pause committed.
        let operation = vault.begin_operation().unwrap();
        let stale = sync_registered_source_checked(&state, &operation, &source, &history, |conn| {
            verify_source_before_commit(conn, &source)
        });
        assert!(stale.unwrap_err().to_string().contains("授权版本已变更"));
        // Even after re-enabling, the old pre-pause snapshot MUST still fail with zero inserts!
        vault
            .with_conn(|conn| toggle_source_enabled(conn, source.id, true))
            .unwrap();
        let stale_after_resume =
            sync_registered_source_checked(&state, &operation, &source, &history, |conn| {
                verify_source_before_commit(conn, &source)
            });
        assert!(stale_after_resume
            .unwrap_err()
            .to_string()
            .contains("授权版本已变更"));
        drop(operation);
        vault
            .with_conn(|conn| {
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM visits", [], |row| row
                        .get::<_, i64>(0))?,
                    0
                );
                assert_eq!(
                    conn.query_row("SELECT COUNT(*) FROM import_jobs", [], |row| row
                        .get::<_, i64>(0))?,
                    0
                );
                Ok(())
            })
            .unwrap();
        // A fresh sync_source request using the new consent_rev succeeds.
        let result = invoke().unwrap().deserialize::<SyncResult>().unwrap();
        assert_eq!(result.inserted_count, 1);

        vault.lock().unwrap();
        drop(webview);
        drop(app);
        drop(vault);
        std::fs::remove_dir_all(root).unwrap();
    }
}
