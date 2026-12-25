//! G6 IPC commands: WebDAV capability probing (T60), encrypted remote backup & isolated restore (T61),
//! device pairing/revocation & key rotation (T62), conflict resolution (T63), and per-source sync auth (T64).

use std::path::PathBuf;
use tauri::State;

use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::sync::crypto::derive_sync_key;
use crate::sync::remote_backup::{
    list_remote_backup_points, restore_remote_backup_isolated, upload_encrypted_remote_backup,
    IsolatedRestoreReport, RemoteBackupPoint,
};
use crate::sync::replication::{
    current_key_generation, init_or_get_local_device, list_sync_conflicts, list_sync_devices,
    pair_remote_device, resolve_sync_conflict as repo_resolve_sync_conflict,
    revoke_sync_device as repo_revoke_sync_device,
    set_source_sync_authorization as repo_set_source_sync_authorization, SourceSyncAuthorization,
    SyncConflictRecord, SyncDevice,
};
use crate::sync::webdav::{WebDavCapabilities, WebDavClient, WebDavConfig};

/// Resolves an independent 32-byte sync encryption key strictly separated from WebDAV HTTP auth (ADR 15, Item 08).
/// - NEVER falls back to `config.password` (WebDAV transport credential).
/// - When `sync_passphrase` is explicitly supplied, rejects reuse of the WebDAV password and derives a 32-byte key.
/// - Otherwise reads/generates the OS-protected independent `sync_root_key` via `get_or_create_sync_secret`.
fn resolve_independent_sync_key(
    app_dir: &std::path::Path,
    config: &WebDavConfig,
    sync_passphrase: Option<&str>,
) -> AppResult<zeroize::Zeroizing<[u8; 32]>> {
    if let Some(pass) = sync_passphrase.map(str::trim).filter(|s| !s.is_empty()) {
        if !config.password.trim().is_empty() && pass == config.password.trim() {
            return Err(AppError::Security(
                "独立同步密钥/口令不得与 WebDAV 认证密码相同，请提供独立的加密口令或留空以使用系统独立同步密钥"
                    .into(),
            ));
        }
        return derive_sync_key(pass).map(zeroize::Zeroizing::new);
    }
    let hex_secret = zeroize::Zeroizing::new(crate::sync::get_or_create_sync_secret(app_dir)?);
    let raw = zeroize::Zeroizing::new(
        hex::decode(hex_secret.trim())
            .map_err(|_| AppError::Security("独立同步根密钥解码失败".into()))?,
    );
    if raw.len() != 32 {
        return Err(AppError::Security(
            "独立同步根密钥长度必须为 32 字节".into(),
        ));
    }
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&raw);
    Ok(key)
}

#[tauri::command]
pub async fn probe_webdav_capabilities(
    config: WebDavConfig,
    db: State<'_, DbState>,
) -> AppResult<WebDavCapabilities> {
    let operation = db.begin_operation()?;
    let app_dir = db.app_dir.clone();
    operation
        .run(async {
            let config = super::blocking::with_operation(&operation, move |op| {
                op.check()?;
                super::sync::hydrate_webdav_password(config, &app_dir)
            })
            .await?;
            let client = WebDavClient::new(config)?;
            client.probe_capabilities().await
        })
        .await?
}

