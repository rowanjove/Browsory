use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::database::models::{
    CollectionPurpose, Source, SourceCollectionMode, SourceHealthItem, SourceState,
};
use crate::error::{AppError, AppResult};

const SOURCE_SELECT_COLUMNS: &str = r#"
    s.id, s.browser, s.profile, s.source_type, s.history_path, s.db_fingerprint,
    s.last_visit_id, s.last_visit_time, s.last_sync_at, s.enabled,
    sc.collection_mode, sc.consent_rev, sc.needs_reconsent
"#;

fn map_source_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Source> {
    let source_type: String = row.get(3)?;
    let enabled = row.get::<_, i64>(9)? == 1;
    let raw_mode: Option<String> = row.get(10)?;
    let consent_rev: Option<i64> = row.get(11)?;
    let raw_needs_reconsent: Option<i64> = row.get(12)?;

    let (collection_mode, consent_rev, needs_reconsent) = match raw_mode {
        Some(mode) => (
            SourceCollectionMode::from_db(&mode),
            consent_rev.unwrap_or(0),
            raw_needs_reconsent.unwrap_or(0) != 0,
        ),
        None => {
            if matches!(source_type.as_str(), "manual" | "takeout") {
                (SourceCollectionMode::OneTime, 0, false)
            } else {
                (SourceCollectionMode::Paused, 0, true)
            }
        }
    };

    Ok(Source {
        id: row.get(0)?,
        browser: row.get(1)?,
        profile: row.get(2)?,
        source_type,
        history_path: row.get(4)?,
        db_fingerprint: row.get(5)?,
        last_visit_id: row.get(6)?,
        last_visit_time: row.get(7)?,
        last_sync_at: row.get(8)?,
        enabled,
        collection_mode,
        consent_rev,
        needs_reconsent,
    })
}

pub fn list_sources(conn: &Connection) -> AppResult<Vec<Source>> {
    let sql = format!(
        "SELECT {SOURCE_SELECT_COLUMNS}
         FROM sources s
         LEFT JOIN source_consents sc ON sc.source_id = s.id
         ORDER BY s.browser ASC, s.profile ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_source_row)?;

    let mut sources = Vec::new();
    for r in rows {
        sources.push(r?);
    }
    Ok(sources)
}

pub fn get_or_create_source(
    conn: &Connection,
    browser: &str,
    profile: &str,
    source_type: &str,
    history_path: &str,
) -> AppResult<Source> {
    let select_sql = format!(
        "SELECT {SOURCE_SELECT_COLUMNS}
         FROM sources s
         LEFT JOIN source_consents sc ON sc.source_id = s.id
         WHERE s.browser = ?1 AND s.profile = ?2 AND s.history_path = ?3"
    );
    let existing: Option<Source> = conn
        .query_row(
            &select_sql,
            params![browser, profile, history_path],
            map_source_row,
        )
        .optional()?;

    if let Some(src) = existing {
        return Ok(src);
    }

    let is_one_time = matches!(source_type, "manual" | "takeout");
    let (enabled_int, mode, needs_reconsent) = if is_one_time {
        (1i64, SourceCollectionMode::OneTime, 0i64)
    } else {
        // Fail closed: newly registered non-file sources remain paused until explicit consent.
        (0i64, SourceCollectionMode::Paused, 1i64)
    };

    conn.execute(
        r#"
        INSERT INTO sources (browser, profile, source_type, history_path, enabled)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
        params![browser, profile, source_type, history_path, enabled_int],
    )?;

    let id = conn.last_insert_rowid();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    conn.execute(
        r#"
        INSERT INTO source_consents (
            source_id, collection_mode, consent_rev, needs_reconsent, updated_at
        ) VALUES (?1, ?2, 1, ?3, ?4)
        "#,
        params![id, mode.as_str(), needs_reconsent, now_ms],
    )?;
    let _ = ensure_source_state(conn, id)?;

    Ok(Source {
        id,
        browser: browser.to_string(),
        profile: profile.to_string(),
        source_type: source_type.to_string(),
        history_path: history_path.to_string(),
        db_fingerprint: None,
        last_visit_id: 0,
        last_visit_time: 0,
        last_sync_at: None,
        enabled: enabled_int == 1,
        collection_mode: mode,
        consent_rev: 1,
        needs_reconsent: needs_reconsent != 0,
    })
}

