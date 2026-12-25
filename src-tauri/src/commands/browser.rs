use tauri::State;

use crate::browser::{detect_all_browsers, get_all_adapters, DiscoveredProfile};
use crate::database::models::{
    CollectionPurpose, Source, SourceCollectionMode, SyncResult, SyncTriggerType,
};
use crate::database::repository::{
    get_or_create_source, get_source_by_id, list_sources,
    set_source_consent as repo_set_source_consent,
    toggle_source_enabled as repo_toggle_source_enabled, verify_explicit_import_source,
};
use crate::database::DbState;
use crate::error::{AppError, AppResult};

fn verify_discovered_browser_profile(
    browser: &str,
    profile_id: &str,
    history_path: &str,
) -> AppResult<DiscoveredProfile> {
    let adapter = get_all_adapters()
        .into_iter()
        .find(|adapter| adapter.browser_id() == browser)
        .ok_or_else(|| AppError::Browser("未知的浏览器来源".into()))?;
    adapter
        .detect_with_running(false)
        .into_iter()
        .find(|profile| profile.profile_id == profile_id && profile.history_path == history_path)
        .ok_or_else(|| AppError::Browser("该浏览器配置已变化，请重新扫描后再操作".into()))
}

fn reconcile_watcher_for_source(conn: &rusqlite::Connection, source: &Source) -> AppResult<()> {
    let path = std::path::Path::new(&source.history_path);
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if source.allows(CollectionPurpose::InAppAuto) {
        crate::history::watcher::watch_history_directory(parent);
    } else {
        let remaining_in_parent = list_sources(conn)?.into_iter().any(|other| {
            other.id != source.id
                && other.allows(CollectionPurpose::InAppAuto)
                && std::path::Path::new(&other.history_path).parent() == Some(parent)
        });
        if !remaining_in_parent {
            crate::history::watcher::unwatch_history_directory(parent);
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn scan_browsers(db: State<'_, DbState>) -> AppResult<Vec<DiscoveredProfile>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let mut discovered = detect_all_browsers();
        if !discovered.is_empty() {
            let sources = operation.with_read_conn(list_sources)?;
            let known: std::collections::HashMap<_, _> = sources
                .iter()
                .map(|source| {
                    (
                        (
                            source.browser.as_str(),
                            source.profile.as_str(),
                            source.history_path.as_str(),
                        ),
                        (
                            source.id,
                            source.collection_mode,
                            source.consent_rev,
                            source.needs_reconsent,
                        ),
                    )
                })
                .collect();
            for profile in &mut discovered {
                if let Some(&(id, mode, rev, needs_reconsent)) = known.get(&(
                    profile.browser.as_str(),
                    profile.profile_id.as_str(),
                    profile.history_path.as_str(),
                )) {
                    profile.source_id = Some(id);
                    profile.collection_mode = Some(mode);
                    profile.consent_rev = Some(rev);
                    profile.needs_reconsent = needs_reconsent;
                }
            }
        }
        operation.check()?;
        Ok(discovered)
    })
    .await?
}

#[tauri::command]
pub async fn list_bound_sources(db: State<'_, DbState>) -> AppResult<Vec<Source>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let sources = operation.with_read_conn(list_sources)?;
        operation.check()?;
        Ok(sources)
    })
    .await?
}

#[tauri::command]
pub async fn bind_discovered_source(
    browser: String,
    profile_id: String,
    history_path: String,
    mode: SourceCollectionMode,
    db: State<'_, DbState>,
) -> AppResult<Source> {
    let operation = db.begin_operation()?;
    let updated = super::blocking::run(move || {
        operation.check()?;
        let profile = verify_discovered_browser_profile(&browser, &profile_id, &history_path)?;
        operation.check()?;
        let promote_to_browser = matches!(
            mode,
            SourceCollectionMode::InApp | SourceCollectionMode::Headless
        );
        let initial_type = if promote_to_browser {
            "browser"
        } else {
            "manual"
        };
        let source = operation.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let created = get_or_create_source(
                &tx,
                &profile.browser,
                &profile.profile_id,
                initial_type,
                &profile.history_path,
            )?;
            let updated = repo_set_source_consent(&tx, created.id, mode, promote_to_browser)?;
            operation.check()?;
            tx.commit()?;
            let _ = reconcile_watcher_for_source(conn, &updated);
            Ok(updated)
        })?;
        operation.check()?;
        Ok::<_, AppError>(source)
    })
    .await??;
    crate::history::watcher::emit_app_event("browsory://auto-sync-updated");
    Ok(updated)
}

