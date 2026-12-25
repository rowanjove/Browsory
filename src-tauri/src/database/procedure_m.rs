//! Unified upgrade Procedure M (T20): contiguous schema inspection, per-source data digest,
//! space preflight, verified pre-upgrade encrypted backup, isolated staging migration,
//! integrity/FTS/FK/digest verification, and crash-safe pair installation via `restore::install`.

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::info;
use uuid::Uuid;

use super::migrations::{
    latest_schema_version, run_migrations, verify_compiled_migrations_contiguous,
};
use super::space::{migration_requirement, require_available_space};
use super::sqlcipher::{check_encrypted_integrity, open_encrypted_database};
use crate::error::{AppError, AppResult};
use crate::security::backup::compute_file_sha256;
use crate::security::envelope::{MasterKey, VaultEnvelope};
use crate::security::restore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceVisitDigest {
    pub source_id: i64,
    pub visit_count: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDataDigest {
    pub urls_count: u64,
    pub total_visits: u64,
    pub per_source_visits: Vec<SourceVisitDigest>,
    pub favorites_count: u64,
    pub favorites_sha256: String,
    pub url_tags_count: u64,
    pub url_tags_sha256: String,
    pub exclusions_count: u64,
    pub exclusions_sha256: String,
    pub archives_count: u64,
    pub archives_sha256: String,
    pub legacy_files_count: u64,
    pub legacy_files_sha256: String,
    pub privacy_rules_count: u64,
    pub privacy_rules_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaInspection {
    pub current_version: i32,
    pub latest_version: i32,
    pub contiguous: bool,
    pub needs_upgrade: bool,
    pub fts_ok: bool,
    pub foreign_keys_ok: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct PreUpgradeManifest {
    format_version: u32,
    from_version: i32,
    to_version: i32,
    created_at: i64,
    db_sha256: String,
    envelope_sha256: String,
    data_digest: VaultDataDigest,
}

fn table_exists(conn: &Connection, name: &str) -> AppResult<bool> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?1",
        [name],
        |r| r.get(0),
    )?;
    Ok(exists > 0)
}

fn trigger_exists(conn: &Connection, name: &str) -> AppResult<bool> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
        [name],
        |r| r.get(0),
    )?;
    Ok(exists > 0)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> AppResult<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for row in rows {
        if row?.eq_ignore_ascii_case(column) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_opt_str(hasher: &mut Sha256, val: Option<&str>) {
    match val {
        Some(s) => {
            hasher.update([1u8]);
            hash_bytes(hasher, s.as_bytes());
        }
        None => hasher.update([0u8]),
    }
}

/// Computes a deterministic per-source & entity digest of user data that MUST remain
/// invariant across schema upgrades and backup/restore roundtrips (Q6).
pub fn compute_vault_data_digest(conn: &Connection) -> AppResult<VaultDataDigest> {
    let urls_count: u64 = if table_exists(conn, "urls")? {
        conn.query_row("SELECT COUNT(*) FROM urls", [], |r| r.get::<_, i64>(0))?
            .max(0) as u64
    } else {
        0
    };

    // Per-source visits digest
    let mut source_hashers: BTreeMap<i64, (u64, Sha256)> = BTreeMap::new();
    let mut total_visits = 0u64;
    if table_exists(conn, "visits")? {
        let mut stmt = conn.prepare(
            "SELECT source_id, id, url_id, source_visit_id, visit_time, event_hash
             FROM visits
             ORDER BY source_id ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (source_id, id, url_id, source_visit_id, visit_time, event_hash) = row?;
            total_visits = total_visits.saturating_add(1);
            let entry = source_hashers
                .entry(source_id)
                .or_insert_with(|| (0, Sha256::new()));
            entry.0 = entry.0.saturating_add(1);
            entry.1.update(id.to_le_bytes());
            entry.1.update(url_id.to_le_bytes());
            entry.1.update(source_visit_id.to_le_bytes());
            entry.1.update(visit_time.to_le_bytes());
            hash_bytes(&mut entry.1, event_hash.as_bytes());
        }
    }
    let per_source_visits = source_hashers
        .into_iter()
        .map(|(source_id, (visit_count, hasher))| SourceVisitDigest {
            source_id,
            visit_count,
            sha256: hex::encode(hasher.finalize()),
        })
        .collect();

    // Favorites
    let (favorites_count, favorites_sha256) = if table_exists(conn, "favorites")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt =
            conn.prepare("SELECT url_id, created_at FROM favorites ORDER BY url_id ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (uid, created) = row?;
            count += 1;
            hasher.update(uid.to_le_bytes());
            hasher.update(created.to_le_bytes());
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    // URL tags
    let (url_tags_count, url_tags_sha256) = if table_exists(conn, "url_tags")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt = conn.prepare(
            "SELECT ut.url_id, t.name, ut.created_at
             FROM url_tags ut
             JOIN tags t ON t.id = ut.tag_id
             ORDER BY ut.url_id ASC, t.name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (uid, name, created) = row?;
            count += 1;
            hasher.update(uid.to_le_bytes());
            hash_bytes(&mut hasher, name.as_bytes());
            hasher.update(created.to_le_bytes());
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    // Visit exclusions
    let (exclusions_count, exclusions_sha256) = if table_exists(conn, "visit_exclusions")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt = conn.prepare(
            "SELECT event_hash, source_id, source_visit_id, deleted_at
             FROM visit_exclusions
             ORDER BY event_hash ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (eh, sid, svid, del) = row?;
            count += 1;
            hash_bytes(&mut hasher, eh.as_bytes());
            hasher.update(sid.to_le_bytes());
            hasher.update(svid.to_le_bytes());
            hasher.update(del.to_le_bytes());
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    // Offline archives
    let (archives_count, archives_sha256) = if table_exists(conn, "offline_archives")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt = conn.prepare(
            "SELECT page_uuid, url_id, archive_level, size_bytes, archived_at,
                    markdown_content, snapshot_html_compressed
             FROM offline_archives
             ORDER BY page_uuid ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<Vec<u8>>>(6)?,
            ))
        })?;
        for row in rows {
            let (uuid, uid, level, size_b, ts, md, html) = row?;
            count += 1;
            hash_bytes(&mut hasher, uuid.as_bytes());
            hasher.update(uid.to_le_bytes());
            hash_bytes(&mut hasher, level.as_bytes());
            hasher.update(size_b.to_le_bytes());
            hasher.update(ts.to_le_bytes());
            hash_opt_str(&mut hasher, md.as_deref());
            match html {
                Some(b) => {
                    hasher.update([1u8]);
                    hash_bytes(&mut hasher, &b);
                }
                None => hasher.update([0u8]),
            }
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    // Legacy migrated archive files
    let (legacy_files_count, legacy_files_sha256) = if table_exists(conn, "legacy_archive_files")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt = conn.prepare(
            "SELECT page_uuid, relative_name, sha256, size_bytes
             FROM legacy_archive_files
             ORDER BY page_uuid ASC, relative_name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (uuid, name, sha, size_b) = row?;
            count += 1;
            hash_bytes(&mut hasher, uuid.as_bytes());
            hash_bytes(&mut hasher, name.as_bytes());
            hash_bytes(&mut hasher, sha.as_bytes());
            hasher.update(size_b.to_le_bytes());
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    // Privacy rules
    let (privacy_rules_count, privacy_rules_sha256) = if table_exists(conn, "privacy_rules")? {
        let mut hasher = Sha256::new();
        let mut count = 0u64;
        let mut stmt = conn.prepare(
            "SELECT pattern, rule_type, enabled FROM privacy_rules ORDER BY pattern ASC, rule_type ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (pat, rtype, enabled) = row?;
            count += 1;
            hash_bytes(&mut hasher, pat.as_bytes());
            hash_bytes(&mut hasher, rtype.as_bytes());
            hasher.update(enabled.to_le_bytes());
        }
        (count, hex::encode(hasher.finalize()))
    } else {
        (0, hex::encode(Sha256::new().finalize()))
    };

    Ok(VaultDataDigest {
        urls_count,
        total_visits,
        per_source_visits,
        favorites_count,
        favorites_sha256,
        url_tags_count,
        url_tags_sha256,
        exclusions_count,
        exclusions_sha256,
        archives_count,
        archives_sha256,
        legacy_files_count,
        legacy_files_sha256,
        privacy_rules_count,
        privacy_rules_sha256,
    })
}

/// Inspects `schema_migrations` contiguity, version bounds, required core tables,
/// FTS5 external-content integrity, and foreign key consistency.
pub fn inspect_schema_state(conn: &Connection) -> AppResult<SchemaInspection> {
    verify_compiled_migrations_contiguous()?;
    let latest = latest_schema_version();

    let has_migrations_table = table_exists(conn, "schema_migrations")?;
    if !has_migrations_table {
        // Brand-new empty DB has no tables at all. If other user tables exist without
        // `schema_migrations`, treat as corrupt/unrecognized rather than silently initializing.
        let user_tables: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            [],
            |r| r.get(0),
        )?;
        if user_tables > 0 {
            return Err(AppError::Migration(
                "数据库缺少 schema_migrations 版本记录，拒绝自动升级或开放访问".into(),
            ));
        }
        return Ok(SchemaInspection {
            current_version: 0,
            latest_version: latest,
            contiguous: true,
            needs_upgrade: latest > 0,
            fts_ok: true,
            foreign_keys_ok: true,
        });
    }

    let mut stmt = conn.prepare("SELECT version FROM schema_migrations ORDER BY version ASC")?;
    let mut versions = Vec::new();
    let rows = stmt.query_map([], |r| r.get::<_, i32>(0))?;
    for row in rows {
        versions.push(row.map_err(|e| {
            AppError::Migration(format!("schema_migrations 版本字段格式无效: {e}"))
        })?);
    }

    let current_version = versions.last().copied().unwrap_or(0);
    if current_version > latest {
        return Err(AppError::Migration(format!(
            "数据库版本 v{current_version} 高于本程序支持的最高版本 v{latest}，拒绝升级或开放业务访问"
        )));
    }

    let contiguous = (1i32..)
        .zip(versions.iter())
        .all(|(expected, &v)| v == expected);
    if !contiguous {
        return Err(AppError::Migration(format!(
            "数据库迁移版本序列不连续（发现 {:?}），拒绝升级或开放访问，已保留现场",
            versions
        )));
    }

    // Core schema structure check once initialized (v1+)
    if current_version >= 1 {
        let required_base = ["sources", "urls", "visits", "settings", "urls_fts"];
        for tbl in required_base {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "数据库缺少核心表 {tbl}，结构不完整，已拒绝继续"
                )));
            }
        }
        for trg in ["urls_ai", "urls_ad", "urls_au"] {
            if !trigger_exists(conn, trg)? {
                return Err(AppError::Migration(format!(
                    "数据库缺少核心索引触发器 {trg}，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 10 {
        for tbl in ["page_contents", "page_contents_fts"] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v10+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
        for trg in ["page_contents_ai", "page_contents_ad", "page_contents_au"] {
            if !trigger_exists(conn, trg)? {
                return Err(AppError::Migration(format!(
                    "v10+ 数据库缺少索引触发器 {trg}，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 17 && !table_exists(conn, "visit_exclusions")? {
        return Err(AppError::Migration(
            "v17+ 数据库缺少 visit_exclusions 表，结构不完整，已拒绝继续".into(),
        ));
    }
    if current_version >= 18 && !table_exists(conn, "source_consents")? {
        return Err(AppError::Migration(
            "v18+ 数据库缺少 source_consents 表，结构不完整，已拒绝继续".into(),
        ));
    }
    if current_version >= 19 {
        for tbl in ["source_state", "visit_event_keys", "quarantined_events"] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v19+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 20 {
        for tbl in ["search_meta", "urls_trigram_fts"] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v20+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
        for trg in ["urls_trigram_ai", "urls_trigram_ad", "urls_trigram_au"] {
            if !trigger_exists(conn, trg)? {
                return Err(AppError::Migration(format!(
                    "v20+ 数据库缺少索引触发器 {trg}，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 21 {
        for tbl in [
            "documents",
            "document_versions",
            "document_versions_fts",
            "content_blobs",
            "version_assets",
            "workspaces",
            "workspace_items",
            "extension_clients",
        ] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v21+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
        for trg in [
            "document_versions_ai",
            "document_versions_ad",
            "document_versions_au",
        ] {
            if !trigger_exists(conn, trg)? {
                return Err(AppError::Migration(format!(
                    "v21+ 数据库缺少索引触发器 {trg}，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 22 {
        for tbl in [
            "topic_suggestions",
            "ai_qa_sessions",
            "embedding_vectors_v2",
            "mcp_grants",
        ] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v22+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 23 {
        for tbl in [
            "sync_devices",
            "sync_outbox",
            "sync_applied_ops",
            "sync_heads",
            "sync_tombstones",
            "sync_conflicts",
            "sync_authorized_sources",
            "sync_visit_events",
        ] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v23+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
    }
    if current_version >= 24 {
        for tbl in [
            "page_forget_tombstones",
            "sync_key_epochs",
            "sync_device_key_wraps",
        ] {
            if !table_exists(conn, tbl)? {
                return Err(AppError::Migration(format!(
                    "v24+ 数据库缺少 {tbl} 表，结构不完整，已拒绝继续"
                )));
            }
        }
        for (tbl, col) in [
            ("mcp_grants", "scope_kind"),
            ("url_tags", "origin"),
            ("url_tags", "origin_suggestion_id"),
            ("url_tags", "link_revision"),
            ("topic_suggestions", "applied_link_revision"),
            ("sync_conflicts", "heads_json"),
        ] {
            if !column_exists(conn, tbl, col)? {
                return Err(AppError::Migration(format!(
                    "v24+ 数据库表 {tbl} 缺少必需列 {col}，结构不完整，已拒绝继续"
                )));
            }
        }
    }

    // Verify FTS5 integrity across all required FTS5 virtual tables
    let mut fts_tables = Vec::new();
    if current_version >= 1 {
        fts_tables.push("urls_fts");
    }
    if current_version >= 10 {
        fts_tables.push("page_contents_fts");
    }
    if current_version >= 20 {
        fts_tables.push("urls_trigram_fts");
    }
    if current_version >= 21 {
        fts_tables.push("document_versions_fts");
    }
    for fts in fts_tables {
        let sql = format!("INSERT INTO {fts}({fts}) VALUES('integrity-check')");
        if conn.execute(&sql, []).is_err() {
            return Err(AppError::Migration(format!(
                "全文检索索引 {fts} 完整性校验失败，请从备份恢复或修复后再试"
            )));
        }
    }
    let fts_ok = true;

    // Verify foreign keys
    let fk_violation: Option<String> = conn
        .query_row("PRAGMA foreign_key_check", [], |r| r.get::<_, String>(0))
        .optional()?;
    let foreign_keys_ok = fk_violation.is_none();
    if let Some(table_name) = fk_violation {
        return Err(AppError::Migration(format!(
            "数据库外键约束检查失败（表 {table_name}），拒绝升级并保留现场"
        )));
    }

    Ok(SchemaInspection {
        current_version,
        latest_version: latest,
        contiguous: true,
        needs_upgrade: current_version < latest,
        fts_ok,
        foreign_keys_ok,
    })
}

fn optional_file_size(path: &Path) -> AppResult<u64> {
    match fs::metadata(path) {
        Ok(m) => Ok(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
    }
}

fn sync_file(path: &Path) -> AppResult<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()?;
    Ok(())
}

/// Procedure M for existing on-disk encrypted vaults:
/// - Validates current schema contiguity, integrity, FTS, foreign keys
/// - If already at latest version, returns `conn` immediately (zero overhead)
/// - If `current_version < latest`:
///   1. Rejects immediately when `!allow_schema_upgrade` (headless CLI never performs first-time schema upgrades)
///   2. Computes pre-upgrade `VaultDataDigest`
///   3. Preflights available disk space
///   4. Writes a verified recoverable pre-upgrade backup copy (`backups/pre_upgrade_v{from}_to_v{to}_{id}/`)
///   5. Runs migrations on an isolated staging copy FIRST and verifies SQLCipher integrity,
///      foreign keys, schema inspection, FTS5 integrity, and 100% `VaultDataDigest` match
///   6. Checkpoints & closes live DB, then installs the verified upgraded pair atomically via `restore::install`
///   7. Reopens and returns the upgraded encrypted connection.
pub fn upgrade_encrypted_vault_procedure_m(
    data_dir: &Path,
    mut conn: Connection,
    master_key: &MasterKey,
    envelope: &VaultEnvelope,
    allow_schema_upgrade: bool,
) -> AppResult<Connection> {
    upgrade_encrypted_vault_procedure_m_with_space_check(
        data_dir,
        &mut conn,
        master_key,
        envelope,
        allow_schema_upgrade,
        require_available_space,
    )
    .map(|upgraded_opt| upgraded_opt.unwrap_or(conn))
}

/// Testable core accepting a custom space check hook for fault injection.
pub fn upgrade_encrypted_vault_procedure_m_with_space_check<F>(
    data_dir: &Path,
    conn: &mut Connection,
    master_key: &MasterKey,
    envelope: &VaultEnvelope,
    allow_schema_upgrade: bool,
    space_check: F,
) -> AppResult<Option<Connection>>
where
    F: Fn(&Path, u64) -> AppResult<()>,
{
    let inspection = inspect_schema_state(conn)?;
    if !inspection.needs_upgrade {
        return Ok(None);
    }
    if !allow_schema_upgrade {
        return Err(AppError::Migration(format!(
            "数据库当前为 v{}，需要主程序 GUI 执行升级程序 M 至 v{}，后台无头任务已跳过",
            inspection.current_version, inspection.latest_version
        )));
    }
    // Brand-new empty DB (v0): run migrations directly in-place.
    if inspection.current_version == 0 {
        run_migrations(conn)?;
        let _ = inspect_schema_state(conn)?;
        return Ok(None);
    }

    let db_path = data_dir.join("archive.db");
    if !db_path.is_file() {
        return Err(AppError::Migration(
            "升级目标数据库文件不存在，拒绝创建空库".into(),
        ));
    }

    // 1. Verify pre-upgrade SQLCipher & SQLite integrity
    if !check_encrypted_integrity(conn)? {
        return Err(AppError::Migration(
            "升级前加密数据库完整性校验失败，已中止升级并保留原库".into(),
        ));
    }

    // 2. Compute pre-upgrade per-source & entity data digest
    let pre_digest = compute_vault_data_digest(conn)?;

    // 3. Preflight available space
    let main_bytes = optional_file_size(&db_path)?;
    let wal_bytes = optional_file_size(&data_dir.join("archive.db-wal"))?;
    let required = migration_requirement(main_bytes, wal_bytes)?;
    space_check(data_dir, required)?;

    let upgrade_id = Uuid::new_v4();
    let backup_dir = data_dir.join("backups").join(format!(
        "pre_upgrade_v{}_to_v{}_{}",
        inspection.current_version, inspection.latest_version, upgrade_id
    ));
    let staging_dir = data_dir
        .join("upgrade-staging")
        .join(upgrade_id.to_string());
    let restore_incoming = data_dir.join(restore::WORKSPACE).join("incoming");

    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup_staging = CleanupDir(staging_dir.clone());

    fs::create_dir_all(&backup_dir)?;
    fs::create_dir_all(&staging_dir)?;

    // 4. Create verified recoverable pre-upgrade encrypted backup pair
    let pre_backup_db = backup_dir.join("archive.db");
    conn.execute(
        "VACUUM main INTO ?1",
        [pre_backup_db.to_string_lossy().as_ref()],
    )?;
    envelope
        .save_atomic(&backup_dir)
        .map_err(AppError::Security)?;
    {
        let verify_conn = open_encrypted_database(&pre_backup_db, master_key.as_bytes(), false)?;
        if !check_encrypted_integrity(&verify_conn)? {
            return Err(AppError::Migration(
                "升级前可恢复备份校验失败，已中止升级并保留原库".into(),
            ));
        }
        let busy: i64 =
            verify_conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(AppError::Migration(
                "升级前备份 WAL 合并未完成，已中止升级".into(),
            ));
        }
    }
    sync_file(&pre_backup_db)?;
    let pre_manifest = PreUpgradeManifest {
        format_version: 1,
        from_version: inspection.current_version,
        to_version: inspection.latest_version,
        created_at: jiff::Timestamp::now().as_millisecond(),
        db_sha256: compute_file_sha256(&pre_backup_db)?,
        envelope_sha256: compute_file_sha256(&backup_dir.join("vault.envelope.json"))?,
        data_digest: pre_digest.clone(),
    };
    fs::write(
        backup_dir.join("upgrade_manifest.json"),
        serde_json::to_vec_pretty(&pre_manifest)?,
    )?;

    // 5. Run migrations on the isolated staging copy FIRST (live archive.db untouched!)
    let staged_db = staging_dir.join("archive.db");
    fs::copy(&pre_backup_db, &staged_db)?;
    {
        let mut staged_conn = open_encrypted_database(&staged_db, master_key.as_bytes(), false)?;
        run_migrations(&mut staged_conn)?;

        if !check_encrypted_integrity(&staged_conn)? {
            return Err(AppError::Migration(
                "升级副本 SQLCipher 完整性校验失败，原库未修改".into(),
            ));
        }
        let post_inspection = inspect_schema_state(&staged_conn)?;
        if post_inspection.current_version != inspection.latest_version
            || post_inspection.needs_upgrade
        {
            return Err(AppError::Migration(
                "升级副本未达到目标版本，原库未修改".into(),
            ));
        }
        let post_digest = compute_vault_data_digest(&staged_conn)?;
        if post_digest != pre_digest {
            return Err(AppError::Migration(
                "升级前后用户数据摘要不一致，已中止切换并保留原库".into(),
            ));
        }
        let busy: i64 =
            staged_conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(AppError::Migration(
                "升级副本 WAL 合并失败，原库未修改".into(),
            ));
        }
    }
    sync_file(&staged_db)?;

    // 6. Prepare restore workspace incoming pair and close live connection cleanly before atomic install
    if restore_incoming.exists() {
        let _ = fs::remove_dir_all(&restore_incoming);
    }
    fs::create_dir_all(&restore_incoming)?;
    fs::copy(&staged_db, restore_incoming.join("archive.db"))?;
    envelope
        .save_atomic(&restore_incoming)
        .map_err(AppError::Security)?;
    sync_file(&restore_incoming.join("archive.db"))?;

    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy != 0 {
        let _ = fs::remove_dir_all(data_dir.join(restore::WORKSPACE));
        return Err(AppError::Migration(
            "旧库 WAL 正在被占用，无法安全切换至升级后副本".into(),
        ));
    }
    // Replace live connection with a temporary in-memory handle so the OS file handle on
    // `archive.db` is released prior to `restore::install` renaming it on Windows.
    let placeholder = Connection::open_in_memory()?;
    let live_conn = std::mem::replace(conn, placeholder);
    drop(live_conn);

    // Remove empty sidecar files if SQLite left 0-byte WAL/SHM before atomic swap
    for sidecar in ["archive.db-wal", "archive.db-shm"] {
        let path = data_dir.join(sidecar);
        if path.is_file() && fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(false) {
            let _ = fs::remove_file(&path);
        }
    }

    restore::install(data_dir, master_key, envelope, master_key).map_err(|e| {
        AppError::Migration(format!(
            "程序 M 原子切换失败，已自动保留或回滚原库与备份: {e}"
        ))
    })?;

    info!(
        from = inspection.current_version,
        to = inspection.latest_version,
        backup = %backup_dir.display(),
        "Procedure M encrypted vault upgrade completed and verified"
    );

    let upgraded_conn = open_encrypted_database(&db_path, master_key.as_bytes(), false)?;
    Ok(Some(upgraded_conn))
}