pub fn get_source_by_id(conn: &Connection, source_id: i64) -> AppResult<Option<Source>> {
    let sql = format!(
        "SELECT {SOURCE_SELECT_COLUMNS}
         FROM sources s
         LEFT JOIN source_consents sc ON sc.source_id = s.id
         WHERE s.id = ?1"
    );
    conn.query_row(&sql, params![source_id], map_source_row)
        .optional()
        .map_err(AppError::from)
}

pub fn set_source_consent(
    conn: &Connection,
    source_id: i64,
    mode: SourceCollectionMode,
    promote_manual_to_browser: bool,
) -> AppResult<Source> {
    let existing = get_source_by_id(conn, source_id)?
        .ok_or_else(|| AppError::Browser("未找到指定数据源".into()))?;
    let enabled_int = if mode == SourceCollectionMode::Paused {
        0i64
    } else {
        1i64
    };
    let next_source_type = if promote_manual_to_browser && existing.source_type == "manual" {
        "browser"
    } else {
        existing.source_type.as_str()
    };

    conn.execute(
        "UPDATE sources SET enabled = ?1, source_type = ?2 WHERE id = ?3",
        params![enabled_int, next_source_type, source_id],
    )?;

    let now_ms = jiff::Timestamp::now().as_millisecond();
    conn.execute(
        r#"
        INSERT INTO source_consents (
            source_id, collection_mode, consent_rev, needs_reconsent, updated_at
        ) VALUES (?1, ?2, 1, 0, ?3)
        ON CONFLICT(source_id) DO UPDATE SET
            collection_mode = excluded.collection_mode,
            consent_rev = source_consents.consent_rev + 1,
            needs_reconsent = 0,
            updated_at = excluded.updated_at
        "#,
        params![source_id, mode.as_str(), now_ms],
    )?;

    get_source_by_id(conn, source_id)?.ok_or_else(|| AppError::Browser("未找到指定数据源".into()))
}

pub fn verify_source_consent_for_purpose(
    conn: &Connection,
    expected: &Source,
    purpose: CollectionPurpose,
) -> AppResult<Source> {
    let current = get_source_by_id(conn, expected.id)?
        .ok_or_else(|| AppError::ConsentRevoked("来源已不存在，已中止采集".into()))?;
    if current.browser != expected.browser
        || current.profile != expected.profile
        || current.history_path != expected.history_path
    {
        return Err(AppError::ConsentRevoked(
            "来源身份已变更，已中止采集".into(),
        ));
    }
    if current.consent_rev != expected.consent_rev {
        return Err(AppError::ConsentRevoked(
            "来源授权版本已变更，旧采集任务已中止".into(),
        ));
    }
    current.require_purpose(purpose)?;
    Ok(current)
}

pub fn verify_explicit_import_source(conn: &Connection, expected: &Source) -> AppResult<Source> {
    let current = get_source_by_id(conn, expected.id)?
        .ok_or_else(|| AppError::ConsentRevoked("来源已不存在，已中止导入".into()))?;
    if current.browser != expected.browser
        || current.profile != expected.profile
        || current.history_path != expected.history_path
    {
        return Err(AppError::ConsentRevoked(
            "来源身份已变更，已中止导入".into(),
        ));
    }
    if current.consent_rev != expected.consent_rev {
        return Err(AppError::ConsentRevoked(
            "来源授权版本已变更，旧导入任务已中止".into(),
        ));
    }
    Ok(current)
}

pub fn update_source_sync(
    conn: &Connection,
    source_id: i64,
    last_visit_id: i64,
    last_visit_time: i64,
    last_sync_at: i64,
    db_fingerprint: Option<&str>,
) -> AppResult<()> {
    update_source_sync_with_reset(
        conn,
        source_id,
        last_visit_id,
        last_visit_time,
        last_sync_at,
        db_fingerprint,
        false,
    )
}