#[tauri::command]
pub async fn set_source_consent(
    source_id: i64,
    mode: SourceCollectionMode,
    db: State<'_, DbState>,
) -> AppResult<Source> {
    let operation = db.begin_operation()?;
    let updated = super::blocking::run(move || {
        operation.check()?;
        let existing = operation
            .with_read_conn(|conn| get_source_by_id(conn, source_id))?
            .ok_or_else(|| AppError::Browser("未找到指定数据源".into()))?;
        let wants_continuous = matches!(
            mode,
            SourceCollectionMode::InApp | SourceCollectionMode::Headless
        );
        let mut promote_manual_to_browser = false;
        if wants_continuous {
            if existing.source_type == "takeout" {
                return Err(AppError::ConsentRevoked(
                    "Google Takeout 导入仅支持一次性归档，不能开启持续采集".into(),
                ));
            }
            if existing.source_type == "manual" {
                verify_discovered_browser_profile(
                    &existing.browser,
                    &existing.profile,
                    &existing.history_path,
                )
                .map_err(|_| {
                    AppError::ConsentRevoked(
                        "手动选择的历史文件仅支持一次性导入，不能开启持续采集".into(),
                    )
                })?;
                promote_manual_to_browser = true;
            }
        }
        operation.check()?;
        let source = operation.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let updated = repo_set_source_consent(&tx, source_id, mode, promote_manual_to_browser)?;
            operation.check()?;
            tx.commit()?;
            let _ = reconcile_watcher_for_source(conn, &updated);
            Ok(updated)
        })?;
        operation.check()?;
        Ok::<_, AppError>(source)
    })
    .await??;
    crate::history::watcher::emit_app_event("browsory://auto-sync-updated");
    Ok(updated)
}

#[tauri::command]
pub async fn import_discovered_history(
    browser: String,
    profile_id: String,
    history_path: String,
    db: State<'_, DbState>,
) -> AppResult<SyncResult> {
    let operation = db.begin_operation()?;
    let db = db.inner().clone();
    super::blocking::run(move || {
        operation.check()?;
        let _lease = crate::history::coordinator::global_sync_coordinator()
            .acquire_or_reject(SyncTriggerType::Manual)?;
        let profile = verify_discovered_browser_profile(&browser, &profile_id, &history_path)?;
        operation.check()?;
        let source = operation.with_conn(|conn| {
            get_or_create_source(
                conn,
                &profile.browser,
                &profile.profile_id,
                "manual",
                &profile.history_path,
            )
        })?;
        let result = crate::history::sync::sync_registered_source_checked(
            &db,
            &operation,
            &source,
            std::path::Path::new(&profile.history_path),
            |tx| verify_explicit_import_source(tx, &source).map(|_| ()),
        );
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn check_browser_running(browser: String, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        for adapter in get_all_adapters() {
            if adapter.browser_id().eq_ignore_ascii_case(&browser)
                || adapter.display_name().eq_ignore_ascii_case(&browser)
            {
                let running = adapter.is_running();
                operation.check()?;
                return Ok(running);
            }
        }
        operation.check()?;
        Ok(false)
    })
    .await?
}

#[tauri::command]
pub async fn toggle_source_enabled(
    source_id: i64,
    enabled: bool,
    db: State<'_, DbState>,
) -> AppResult<()> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;

        let result: AppResult<()> = (|| {
            let conn_arc = operation.connection()?;
            let conn = conn_arc.lock()?;
            repo_toggle_source_enabled(&conn, source_id, enabled)?;
            if let Some(updated) = get_source_by_id(&conn, source_id)? {
                let _ = reconcile_watcher_for_source(&conn, &updated);
            }
            Ok(())
        })();
        operation.check()?;
        result
    })
    .await??;
    crate::history::watcher::emit_app_event("browsory://auto-sync-updated");
    Ok(())
}

fn external_http_url(raw: &str) -> AppResult<url::Url> {
    let invalid = || AppError::Browser("仅允许打开不含凭据的 HTTP(S) 网页".into());
    if raw.chars().any(char::is_control) {
        return Err(invalid());
    }
    let parsed = url::Url::parse(raw.trim()).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid());
    }
    Ok(parsed)
}

#[cfg(windows)]
fn launch_http_url(url: &url::Url) -> AppResult<()> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let target: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
    // SAFETY: the validated URL is a NUL-terminated UTF-16 buffer alive for the
    // call. No shell command line, parameters or working directory are supplied.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::core::w!("open"),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        return Err(AppError::Browser("系统未能打开网页".into()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_http_url(url: &url::Url) -> AppResult<()> {
    open::that(url.as_str()).map_err(|_| AppError::Browser("系统未能打开网页".into()))
}

#[tauri::command]
pub async fn open_external_http_url(url: String, db: State<'_, DbState>) -> AppResult<()> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        let target = external_http_url(&url)?;
        operation.check()?;
        launch_http_url(&target)
    })
    .await?
}

