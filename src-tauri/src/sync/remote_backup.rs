//! G6a (T61) Encrypted Remote Backup over WebDAV:
//! - Random opaque remote object IDs (`backups/bkp_{uuid}.enc`, never leaking URLs or local paths)
//! - Mandatory read-back SHA-256 + AEAD decryption verification BEFORE promoting manifest
//! - Failed or interrupted uploads NEVER delete the previous last-known-good restore point
//! - Cross-machine isolated restore to a fresh target directory with full integrity checks.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::sync::crypto::{decrypt_envelope_v2, encrypt_envelope_v2, sha256_hex};
use crate::sync::webdav::WebDavClient;

pub const MAX_REMOTE_RESTORE_POINTS: usize = 30;
const MANIFEST_OBJECT_ID: &str = "backups/manifest";

fn default_backup_format() -> String {
    "browsory_vault_bundle_v1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteBackupPoint {
    pub backup_id: String,
    pub label: String,
    pub created_at: i64,
    pub key_generation: u32,
    pub plaintext_sha256: String,
    pub ciphertext_sha256: String,
    pub plaintext_bytes: usize,
    pub ciphertext_bytes: usize,
    pub verified_readback: bool,
    #[serde(default = "default_backup_format")]
    pub backup_format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteBackupManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub manifest_generation: u64,
    pub updated_at: i64,
    pub points: Vec<RemoteBackupPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsolatedRestoreReport {
    pub backup_id: String,
    pub target_file: String,
    pub restored_bytes: usize,
    pub verified_plaintext_sha256: String,
    pub key_generation: u32,
    #[serde(default)]
    pub restored_db_path: Option<String>,
    #[serde(default)]
    pub restored_envelope_path: Option<String>,
    #[serde(default)]
    pub verified_vault_bundle: bool,
}

fn manifest_rel_path(client: &WebDavClient) -> String {
    client.join_remote_path("backups/manifest.enc")
}

fn manifest_gen_object_id(gen: u64) -> String {
    format!("backups/manifests/manifest-gen-{gen:06}")
}

fn manifest_gen_rel_path(client: &WebDavClient, gen: u64) -> String {
    client.join_remote_path(&format!("backups/manifests/manifest-gen-{gen:06}.enc"))
}

fn backup_object_id(backup_id: &str) -> String {
    format!("backups/{backup_id}")
}

fn backup_rel_path(client: &WebDavClient, backup_id: &str) -> String {
    client.join_remote_path(&format!("backups/{backup_id}.enc"))
}

/// Uploads an encrypted backup snapshot with mandatory read-back SHA-256 + AEAD decryption verification
/// AND immutable generation-versioned manifest staging (`backups/manifests/manifest-gen-NNNNNN.enc`)
/// verified BEFORE updating `backups/manifest.enc` (ADR 15, Item 01).
pub async fn upload_encrypted_remote_backup(
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    key_generation: u32,
    snapshot_bytes: &[u8],
    label: &str,
) -> AppResult<RemoteBackupPoint> {
    if snapshot_bytes.is_empty() {
        return Err(AppError::Parse("远端备份快照内容不能为空".into()));
    }

    client.ensure_directory(client.remote_dir()).await?;
    client
        .ensure_directory(&client.join_remote_path("backups"))
        .await?;
    client
        .ensure_directory(&client.join_remote_path("backups/manifests"))
        .await?;

    let backup_id = format!("bkp_{}", Uuid::new_v4().simple());
    let obj_id = backup_object_id(&backup_id);
    let plaintext_sha256 = sha256_hex(snapshot_bytes);
    let ciphertext = encrypt_envelope_v2(snapshot_bytes, sync_master_key, &obj_id, key_generation)?;
    let ciphertext_sha256 = sha256_hex(&ciphertext);

    // 1. Upload immutable ciphertext object
    let rel_path = backup_rel_path(client, &backup_id);
    client
        .put_file_checked(&rel_path, ciphertext.clone(), None)
        .await?;

    // 2. Mandatory read-back verification (hash + full AEAD decrypt + plaintext digest)
    let readback = client
        .get_file(&rel_path)
        .await?
        .ok_or_else(|| AppError::Other("远端备份上传后回读返回 404，已中止更新恢复清单".into()))?;
    let readback_cipher_sha = sha256_hex(&readback);
    if readback_cipher_sha != ciphertext_sha256 {
        let _ = client.delete_file(&rel_path).await;
        return Err(AppError::Security(
            "远端备份回读密文 SHA-256 不一致（疑似传输损坏），已保留旧恢复点".into(),
        ));
    }
    let (dec_gen, dec_plain) =
        decrypt_envelope_v2(&readback, sync_master_key, &obj_id, key_generation)?;
    if dec_gen != key_generation || sha256_hex(&dec_plain) != plaintext_sha256 {
        let _ = client.delete_file(&rel_path).await;
        return Err(AppError::Security(
            "远端备份回读解密校验失败，已拒绝写入恢复点清单".into(),
        ));
    }

    // 3. Load existing manifest (falling back to generation history if pointer manifest is corrupt)
    let mut manifest = load_remote_manifest(client, sync_master_key, 1).await?;
    let backup_format = if snapshot_bytes.starts_with(b"PK\x03\x04") {
        "browsory_vault_bundle_v1".to_string()
    } else {
        "raw_snapshot".to_string()
    };
    let point = RemoteBackupPoint {
        backup_id: backup_id.clone(),
        label: if label.trim().is_empty() {
            "Encrypted Vault Backup".into()
        } else {
            label.trim().to_string()
        },
        created_at: jiff::Timestamp::now().as_millisecond(),
        key_generation,
        plaintext_sha256,
        ciphertext_sha256,
        plaintext_bytes: snapshot_bytes.len(),
        ciphertext_bytes: ciphertext.len(),
        verified_readback: true,
        backup_format,
    };
    manifest.schema_version = 2;
    manifest.manifest_generation = manifest.manifest_generation.saturating_add(1);
    manifest.updated_at = point.created_at;
    manifest.points.insert(0, point.clone());
    if manifest.points.len() > MAX_REMOTE_RESTORE_POINTS {
        manifest.points.truncate(MAX_REMOTE_RESTORE_POINTS);
    }

    let manifest_plain =
        serde_json::to_vec(&manifest).map_err(|e| AppError::Parse(e.to_string()))?;

    // 4. Stage and verify immutable generation manifest FIRST so prior points are NEVER lost
    // even if updating the pointer manifest fails or gets corrupted mid-flight.
    let gen_num = manifest.manifest_generation;
    let gen_obj_id = manifest_gen_object_id(gen_num);
    let gen_path = manifest_gen_rel_path(client, gen_num);
    let gen_enc = encrypt_envelope_v2(
        &manifest_plain,
        sync_master_key,
        &gen_obj_id,
        key_generation,
    )?;
    client
        .put_file_checked(&gen_path, gen_enc.clone(), None)
        .await?;
    let gen_rb = client
        .get_file(&gen_path)
        .await?
        .ok_or_else(|| AppError::Other("分代恢复点清单上传后回读失败".into()))?;
    if sha256_hex(&gen_rb) != sha256_hex(&gen_enc) {
        let _ = client.delete_file(&gen_path).await;
        return Err(AppError::Security(
            "分代恢复点清单回读摘要不匹配，已保留旧清单".into(),
        ));
    }
    let (_, gen_dec) = decrypt_envelope_v2(&gen_rb, sync_master_key, &gen_obj_id, key_generation)?;
    if sha256_hex(&gen_dec) != sha256_hex(&manifest_plain) {
        let _ = client.delete_file(&gen_path).await;
        return Err(AppError::Security(
            "分代恢复点清单回读解密校验失败，已保留旧清单".into(),
        ));
    }

    // 5. Only after immutable generation manifest is verified, promote pointer `backups/manifest.enc`
    let manifest_enc = encrypt_envelope_v2(
        &manifest_plain,
        sync_master_key,
        MANIFEST_OBJECT_ID,
        key_generation,
    )?;
    let manifest_path = manifest_rel_path(client);
    client
        .put_file_checked(&manifest_path, manifest_enc.clone(), None)
        .await?;

    let manifest_rb = client
        .get_file(&manifest_path)
        .await?
        .ok_or_else(|| AppError::Other("恢复点清单指针上传后回读失败".into()))?;
    if sha256_hex(&manifest_rb) != sha256_hex(&manifest_enc) {
        return Err(AppError::Security("恢复点清单指针回读摘要不匹配".into()));
    }

    Ok(point)
}

async fn load_latest_valid_generation_manifest(
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    min_allowed_generation: u32,
) -> AppResult<Option<RemoteBackupManifest>> {
    let dir = client.join_remote_path("backups/manifests");
    let entries = match client.list_collection(&dir).await {
        Ok(e) => e,
        Err(_) => return Ok(None),
    };
    let mut gens: Vec<u64> = Vec::new();
    for entry in entries {
        let name = entry.href.rsplit('/').next().unwrap_or("");
        if let Some(stem) = name
            .strip_prefix("manifest-gen-")
            .and_then(|s| s.strip_suffix(".enc"))
        {
            if let Ok(g) = stem.parse::<u64>() {
                gens.push(g);
            }
        }
    }
    gens.sort_unstable_by(|a, b| b.cmp(a));
    gens.dedup();
    for g in gens {
        let path = manifest_gen_rel_path(client, g);
        let obj_id = manifest_gen_object_id(g);
        if let Ok(Some(bytes)) = client.get_file(&path).await {
            if let Ok((_, plain)) =
                decrypt_envelope_v2(&bytes, sync_master_key, &obj_id, min_allowed_generation)
            {
                if let Ok(manifest) = serde_json::from_slice::<RemoteBackupManifest>(&plain) {
                    return Ok(Some(manifest));
                }
            }
        }
    }
    Ok(None)
}

pub async fn load_remote_manifest(
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    min_allowed_generation: u32,
) -> AppResult<RemoteBackupManifest> {
    let manifest_path = manifest_rel_path(client);
    match client.get_file(&manifest_path).await? {
        Some(bytes) => {
            if let Ok((_, plain)) = decrypt_envelope_v2(
                &bytes,
                sync_master_key,
                MANIFEST_OBJECT_ID,
                min_allowed_generation,
            ) {
                if let Ok(manifest) = serde_json::from_slice::<RemoteBackupManifest>(&plain) {
                    return Ok(manifest);
                }
            }
            // Pointer manifest is corrupted or unreadable -> recover latest valid generation manifest!
            if let Some(recovered) = load_latest_valid_generation_manifest(
                client,
                sync_master_key,
                min_allowed_generation,
            )
            .await?
            {
                return Ok(recovered);
            }
            Err(AppError::Security(
                "远端恢复点清单解密或校验失败，且未找到可用的分代历史清单".into(),
            ))
        }
        None => {
            if let Some(recovered) = load_latest_valid_generation_manifest(
                client,
                sync_master_key,
                min_allowed_generation,
            )
            .await?
            {
                return Ok(recovered);
            }
            Ok(RemoteBackupManifest {
                schema_version: 2,
                manifest_generation: 0,
                updated_at: 0,
                points: Vec::new(),
            })
        }
    }
}

pub async fn list_remote_backup_points(
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    min_allowed_generation: u32,
) -> AppResult<Vec<RemoteBackupPoint>> {
    Ok(
        load_remote_manifest(client, sync_master_key, min_allowed_generation)
            .await?
            .points,
    )
}

/// Downloads, authenticates, verifies SHA-256, and restores a remote backup point into an
/// isolated directory WITHOUT touching any live vault database (T61 / ADR 15 Item 01).
/// When the payload is a verified Browsory vault bundle ZIP, extracts and verifies `archive.db`,
/// `vault.envelope.json`, and `backup.manifest.json` directly into `isolated_target_dir`.
pub async fn restore_remote_backup_isolated(
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    min_allowed_generation: u32,
    backup_id: &str,
    isolated_target_dir: &Path,
) -> AppResult<IsolatedRestoreReport> {
    let manifest = load_remote_manifest(client, sync_master_key, min_allowed_generation).await?;
    let point = manifest
        .points
        .iter()
        .find(|p| p.backup_id == backup_id)
        .ok_or_else(|| AppError::Other(format!("远端恢复点不存在: {backup_id}")))?;

    let rel_path = backup_rel_path(client, backup_id);
    let ciphertext = client
        .get_file(&rel_path)
        .await?
        .ok_or_else(|| AppError::Other(format!("远端备份对象缺失: {backup_id}")))?;

    if sha256_hex(&ciphertext) != point.ciphertext_sha256 {
        return Err(AppError::Security(
            "远端备份对象密文校验和与清单不一致，疑似损坏或被篡改，拒绝恢复".into(),
        ));
    }

    let obj_id = backup_object_id(backup_id);
    let (gen, plaintext) = decrypt_envelope_v2(
        &ciphertext,
        sync_master_key,
        &obj_id,
        min_allowed_generation,
    )?;
    let actual_plain_sha = sha256_hex(&plaintext);
    if actual_plain_sha != point.plaintext_sha256 {
        return Err(AppError::Security(
            "解密后明文校验和与清单不一致，拒绝恢复".into(),
        ));
    }

    fs::create_dir_all(isolated_target_dir)?;
    let is_zip_bundle = plaintext.starts_with(b"PK\x03\x04");
    let target_file = if is_zip_bundle {
        isolated_target_dir.join(format!("{backup_id}.browsory-backup.zip"))
    } else {
        isolated_target_dir.join(format!("{backup_id}_restored.snapshot"))
    };
    fs::write(&target_file, &plaintext)?;

    let (restored_db_path, restored_envelope_path, verified_vault_bundle) = if is_zip_bundle {
        let (db_path, env_path) = crate::security::backup::extract_verified_backup_to_isolated_dir(
            &target_file,
            isolated_target_dir,
        )
        .map_err(|e| AppError::Security(format!("远端保险库备份包解包验签失败: {e}")))?;
        (
            Some(db_path.to_string_lossy().to_string()),
            Some(env_path.to_string_lossy().to_string()),
            true,
        )
    } else {
        (None, None, false)
    };

    Ok(IsolatedRestoreReport {
        backup_id: backup_id.to_string(),
        target_file: target_file.to_string_lossy().to_string(),
        restored_bytes: plaintext.len(),
        verified_plaintext_sha256: actual_plain_sha,
        key_generation: gen,
        restored_db_path,
        restored_envelope_path,
        verified_vault_bundle,
    })
}
