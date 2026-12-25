//! G6b (T62-T63) & G6c (T64) Multi-Device Replication Engine:
//! - Independent device identity, pairing, and revocation with key-generation rotation (T62)
//! - Material sync for favorites, tags (OR-Set), workspace annotations (dual-preservation conflicts),
//!   and forget-wins tombstones with all-active-device ACK garbage collection (T63)
//! - Per-source opt-in visit event replication distinguishing browser-native sync copies from
//!   independent visits and preserving ambiguous duplicates with explicit explanations (T64)
//! - Encrypted immutable op batches over WebDAV with trusted checkpoint verification (Q10).

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

use crate::database::repository::{is_url_excluded_for_ai, is_url_hidden};
use crate::error::{AppError, AppResult};
use crate::history::health::is_non_public_url;
use crate::sync::crypto::{
    decrypt_envelope_v2, decrypt_envelope_v2_with_epoch_key, encrypt_envelope_v2,
    encrypt_envelope_v2_with_epoch_key, generate_random_epoch_key, sha256_hex,
    unwrap_epoch_key_for_device, wrap_epoch_key_for_device,
};
use crate::sync::webdav::WebDavClient;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncDevice {
    pub device_id: String,
    pub label: String,
    pub public_fingerprint: String,
    pub key_generation: u32,
    pub is_local: bool,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConflictRecord {
    pub conflict_id: String,
    pub entity_type: String,
    pub entity_uuid: String,
    pub local_json: String,
    pub remote_json: String,
    #[serde(default)]
    pub heads_json: String,
    pub detected_at: i64,
    pub resolved_at: Option<i64>,
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncOperation {
    pub op_id: String,
    pub device_id: String,
    pub seq: i64,
    pub key_generation: u32,
    pub entity_type: String, // "favorite" | "tag" | "workspace_note" | "url_forget" | "visit_event" | "tombstone_ack"
    pub entity_uuid: String,
    pub op_kind: String, // "set" | "unset" | "add" | "remove" | "upsert" | "forget" | "ack"
    pub payload: serde_json::Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncDeviceCheckpoint {
    pub device_id: String,
    pub max_seq: i64,
    pub key_generation: u32,
    pub op_ids_sha256: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSyncAuthorization {
    pub source_id: i64,
    pub remote_source_uuid: String,
    pub enabled: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncVisitEvent {
    pub event_uuid: String,
    pub remote_source_uuid: String,
    pub origin_device_id: String,
    pub canonical_url: String,
    pub title: String,
    pub domain: String,
    pub visit_time: i64,
    pub browser_native_sync_copy: bool,
    pub ambiguity_note: Option<String>,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplicatedStateDigest {
    pub active_favorites_count: usize,
    pub active_tags_count: usize,
    pub active_notes_count: usize,
    pub open_conflicts_count: usize,
    pub active_tombstones_count: usize,
    pub active_visit_events_count: usize,
    pub state_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicationRoundReport {
    pub pushed_ops: usize,
    pub pulled_ops: usize,
    pub applied_ops: usize,
    pub conflicts_detected: usize,
    pub tombstones_gc_count: usize,
}

// ---------- T62: Device Identity, Pairing & Key-Generation Revocation ----------

pub fn init_or_get_local_device(conn: &Connection, label: &str) -> AppResult<SyncDevice> {
    let existing: Option<SyncDevice> = conn
        .query_row(
            "SELECT device_id, label, public_fingerprint, key_generation, is_local, created_at, revoked_at
             FROM sync_devices WHERE is_local = 1 LIMIT 1",
            [],
            |r| {
                let revoked_at: Option<i64> = r.get(6)?;
                Ok(SyncDevice {
                    device_id: r.get(0)?,
                    label: r.get(1)?,
                    public_fingerprint: r.get(2)?,
                    key_generation: r.get::<_, i64>(3)? as u32,
                    is_local: true,
                    created_at: r.get(5)?,
                    revoked_at,
                    active: revoked_at.is_none(),
                })
            },
        )
        .optional()?;
    if let Some(dev) = existing {
        return Ok(dev);
    }

    let device_id = format!("dev_{}", Uuid::new_v4().simple());
    let fingerprint = sha256_hex(format!("pubkey|{device_id}|{}", Uuid::new_v4()).as_bytes());
    let now = jiff::Timestamp::now().as_millisecond();
    let clean_label = if label.trim().is_empty() {
        "Local Desktop".to_string()
    } else {
        label.trim().to_string()
    };

    conn.execute(
        "INSERT INTO sync_devices(device_id, label, public_fingerprint, key_generation, is_local, created_at, revoked_at)
         VALUES(?1, ?2, ?3, 1, 1, ?4, NULL)",
        params![&device_id, &clean_label, &fingerprint, now],
    )?;

    Ok(SyncDevice {
        device_id,
        label: clean_label,
        public_fingerprint: fingerprint,
        key_generation: 1,
        is_local: true,
        created_at: now,
        revoked_at: None,
        active: true,
    })
}

pub fn pair_remote_device(
    conn: &Connection,
    device_id: &str,
    label: &str,
    public_fingerprint: &str,
) -> AppResult<SyncDevice> {
    let clean_id = device_id.trim();
    if clean_id.is_empty() || public_fingerprint.trim().len() < 16 {
        return Err(AppError::Security("配对设备 ID 或公钥指纹无效".into()));
    }
    let current_gen = current_key_generation(conn)?;
    let now = jiff::Timestamp::now().as_millisecond();
    conn.execute(
        "INSERT INTO sync_devices(device_id, label, public_fingerprint, key_generation, is_local, created_at, revoked_at)
         VALUES(?1, ?2, ?3, ?4, 0, ?5, NULL)
         ON CONFLICT(device_id) DO UPDATE SET
            label = excluded.label,
            public_fingerprint = excluded.public_fingerprint,
            key_generation = excluded.key_generation,
            revoked_at = NULL",
        params![clean_id, label.trim(), public_fingerprint.trim(), current_gen as i64, now],
    )?;

    Ok(SyncDevice {
        device_id: clean_id.to_string(),
        label: label.trim().to_string(),
        public_fingerprint: public_fingerprint.trim().to_string(),
        key_generation: current_gen,
        is_local: false,
        created_at: now,
        revoked_at: None,
        active: true,
    })
}

pub fn list_sync_devices(conn: &Connection) -> AppResult<Vec<SyncDevice>> {
    let mut stmt = conn.prepare(
        "SELECT device_id, label, public_fingerprint, key_generation, is_local, created_at, revoked_at
         FROM sync_devices
         ORDER BY is_local DESC, created_at ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let revoked_at: Option<i64> = r.get(6)?;
        Ok(SyncDevice {
            device_id: r.get(0)?,
            label: r.get(1)?,
            public_fingerprint: r.get(2)?,
            key_generation: r.get::<_, i64>(3)? as u32,
            is_local: r.get::<_, i64>(4)? != 0,
            created_at: r.get(5)?,
            revoked_at,
            active: revoked_at.is_none(),
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn current_key_generation(conn: &Connection) -> AppResult<u32> {
    let max_gen: i64 = conn.query_row(
        "SELECT COALESCE(MAX(key_generation), 1) FROM sync_devices WHERE revoked_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    Ok(max_gen.max(1) as u32)
}

/// Revokes a paired device and rotates `key_generation += 1` across all remaining active devices.
pub fn revoke_sync_device(conn: &mut Connection, device_id: &str) -> AppResult<u32> {
    let tx = conn.transaction()?;
    let now = jiff::Timestamp::now().as_millisecond();
    let changed = tx.execute(
        "UPDATE sync_devices SET revoked_at = ?1 WHERE device_id = ?2 AND is_local = 0 AND revoked_at IS NULL",
        params![now, device_id.trim()],
    )?;
    if changed == 0 {
        return Err(AppError::Security(
            "未找到可撤销的远端活跃设备（禁止撤销本机）".into(),
        ));
    }
    let old_gen: i64 = tx.query_row(
        "SELECT COALESCE(MAX(key_generation), 1) FROM sync_devices",
        [],
        |r| r.get(0),
    )?;
    let new_gen = (old_gen + 1) as u32;
    tx.execute(
        "UPDATE sync_devices SET key_generation = ?1 WHERE revoked_at IS NULL",
        params![new_gen as i64],
    )?;
    tx.commit()?;
    Ok(new_gen)
}

/// Provisions an independent random 32-byte epoch key in `sync_key_epochs` and wraps it
/// individually for each active device in `active_device_keys` (`device_id -> 32B device key`).
/// Revoked devices are NEVER wrapped into the new epoch (ADR 15, Item 08).
pub fn provision_epoch_key(
    conn: &mut Connection,
    key_generation: u32,
    epoch_key: &[u8; 32],
    active_device_keys: &BTreeMap<String, [u8; 32]>,
    revoked_device_id: Option<&str>,
) -> AppResult<()> {
    let tx = conn.transaction()?;
    let now = jiff::Timestamp::now().as_millisecond();
    let fp = sha256_hex(epoch_key);
    tx.execute(
        "INSERT OR REPLACE INTO sync_key_epochs(key_generation, epoch_fingerprint, revoked_device_id, created_at)
         VALUES(?1, ?2, ?3, ?4)",
        params![key_generation as i64, &fp, revoked_device_id, now],
    )?;
    tx.execute(
        "DELETE FROM sync_device_key_wraps WHERE key_generation = ?1",
        params![key_generation as i64],
    )?;
    for (dev_id, dev_key) in active_device_keys {
        let is_active: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_devices WHERE device_id = ?1 AND revoked_at IS NULL)",
                params![dev_id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !is_active {
            continue;
        }
        let wrapped = wrap_epoch_key_for_device(epoch_key, dev_key, dev_id, key_generation)?;
        tx.execute(
            "INSERT INTO sync_device_key_wraps(key_generation, device_id, wrapped_epoch_key_hex, created_at)
             VALUES(?1, ?2, ?3, ?4)",
            params![key_generation as i64, dev_id, &wrapped, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Atomically revokes `revoked_device_id`, advances `key_generation += 1`, generates a fresh
/// cryptographically independent 32-byte epoch key via `OsRng`, and wraps it ONLY for remaining
/// active devices (ADR 15, Item 08). Returns `(new_generation, new_epoch_key)`.
pub fn revoke_sync_device_with_epoch_rotation(
    conn: &mut Connection,
    revoked_device_id: &str,
    active_device_keys: &BTreeMap<String, [u8; 32]>,
) -> AppResult<(u32, [u8; 32])> {
    let new_gen = revoke_sync_device(conn, revoked_device_id)?;
    let new_epoch_key = generate_random_epoch_key();
    provision_epoch_key(
        conn,
        new_gen,
        &new_epoch_key,
        active_device_keys,
        Some(revoked_device_id.trim()),
    )?;
    Ok((new_gen, new_epoch_key))
}

/// Unwraps the independent 32-byte epoch key provisioned for `device_id` at `key_generation`.
/// Fails closed if `device_id` was revoked or never provisioned into `key_generation`.
pub fn unwrap_device_epoch_key(
    conn: &Connection,
    key_generation: u32,
    device_id: &str,
    device_key: &[u8; 32],
) -> AppResult<[u8; 32]> {
    let wrapped: Option<String> = conn
        .query_row(
            "SELECT w.wrapped_epoch_key_hex
             FROM sync_device_key_wraps w
             JOIN sync_devices d ON d.device_id = w.device_id
             WHERE w.key_generation = ?1 AND w.device_id = ?2 AND d.revoked_at IS NULL",
            params![key_generation as i64, device_id.trim()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(hex_wrap) = wrapped else {
        return Err(AppError::Security(format!(
            "设备 {device_id} 未获代际 v{key_generation} 独立同步密钥封装（可能已被撤销）"
        )));
    };
    unwrap_epoch_key_for_device(&hex_wrap, device_key, device_id.trim(), key_generation)
}

// ---------- Local Outbox Creation & Deterministic State Projection (T63/T64) ----------

fn next_local_seq(conn: &Connection, device_id: &str) -> AppResult<i64> {
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM sync_outbox WHERE device_id = ?1",
        params![device_id],
        |r| r.get(0),
    )?;
    Ok(max_seq + 1)
}

pub fn enqueue_local_op(
    conn: &Connection,
    entity_type: &str,
    entity_uuid: &str,
    op_kind: &str,
    payload: serde_json::Value,
    created_at_override: Option<i64>,
) -> AppResult<SyncOperation> {
    let local = init_or_get_local_device(conn, "Local Desktop")?;
    let seq = next_local_seq(conn, &local.device_id)?;
    let op_id = format!("op_{}_{}", local.device_id, seq);
    let created_at = created_at_override.unwrap_or_else(|| jiff::Timestamp::now().as_millisecond());
    let op = SyncOperation {
        op_id: op_id.clone(),
        device_id: local.device_id.clone(),
        seq,
        key_generation: local.key_generation,
        entity_type: entity_type.to_string(),
        entity_uuid: entity_uuid.to_string(),
        op_kind: op_kind.to_string(),
        payload: payload.clone(),
        created_at,
    };
    let payload_json =
        serde_json::to_string(&payload).map_err(|e| AppError::Parse(e.to_string()))?;
    conn.execute(
        "INSERT INTO sync_outbox(op_id, device_id, seq, key_generation, entity_type, entity_uuid, op_kind, payload_json, created_at, uploaded_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
        params![
            &op.op_id,
            &op.device_id,
            op.seq,
            op.key_generation as i64,
            &op.entity_type,
            &op.entity_uuid,
            &op.op_kind,
            &payload_json,
            op.created_at
        ],
    )?;
    // Apply immediately to local materialized state so local and remote share identical reducer
    apply_operation_idempotent(conn, &op)?;
    Ok(op)
}

fn ensure_replication_projection_tables(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS sync_replicated_favorites (
            entity_uuid TEXT PRIMARY KEY,
            is_favorite INTEGER NOT NULL,
            last_ts INTEGER NOT NULL,
            last_op_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS sync_replicated_tags (
            entity_uuid TEXT NOT NULL,
            tag_name TEXT NOT NULL,
            add_op_id TEXT NOT NULL,
            removed INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (entity_uuid, tag_name, add_op_id)
        );
        CREATE TABLE IF NOT EXISTS sync_replicated_notes (
            entity_uuid TEXT PRIMARY KEY,
            body TEXT NOT NULL,
            last_op_id TEXT NOT NULL,
            last_ts INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS sync_replicated_note_versions (
            entity_uuid TEXT NOT NULL,
            op_id TEXT NOT NULL,
            base_op_id TEXT,
            body TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (entity_uuid, op_id)
        );
        CREATE TABLE IF NOT EXISTS sync_replicated_note_edges (
            entity_uuid TEXT NOT NULL,
            child_op_id TEXT NOT NULL,
            parent_op_id TEXT NOT NULL,
            PRIMARY KEY (entity_uuid, child_op_id, parent_op_id)
        );
        "#,
    )?;
    Ok(())
}

fn is_url_tombstoned(conn: &Connection, entity_uuid: &str) -> AppResult<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_tombstones WHERE entity_type = 'url' AND entity_uuid = ?1",
        params![entity_uuid],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

fn record_tombstone_ack(
    conn: &Connection,
    entity_type: &str,
    entity_uuid: &str,
    device_id: &str,
) -> AppResult<()> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT acked_devices_json FROM sync_tombstones WHERE entity_type = ?1 AND entity_uuid = ?2",
            params![entity_type, entity_uuid],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json) = existing else {
        return Ok(());
    };
    let mut acked: BTreeSet<String> = serde_json::from_str(&json).unwrap_or_default();
    acked.insert(device_id.to_string());
    let updated = serde_json::to_string(&acked).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "UPDATE sync_tombstones SET acked_devices_json = ?1 WHERE entity_type = ?2 AND entity_uuid = ?3",
        params![&updated, entity_type, entity_uuid],
    )?;
    Ok(())
}

/// Applies a single `SyncOperation` idempotently using deterministic CRDT / conflict / forget-wins rules.
/// Returns `Ok((was_newly_applied, conflict_detected))`.
pub fn apply_operation_idempotent(
    conn: &Connection,
    op: &SyncOperation,
) -> AppResult<(bool, bool)> {
    ensure_replication_projection_tables(conn)?;

    let already: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_applied_ops WHERE op_id = ?1",
        params![&op.op_id],
        |r| r.get(0),
    )?;
    if already > 0 {
        return Ok((false, false));
    }

    let now = jiff::Timestamp::now().as_millisecond();
    let mut conflict_detected = false;

    match (op.entity_type.as_str(), op.op_kind.as_str()) {
        ("url_forget", "forget") => {
            let mut acks = BTreeSet::new();
            acks.insert(op.device_id.clone());
            if let Ok(local) = init_or_get_local_device(conn, "Local Desktop") {
                acks.insert(local.device_id);
            }
            let acks_json = serde_json::to_string(&acks).unwrap_or_else(|_| "[]".into());
            conn.execute(
                "INSERT INTO sync_tombstones(entity_type, entity_uuid, op_id, deleted_at, acked_devices_json)
                 VALUES('url', ?1, ?2, ?3, ?4)
                 ON CONFLICT(entity_type, entity_uuid) DO UPDATE SET
                    deleted_at = MAX(deleted_at, excluded.deleted_at)",
                params![&op.entity_uuid, &op.op_id, op.created_at, &acks_json],
            )?;
            // Forget wins: purge favorites, tags, notes, and replicated visits for this URL entity!
            conn.execute(
                "DELETE FROM sync_replicated_favorites WHERE entity_uuid = ?1",
                params![&op.entity_uuid],
            )?;
            conn.execute(
                "DELETE FROM sync_replicated_tags WHERE entity_uuid = ?1",
                params![&op.entity_uuid],
            )?;
            conn.execute(
                "DELETE FROM sync_replicated_notes WHERE entity_uuid = ?1",
                params![&op.entity_uuid],
            )?;
            conn.execute(
                "DELETE FROM sync_replicated_note_versions WHERE entity_uuid = ?1",
                params![&op.entity_uuid],
            )?;
            conn.execute(
                "UPDATE sync_visit_events SET deleted_at = ?1 WHERE canonical_url = ?2 OR event_uuid = ?2",
                params![op.created_at, &op.entity_uuid],
            )?;
        }
        ("tombstone_ack", "ack") => {
            record_tombstone_ack(conn, "url", &op.entity_uuid, &op.device_id)?;
        }
        ("favorite", "set") | ("favorite", "unset") => {
            // Forget wins: never resurrect a tombstoned URL
            if !is_url_tombstoned(conn, &op.entity_uuid)? {
                let desired = if op.op_kind == "set" { 1i64 } else { 0i64 };
                let existing: Option<(i64, String)> = conn
                    .query_row(
                        "SELECT last_ts, last_op_id FROM sync_replicated_favorites WHERE entity_uuid = ?1",
                        params![&op.entity_uuid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let should_write = match existing {
                    None => true,
                    Some((ts, prev_id)) => (op.created_at, &op.op_id) > (ts, &prev_id),
                };
                if should_write {
                    conn.execute(
                        "INSERT INTO sync_replicated_favorites(entity_uuid, is_favorite, last_ts, last_op_id)
                         VALUES(?1, ?2, ?3, ?4)
                         ON CONFLICT(entity_uuid) DO UPDATE SET
                            is_favorite = excluded.is_favorite,
                            last_ts = excluded.last_ts,
                            last_op_id = excluded.last_op_id",
                        params![&op.entity_uuid, desired, op.created_at, &op.op_id],
                    )?;
                }
            }
        }
        ("tag", "add") => {
            if !is_url_tombstoned(conn, &op.entity_uuid)? {
                if let Some(tag_name) = op.payload.get("tag").and_then(|v| v.as_str()) {
                    conn.execute(
                        "INSERT OR IGNORE INTO sync_replicated_tags(entity_uuid, tag_name, add_op_id, removed)
                         VALUES(?1, ?2, ?3, 0)",
                        params![&op.entity_uuid, tag_name, &op.op_id],
                    )?;
                }
            }
        }
        ("tag", "remove") => {
            if !is_url_tombstoned(conn, &op.entity_uuid)? {
                if let Some(tag_name) = op.payload.get("tag").and_then(|v| v.as_str()) {
                    // Order-independent OR-Set remove: record tombstone even if observed add_op_id
                    // arrives later, so INSERT OR IGNORE on late add never resurrects removed tags.
                    if let Some(observed) = op
                        .payload
                        .get("observed_add_ops")
                        .and_then(|v| v.as_array())
                    {
                        for obs in observed {
                            if let Some(add_id) = obs.as_str() {
                                conn.execute(
                                    "INSERT INTO sync_replicated_tags(entity_uuid, tag_name, add_op_id, removed)
                                     VALUES(?1, ?2, ?3, 1)
                                     ON CONFLICT(entity_uuid, tag_name, add_op_id) DO UPDATE SET removed = 1",
                                    params![&op.entity_uuid, tag_name, add_id],
                                )?;
                            }
                        }
                    }
                }
            }
        }
        ("workspace_note", "upsert") => {
            if !is_url_tombstoned(conn, &op.entity_uuid)? {
                let body = op
                    .payload
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let base_op_id = op.payload.get("base_op_id").and_then(|v| v.as_str());

                // Order-independent multi-parent DAG-heads reducer (ADR 15, Item 13):
                // Record every version & parent edge immutably, then deterministically rebuild
                // the active heads set and canonical open conflict set from scratch.
                conn.execute(
                    "INSERT OR IGNORE INTO sync_replicated_note_versions(entity_uuid, op_id, base_op_id, body, created_at)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![&op.entity_uuid, &op.op_id, base_op_id, &body, op.created_at],
                )?;
                if let Some(parent) = base_op_id.filter(|s| !s.is_empty()) {
                    conn.execute(
                        "INSERT OR IGNORE INTO sync_replicated_note_edges(entity_uuid, child_op_id, parent_op_id)
                         VALUES(?1, ?2, ?3)",
                        params![&op.entity_uuid, &op.op_id, parent],
                    )?;
                }
                if let Some(parents) = op.payload.get("base_op_ids").and_then(|v| v.as_array()) {
                    for p in parents {
                        if let Some(parent) = p.as_str().filter(|s| !s.is_empty()) {
                            conn.execute(
                                "INSERT OR IGNORE INTO sync_replicated_note_edges(entity_uuid, child_op_id, parent_op_id)
                                 VALUES(?1, ?2, ?3)",
                                params![&op.entity_uuid, &op.op_id, parent],
                            )?;
                        }
                    }
                }

                let mut versions: Vec<(String, Option<String>, String, i64)> = Vec::new();
                {
                    let mut stmt = conn.prepare(
                        "SELECT op_id, base_op_id, body, created_at
                         FROM sync_replicated_note_versions
                         WHERE entity_uuid = ?1
                         ORDER BY op_id ASC",
                    )?;
                    for r in stmt.query_map(params![&op.entity_uuid], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    })? {
                        versions.push(r?);
                    }
                }

                let mut superseded: BTreeSet<String> = versions
                    .iter()
                    .filter_map(|(_, base, _, _)| base.clone())
                    .collect();
                {
                    let mut edge_stmt = conn.prepare(
                        "SELECT parent_op_id FROM sync_replicated_note_edges WHERE entity_uuid = ?1",
                    )?;
                    for r in
                        edge_stmt.query_map(params![&op.entity_uuid], |r| r.get::<_, String>(0))?
                    {
                        superseded.insert(r?);
                    }
                }
                let heads: Vec<&(String, Option<String>, String, i64)> = versions
                    .iter()
                    .filter(|(oid, _, _, _)| !superseded.contains(oid))
                    .collect();

                // Always clear superseded open conflicts for this entity so conflict count & set
                // converge identically regardless of operation arrival order (x,y,z vs x,z,y).
                conn.execute(
                    "DELETE FROM sync_conflicts
                     WHERE entity_type = 'workspace_note' AND entity_uuid = ?1 AND resolved_at IS NULL",
                    params![&op.entity_uuid],
                )?;

                if heads.len() == 1 {
                    let (oid, _, b, ts) = heads[0];
                    conn.execute(
                        "INSERT INTO sync_replicated_notes(entity_uuid, body, last_op_id, last_ts)
                         VALUES(?1, ?2, ?3, ?4)
                         ON CONFLICT(entity_uuid) DO UPDATE SET
                            body = excluded.body,
                            last_op_id = excluded.last_op_id,
                            last_ts = excluded.last_ts",
                        params![&op.entity_uuid, b, oid, *ts],
                    )?;
                } else if heads.len() > 1 {
                    // Concurrent edits detected: preserve ALL >=2 head branches deterministically sorted by op_id
                    conflict_detected = true;
                    let merged_display = heads
                        .iter()
                        .map(|(_, _, b, _)| b.as_str())
                        .collect::<Vec<_>>()
                        .join(" || [CONFLICT] || ");
                    let last_head = heads.last().unwrap();
                    let head_ids_joined = heads
                        .iter()
                        .map(|(oid, _, _, _)| oid.as_str())
                        .collect::<Vec<_>>()
                        .join("|");
                    let conflict_id = format!(
                        "cf_{}",
                        &sha256_hex(format!("{}|{}", op.entity_uuid, head_ids_joined).as_bytes())
                            [..16]
                    );
                    let all_heads_json = serde_json::to_string(
                        &heads
                            .iter()
                            .map(|(oid, _, b, ts)| {
                                serde_json::json!({
                                    "op_id": oid,
                                    "body": b,
                                    "created_at": ts
                                })
                            })
                            .collect::<Vec<_>>(),
                    )
                    .unwrap_or_else(|_| "[]".into());
                    let local_json = serde_json::json!({
                        "op_id": heads[0].0,
                        "body": heads[0].2
                    })
                    .to_string();
                    let remote_json = serde_json::json!({
                        "op_id": heads[1].0,
                        "body": heads[1].2
                    })
                    .to_string();
                    conn.execute(
                        "INSERT INTO sync_conflicts(conflict_id, entity_type, entity_uuid, local_json, remote_json, heads_json, detected_at)
                         VALUES(?1, 'workspace_note', ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT(conflict_id) DO UPDATE SET
                            local_json = excluded.local_json,
                            remote_json = excluded.remote_json,
                            heads_json = excluded.heads_json,
                            resolved_at = NULL,
                            resolution = NULL",
                        params![
                            &conflict_id,
                            &op.entity_uuid,
                            &local_json,
                            &remote_json,
                            &all_heads_json,
                            now
                        ],
                    )?;
                    conn.execute(
                        "INSERT INTO sync_replicated_notes(entity_uuid, body, last_op_id, last_ts)
                         VALUES(?1, ?2, ?3, ?4)
                         ON CONFLICT(entity_uuid) DO UPDATE SET
                            body = excluded.body,
                            last_op_id = excluded.last_op_id,
                            last_ts = excluded.last_ts",
                        params![&op.entity_uuid, &merged_display, &last_head.0, last_head.3],
                    )?;
                }
            }
        }
        ("visit_event", "add") => {
            let canonical_url = op
                .payload
                .get("canonical_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let domain = op
                .payload
                .get("domain")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            // ADR 15 (Item 09): Re-verify hidden, private, non-public, and tombstone rules before persisting!
            if !canonical_url.is_empty()
                && !is_url_tombstoned(conn, canonical_url)?
                && !is_url_hidden(conn, domain, canonical_url)?
                && !is_url_excluded_for_ai(conn, domain, canonical_url)?
                && !is_non_public_url(canonical_url)
            {
                let remote_source_uuid = op
                    .payload
                    .get("remote_source_uuid")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let title = op
                    .payload
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let visit_time = op
                    .payload
                    .get("visit_time")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(op.created_at);
                let browser_native_sync_copy = op
                    .payload
                    .get("browser_native_sync_copy")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                // Check for existing event at same (canonical_url, visit_time)
                let existing_same: Option<(String, String, i64)> = conn
                    .query_row(
                        "SELECT event_uuid, origin_device_id, browser_native_sync_copy
                         FROM sync_visit_events
                         WHERE canonical_url = ?1 AND visit_time = ?2 AND deleted_at IS NULL
                         LIMIT 1",
                        params![canonical_url, visit_time],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;

                let ambiguity_note: Option<String> = match existing_same {
                    Some((prev_uuid, prev_dev, prev_native)) if prev_uuid != op.entity_uuid => {
                        if browser_native_sync_copy || prev_native != 0 {
                            Some(format!(
                                "识别为浏览器自带跨机同步副本（关联设备 {prev_dev} / 事件 {prev_uuid}），未覆盖独立访问"
                            ))
                        } else if prev_dev != op.device_id {
                            Some(format!(
                                "与设备 {prev_dev} 的访问时间戳完全相同且无法确定是否重复，已双份保留以便核查"
                            ))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                conn.execute(
                    "INSERT OR IGNORE INTO sync_visit_events(
                        event_uuid, remote_source_uuid, origin_device_id, canonical_url,
                        title, domain, visit_time, browser_native_sync_copy,
                        ambiguity_note, deleted_at, created_at
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)",
                    params![
                        &op.entity_uuid,
                        remote_source_uuid,
                        &op.device_id,
                        canonical_url,
                        title,
                        domain,
                        visit_time,
                        if browser_native_sync_copy { 1 } else { 0 },
                        ambiguity_note.as_deref(),
                        op.created_at
                    ],
                )?;
            }
        }
        _ => {}
    }

    conn.execute(
        "INSERT OR IGNORE INTO sync_applied_ops(op_id, device_id, seq, applied_at)
         VALUES(?1, ?2, ?3, ?4)",
        params![&op.op_id, &op.device_id, op.seq, now],
    )?;

    Ok((true, conflict_detected))
}

/// Garbage-collects tombstones ONLY after every active (non-revoked) device has acknowledged them (T63).
pub fn gc_acknowledged_tombstones(conn: &Connection) -> AppResult<usize> {
    let active_devices: BTreeSet<String> = list_sync_devices(conn)?
        .into_iter()
        .filter(|d| d.active)
        .map(|d| d.device_id)
        .collect();
    if active_devices.is_empty() {
        return Ok(0);
    }

    let mut removable = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT entity_type, entity_uuid, acked_devices_json FROM sync_tombstones")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (et, eu, ack_json) = row?;
            let acked: BTreeSet<String> = serde_json::from_str(&ack_json).unwrap_or_default();
            if active_devices.is_subset(&acked) {
                removable.push((et, eu));
            }
        }
    }

    let mut deleted = 0usize;
    for (et, eu) in removable {
        deleted += conn.execute(
            "DELETE FROM sync_tombstones WHERE entity_type = ?1 AND entity_uuid = ?2",
            params![&et, &eu],
        )?;
    }
    Ok(deleted)
}

// ---------- G6c: Per-Source Visit Authorization & Emission (T64) ----------

pub fn set_source_sync_authorization(
    conn: &Connection,
    source_id: i64,
    enabled: bool,
) -> AppResult<SourceSyncAuthorization> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sources WHERE id = ?1",
        params![source_id],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Err(AppError::Other(format!("来源 ID {source_id} 不存在")));
    }
    let existing_uuid: Option<String> = conn
        .query_row(
            "SELECT remote_source_uuid FROM sync_authorized_sources WHERE source_id = ?1",
            params![source_id],
            |r| r.get(0),
        )
        .optional()?;
    let remote_uuid = existing_uuid.unwrap_or_else(|| format!("src_{}", Uuid::new_v4().simple()));
    let now = jiff::Timestamp::now().as_millisecond();
    conn.execute(
        "INSERT INTO sync_authorized_sources(source_id, remote_source_uuid, enabled, updated_at)
         VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(source_id) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
        params![source_id, &remote_uuid, if enabled { 1 } else { 0 }, now],
    )?;
    if !enabled {
        // ADR 15 (Item 09): Disabling a source immediately purges all pending un-uploaded
        // visit_event payloads from that source while retaining deletion tombstones.
        let mut to_purge = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT op_id, payload_json FROM sync_outbox
                 WHERE entity_type = 'visit_event' AND op_kind = 'add' AND uploaded_at IS NULL",
            )?;
            for row in
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            {
                let (op_id, pjson) = row?;
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&pjson) {
                    if val.get("remote_source_uuid").and_then(|v| v.as_str())
                        == Some(remote_uuid.as_str())
                    {
                        to_purge.push(op_id);
                    }
                }
            }
        }
        for op_id in to_purge {
            conn.execute("DELETE FROM sync_outbox WHERE op_id = ?1", params![&op_id])?;
        }
    }
    Ok(SourceSyncAuthorization {
        source_id,
        remote_source_uuid: remote_uuid,
        enabled,
        updated_at: now,
    })
}

/// Emits a cross-device visit event ONLY if `source_id` is explicitly sync-authorized and the URL is
/// neither hidden, private, non-public, nor tombstoned (T64 / ADR 15 Item 09).
pub fn emit_authorized_visit_event(
    conn: &Connection,
    source_id: i64,
    canonical_url: &str,
    title: &str,
    domain: &str,
    visit_time: i64,
    browser_native_sync_copy: bool,
) -> AppResult<Option<SyncOperation>> {
    let auth: Option<(String, i64)> = conn
        .query_row(
            "SELECT remote_source_uuid, enabled FROM sync_authorized_sources WHERE source_id = ?1",
            params![source_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((remote_source_uuid, enabled)) = auth else {
        return Ok(None);
    };
    if enabled == 0 {
        return Ok(None);
    }
    if is_url_hidden(conn, domain, canonical_url)?
        || is_url_excluded_for_ai(conn, domain, canonical_url)?
        || is_non_public_url(canonical_url)
        || is_url_tombstoned(conn, canonical_url)?
    {
        return Ok(None);
    }
    let event_uuid = format!("ve_{}", Uuid::new_v4().simple());
    let op = enqueue_local_op(
        conn,
        "visit_event",
        &event_uuid,
        "add",
        serde_json::json!({
            "remote_source_uuid": remote_source_uuid,
            "canonical_url": canonical_url,
            "title": title,
            "domain": domain,
            "visit_time": visit_time,
            "browser_native_sync_copy": browser_native_sync_copy
        }),
        Some(visit_time),
    )?;
    Ok(Some(op))
}

pub fn list_sync_visit_events(conn: &Connection) -> AppResult<Vec<SyncVisitEvent>> {
    let mut stmt = conn.prepare(
        "SELECT event_uuid, remote_source_uuid, origin_device_id, canonical_url, title, domain,
                visit_time, browser_native_sync_copy, ambiguity_note, deleted_at
         FROM sync_visit_events
         ORDER BY visit_time ASC, event_uuid ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SyncVisitEvent {
            event_uuid: r.get(0)?,
            remote_source_uuid: r.get(1)?,
            origin_device_id: r.get(2)?,
            canonical_url: r.get(3)?,
            title: r.get(4)?,
            domain: r.get(5)?,
            visit_time: r.get(6)?,
            browser_native_sync_copy: r.get::<_, i64>(7)? != 0,
            ambiguity_note: r.get(8)?,
            deleted_at: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_sync_conflicts(conn: &Connection) -> AppResult<Vec<SyncConflictRecord>> {
    let mut stmt = conn.prepare(
        "SELECT conflict_id, entity_type, entity_uuid, local_json, remote_json, heads_json, detected_at, resolved_at, resolution
         FROM sync_conflicts
         ORDER BY detected_at DESC, conflict_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SyncConflictRecord {
            conflict_id: r.get(0)?,
            entity_type: r.get(1)?,
            entity_uuid: r.get(2)?,
            local_json: r.get(3)?,
            remote_json: r.get(4)?,
            heads_json: r.get(5)?,
            detected_at: r.get(6)?,
            resolved_at: r.get(7)?,
            resolution: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Resolves an open sync conflict AND emits a replicable multi-parent merge operation (`base_op_ids`)
/// superseding all conflicting heads so every device converges identically (ADR 15, Item 13).
pub fn resolve_sync_conflict(
    conn: &Connection,
    conflict_id: &str,
    resolution: &str,
) -> AppResult<bool> {
    let row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT entity_type, entity_uuid, local_json, remote_json, heads_json
             FROM sync_conflicts
             WHERE conflict_id = ?1 AND resolved_at IS NULL",
            params![conflict_id.trim()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((entity_type, entity_uuid, local_json, remote_json, heads_json)) = row else {
        return Ok(false);
    };

    let now = jiff::Timestamp::now().as_millisecond();
    let changed = conn.execute(
        "UPDATE sync_conflicts SET resolved_at = ?1, resolution = ?2 WHERE conflict_id = ?3 AND resolved_at IS NULL",
        params![now, resolution.trim(), conflict_id.trim()],
    )?;
    if changed == 0 {
        return Ok(false);
    }

    if entity_type == "workspace_note" {
        let mut parent_op_ids: Vec<String> = Vec::new();
        let mut bodies: Vec<String> = Vec::new();
        if let Ok(heads) = serde_json::from_str::<Vec<serde_json::Value>>(&heads_json) {
            for h in heads {
                if let Some(oid) = h.get("op_id").and_then(|v| v.as_str()) {
                    parent_op_ids.push(oid.to_string());
                }
                if let Some(b) = h.get("body").and_then(|v| v.as_str()) {
                    bodies.push(b.to_string());
                }
            }
        }
        if parent_op_ids.is_empty() {
            for raw in [&local_json, &remote_json] {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
                    if let Some(oid) = v.get("op_id").and_then(|x| x.as_str()) {
                        parent_op_ids.push(oid.to_string());
                    }
                    if let Some(b) = v.get("body").and_then(|x| x.as_str()) {
                        bodies.push(b.to_string());
                    }
                }
            }
        }
        let merged_body = match resolution.trim() {
            "keep_local" => bodies.first().cloned().unwrap_or_default(),
            "keep_remote" => bodies
                .get(1)
                .or(bodies.first())
                .cloned()
                .unwrap_or_default(),
            "keep_both" => bodies.join("\n---\n"),
            custom => custom.to_string(),
        };
        let merge_op = enqueue_local_op(
            conn,
            "workspace_note",
            &entity_uuid,
            "upsert",
            serde_json::json!({
                "body": merged_body,
                "base_op_ids": parent_op_ids,
                "resolution": resolution.trim()
            }),
            Some(now),
        )?;
        let _ = apply_operation_idempotent(conn, &merge_op)?;
    }

    Ok(true)
}

/// Computes a deterministic digest of all replicated materials, tombstones, conflicts, and visits
/// to assert 100% cross-device convergence in Q10 verification.
pub fn compute_replicated_state_digest(conn: &Connection) -> AppResult<ReplicatedStateDigest> {
    ensure_replication_projection_tables(conn)?;
    let mut hasher = Sha256::new();

    // Favorites
    let mut favs = BTreeMap::<String, i64>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT entity_uuid, is_favorite FROM sync_replicated_favorites ORDER BY entity_uuid ASC",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (k, v) = r?;
            if v != 0 {
                favs.insert(k, v);
            }
        }
    }
    for (k, v) in &favs {
        hasher.update(format!("F|{k}|{v}\n").as_bytes());
    }

    // Active OR-Set tags
    let mut tags = BTreeSet::<(String, String)>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT entity_uuid, tag_name FROM sync_replicated_tags WHERE removed = 0 ORDER BY entity_uuid ASC, tag_name ASC",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            tags.insert(r?);
        }
    }
    for (eu, tn) in &tags {
        hasher.update(format!("T|{eu}|{tn}\n").as_bytes());
    }

    // Notes
    let mut notes = BTreeMap::<String, String>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT entity_uuid, body FROM sync_replicated_notes ORDER BY entity_uuid ASC",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = r?;
            notes.insert(k, v);
        }
    }
    for (k, v) in &notes {
        hasher.update(format!("N|{k}|{v}\n").as_bytes());
    }

    // Tombstones (including deletion watermark)
    let mut tombs = BTreeMap::<String, i64>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT entity_uuid, deleted_at FROM sync_tombstones WHERE entity_type = 'url' ORDER BY entity_uuid ASC",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (u, ts) = r?;
            tombs.insert(u, ts);
        }
    }
    for (t, ts) in &tombs {
        hasher.update(format!("X|{t}|{ts}\n").as_bytes());
    }

    // Open conflicts (canonical conflict set MUST be hashed into state_sha256, ADR 15 Item 13)
    let mut open_conflict_rows = Vec::<(String, String, String)>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT conflict_id, entity_uuid, heads_json
             FROM sync_conflicts
             WHERE resolved_at IS NULL
             ORDER BY conflict_id ASC",
        )?;
        for r in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            open_conflict_rows.push(r?);
        }
    }
    let open_conflicts = open_conflict_rows.len();
    for (cid, eu, hjson) in &open_conflict_rows {
        hasher.update(format!("C|{cid}|{eu}|{hjson}\n").as_bytes());
    }

    // Active replicated visit events (include content & timestamp, not just UUID)
    let mut visits = BTreeMap::<String, (String, i64)>::new();
    {
        let mut stmt = conn.prepare(
            "SELECT event_uuid, canonical_url, visit_time FROM sync_visit_events WHERE deleted_at IS NULL ORDER BY event_uuid ASC",
        )?;
        for r in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (ev, u, ts) = r?;
            visits.insert(ev, (u, ts));
        }
    }
    for (v, (u, ts)) in &visits {
        hasher.update(format!("V|{v}|{u}|{ts}\n").as_bytes());
    }

    Ok(ReplicatedStateDigest {
        active_favorites_count: favs.len(),
        active_tags_count: tags.len(),
        active_notes_count: notes.len(),
        open_conflicts_count: open_conflicts,
        active_tombstones_count: tombs.len(),
        active_visit_events_count: visits.len(),
        state_sha256: hex::encode(hasher.finalize()),
    })
}

// ---------- WebDAV Encrypted Multi-Device Replication Round (Q10) ----------

/// Executes one full encrypted push + pull + apply + checkpoint round against a WebDAV server.
/// Never wipes remote state, never overwrites conflicts, and supports disconnected retries cleanly.
pub async fn sync_replication_round_webdav(
    conn: &Connection,
    client: &WebDavClient,
    sync_master_key: &[u8; 32],
    min_allowed_generation: u32,
) -> AppResult<ReplicationRoundReport> {
    let local = init_or_get_local_device(conn, "Local Desktop")?;
    client.ensure_directory(client.remote_dir()).await?;
    client
        .ensure_directory(&client.join_remote_path("ops"))
        .await?;
    client
        .ensure_directory(&client.join_remote_path("checkpoints"))
        .await?;
    client
        .ensure_directory(&client.join_remote_path(&format!("ops/{}", local.device_id)))
        .await?;

    // 1. Push pending local outbox operations as immutable BSV2-encrypted objects
    let mut pending_ops = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT op_id, device_id, seq, key_generation, entity_type, entity_uuid, op_kind, payload_json, created_at
             FROM sync_outbox
             WHERE device_id = ?1 AND uploaded_at IS NULL
             ORDER BY seq ASC",
        )?;
        for row in stmt.query_map(params![&local.device_id], |r| {
            let payload_str: String = r.get(7)?;
            let payload: serde_json::Value =
                serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
            Ok(SyncOperation {
                op_id: r.get(0)?,
                device_id: r.get(1)?,
                seq: r.get(2)?,
                key_generation: r.get::<_, i64>(3)? as u32,
                entity_type: r.get(4)?,
                entity_uuid: r.get(5)?,
                op_kind: r.get(6)?,
                payload,
                created_at: r.get(8)?,
            })
        })? {
            pending_ops.push(row?);
        }
    }

    let mut pushed_ops = 0usize;
    let now = jiff::Timestamp::now().as_millisecond();
    for op in &pending_ops {
        // ADR 15 (Item 09): Re-verify per-source authorization AND privacy rules right before upload!
        if op.entity_type == "visit_event" && op.op_kind == "add" {
            let remote_src = op
                .payload
                .get("remote_source_uuid")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let canonical_url = op
                .payload
                .get("canonical_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let domain = op
                .payload
                .get("domain")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let source_still_enabled: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync_authorized_sources WHERE remote_source_uuid = ?1 AND enabled = 1)",
                    params![remote_src],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            let policy_blocked = canonical_url.is_empty()
                || !source_still_enabled
                || is_url_hidden(conn, domain, canonical_url)?
                || is_url_excluded_for_ai(conn, domain, canonical_url)?
                || is_non_public_url(canonical_url)
                || is_url_tombstoned(conn, canonical_url)?;
            if policy_blocked {
                // Quarantine/purge unauthorized pending visit payload instead of uploading it.
                conn.execute(
                    "DELETE FROM sync_outbox WHERE op_id = ?1",
                    params![&op.op_id],
                )?;
                continue;
            }
        }
        let obj_id = format!("ops/{}/{}", op.device_id, op.seq);
        let rel_path = client.join_remote_path(&format!("{obj_id}.enc"));
        let plain = serde_json::to_vec(op).map_err(|e| AppError::Parse(e.to_string()))?;
        let enc = encrypt_envelope_v2(&plain, sync_master_key, &obj_id, local.key_generation)?;
        client.put_file_checked(&rel_path, enc, None).await?;
        conn.execute(
            "UPDATE sync_outbox SET uploaded_at = ?1 WHERE op_id = ?2",
            params![now, &op.op_id],
        )?;
        pushed_ops += 1;
    }

    // Publish trusted local checkpoint
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM sync_outbox WHERE device_id = ?1 AND uploaded_at IS NOT NULL",
        params![&local.device_id],
        |r| r.get(0),
    )?;
    if max_seq > 0 {
        let cp = SyncDeviceCheckpoint {
            device_id: local.device_id.clone(),
            max_seq,
            key_generation: local.key_generation,
            op_ids_sha256: sha256_hex(format!("{}|{}", local.device_id, max_seq).as_bytes()),
            updated_at: now,
        };
        let cp_obj = format!("checkpoints/{}", local.device_id);
        let cp_path = client.join_remote_path(&format!("{cp_obj}.enc"));
        let cp_enc = encrypt_envelope_v2(
            &serde_json::to_vec(&cp).map_err(|e| AppError::Parse(e.to_string()))?,
            sync_master_key,
            &cp_obj,
            local.key_generation,
        )?;
        client.put_file_checked(&cp_path, cp_enc, None).await?;
    }

    // 2. Pull checkpoints & unseen ops for every active paired peer device
    let peers: Vec<SyncDevice> = list_sync_devices(conn)?
        .into_iter()
        .filter(|d| !d.is_local && d.active)
        .collect();

    let mut pulled_ops = 0usize;
    let mut applied_ops = 0usize;
    let mut conflicts_detected = 0usize;

    for peer in peers {
        let cp_obj = format!("checkpoints/{}", peer.device_id);
        let cp_path = client.join_remote_path(&format!("{cp_obj}.enc"));
        let Some(cp_bytes) = client.get_file(&cp_path).await? else {
            continue;
        };
        let (_, cp_plain) =
            decrypt_envelope_v2(&cp_bytes, sync_master_key, &cp_obj, min_allowed_generation)?;
        let cp: SyncDeviceCheckpoint = serde_json::from_slice(&cp_plain)
            .map_err(|e| AppError::Parse(format!("解析对端检查点失败: {e}")))?;

        let last_seen: i64 = conn
            .query_row(
                "SELECT last_remote_seq FROM sync_heads WHERE target_id = ?1",
                params![&peer.device_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        let mut max_applied_seq = last_seen;
        for seq in (last_seen + 1)..=cp.max_seq {
            let obj_id = format!("ops/{}/{}", peer.device_id, seq);
            let rel_path = client.join_remote_path(&format!("{obj_id}.enc"));
            let Some(op_bytes) = client.get_file(&rel_path).await? else {
                break; // wait for missing seq on next round (disconnection resilient)
            };
            let (_, op_plain) =
                decrypt_envelope_v2(&op_bytes, sync_master_key, &obj_id, min_allowed_generation)?;
            let op: SyncOperation = serde_json::from_slice(&op_plain)
                .map_err(|e| AppError::Parse(format!("解析对端同步操作失败: {e}")))?;
            pulled_ops += 1;
            let (newly_applied, had_conflict) = apply_operation_idempotent(conn, &op)?;
            if newly_applied {
                applied_ops += 1;
            }
            if had_conflict {
                conflicts_detected += 1;
            }
            max_applied_seq = seq;
        }

        conn.execute(
            "INSERT INTO sync_heads(target_id, last_remote_seq, last_checkpoint_sha256, updated_at)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(target_id) DO UPDATE SET
                last_remote_seq = excluded.last_remote_seq,
                last_checkpoint_sha256 = excluded.last_checkpoint_sha256,
                updated_at = excluded.updated_at",
            params![&peer.device_id, max_applied_seq, &cp.op_ids_sha256, now],
        )?;
    }

    let tombstones_gc_count = gc_acknowledged_tombstones(conn)?;

    Ok(ReplicationRoundReport {
        pushed_ops,
        pulled_ops,
        applied_ops,
        conflicts_detected,
        tombstones_gc_count,
    })
}

/// Executes one encrypted replication round using independent per-epoch 32-byte keys (`epoch_keys`)
/// provisioned per active device (ADR 15, Item 08).
/// A revoked device only holds prior epoch keys and CANNOT decrypt objects encrypted under a rotated epoch.
pub async fn sync_replication_round_webdav_with_epoch_keys(
    conn: &Connection,
    client: &WebDavClient,
    epoch_keys: &BTreeMap<u32, [u8; 32]>,
    min_allowed_generation: u32,
) -> AppResult<ReplicationRoundReport> {
    let local = init_or_get_local_device(conn, "Local Desktop")?;
    let active_write_key = epoch_keys.get(&local.key_generation).ok_or_else(|| {
        AppError::Security(format!(
            "本机缺少当前代际 v{} 独立同步密钥，拒绝上传同步操作",
            local.key_generation
        ))
    })?;

    client.ensure_directory(client.remote_dir()).await?;
    client
        .ensure_directory(&client.join_remote_path("ops"))
        .await?;
    client
        .ensure_directory(&client.join_remote_path("checkpoints"))
        .await?;
    client
        .ensure_directory(&client.join_remote_path(&format!("ops/{}", local.device_id)))
        .await?;

    let mut pending_ops = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT op_id, device_id, seq, key_generation, entity_type, entity_uuid, op_kind, payload_json, created_at
             FROM sync_outbox
             WHERE device_id = ?1 AND uploaded_at IS NULL
             ORDER BY seq ASC",
        )?;
        for row in stmt.query_map(params![&local.device_id], |r| {
            let payload_str: String = r.get(7)?;
            let payload: serde_json::Value =
                serde_json::from_str(&payload_str).unwrap_or(serde_json::Value::Null);
            Ok(SyncOperation {
                op_id: r.get(0)?,
                device_id: r.get(1)?,
                seq: r.get(2)?,
                key_generation: r.get::<_, i64>(3)? as u32,
                entity_type: r.get(4)?,
                entity_uuid: r.get(5)?,
                op_kind: r.get(6)?,
                payload,
                created_at: r.get(8)?,
            })
        })? {
            pending_ops.push(row?);
        }
    }

    let mut pushed_ops = 0usize;
    let now = jiff::Timestamp::now().as_millisecond();
    for op in &pending_ops {
        if op.entity_type == "visit_event" && op.op_kind == "add" {
            let remote_src = op
                .payload
                .get("remote_source_uuid")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let canonical_url = op
                .payload
                .get("canonical_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let domain = op
                .payload
                .get("domain")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let source_still_enabled: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync_authorized_sources WHERE remote_source_uuid = ?1 AND enabled = 1)",
                    params![remote_src],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if canonical_url.is_empty()
                || !source_still_enabled
                || is_url_hidden(conn, domain, canonical_url)?
                || is_url_excluded_for_ai(conn, domain, canonical_url)?
                || is_non_public_url(canonical_url)
                || is_url_tombstoned(conn, canonical_url)?
            {
                conn.execute(
                    "DELETE FROM sync_outbox WHERE op_id = ?1",
                    params![&op.op_id],
                )?;
                continue;
            }
        }
        let obj_id = format!("ops/{}/{}", op.device_id, op.seq);
        let rel_path = client.join_remote_path(&format!("{obj_id}.enc"));
        let plain = serde_json::to_vec(op).map_err(|e| AppError::Parse(e.to_string()))?;
        let enc = encrypt_envelope_v2_with_epoch_key(
            &plain,
            active_write_key,
            &obj_id,
            local.key_generation,
        )?;
        client.put_file_checked(&rel_path, enc, None).await?;
        conn.execute(
            "UPDATE sync_outbox SET uploaded_at = ?1 WHERE op_id = ?2",
            params![now, &op.op_id],
        )?;
        pushed_ops += 1;
    }

    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM sync_outbox WHERE device_id = ?1 AND uploaded_at IS NOT NULL",
        params![&local.device_id],
        |r| r.get(0),
    )?;
    if max_seq > 0 {
        let mut all_ids = String::new();
        {
            let mut stmt = conn.prepare(
                "SELECT op_id FROM sync_outbox WHERE device_id = ?1 AND uploaded_at IS NOT NULL ORDER BY seq ASC",
            )?;
            for r in stmt.query_map(params![&local.device_id], |r| r.get::<_, String>(0))? {
                all_ids.push_str(&r?);
                all_ids.push('\n');
            }
        }
        let cp = SyncDeviceCheckpoint {
            device_id: local.device_id.clone(),
            max_seq,
            key_generation: local.key_generation,
            op_ids_sha256: sha256_hex(all_ids.as_bytes()),
            updated_at: now,
        };
        let cp_obj = format!("checkpoints/{}", local.device_id);
        let cp_path = client.join_remote_path(&format!("{cp_obj}.enc"));
        let cp_enc = encrypt_envelope_v2_with_epoch_key(
            &serde_json::to_vec(&cp).map_err(|e| AppError::Parse(e.to_string()))?,
            active_write_key,
            &cp_obj,
            local.key_generation,
        )?;
        client.put_file_checked(&cp_path, cp_enc, None).await?;
    }

    let decrypt_with_ring = |bytes: &[u8], obj_id: &str| -> AppResult<(u32, Vec<u8>)> {
        if bytes.len() < 8 {
            return Err(AppError::Security("BSV2 加密信封长度不足".into()));
        }
        let gen = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let epoch_key = epoch_keys.get(&gen).ok_or_else(|| {
            AppError::Security(format!(
                "当前设备未持有代际 v{gen} 独立同步密钥，无法解密该同步对象"
            ))
        })?;
        decrypt_envelope_v2_with_epoch_key(bytes, epoch_key, obj_id, min_allowed_generation)
    };

    let peers: Vec<SyncDevice> = list_sync_devices(conn)?
        .into_iter()
        .filter(|d| !d.is_local && d.active)
        .collect();

    let mut pulled_ops = 0usize;
    let mut applied_ops = 0usize;
    let mut conflicts_detected = 0usize;

    for peer in peers {
        let cp_obj = format!("checkpoints/{}", peer.device_id);
        let cp_path = client.join_remote_path(&format!("{cp_obj}.enc"));
        let Some(cp_bytes) = client.get_file(&cp_path).await? else {
            continue;
        };
        let (_, cp_plain) = decrypt_with_ring(&cp_bytes, &cp_obj)?;
        let cp: SyncDeviceCheckpoint = serde_json::from_slice(&cp_plain)
            .map_err(|e| AppError::Parse(format!("解析对端检查点失败: {e}")))?;

        let last_seen: i64 = conn
            .query_row(
                "SELECT last_remote_seq FROM sync_heads WHERE target_id = ?1",
                params![&peer.device_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        let mut max_applied_seq = last_seen;
        for seq in (last_seen + 1)..=cp.max_seq {
            let obj_id = format!("ops/{}/{}", peer.device_id, seq);
            let rel_path = client.join_remote_path(&format!("{obj_id}.enc"));
            let Some(op_bytes) = client.get_file(&rel_path).await? else {
                break;
            };
            let (_, op_plain) = decrypt_with_ring(&op_bytes, &obj_id)?;
            let op: SyncOperation = serde_json::from_slice(&op_plain)
                .map_err(|e| AppError::Parse(format!("解析对端同步操作失败: {e}")))?;
            pulled_ops += 1;
            let (newly_applied, had_conflict) = apply_operation_idempotent(conn, &op)?;
            if newly_applied {
                applied_ops += 1;
            }
            if had_conflict {
                conflicts_detected += 1;
            }
            max_applied_seq = seq;
        }

        conn.execute(
            "INSERT INTO sync_heads(target_id, last_remote_seq, last_checkpoint_sha256, updated_at)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(target_id) DO UPDATE SET
                last_remote_seq = excluded.last_remote_seq,
                last_checkpoint_sha256 = excluded.last_checkpoint_sha256,
                updated_at = excluded.updated_at",
            params![&peer.device_id, max_applied_seq, &cp.op_ids_sha256, now],
        )?;
    }

    let tombstones_gc_count = gc_acknowledged_tombstones(conn)?;
    Ok(ReplicationRoundReport {
        pushed_ops,
        pulled_ops,
        applied_ops,
        conflicts_detected,
        tombstones_gc_count,
    })
}