#[tauri::command]
pub async fn upload_remote_encrypted_backup(
    config: WebDavConfig,
    sync_passphrase: Option<String>,
    label: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<RemoteBackupPoint> {
    let operation = db.begin_operation()?;
    let sync_passphrase = sync_passphrase.map(zeroize::Zeroizing::new);
    let app_dir = db.app_dir.clone();
    let temp_dir = db.temp_dir.clone();
    let master_key = db
        .vault
        .master_key()
        .ok_or_else(|| AppError::VaultLocked("保险库未解锁，无法创建完整加密备份".into()))?;
    let envelope = db
        .vault
        .envelope()
        .ok_or_else(|| AppError::Security("保险库信封元数据不可用".into()))?;

    operation
        .run(async {
            // ADR 15 (Item 01): Create a REAL verified full encrypted SQLCipher vault backup bundle
            // (`archive.db` + `vault.envelope.json` + `backup.manifest.json`) in an ephemeral stage dir
            // without registering a broken row in the local `backups` table.
            let (config, sync_key, key_gen, bundle_bytes) =
                super::blocking::with_operation(&operation, move |op| {
                    op.check()?;
                    let config = super::sync::hydrate_webdav_password(config, &app_dir)?;
                    let sync_key = resolve_independent_sync_key(
                        &app_dir,
                        &config,
                        sync_passphrase.as_ref().map(|s| s.as_str()),
                    )?;
                    let gen = op.with_read_conn(current_key_generation)?;
                    let stage_dir =
                        temp_dir.join(format!("g6a-stage-{}", uuid::Uuid::new_v4().simple()));
                    std::fs::create_dir_all(&stage_dir)?;
                    let bundle_res =
                        crate::security::backup::stage_encrypted_backup_bundle_with_operation(
                            op,
                            crate::security::backup::BackupVaultContext {
                                app_dir: &app_dir,
                                backups_dir: &stage_dir,
                                key: &master_key,
                                envelope: &envelope,
                            },
                            "remote_g6a",
                        )
                        .map_err(|e| AppError::Security(format!("创建完整加密备份失败: {e}")));
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    let payload = bundle_res?;
                    op.check()?;
                    Ok((config, sync_key, gen, payload))
                })
                .await?;

            let client = WebDavClient::new(config)?;
            upload_encrypted_remote_backup(
                &client,
                &sync_key,
                key_gen,
                &bundle_bytes,
                label.as_deref().unwrap_or("Full Encrypted Vault Backup"),
            )
            .await
        })
        .await?
}

#[tauri::command]
pub async fn list_remote_encrypted_backups(
    config: WebDavConfig,
    sync_passphrase: Option<String>,
    db: State<'_, DbState>,
) -> AppResult<Vec<RemoteBackupPoint>> {
    let operation = db.begin_operation()?;
    let sync_passphrase = sync_passphrase.map(zeroize::Zeroizing::new);
    let app_dir = db.app_dir.clone();
    operation
        .run(async {
            let (config, sync_key) = super::blocking::with_operation(&operation, move |op| {
                op.check()?;
                let config = super::sync::hydrate_webdav_password(config, &app_dir)?;
                let sync_key = resolve_independent_sync_key(
                    &app_dir,
                    &config,
                    sync_passphrase.as_ref().map(|s| s.as_str()),
                )?;
                Ok((config, sync_key))
            })
            .await?;
            let client = WebDavClient::new(config)?;
            list_remote_backup_points(&client, &sync_key, 1).await
        })
        .await?
}

#[tauri::command]
pub async fn restore_remote_encrypted_backup(
    config: WebDavConfig,
    sync_passphrase: Option<String>,
    backup_id: String,
    target_dir: String,
    db: State<'_, DbState>,
) -> AppResult<IsolatedRestoreReport> {
    let operation = db.begin_operation()?;
    let sync_passphrase = sync_passphrase.map(zeroize::Zeroizing::new);
    let app_dir = db.app_dir.clone();
    let target = PathBuf::from(&target_dir);
    operation
        .run(async {
            let (config, sync_key) = super::blocking::with_operation(&operation, move |op| {
                op.check()?;
                super::export_destination::validate(&app_dir, &target)?;
                let config = super::sync::hydrate_webdav_password(config, &app_dir)?;
                let sync_key = resolve_independent_sync_key(
                    &app_dir,
                    &config,
                    sync_passphrase.as_ref().map(|s| s.as_str()),
                )?;
                Ok((config, sync_key))
            })
            .await?;
            let client = WebDavClient::new(config)?;
            let target_path = PathBuf::from(&target_dir);
            restore_remote_backup_isolated(&client, &sync_key, 1, &backup_id, &target_path).await
        })
        .await?
}

#[tauri::command]
pub async fn list_sync_devices_cmd(db: State<'_, DbState>) -> AppResult<Vec<SyncDevice>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res = operation.with_conn(|conn| {
            let _ = init_or_get_local_device(conn, "Local Desktop")?;
            list_sync_devices(conn)
        });
        operation.check()?;
        res
    })
    .await?
}

#[tauri::command]
pub async fn pair_sync_device(
    device_id: String,
    label: String,
    public_fingerprint: String,
    db: State<'_, DbState>,
) -> AppResult<SyncDevice> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res = operation.with_conn(|conn| {
            let _ = init_or_get_local_device(conn, "Local Desktop")?;
            pair_remote_device(conn, &device_id, &label, &public_fingerprint)
        });
        operation.check()?;
        res
    })
    .await?
}

#[tauri::command]
pub async fn revoke_sync_device(device_id: String, db: State<'_, DbState>) -> AppResult<u32> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res = operation.with_conn_mut(|conn| repo_revoke_sync_device(conn, &device_id));
        operation.check()?;
        res
    })
    .await?
}

#[tauri::command]
pub async fn list_sync_conflicts_cmd(db: State<'_, DbState>) -> AppResult<Vec<SyncConflictRecord>> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res = operation.with_read_conn(list_sync_conflicts);
        operation.check()?;
        res
    })
    .await?
}

#[tauri::command]
pub async fn resolve_sync_conflict(
    conflict_id: String,
    resolution: String,
    db: State<'_, DbState>,
) -> AppResult<bool> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res =
            operation.with_conn(|conn| repo_resolve_sync_conflict(conn, &conflict_id, &resolution));
        operation.check()?;
        res
    })
    .await?
}

#[tauri::command]
pub async fn set_source_sync_authorization(
    source_id: i64,
    enabled: bool,
    db: State<'_, DbState>,
) -> AppResult<SourceSyncAuthorization> {
    let operation = db.begin_operation()?;
    super::blocking::run(move || {
        operation.check()?;
        let res = operation
            .with_conn(|conn| repo_set_source_sync_authorization(conn, source_id, enabled));
        operation.check()?;
        res
    })
    .await?
}
