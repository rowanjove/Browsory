//! T52 Semantic Retrieval v2: model-fingerprinted, content-deduplicated embeddings
//! (`embedding_vectors_v2`), cancellable batch indexing, bounded cosine candidate scoring,
//! Reciprocal Rank Fusion (RRF) with `search_v2`, and explicit lexical fallback.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ai::embedding::{bytes_to_floats, cosine_similarity, floats_to_bytes, rrf_score};
use crate::ai::privacy::sanitize_prompt_for_ai;
use crate::database::repository::{
    get_privacy_policy_revision, is_url_excluded_for_ai, is_url_hidden,
};
use crate::error::{AppError, AppResult};
use crate::history::health::is_non_public_url;
use crate::search::{search_v2, SearchV2Request};

pub const REDACTION_VERSION: &str = "g5-redaction-v1";
pub const MAX_SEMANTIC_CANDIDATE_SCAN: usize = 4_000;
pub const MAX_EMBEDDING_TEXT_CHARS: usize = 1_200;
const SEMANTIC_MIN_COSINE: f32 = 0.15;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticIndexStatus {
    pub model_fingerprint_prefix: String,
    pub endpoint_host: String,
    pub model: String,
    pub redaction_version: String,
    pub active_dimension: Option<i64>,
    pub total_eligible_urls: i64,
    pub indexed_current_fingerprint: i64,
    pub stale_fingerprint_vectors: i64,
    pub pending_urls: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticBatchIndexReport {
    pub model_fingerprint: String,
    pub indexed_count: usize,
    pub skipped_unchanged_count: usize,
    pub skipped_sensitive_count: usize,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSearchItem {
    pub url_id: i64,
    pub visit_id: i64,
    pub url: String,
    pub title: String,
    pub domain: String,
    pub visit_time: i64,
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    pub cosine_similarity: Option<f64>,
    pub rrf_score: f64,
    pub match_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSearchResponse {
    pub items: Vec<SemanticSearchItem>,
    pub model_fingerprint: String,
    pub semantic_used: bool,
    pub degraded_to_lexical: bool,
    pub degradation_reason: Option<String>,
    pub policy_revision: i64,
    #[serde(default)]
    pub scanned_vector_count: usize,
    #[serde(default)]
    pub semantic_hit_count: usize,
}

#[derive(Debug, Clone)]
pub struct PendingEmbeddingCandidate {
    pub url_id: i64,
    pub text_sha256: String,
    pub redacted_text: String,
}

fn normalize_endpoint_id(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let path = parsed.path().trim_end_matches('/');
        format!("{}://{host}{port}{path}", parsed.scheme())
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub fn endpoint_display_host(base_url: &str) -> String {
    let trimmed = base_url.trim();
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let host = parsed.host_str().unwrap_or("");
        if let Some(port) = parsed.port() {
            format!("{host}:{port}")
        } else {
            host.to_string()
        }
    } else {
        String::new()
    }
}

/// Computes the deterministic prefix binding endpoint + model + redaction version.
pub fn compute_model_fingerprint_prefix(
    base_url: &str,
    model: &str,
    redaction_version: &str,
) -> String {
    let norm = normalize_endpoint_id(base_url);
    let mut hasher = Sha256::new();
    hasher.update(norm.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(model.trim().as_bytes());
    hasher.update(b"\x1f");
    hasher.update(redaction_version.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("fp1:{}", &digest[..24])
}

/// Computes the full model fingerprint binding endpoint + model + redaction version + vector dimension.
/// Changing any of these invalidates prior vectors and prevents cross-model/cross-dimension mixing.
pub fn compute_model_fingerprint(
    base_url: &str,
    model: &str,
    dimension: usize,
    redaction_version: &str,
) -> String {
    let prefix = compute_model_fingerprint_prefix(base_url, model, redaction_version);
    format!("{prefix}:d{dimension}")
}

pub fn compute_text_sha256(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

fn strip_url_query_fragment_for_embedding(raw: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw) {
        if matches!(parsed.scheme(), "http" | "https") {
            let host = parsed.host_str().unwrap_or("");
            let path: String = parsed.path().chars().take(120).collect();
            return format!("{host}{path}");
        }
    }
    String::new()
}

pub fn build_redacted_embedding_text(
    title: &str,
    domain: &str,
    url: &str,
    body: Option<&str>,
    is_local: bool,
) -> String {
    let safe_url = strip_url_query_fragment_for_embedding(url);
    let mut combined = String::new();
    if !title.trim().is_empty() {
        combined.push_str(title.trim());
        combined.push(' ');
    }
    if !domain.trim().is_empty() {
        combined.push_str(domain.trim());
        combined.push(' ');
    }
    if !safe_url.is_empty() {
        combined.push_str(&safe_url);
    }
    if let Some(b) = body {
        let trimmed_b = b.trim();
        if !trimmed_b.is_empty() {
            combined.push('\n');
            combined.push_str(trimmed_b);
        }
    }
    let sanitized = sanitize_prompt_for_ai(&combined, is_local);
    if sanitized.chars().count() > MAX_EMBEDDING_TEXT_CHARS {
        sanitized.chars().take(MAX_EMBEDDING_TEXT_CHARS).collect()
    } else {
        sanitized
    }
}

pub fn get_semantic_index_status(
    conn: &Connection,
    base_url: &str,
    model: &str,
) -> AppResult<SemanticIndexStatus> {
    let prefix = compute_model_fingerprint_prefix(base_url, model, REDACTION_VERSION);
    let like_pattern = format!("{prefix}:d%");

    let mut total_eligible_urls = 0i64;
    let mut eligible_ids = HashSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT u.id, u.url, COALESCE(u.domain, '')
             FROM urls u
             WHERE EXISTS (SELECT 1 FROM visits v WHERE v.url_id = u.id)",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (url_id, url, domain) = row?;
            if is_url_hidden(conn, &domain, &url)?
                || is_url_excluded_for_ai(conn, &domain, &url)?
                || is_non_public_url(&url)
            {
                continue;
            }
            total_eligible_urls += 1;
            eligible_ids.insert(url_id);
        }
    }

    let mut indexed_current_fingerprint = 0i64;
    let mut stale_fingerprint_vectors = 0i64;
    let mut active_dimension: Option<i64> = None;
    {
        let mut stmt =
            conn.prepare("SELECT url_id, model_fingerprint, dimension FROM embedding_vectors_v2")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (url_id, fp, dim) = row?;
            if fp.starts_with(&format!("{prefix}:d")) && eligible_ids.contains(&url_id) {
                indexed_current_fingerprint += 1;
                if active_dimension.is_none() {
                    active_dimension = Some(dim);
                }
            } else {
                stale_fingerprint_vectors += 1;
            }
        }
    }

    let _ = like_pattern;
    let pending_urls = (total_eligible_urls - indexed_current_fingerprint).max(0);
    Ok(SemanticIndexStatus {
        model_fingerprint_prefix: prefix,
        endpoint_host: endpoint_display_host(base_url),
        model: model.trim().to_string(),
        redaction_version: REDACTION_VERSION.to_string(),
        active_dimension,
        total_eligible_urls,
        indexed_current_fingerprint,
        stale_fingerprint_vectors,
        pending_urls,
    })
}

/// Collects up to `limit` public, non-hidden, visited URLs whose redacted content SHA-256 is not
/// yet indexed under the current `(endpoint, model, redaction_version)` fingerprint prefix.
pub fn collect_pending_embedding_candidates(
    conn: &Connection,
    base_url: &str,
    model: &str,
    is_local: bool,
    limit: usize,
) -> AppResult<(i64, Vec<PendingEmbeddingCandidate>, usize, usize)> {
    let policy_rev = get_privacy_policy_revision(conn)?;
    let prefix = compute_model_fingerprint_prefix(base_url, model, REDACTION_VERSION);
    let prefix_match = format!("{prefix}:d%");
    let cap = limit.clamp(1, 100);

    let mut existing_hashes: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT url_id, text_sha256
             FROM embedding_vectors_v2
             WHERE model_fingerprint LIKE ?1",
        )?;
        let rows = stmt.query_map(params![&prefix_match], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (uid, sha) = row?;
            existing_hashes.insert(uid, sha);
        }
    }

    let mut candidates = Vec::new();
    let mut skipped_unchanged = 0usize;
    let mut skipped_sensitive = 0usize;

    let mut stmt = conn.prepare(
        "SELECT u.id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''),
                COALESCE(
                    (SELECT dv.plain_text FROM documents d
                     JOIN document_versions dv ON dv.id = d.current_version_id
                     WHERE d.url_id = u.id LIMIT 1),
                    (SELECT pc.plain_text FROM page_contents pc WHERE pc.url_id = u.id LIMIT 1),
                    (SELECT oa.markdown_content FROM offline_archives oa WHERE oa.url_id = u.id LIMIT 1)
                )
         FROM urls u
         WHERE EXISTS (SELECT 1 FROM visits v WHERE v.url_id = u.id)
         ORDER BY u.id DESC
         LIMIT ?1",
    )?;
    let scan_cap = (cap * 8).min(2_000) as i64;
    let rows = stmt.query_map(params![scan_cap], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    })?;

    for row in rows {
        if candidates.len() >= cap {
            break;
        }
        let (url_id, url, title, domain, body) = row?;
        if is_url_hidden(conn, &domain, &url)?
            || is_url_excluded_for_ai(conn, &domain, &url)?
            || is_non_public_url(&url)
        {
            skipped_sensitive += 1;
            continue;
        }
        let redacted_text =
            build_redacted_embedding_text(&title, &domain, &url, body.as_deref(), is_local);
        if redacted_text.trim().is_empty() {
            continue;
        }
        let text_sha256 = compute_text_sha256(&redacted_text);
        if existing_hashes.get(&url_id).map(String::as_str) == Some(text_sha256.as_str()) {
            skipped_unchanged += 1;
            continue;
        }
        candidates.push(PendingEmbeddingCandidate {
            url_id,
            text_sha256,
            redacted_text,
        });
    }

    Ok((policy_rev, candidates, skipped_unchanged, skipped_sensitive))
}

