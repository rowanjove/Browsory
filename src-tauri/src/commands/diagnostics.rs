use tauri::State;

use crate::database::connection::DbState;
use crate::diagnostics::{
    build_diagnostics_bundle_preview, collect_diagnostics_info, collect_diagnostics_info_fast,
    export_diagnostics_bundle_with_options, DiagnosticsBundlePreview, DiagnosticsInfo,
};
use crate::error::AppResult;

#[tauri::command]
pub async fn get_diagnostics_info(db_state: State<'_, DbState>) -> AppResult<DiagnosticsInfo> {
    let operation = db_state.begin_operation()?;
    let db_state = db_state.inner().clone();
    super::blocking::run(move || {
        operation.check()?;
        let db_path = db_state.app_dir.join("archive.db");
        let result = operation.with_read_conn(|conn| collect_diagnostics_info_fast(conn, &db_path));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn preview_diagnostics_bundle(
    include_logs: Option<bool>,
    db_state: State<'_, DbState>,
) -> AppResult<DiagnosticsBundlePreview> {
    let operation = db_state.begin_operation()?;
    let db_state = db_state.inner().clone();
    let include_logs = include_logs.unwrap_or(false);
    super::blocking::run(move || {
        operation.check()?;
        let db_path = db_state.app_dir.join("archive.db");
        let info =
            operation.with_read_conn(|conn| collect_diagnostics_info_fast(conn, &db_path))?;
        operation.check()?;
        let preview = build_diagnostics_bundle_preview(&info, &db_state.logs_dir, include_logs)?;
        operation.check()?;
        Ok(preview)
    })
    .await?
}

#[tauri::command]
pub async fn export_diagnostics_bundle(
    target_path: Option<String>,
    include_logs: Option<bool>,
    db_state: State<'_, DbState>,
) -> AppResult<String> {
    let operation = db_state.begin_operation()?;
    let db_state = db_state.inner().clone();
    let include_logs = include_logs.unwrap_or(false);
    super::blocking::run(move || {
        operation.check()?;
        let db_path = db_state.app_dir.join("archive.db");

        let out_path = if let Some(p) = target_path {
            std::path::PathBuf::from(p)
        } else {
            let now_str = jiff::Timestamp::now().strftime("%Y%m%d_%H%M%S").to_string();
            let downloads = directories::UserDirs::new()
                .and_then(|u| u.download_dir().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| db_state.app_dir.clone());
            downloads.join(format!("browsory-diagnostics-{}.zip", now_str))
        };

        super::export_destination::validate(&db_state.app_dir, &out_path)?;
        let info = {
            operation.check()?;
            let conn_arc = operation.connection()?;
            let conn = conn_arc
                .lock()
                .map_err(|e| crate::error::AppError::System(format!("Lock error: {}", e)))?;
            let result = collect_diagnostics_info(&conn, &db_path)?;
            operation.check()?;
            result
        };
        let result = export_diagnostics_bundle_with_options(
            &info,
            &db_state.logs_dir,
            &out_path,
            include_logs,
        );
        operation.check()?;
        result
    })
    .await?
}