pub fn update_source_sync_with_reset(
    conn: &Connection,
    source_id: i64,
    last_visit_id: i64,
    last_visit_time: i64,
    last_sync_at: i64,
    db_fingerprint: Option<&str>,
    reset_visit_id: bool,
) -> AppResult<()> {
    if reset_visit_id {
        conn.execute(
            r#"
            UPDATE sources
            SET last_visit_id = ?1,
                last_visit_time = ?2,
                last_sync_at = ?3,
                db_fingerprint = COALESCE(?5, db_fingerprint)
            WHERE id = ?4
            "#,
            params![
                last_visit_id,
                last_visit_time,
                last_sync_at,
                source_id,
                db_fingerprint
            ],
        )?;
    } else {
        conn.execute(
            r#"
            UPDATE sources
            SET last_visit_id = MAX(last_visit_id, ?1),
                last_visit_time = MAX(last_visit_time, ?2),
                last_sync_at = ?3,
                db_fingerprint = COALESCE(?5, db_fingerprint)
            WHERE id = ?4
            "#,
            params![
                last_visit_id,
                last_visit_time,
                last_sync_at,
                source_id,
                db_fingerprint
            ],
        )?;
    }
    Ok(())
}

/// Ensures a `source_state` row exists for `source_id` with a stable UUID and returns it.
pub fn ensure_source_state(conn: &Connection, source_id: i64) -> AppResult<SourceState> {
    if let Some(existing) = get_source_state(conn, source_id)? {
        return Ok(existing);
    }
    let source = get_source_by_id(conn, source_id)?
        .ok_or_else(|| AppError::Browser("未找到指定数据源".into()))?;
    let source_uuid = Uuid::new_v4().to_string();
    let initial_status = if source.last_sync_at.is_some() {
        "synced"
    } else if !source.enabled || source.collection_mode == SourceCollectionMode::Paused {
        "paused"
    } else {
        "unchecked"
    };
    conn.execute(
        r#"
        INSERT OR IGNORE INTO source_state (
            source_id, source_uuid, epoch, high_id, high_time, checked_at,
            last_status, consent_rev
        ) VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7)
        "#,
        params![
            source_id,
            source_uuid,
            source.last_visit_id,
            source.last_visit_time,
            source.last_sync_at,
            initial_status,
            source.consent_rev.max(1)
        ],
    )?;
    get_source_state(conn, source_id)?
        .ok_or_else(|| AppError::System("初始化数据源身份状态失败".into()))
}

pub fn get_source_state(conn: &Connection, source_id: i64) -> AppResult<Option<SourceState>> {
    conn.query_row(
        r#"
        SELECT source_id, source_uuid, epoch, high_id, high_time,
               checked_at, reconciled_at, reconcile_cursor_id,
               last_status, last_error,
               last_read_count, last_inserted_count, last_duplicate_count,
               last_excluded_count, last_invalid_count, last_quarantined_count,
               consent_rev
        FROM source_state
        WHERE source_id = ?1
        "#,
        params![source_id],
        |r| {
            Ok(SourceState {
                source_id: r.get(0)?,
                source_uuid: r.get(1)?,
                epoch: r.get(2)?,
                high_id: r.get(3)?,
                high_time: r.get(4)?,
                checked_at: r.get(5)?,
                reconciled_at: r.get(6)?,
                reconcile_cursor_id: r.get(7)?,
                last_status: r.get(8)?,
                last_error: r.get(9)?,
                last_read_count: r.get::<_, i64>(10)?.max(0) as u32,
                last_inserted_count: r.get::<_, i64>(11)?.max(0) as u32,
                last_duplicate_count: r.get::<_, i64>(12)?.max(0) as u32,
                last_excluded_count: r.get::<_, i64>(13)?.max(0) as u32,
                last_invalid_count: r.get::<_, i64>(14)?.max(0) as u32,
                last_quarantined_count: r.get::<_, i64>(15)?.max(0) as u32,
                consent_rev: r.get(16)?,
            })
        },
    )
    .optional()
    .map_err(AppError::from)
}