/// Persists model-fingerprinted embeddings into `embedding_vectors_v2` after re-checking policy
/// revision, live visit existence, privacy rules, and optional cancellation flag.
pub fn save_embedding_vectors_v2(
    conn: &mut Connection,
    expected_policy_rev: i64,
    base_url: &str,
    model: &str,
    records: &[(i64, String, Vec<f32>)],
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<(String, usize, bool)> {
    let current_rev = get_privacy_policy_revision(conn)?;
    if current_rev != expected_policy_rev {
        return Err(AppError::Security(
            "隐私规则或删除记录在向量生成期间变更，已作废在途向量落库".into(),
        ));
    }

    let first_dim = records.first().map(|r| r.2.len()).unwrap_or(0);
    let fingerprint = if first_dim > 0 {
        compute_model_fingerprint(base_url, model, first_dim, REDACTION_VERSION)
    } else {
        compute_model_fingerprint_prefix(base_url, model, REDACTION_VERSION)
    };

    let now = jiff::Timestamp::now().as_millisecond();
    let tx = conn.transaction()?;
    let mut saved = 0usize;
    let mut cancelled = false;

    for (url_id, text_sha256, vector) in records {
        if cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            cancelled = true;
            break;
        }
        if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) {
            continue;
        }
        let meta: Option<(String, String, bool)> = tx
            .query_row(
                "SELECT url, COALESCE(domain, ''), EXISTS(SELECT 1 FROM visits WHERE url_id = urls.id)
                 FROM urls WHERE id = ?1",
                params![url_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((url, domain, has_visits)) = meta else {
            continue;
        };
        if !has_visits
            || is_url_hidden(&tx, &domain, &url)?
            || is_url_excluded_for_ai(&tx, &domain, &url)?
            || is_non_public_url(&url)
        {
            continue;
        }

        let item_fp = compute_model_fingerprint(base_url, model, vector.len(), REDACTION_VERSION);
        let blob = floats_to_bytes(vector);
        tx.execute(
            "INSERT INTO embedding_vectors_v2(url_id, model_fingerprint, text_sha256, dimension, vector_blob, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(url_id, model_fingerprint) DO UPDATE SET
               text_sha256 = excluded.text_sha256,
               dimension = excluded.dimension,
               vector_blob = excluded.vector_blob,
               updated_at = excluded.updated_at",
            params![url_id, &item_fp, text_sha256, vector.len() as i64, &blob, now],
        )?;
        saved += 1;
    }

    tx.commit()?;
    Ok((fingerprint, saved, cancelled))
}

/// Removes vectors belonging to outdated model/endpoint fingerprints.
pub fn purge_stale_embedding_vectors_v2(
    conn: &Connection,
    base_url: &str,
    model: &str,
) -> AppResult<usize> {
    let prefix = compute_model_fingerprint_prefix(base_url, model, REDACTION_VERSION);
    let like_pattern = format!("{prefix}:d%");
    let deleted = conn.execute(
        "DELETE FROM embedding_vectors_v2 WHERE model_fingerprint NOT LIKE ?1",
        params![&like_pattern],
    )?;
    Ok(deleted)
}

/// Executes lexical `search_v2` plus optional bounded semantic cosine ranking fused via RRF.
/// When semantic vectors are unavailable, unindexed for the active fingerprint, or errored,
/// cleanly degrades to lexical search with an explicit `degraded_to_lexical = true` marker.
pub fn semantic_search_with_rrf(
    conn: &Connection,
    query: &str,
    base_url: &str,
    model: &str,
    query_vector: Option<&[f32]>,
    limit: usize,
    semantic_error: Option<String>,
) -> AppResult<SemanticSearchResponse> {
    let cap = limit.clamp(1, 50);
    let policy_revision = get_privacy_policy_revision(conn)?;

    let lex_req = SearchV2Request {
        query: query.to_string(),
        page_size: Some(cap.min(50) as u32),
        local_only: true,
        deep_search: true,
        ..Default::default()
    };
    let lex_resp = search_v2(conn, &lex_req, std::sync::Arc::new(|| false))?;

    // Build lexical rank map (keyed by url_id, preserving best visit per url).
    let mut lex_by_url: HashMap<i64, (usize, crate::search::SearchV2Item)> = HashMap::new();
    for item in lex_resp.items {
        let next_rank = lex_by_url.len();
        lex_by_url.entry(item.url_id).or_insert((next_rank, item));
    }

    let mut semantic_hits: Vec<(i64, f32)> = Vec::new();
    let fingerprint;
    let mut semantic_used = false;
    let mut degraded_to_lexical = false;
    let mut degradation_reason = semantic_error;
    let mut total_scanned_for_fp = 0usize;

    if let Some(qv) = query_vector.filter(|v| !v.is_empty()) {
        fingerprint = compute_model_fingerprint(base_url, model, qv.len(), REDACTION_VERSION);
        let mut stmt = conn.prepare(
            "SELECT ev.url_id, ev.vector_blob, u.url, COALESCE(u.domain, '')
             FROM embedding_vectors_v2 ev
             JOIN urls u ON u.id = ev.url_id
             WHERE ev.model_fingerprint = ?1
               AND ev.dimension = ?2
               AND EXISTS (SELECT 1 FROM visits v WHERE v.url_id = u.id)
             ORDER BY ev.updated_at DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![
                &fingerprint,
                qv.len() as i64,
                MAX_SEMANTIC_CANDIDATE_SCAN as i64
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )?;

        for row in rows {
            let (url_id, blob, url, domain) = row?;
            if is_url_hidden(conn, &domain, &url)?
                || is_url_excluded_for_ai(conn, &domain, &url)?
                || is_non_public_url(&url)
            {
                continue;
            }
            total_scanned_for_fp += 1;
            let vec = bytes_to_floats(&blob);
            if vec.len() != qv.len() {
                continue;
            }
            let sim = cosine_similarity(qv, &vec);
            if sim.is_finite() && sim >= SEMANTIC_MIN_COSINE {
                semantic_hits.push((url_id, sim));
            }
        }

        if total_scanned_for_fp == 0 {
            degraded_to_lexical = true;
            degradation_reason =
                Some("当前模型指纹下尚无可用向量索引，已自动回退至词法检索".into());
        } else if semantic_hits.is_empty() {
            // ADR 15 (Item 19): scanning vectors without any candidate meeting similarity threshold
            // contributes zero semantic gain and MUST explicitly report lexical fallback.
            semantic_used = false;
            degraded_to_lexical = true;
            degradation_reason = Some(format!(
                "已扫描 {total_scanned_for_fp} 条向量，但无候选达到相似度阈值，已回退至词法检索"
            ));
        } else {
            semantic_used = true;
            semantic_hits.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            semantic_hits.truncate(cap * 2);
        }
    } else {
        fingerprint = compute_model_fingerprint_prefix(base_url, model, REDACTION_VERSION);
        degraded_to_lexical = true;
        if degradation_reason.is_none() {
            degradation_reason = Some("语义模式未启用或查询向量不可用，已回退至词法检索".into());
        }
    }

    let semantic_hit_count = semantic_hits.len();

    let mut sem_by_url: HashMap<i64, (usize, f32)> = HashMap::new();
    for (rank, (uid, sim)) in semantic_hits.into_iter().enumerate() {
        sem_by_url.insert(uid, (rank, sim));
    }

    let mut all_url_ids: HashSet<i64> = HashSet::new();
    all_url_ids.extend(lex_by_url.keys().copied());
    all_url_ids.extend(sem_by_url.keys().copied());

    let mut merged = Vec::with_capacity(all_url_ids.len());
    for url_id in all_url_ids {
        let lex_entry = lex_by_url.get(&url_id);
        let sem_entry = sem_by_url.get(&url_id);
        let lex_rank = lex_entry.map(|(r, _)| *r);
        let sem_rank = sem_entry.map(|(r, _)| *r);
        let cosine = sem_entry.map(|(_, s)| f64::from(*s));
        let fused = rrf_score(lex_rank, sem_rank, 60.0);

        let (visit_id, url, title, domain, visit_time) = if let Some((_, item)) = lex_entry {
            (
                item.visit_id,
                item.url.clone(),
                item.title.clone(),
                item.domain.clone(),
                item.visit_time,
            )
        } else {
            let meta: Option<(i64, String, String, String, i64)> = conn
                .query_row(
                    "SELECT v.id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''), v.visit_time
                     FROM visits v
                     JOIN urls u ON u.id = v.url_id
                     WHERE u.id = ?1
                     ORDER BY v.visit_time DESC, v.id DESC
                     LIMIT 1",
                    params![url_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some(m) = meta else {
                continue;
            };
            m
        };

        let match_reason = match (lex_rank, sem_rank, cosine) {
            (Some(lr), Some(sr), Some(c)) => {
                format!(
                    "词法 #{} + 语义 #{} (cos {:.2}) RRF 融合",
                    lr + 1,
                    sr + 1,
                    c
                )
            }
            (None, Some(sr), Some(c)) => format!("语义召回 #{} (cos {:.2})", sr + 1, c),
            (Some(lr), None, _) => format!("词法召回 #{}", lr + 1),
            _ => "词法召回".into(),
        };

        merged.push(SemanticSearchItem {
            url_id,
            visit_id,
            url,
            title,
            domain,
            visit_time,
            lexical_rank: lex_rank,
            semantic_rank: sem_rank,
            cosine_similarity: cosine,
            rrf_score: fused,
            match_reason,
        });
    }

    merged.sort_by(|a, b| {
        b.rrf_score
            .partial_cmp(&a.rrf_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.visit_time.cmp(&a.visit_time))
            .then_with(|| a.url_id.cmp(&b.url_id))
    });
    merged.truncate(cap);

    Ok(SemanticSearchResponse {
        items: merged,
        model_fingerprint: fingerprint,
        semantic_used,
        degraded_to_lexical,
        degradation_reason,
        policy_revision,
        scanned_vector_count: total_scanned_for_fp,
        semantic_hit_count,
    })
}
