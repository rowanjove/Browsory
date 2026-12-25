//! T50 Local Knowledge Organization: rule-baseline + explainable lexical topic suggestions
//! with explicit accept / reject / revert workflow that NEVER overwrites user-authored tags.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::ai::topics::DEFAULT_TOPICS;
use crate::database::repository::{is_url_excluded_for_ai, is_url_hidden};
use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopicSuggestionItem {
    pub id: i64,
    pub url_id: i64,
    pub url: String,
    pub title: String,
    pub domain: String,
    pub topic_name: String,
    pub reason: String,
    pub confidence: f64,
    pub status: String,
    pub applied_tag_id: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Evaluates rule-baseline + keyword clustering against a single page, returning
/// `(topic_name, explainable_reason, confidence)` when a deterministic match exists.
pub fn classify_page_explainable(
    domain: &str,
    title: &str,
    url: &str,
) -> Option<(String, String, f64)> {
    let domain_l = domain.to_ascii_lowercase();
    let title_l = title.to_ascii_lowercase();
    let url_l = url.to_ascii_lowercase();

    let mut best: Option<(String, String, f64)> = None;
    for def in DEFAULT_TOPICS {
        let mut matched_domains = Vec::new();
        let mut matched_keywords = Vec::new();

        for dk in def.domain_keywords {
            if domain_l == *dk || domain_l.ends_with(&format!(".{dk}")) {
                matched_domains.push(*dk);
            }
        }
        for tk in def.title_keywords {
            if title_l.contains(tk) || url_l.contains(tk) {
                matched_keywords.push(*tk);
            }
        }

        if matched_domains.is_empty() && matched_keywords.is_empty() {
            continue;
        }

        let mut score = 0.0f64;
        if !matched_domains.is_empty() {
            score += 0.65;
        }
        score += (matched_keywords.len().min(3) as f64) * 0.15;
        score = score.min(0.98);

        let mut reasons = Vec::new();
        if !matched_domains.is_empty() {
            reasons.push(format!("域名匹配: {}", matched_domains.join(", ")));
        }
        if !matched_keywords.is_empty() {
            reasons.push(format!("关键词匹配: {}", matched_keywords.join(", ")));
        }
        let reason = reasons.join("；");

        if best.as_ref().map(|b| score > b.2).unwrap_or(true) {
            best = Some((def.name.to_string(), reason, score));
        }
    }
    best
}

/// Generates explainable pending topic suggestions locally without touching user `url_tags`.
/// Hidden/private/deleted (0-visit) URLs are strictly excluded.
pub fn generate_topic_suggestions(
    conn: &mut Connection,
    limit: usize,
) -> AppResult<Vec<TopicSuggestionItem>> {
    let cap = limit.clamp(1, 500) as i64;
    let active_rules = crate::database::repository::get_active_privacy_rules(conn)?;
    let mut conditions = vec!["EXISTS (SELECT 1 FROM visits v WHERE v.url_id = u.id)".to_string()];
    let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    crate::database::repository::build_ai_rule_conditions(
        &active_rules,
        "u.domain",
        "u.url",
        &mut conditions,
        &mut param_values,
    );
    param_values.push(Box::new(cap));
    let sql = format!(
        "SELECT u.id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, '')
         FROM urls u
         WHERE {}
         ORDER BY u.id DESC
         LIMIT ?",
        conditions.join(" AND ")
    );
    let mut candidates = Vec::new();
    {
        let mut stmt = conn.prepare(&sql)?;
        let params_ref: Vec<&dyn rusqlite::ToSql> =
            param_values.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(params_ref.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for r in rows {
            candidates.push(r?);
        }
    }

    let now = jiff::Timestamp::now().as_millisecond();
    let tx = conn.transaction()?;
    for (url_id, url, title, domain) in candidates {
        if is_url_hidden(&tx, &domain, &url)? || is_url_excluded_for_ai(&tx, &domain, &url)? {
            continue;
        }
        let Some((topic_name, reason, confidence)) =
            classify_page_explainable(&domain, &title, &url)
        else {
            continue;
        };
        // Never overwrite rejected/accepted/reverted user decisions
        tx.execute(
            "INSERT OR IGNORE INTO topic_suggestions(
                url_id, topic_name, reason, confidence, status, applied_tag_id, created_at, updated_at
             ) VALUES(?1, ?2, ?3, ?4, 'pending', NULL, ?5, ?5)",
            params![url_id, &topic_name, &reason, confidence, now],
        )?;
    }
    tx.commit()?;

    list_topic_suggestions(conn, Some("pending"), limit)
}

pub fn list_topic_suggestions(
    conn: &Connection,
    status: Option<&str>,
    limit: usize,
) -> AppResult<Vec<TopicSuggestionItem>> {
    let cap = limit.clamp(1, 500) as i64;
    let active_rules = crate::database::repository::get_active_privacy_rules(conn)?;
    let mut conditions = vec!["EXISTS (SELECT 1 FROM visits v WHERE v.url_id = u.id)".to_string()];
    let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(st) = status {
        conditions.push("ts.status = ?".to_string());
        param_values.push(Box::new(st.to_string()));
    }
    crate::database::repository::build_hidden_rule_conditions(
        &active_rules,
        "u.domain",
        "u.url",
        &mut conditions,
        &mut param_values,
    );
    param_values.push(Box::new(cap));
    let order_sql = if status.is_some() {
        "ORDER BY ts.confidence DESC, ts.id DESC"
    } else {
        "ORDER BY ts.updated_at DESC, ts.id DESC"
    };
    let sql = format!(
        "SELECT ts.id, ts.url_id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''),
                ts.topic_name, ts.reason, ts.confidence, ts.status, ts.applied_tag_id,
                ts.created_at, ts.updated_at
         FROM topic_suggestions ts
         JOIN urls u ON u.id = ts.url_id
         WHERE {}
         {order_sql}
         LIMIT ?",
        conditions.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::ToSql> = param_values.iter().map(|b| b.as_ref()).collect();

    let mut out = Vec::new();
    let rows = stmt.query_map(params_ref.as_slice(), |r| {
        Ok(TopicSuggestionItem {
            id: r.get(0)?,
            url_id: r.get(1)?,
            url: r.get(2)?,
            title: r.get(3)?,
            domain: r.get(4)?,
            topic_name: r.get(5)?,
            reason: r.get(6)?,
            confidence: r.get(7)?,
            status: r.get(8)?,
            applied_tag_id: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
        })
    })?;
    for r in rows {
        let item = r?;
        if !is_url_hidden(conn, &item.domain, &item.url)? {
            out.push(item);
        }
    }
    Ok(out)
}

/// Applies user decision ("accept" | "reject" | "revert") on a topic suggestion.
/// Accepting adds a tag link ONLY if not already present (tracks `applied_tag_id` only when
/// newly created by this suggestion so `revert` NEVER deletes a tag the user already owned!).
pub fn respond_topic_suggestion(
    conn: &mut Connection,
    suggestion_id: i64,
    decision: &str,
) -> AppResult<TopicSuggestionItem> {
    let tx = conn.transaction()?;
    type SuggestionRow = (i64, String, String, Option<i64>, Option<i64>);
    let row: Option<SuggestionRow> = tx
        .query_row(
            "SELECT url_id, topic_name, status, applied_tag_id, applied_link_revision
             FROM topic_suggestions WHERE id = ?1",
            params![suggestion_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((url_id, topic_name, old_status, applied_tag_id, applied_link_revision)) = row else {
        return Err(AppError::Other("主题建议不存在".into()));
    };
    let url_meta: Option<(String, String, bool)> = tx
        .query_row(
            "SELECT u.url, COALESCE(u.domain, ''), EXISTS(SELECT 1 FROM visits v WHERE v.url_id = u.id)
             FROM urls u WHERE u.id = ?1",
            params![url_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((url, domain, has_visits)) = url_meta else {
        return Err(AppError::Other("关联页面不存在".into()));
    };
    if !has_visits || is_url_hidden(&tx, &domain, &url)? {
        return Err(AppError::Security(
            "关联页面已删除或隐藏，拒绝操作主题建议".into(),
        ));
    }

    let now = jiff::Timestamp::now().as_millisecond();
    match decision {
        "accept" => {
            // Idempotent when already accepted.
            if old_status != "accepted" {
                let tag_id: i64 = match tx
                    .query_row(
                        "SELECT id FROM tags WHERE name = ?1",
                        params![&topic_name],
                        |r| r.get(0),
                    )
                    .optional()?
                {
                    Some(id) => id,
                    None => {
                        tx.execute(
                            "INSERT INTO tags(name, color, created_at) VALUES(?1, '#3b82f6', ?2)",
                            params![&topic_name, now],
                        )?;
                        tx.last_insert_rowid()
                    }
                };
                let already_tagged: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM url_tags WHERE url_id = ?1 AND tag_id = ?2",
                    params![url_id, tag_id],
                    |r| r.get(0),
                )?;
                let (tracked_tag_id, tracked_rev) = if already_tagged == 0 {
                    tx.execute(
                        "INSERT INTO url_tags(url_id, tag_id, created_at, origin, origin_suggestion_id, link_revision)
                         VALUES(?1, ?2, ?3, 'suggestion', ?4, 1)",
                        params![url_id, tag_id, now, suggestion_id],
                    )?;
                    (Some(tag_id), Some(1i64))
                } else {
                    // User already had this tag -> do NOT take ownership so revert won't erase it.
                    (None, None)
                };
                tx.execute(
                    "UPDATE topic_suggestions
                     SET status = 'accepted', applied_tag_id = ?1, applied_link_revision = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![tracked_tag_id, tracked_rev, now, suggestion_id],
                )?;
            }
        }
        "reject" => {
            if old_status == "accepted" {
                return Err(AppError::Parse(
                    "已采纳的主题建议不能直接拒绝，请先撤销".into(),
                ));
            }
            if old_status != "rejected" {
                tx.execute(
                    "UPDATE topic_suggestions
                     SET status = 'rejected', applied_tag_id = NULL, applied_link_revision = NULL, updated_at = ?1
                     WHERE id = ?2",
                    params![now, suggestion_id],
                )?;
            }
        }
        "revert" => {
            if old_status == "pending" || old_status == "rejected" {
                return Err(AppError::Parse("仅已采纳的主题建议允许撤销".into()));
            }
            if old_status == "accepted" {
                if let (Some(tid), Some(rev)) = (applied_tag_id, applied_link_revision) {
                    tx.execute(
                        "DELETE FROM url_tags
                         WHERE url_id = ?1
                           AND tag_id = ?2
                           AND origin = 'suggestion'
                           AND origin_suggestion_id = ?3
                           AND link_revision = ?4",
                        params![url_id, tid, suggestion_id, rev],
                    )?;
                }
                tx.execute(
                    "UPDATE topic_suggestions
                     SET status = 'reverted', applied_tag_id = NULL, applied_link_revision = NULL, updated_at = ?1
                     WHERE id = ?2",
                    params![now, suggestion_id],
                )?;
            }
        }
        other => {
            return Err(AppError::Parse(format!("不支持的建议决策: {other}")));
        }
    }
    tx.commit()?;

    let updated = conn.query_row(
        "SELECT ts.id, ts.url_id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''),
                    ts.topic_name, ts.reason, ts.confidence, ts.status, ts.applied_tag_id,
                    ts.created_at, ts.updated_at
             FROM topic_suggestions ts
             JOIN urls u ON u.id = ts.url_id
             WHERE ts.id = ?1",
        params![suggestion_id],
        |r| {
            Ok(TopicSuggestionItem {
                id: r.get(0)?,
                url_id: r.get(1)?,
                url: r.get(2)?,
                title: r.get(3)?,
                domain: r.get(4)?,
                topic_name: r.get(5)?,
                reason: r.get(6)?,
                confidence: r.get(7)?,
                status: r.get(8)?,
                applied_tag_id: r.get(9)?,
                created_at: r.get(10)?,
                updated_at: r.get(11)?,
            })
        },
    )?;
    Ok(updated)
}