/// Relocates an existing source to a new filesystem path while preserving its `source_id`,
/// `source_uuid`, `epoch`, visit history, and `visit_exclusions` (T21).
pub fn migrate_source_path(
    conn: &Connection,
    source_id: i64,
    new_history_path: &str,
) -> AppResult<Source> {
    let trimmed = new_history_path.trim();
    if trimmed.is_empty() {
        return Err(AppError::Browser("新的历史文件路径不能为空".into()));
    }
    let _ = ensure_source_state(conn, source_id)?;
    conn.execute(
        "UPDATE sources SET history_path = ?1 WHERE id = ?2",
        params![trimmed, source_id],
    )?;
    get_source_by_id(conn, source_id)?.ok_or_else(|| AppError::Browser("未找到指定数据源".into()))
}

/// Finds an existing source matching `(browser, profile, db_fingerprint)` so a relocated
/// browser profile reuses the same identity and exclusions instead of duplicating.
pub fn find_relocated_source_by_fingerprint(
    conn: &Connection,
    browser: &str,
    profile: &str,
    db_fingerprint: &str,
) -> AppResult<Option<Source>> {
    if db_fingerprint.trim().is_empty() {
        return Ok(None);
    }
    let sql = format!(
        "SELECT {SOURCE_SELECT_COLUMNS}
         FROM sources s
         LEFT JOIN source_consents sc ON sc.source_id = s.id
         WHERE s.browser = ?1 AND s.profile = ?2 AND s.db_fingerprint = ?3
         ORDER BY s.id ASC
         LIMIT 1"
    );
    conn.query_row(
        &sql,
        params![browser, profile, db_fingerprint],
        map_source_row,
    )
    .optional()
    .map_err(AppError::from)
}

#[allow(clippy::too_many_arguments)]
pub fn update_source_state_after_sync(
    conn: &Connection,
    source_id: i64,
    epoch: i64,
    high_id: i64,
    high_time: i64,
    checked_at: i64,
    reset_watermarks: bool,
    status: &str,
    read_count: u32,
    inserted_count: u32,
    duplicate_count: u32,
    excluded_count: u32,
    invalid_count: u32,
    quarantined_count: u32,
    consent_rev: i64,
) -> AppResult<()> {
    let _ = ensure_source_state(conn, source_id)?;
    if reset_watermarks {
        conn.execute(
            r#"
            UPDATE source_state
            SET epoch = ?2,
                high_id = ?3,
                high_time = ?4,
                checked_at = ?5,
                last_status = ?6,
                last_error = NULL,
                last_read_count = ?7,
                last_inserted_count = ?8,
                last_duplicate_count = ?9,
                last_excluded_count = ?10,
                last_invalid_count = ?11,
                last_quarantined_count = ?12,
                consent_rev = ?13
            WHERE source_id = ?1
            "#,
            params![
                source_id,
                epoch,
                high_id,
                high_time,
                checked_at,
                status,
                read_count as i64,
                inserted_count as i64,
                duplicate_count as i64,
                excluded_count as i64,
                invalid_count as i64,
                quarantined_count as i64,
                consent_rev
            ],
        )?;
    } else {
        conn.execute(
            r#"
            UPDATE source_state
            SET epoch = ?2,
                high_id = MAX(high_id, ?3),
                high_time = MAX(high_time, ?4),
                checked_at = ?5,
                last_status = ?6,
                last_error = NULL,
                last_read_count = ?7,
                last_inserted_count = ?8,
                last_duplicate_count = ?9,
                last_excluded_count = ?10,
                last_invalid_count = ?11,
                last_quarantined_count = ?12,
                consent_rev = ?13
            WHERE source_id = ?1
            "#,
            params![
                source_id,
                epoch,
                high_id,
                high_time,
                checked_at,
                status,
                read_count as i64,
                inserted_count as i64,
                duplicate_count as i64,
                excluded_count as i64,
                invalid_count as i64,
                quarantined_count as i64,
                consent_rev
            ],
        )?;
    }
    Ok(())
}

pub fn record_source_sync_failure(
    conn: &Connection,
    source_id: i64,
    checked_at: i64,
    error_message: &str,
) -> AppResult<()> {
    let _ = ensure_source_state(conn, source_id)?;
    let sanitized = crate::diagnostics::sanitize_log_text(error_message);
    conn.execute(
        r#"
        UPDATE source_state
        SET checked_at = ?2,
            last_status = 'failed',
            last_error = ?3
        WHERE source_id = ?1
        "#,
        params![source_id, checked_at, sanitized],
    )?;
    Ok(())
}