#[tauri::command]
pub async fn open_path_in_folder(path: String, db: State<'_, DbState>) -> Result<(), String> {
    let _operation = db.begin_operation().map_err(|e| e.to_string())?;
    let managed_dirs = [
        db.app_dir.clone(),
        db.temp_dir.clone(),
        db.logs_dir.clone(),
        db.app_dir.join("backups"),
    ];
    super::blocking::run(move || {
        _operation.check().map_err(|error| error.to_string())?;

        let raw_path = std::path::PathBuf::from(&path);
        let mut target = raw_path.clone();
        if !target.exists() {
            if managed_dirs.iter().any(|dir| dir == &raw_path) {
                std::fs::create_dir_all(&target).map_err(|e| format!("无法创建应用目录: {}", e))?;
            } else if let Some(parent) = raw_path.parent().filter(|parent| parent.is_dir()) {
                target = parent.to_path_buf();
            } else {
                return Err("指定的文件或父级目录不存在".to_string());
            }
        }

        #[cfg(target_os = "windows")]
        {
            let win_target = target.to_string_lossy().replace('/', "\\");
            if target.is_dir() {
                std::process::Command::new("explorer")
                    .arg(&win_target)
                    .spawn()
                    .map_err(|e| format!("无法打开资源管理器: {}", e))?;
            } else {
                std::process::Command::new("explorer")
                    .args(["/select,", &win_target])
                    .spawn()
                    .map_err(|e| format!("无法打开资源管理器: {}", e))?;
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let open_target = if target.is_dir() {
                target.as_path()
            } else {
                target.parent().unwrap_or(target.as_path())
            };
            let _ = open::that(open_target);
        }

        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn import_history_file(
    file_path: String,
    browser_name: Option<String>,
    profile_name: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<crate::database::models::SyncResult> {
    let operation = db.begin_operation()?;
    let db = db.inner().clone();
    super::blocking::run(move || {
        operation.check()?;

        let result = (|| {
            let path = std::path::PathBuf::from(&file_path);
            if !path.exists() {
                return Err(crate::error::AppError::Browser(
                    "历史数据库文件不存在".to_string(),
                ));
            }

            let b_name = browser_name.unwrap_or_else(|| "custom".to_string());
            let p_name = profile_name.unwrap_or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Imported")
                    .to_string()
            });

            let source = {
                let conn_arc = operation.connection()?;
                let conn = conn_arc.lock()?;
                get_or_create_source(&conn, &b_name, &p_name, "manual", &file_path)?
            };

            crate::history::sync::sync_registered_source_checked(
                &db,
                &operation,
                &source,
                &path,
                |tx| verify_explicit_import_source(tx, &source).map(|_| ()),
            )
        })();
        operation.check()?;
        result
    })
    .await?
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct BatchImportFileResult {
    pub file_path: String,
    pub file_name: String,
    pub success: bool,
    pub inserted_count: u32,
    pub duplicate_count: u32,
    pub failed_count: u32,
    pub error: Option<String>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct BatchImportResult {
    pub total_files: usize,
    pub successful_files: usize,
    pub failed_files: usize,
    pub total_inserted: u32,
    pub total_duplicate: u32,
    pub results: Vec<BatchImportFileResult>,
}

#[tauri::command]
pub async fn import_history_batch(
    file_paths: Vec<String>,
    db: State<'_, DbState>,
) -> Result<BatchImportResult, String> {
    let operation = db.begin_operation().map_err(|e| e.to_string())?;
    let db = db.inner().clone();
    super::blocking::run(move || {
operation.check().map_err(|error| error.to_string())?;

    let result = (|| {
        let mut file_results = Vec::new();
        let mut total_inserted: u32 = 0;
        let mut total_duplicate: u32 = 0;
        let mut successful_files = 0;
        let mut failed_files = 0;

        for file_path in &file_paths {
            operation.check().map_err(|e| e.to_string())?;
            let path = std::path::PathBuf::from(file_path);
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("history_file")
                .to_string();

            if !path.exists() {
                failed_files += 1;
                file_results.push(BatchImportFileResult {
                    file_path: file_path.clone(),
                    file_name,
                    success: false,
                    inserted_count: 0,
                    duplicate_count: 0,
                    failed_count: 0,
                    error: Some("文件不存在".to_string()),
                });
                continue;
            }

            // Quick probe: handle both unlocked and exclusively locked open-browser History DBs
            let is_valid_sqlite = crate::history::snapshot::probe_supported_history_db(&path);

            if !is_valid_sqlite {
                let is_json = path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));

                let try_takeout = is_json || path.extension().is_none();
                let mut takeout_handled = false;

                if try_takeout {
                    let takeout_res = {
                        let probe = operation.cancellation_probe();
                        let prepared = crate::history::takeout::prepare_google_takeout_file_checked(&path, probe.clone());
                        operation.check().map_err(|e| e.to_string())?;
                        match prepared {
                        Ok(prepared) => {
                        let conn_arc = operation.connection().map_err(|e| e.to_string())?;
                        let mut conn = conn_arc.lock().map_err(|e| e.to_string())?;
                        crate::history::takeout::commit_google_takeout_file(&mut conn, prepared, probe)
                        },
                        Err(error) => Err(error),
                        }
                    };

                    match takeout_res {
                        Ok(summary) => {
                            successful_files += 1;
                            total_inserted += summary.visits_inserted as u32;
                            total_duplicate += summary.duplicates_skipped as u32;
                            file_results.push(BatchImportFileResult {
                                file_path: file_path.clone(),
                                file_name: file_name.clone(),
                                success: true,
                                inserted_count: summary.visits_inserted as u32,
                                duplicate_count: summary.duplicates_skipped as u32,
                                failed_count: summary.invalid_records_skipped as u32,
                                error: None,
                            });
                            takeout_handled = true;
                        }
                        Err(e) if is_json => {
                            failed_files += 1;
                            file_results.push(BatchImportFileResult {
                                file_path: file_path.clone(),
                                file_name: file_name.clone(),
                                success: false,
                                inserted_count: 0,
                                duplicate_count: 0,
                                failed_count: 0,
                                error: Some(format!("Google Takeout 归档解析失败: {}", e)),
                            });
                            takeout_handled = true;
                        }
                        Err(_) => {}
                    }
                }

                if takeout_handled {
                    continue;
                }

                failed_files += 1;
                file_results.push(BatchImportFileResult {
                file_path: file_path.clone(),
                file_name,
                success: false,
                inserted_count: 0,
                duplicate_count: 0,
                failed_count: 0,
                error: Some("不是有效的 Chromium 或 Firefox 历史记录数据库，亦非支持的 Google Takeout JSON 归档".to_string()),
            });
                continue;
            }

            let b_name = "custom".to_string();
            let p_name = file_name.clone();

            let source = {
                let conn_arc = operation.connection().map_err(|e| e.to_string())?;
                let conn = conn_arc.lock().map_err(|e| e.to_string())?;
                match get_or_create_source(&conn, &b_name, &p_name, "manual", file_path) {
                    Ok(s) => s,
                    Err(e) => {
                        failed_files += 1;
                        file_results.push(BatchImportFileResult {
                            file_path: file_path.clone(),
                            file_name,
                            success: false,
                            inserted_count: 0,
                            duplicate_count: 0,
                            failed_count: 0,
                            error: Some(format!("创建/获取数据源失败: {}", e)),
                        });
                        continue;
                    }
                }
            };

            let sync_res = crate::history::sync::sync_registered_source_checked(
                &db,
                &operation,
                &source,
                &path,
                |tx| verify_explicit_import_source(tx, &source).map(|_| ()),
            );

            match sync_res {
                Ok(res) => {
                    successful_files += 1;
                    total_inserted += res.inserted_count;
                    total_duplicate += res.duplicate_count;
                    file_results.push(BatchImportFileResult {
                        file_path: file_path.clone(),
                        file_name,
                        success: true,
                        inserted_count: res.inserted_count,
                        duplicate_count: res.duplicate_count,
                        failed_count: res.failed_count,
                        error: None,
                    });
                }
                Err(e) => {
                    failed_files += 1;
                    file_results.push(BatchImportFileResult {
                        file_path: file_path.clone(),
                        file_name,
                        success: false,
                        inserted_count: 0,
                        duplicate_count: 0,
                        failed_count: 0,
                        error: Some(format!("解析同步失败: {}", e)),
                    });
                }
            }
        }

        Ok(BatchImportResult {
            total_files: file_paths.len(),
            successful_files,
            failed_files,
            total_inserted,
            total_duplicate,
            results: file_results,
        })
    })();
    operation.check().map_err(|e| e.to_string())?;
    result

}).await.map_err(|error| error.to_string())?
}

#[cfg(test)]
mod external_url_tests {
    use super::*;

    #[test]
    fn permits_only_canonical_web_urls_without_credentials() {
        for raw in [
            "file:///C:/file",
            "mailto:user@example.test",
            "custom://host",
            "https://user:secret@example.test",
            "https://example.test/\n",
            "https://",
            "invalid",
        ] {
            let error = external_http_url(raw).unwrap_err().to_string();
            assert!(!error.contains("secret"));
        }
        assert_eq!(
            external_http_url(" HTTPS://Example.test/a b?x=1&y=2 ")
                .unwrap()
                .as_str(),
            "https://example.test/a%20b?x=1&y=2"
        );
        assert_eq!(
            external_http_url("http://localhost:8000").unwrap().as_str(),
            "http://localhost:8000/"
        );
    }
}
