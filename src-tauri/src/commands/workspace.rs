//! G4 IPC commands: versioned offline documents (T40/T41), extension pairing (T42), and research workspaces (T43).

use std::path::PathBuf;
use tauri::State;

use crate::archive::native_receiver::{
    list_extension_clients as repo_list_extension_clients,
    pair_extension_client as repo_pair_extension_client,
    revoke_extension_client as repo_revoke_extension_client, ExtensionPairingIssued,
    PairedExtensionClient,
};
use crate::archive::versions::{
    delete_document_version as repo_delete_document_version,
    diff_document_versions as repo_diff_document_versions,
    get_document_version as repo_get_document_version,
    list_document_versions as repo_list_document_versions,
    save_document_version as repo_save_document_version, DocumentVersionDetail,
    DocumentVersionDiff, DocumentVersionSummary, SaveDocumentVersionPayload,
};
use crate::database::repository::workspaces::{
    add_workspace_item as repo_add_workspace_item, create_workspace as repo_create_workspace,
    delete_workspace as repo_delete_workspace, list_workspace_items as repo_list_workspace_items,
    list_workspaces as repo_list_workspaces, merge_workspaces as repo_merge_workspaces,
    split_workspace as repo_split_workspace, ResearchWorkspace, WorkspaceBundleReport,
    WorkspaceItemDetail, WorkspaceItemInput,
};
use crate::database::DbState;
use crate::error::AppResult;

#[tauri::command]
pub async fn save_document_version(
    payload: SaveDocumentVersionPayload,
    db: State<'_, DbState>,
) -> AppResult<DocumentVersionSummary> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn_mut(|conn| repo_save_document_version(conn, payload));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_document_versions(
    url_id: Option<i64>,
    doc_uuid: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<Vec<DocumentVersionSummary>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation
            .with_read_conn(|conn| repo_list_document_versions(conn, url_id, doc_uuid.as_deref()));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn get_document_version(
    version_id: i64,
    db: State<'_, DbState>,
) -> AppResult<Option<DocumentVersionDetail>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| repo_get_document_version(conn, version_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn diff_document_versions(
    from_version_id: i64,
    to_version_id: i64,
    db: State<'_, DbState>,
) -> AppResult<DocumentVersionDiff> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| {
            repo_diff_document_versions(conn, from_version_id, to_version_id)
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn delete_document_version(version_id: i64, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn_mut(|conn| repo_delete_document_version(conn, version_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_workspaces(db: State<'_, DbState>) -> AppResult<Vec<ResearchWorkspace>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(repo_list_workspaces);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn create_workspace(
    name: String,
    description: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<ResearchWorkspace> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result =
            operation.with_conn(|conn| repo_create_workspace(conn, &name, description.as_deref()));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn delete_workspace(workspace_id: i64, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| repo_delete_workspace(conn, workspace_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn add_workspace_item(
    input: WorkspaceItemInput,
    db: State<'_, DbState>,
) -> AppResult<WorkspaceItemDetail> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| repo_add_workspace_item(conn, input));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_workspace_items(
    workspace_id: i64,
    db: State<'_, DbState>,
) -> AppResult<Vec<WorkspaceItemDetail>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(|conn| repo_list_workspace_items(conn, workspace_id));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn merge_workspaces(
    source_workspace_id: i64,
    target_workspace_id: i64,
    db: State<'_, DbState>,
) -> AppResult<usize> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn_mut(|conn| {
            repo_merge_workspaces(conn, source_workspace_id, target_workspace_id)
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn split_workspace(
    new_name: String,
    item_ids: Vec<i64>,
    db: State<'_, DbState>,
) -> AppResult<ResearchWorkspace> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result =
            operation.with_conn_mut(|conn| repo_split_workspace(conn, &new_name, &item_ids));
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn export_workspace_bundle(
    workspace_id: i64,
    target_path: String,
    include_private: Option<bool>,
    db: State<'_, DbState>,
) -> AppResult<WorkspaceBundleReport> {
    let operation = db.begin_operation()?;
    let app_dir = db.app_dir.clone();
    let include_private = include_private.unwrap_or(false);
    super::blocking::run(move || {
        operation.check()?;
        let target = PathBuf::from(target_path);
        super::export_destination::validate(&app_dir, &target)?;
        let result = operation.with_read_conn(|conn| {
            crate::database::repository::workspaces::export_workspace_bundle_with_options(
                conn,
                workspace_id,
                &target,
                include_private,
            )
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn pair_extension_client(
    browser_family: String,
    extension_id: String,
    label: String,
    db: State<'_, DbState>,
) -> AppResult<ExtensionPairingIssued> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| {
            repo_pair_extension_client(conn, &browser_family, &extension_id, &label)
        });
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn list_extension_clients(
    db: State<'_, DbState>,
) -> AppResult<Vec<PairedExtensionClient>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_read_conn(repo_list_extension_clients);
        operation.check()?;
        result
    })
    .await?
}

#[tauri::command]
pub async fn revoke_extension_client(client_id: String, db: State<'_, DbState>) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let result = operation.with_conn(|conn| repo_revoke_extension_client(conn, &client_id));
        operation.check()?;
        result
    })
    .await?
}