pub fn record_source_no_change(
    conn: &Connection,
    source_id: i64,
    checked_at: i64,
) -> AppResult<()> {
    let _ = ensure_source_state(conn, source_id)?;
    conn.execute(
        r#"
        UPDATE source_state
        SET checked_at = ?2,
            last_status = 'no_change',
            last_error = NULL
        WHERE source_id = ?1
        "#,
        params![source_id, checked_at],
    )?;
    Ok(())
}

pub fn update_source_reconcile_progress(
    conn: &Connection,
    source_id: i64,
    next_cursor_id: i64,
    reconciled_at: Option<i64>,
) -> AppResult<()> {
    let _ = ensure_source_state(conn, source_id)?;
    conn.execute(
        r#"
        UPDATE source_state
        SET reconcile_cursor_id = ?2,
            reconciled_at = COALESCE(?3, reconciled_at)
        WHERE source_id = ?1
        "#,
        params![source_id, next_cursor_id, reconciled_at],
    )?;
    Ok(())
}

/// Builds the full Source Health Center report (T23), distinguishing `unchecked`, `no_change`,
/// `synced`, `partial_success`, `paused`, `needs_reconsent`, and `failed`.
pub fn list_source_health_items(conn: &Connection) -> AppResult<Vec<SourceHealthItem>> {
    let sources = list_sources(conn)?;
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let mut items = Vec::with_capacity(sources.len());

    for src in sources {
        let state = ensure_source_state(conn, src.id)?;
        let (total_visits, earliest_visit_time, latest_visit_time): (
            i64,
            Option<i64>,
            Option<i64>,
        ) = conn.query_row(
            "SELECT COUNT(*), MIN(visit_time), MAX(visit_time) FROM visits WHERE source_id = ?1",
            params![src.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let quarantined_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM quarantined_events WHERE source_id = ?1",
            params![src.id],
            |r| r.get(0),
        )?;
        let total_exclusions: i64 = conn.query_row(
            "SELECT COUNT(*) FROM visit_exclusions WHERE source_id = ?1 OR source_uuid = ?2",
            params![src.id, &state.source_uuid],
            |r| r.get(0),
        )?;

        let health_status = if src.needs_reconsent {
            "needs_reconsent".to_string()
        } else if !src.enabled || src.collection_mode == SourceCollectionMode::Paused {
            "paused".to_string()
        } else if state.last_status == "failed" {
            "failed".to_string()
        } else if state.checked_at.is_none() && src.last_sync_at.is_none() {
            "unchecked".to_string()
        } else if state.last_status == "no_change" {
            "no_change".to_string()
        } else if state.last_invalid_count > 0 || state.last_quarantined_count > 0 {
            "partial_success".to_string()
        } else {
            "synced".to_string()
        };

        let lag_ms = state
            .checked_at
            .or(src.last_sync_at)
            .map(|ts| now_ms.saturating_sub(ts).max(0));

        items.push(SourceHealthItem {
            source_id: src.id,
            source_uuid: state.source_uuid,
            browser: src.browser,
            profile: src.profile,
            source_type: src.source_type,
            history_path: src.history_path,
            enabled: src.enabled,
            collection_mode: src.collection_mode,
            consent_rev: src.consent_rev,
            needs_reconsent: src.needs_reconsent,
            epoch: state.epoch,
            high_id: state.high_id.max(src.last_visit_id),
            high_time: state.high_time.max(src.last_visit_time),
            total_visits: total_visits.max(0) as u64,
            earliest_visit_time,
            latest_visit_time,
            checked_at: state.checked_at,
            last_sync_at: src.last_sync_at,
            reconciled_at: state.reconciled_at,
            reconcile_cursor_id: state.reconcile_cursor_id,
            health_status,
            last_error: state.last_error,
            last_read_count: state.last_read_count,
            last_inserted_count: state.last_inserted_count,
            last_duplicate_count: state.last_duplicate_count,
            last_excluded_count: state.last_excluded_count,
            last_invalid_count: state.last_invalid_count,
            quarantined_count: quarantined_count.max(0) as u64,
            total_exclusions: total_exclusions.max(0) as u64,
            lag_ms,
        });
    }

    Ok(items)
}
