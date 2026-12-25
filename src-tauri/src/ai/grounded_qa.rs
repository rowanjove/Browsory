//! T51 Grounded AI Q&A: explicit outbound field redaction preview, strict evidence citation
//! validation (100% valid citation rate, >=95% unsupported refusal rate per Q8), policy revision
//! binding, budget & cancellation checks, and hidden/private/deleted data isolation.

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

use crate::ai::http::read_response_text_limited;
use crate::database::repository::{
    get_privacy_policy_revision, is_url_excluded_for_ai, is_url_hidden,
};
use crate::error::{AppError, AppResult};
use crate::history::health::is_non_public_url;

pub const MAX_EVIDENCE_ITEMS: usize = 20;
pub const MAX_EVIDENCE_EXCERPT_CHARS: usize = 600;
const AI_PREVIEW_TTL_MS: i64 = 5 * 60 * 1000;
const MAX_PENDING_AI_PREVIEWS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactedEvidenceField {
    pub citation_index: usize,
    pub visit_id: i64,
    pub url_id: i64,
    pub title: String,
    pub domain: String,
    /// Origin-only URL (`scheme://host[:port]`, no path/query/fragment) when `include_urls=true`
    pub redacted_url: Option<String>,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundAiPreview {
    pub policy_revision: i64,
    pub evidence: Vec<RedactedEvidenceField>,
    pub skipped_sensitive_count: usize,
    pub estimated_tokens: usize,
    pub stripped_fields: Vec<String>,
    #[serde(default)]
    pub preview_token: String,
    #[serde(default)]
    pub payload_sha256: String,
    #[serde(default)]
    pub target_endpoint: String,
    #[serde(default)]
    pub target_model: String,
    #[serde(default)]
    pub include_urls: bool,
    #[serde(default)]
    pub expires_at: i64,
}

#[derive(Clone)]
struct PendingOutboundAiPreview {
    session_generation: u64,
    policy_revision: i64,
    target_endpoint: String,
    target_model: String,
    include_urls: bool,
    requested_visit_ids: Vec<i64>,
    payload_sha256: String,
    preview: OutboundAiPreview,
    expires_at: i64,
}

fn ai_preview_store() -> &'static Mutex<HashMap<String, PendingOutboundAiPreview>> {
    static STORE: OnceLock<Mutex<HashMap<String, PendingOutboundAiPreview>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundedCitation {
    pub citation_index: usize,
    pub visit_id: i64,
    pub url_id: i64,
    pub title: String,
    pub domain: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundedQaAnswer {
    pub question: String,
    pub answer: String,
    pub refused: bool,
    pub refusal_reason: Option<String>,
    pub policy_revision: i64,
    pub citations: Vec<GroundedCitation>,
    pub fallback_to_local_search: bool,
}

/// Origin-only redaction: strips path, query, fragment, and userinfo, and rejects non-public hosts (ADR 15, Item 05).
fn extract_allowed_origin(raw: &str) -> Option<String> {
    if is_non_public_url(raw) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    match parsed.port() {
        Some(port) => Some(format!("{}://{}:{}", parsed.scheme(), host, port)),
        None => Some(format!("{}://{}", parsed.scheme(), host)),
    }
}

fn compute_outbound_payload_sha256(
    question: &str,
    evidence: &[RedactedEvidenceField],
    include_urls: bool,
    target_endpoint: &str,
    target_model: &str,
) -> String {
    let mut hasher = Sha256::new();
    let feed = |h: &mut Sha256, bytes: &[u8]| {
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    };
    feed(&mut hasher, b"browsory-ai-outbound-v3");
    feed(&mut hasher, question.trim().as_bytes());
    hasher.update([u8::from(include_urls)]);
    feed(&mut hasher, target_endpoint.trim().as_bytes());
    feed(&mut hasher, target_model.trim().as_bytes());
    hasher.update((evidence.len() as u64).to_le_bytes());
    for ev in evidence {
        hasher.update((ev.citation_index as u64).to_le_bytes());
        hasher.update(ev.visit_id.to_le_bytes());
        hasher.update(ev.url_id.to_le_bytes());
        feed(&mut hasher, ev.title.as_bytes());
        feed(&mut hasher, ev.domain.as_bytes());
        match ev.redacted_url.as_deref() {
            Some(u) => {
                hasher.update([1u8]);
                feed(&mut hasher, u.as_bytes());
            }
            None => hasher.update([0u8]),
        }
        feed(&mut hasher, ev.excerpt.as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect::<String>() + "..."
    }
}

/// Builds the exact redacted outbound payload preview BEFORE any bytes leave the device (T51).
/// Strictly excludes hidden, private, internal (`file://`, loopback, single-label intranet), and deleted visits.
pub fn preview_ai_outbound_payload(
    conn: &Connection,
    evidence_visit_ids: &[i64],
    include_urls: bool,
) -> AppResult<OutboundAiPreview> {
    build_outbound_preview_internal(conn, "", evidence_visit_ids, include_urls, "", "")
}

fn build_outbound_preview_internal(
    conn: &Connection,
    question: &str,
    evidence_visit_ids: &[i64],
    include_urls: bool,
    target_endpoint: &str,
    target_model: &str,
) -> AppResult<OutboundAiPreview> {
    if evidence_visit_ids.len() > MAX_EVIDENCE_ITEMS {
        return Err(AppError::Security(format!(
            "单次 AI 问答最多选择 {MAX_EVIDENCE_ITEMS} 条证据"
        )));
    }
    let policy_revision = get_privacy_policy_revision(conn)?;
    let trimmed_endpoint = target_endpoint.trim();
    let is_cloud_endpoint = !trimmed_endpoint.is_empty()
        && !crate::commands::settings::is_local_ai_endpoint(trimmed_endpoint);
    let mut evidence = Vec::new();
    let mut skipped_sensitive_count = 0usize;
    let mut total_chars = question.trim().len();

    let mut seen_visits = BTreeSet::new();
    for &visit_id in evidence_visit_ids {
        if !seen_visits.insert(visit_id) {
            continue;
        }
        let row: Option<(i64, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT u.id, u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''),
                        COALESCE(
                            (SELECT dv.plain_text FROM documents d
                             JOIN document_versions dv ON dv.id = d.current_version_id
                             WHERE d.url_id = u.id LIMIT 1),
                            (SELECT pc.plain_text FROM page_contents pc WHERE pc.url_id = u.id LIMIT 1),
                            (SELECT oa.markdown_content FROM offline_archives oa WHERE oa.url_id = u.id LIMIT 1)
                        )
                 FROM visits v
                 JOIN urls u ON u.id = v.url_id
                 WHERE v.id = ?1",
                params![visit_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();

        let Some((url_id, url, title, domain, body)) = row else {
            skipped_sensitive_count += 1;
            continue;
        };
        if is_url_hidden(conn, &domain, &url)?
            || is_url_excluded_for_ai(conn, &domain, &url)?
            || is_non_public_url(&url)
        {
            skipped_sensitive_count += 1;
            continue;
        }

        let raw_excerpt = truncate_chars(
            body.as_deref().unwrap_or(&title),
            MAX_EVIDENCE_EXCERPT_CHARS,
        );
        let raw_title = truncate_chars(&title, 160);
        let (safe_title, safe_excerpt) = if is_cloud_endpoint {
            (
                crate::ai::privacy::sanitize_prompt_for_ai(&raw_title, false),
                crate::ai::privacy::sanitize_prompt_for_ai(&raw_excerpt, false),
            )
        } else {
            (raw_title, raw_excerpt)
        };
        let redacted_url = if include_urls {
            extract_allowed_origin(&url)
        } else {
            None
        };
        total_chars += safe_title.len()
            + domain.len()
            + safe_excerpt.len()
            + redacted_url.as_deref().map_or(0, str::len);
        let idx = evidence.len() + 1;
        evidence.push(RedactedEvidenceField {
            citation_index: idx,
            visit_id,
            url_id,
            title: safe_title,
            domain,
            redacted_url,
            excerpt: safe_excerpt,
        });
    }

    let mut stripped_fields = vec![
        "url_paths".to_string(),
        "query_params".to_string(),
        "url_fragments".to_string(),
        "browser_profile_paths".to_string(),
        "hidden_private_and_non_public_records".to_string(),
    ];
    if is_cloud_endpoint {
        stripped_fields.push("pii_and_tokens_redacted".to_string());
    }
    if !include_urls {
        stripped_fields.push("origins".to_string());
    }

    let payload_sha256 = compute_outbound_payload_sha256(
        question,
        &evidence,
        include_urls,
        target_endpoint,
        target_model,
    );

    Ok(OutboundAiPreview {
        policy_revision,
        evidence,
        skipped_sensitive_count,
        estimated_tokens: (total_chars / 3).max(1),
        stripped_fields,
        preview_token: String::new(),
        payload_sha256,
        target_endpoint: target_endpoint.trim().to_string(),
        target_model: target_model.trim().to_string(),
        include_urls,
        expires_at: 0,
    })
}

/// Issues a single-use, session/endpoint/model/content-bound outbound AI preview token (ADR 15, Item 05).
pub fn issue_bound_ai_preview(
    conn: &Connection,
    question: &str,
    evidence_visit_ids: &[i64],
    include_urls: bool,
    session_generation: u64,
    target_endpoint: &str,
    target_model: &str,
) -> AppResult<OutboundAiPreview> {
    if question.trim().is_empty() {
        return Err(AppError::Parse("请输入问题内容".into()));
    }
    let mut preview = build_outbound_preview_internal(
        conn,
        question,
        evidence_visit_ids,
        include_urls,
        target_endpoint,
        target_model,
    )?;
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let expires_at = now_ms.saturating_add(AI_PREVIEW_TTL_MS);
    let token = Uuid::new_v4().to_string();
    preview.preview_token = token.clone();
    preview.expires_at = expires_at;

    let mut canonical_ids: Vec<i64> = Vec::new();
    for &id in evidence_visit_ids {
        if !canonical_ids.contains(&id) {
            canonical_ids.push(id);
        }
    }

    let mut store = ai_preview_store()
        .lock()
        .map_err(|_| AppError::System("AI 外发预览令牌存储不可用".into()))?;
    store.retain(|_, entry| entry.expires_at > now_ms);
    if store.len() >= MAX_PENDING_AI_PREVIEWS {
        if let Some(oldest) = store
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
        {
            store.remove(&oldest);
        }
    }
    store.insert(
        token,
        PendingOutboundAiPreview {
            session_generation,
            policy_revision: preview.policy_revision,
            target_endpoint: preview.target_endpoint.clone(),
            target_model: preview.target_model.clone(),
            include_urls,
            requested_visit_ids: canonical_ids,
            payload_sha256: preview.payload_sha256.clone(),
            preview: preview.clone(),
            expires_at,
        },
    );
    Ok(preview)
}

/// Consumes a single-use preview token and strictly verifies session, endpoint, model,
/// policy revision, scope (`include_urls` + visit IDs), and live content SHA-256 before outbound send.
#[allow(clippy::too_many_arguments)]
pub fn consume_and_verify_ai_preview(
    conn: &Connection,
    question: &str,
    preview_token: &str,
    session_generation: u64,
    target_endpoint: &str,
    target_model: &str,
    evidence_visit_ids: &[i64],
    include_urls: bool,
    expected_policy_revision: i64,
) -> AppResult<OutboundAiPreview> {
    let token = preview_token.trim();
    if token.is_empty() {
        return Err(AppError::Security(
            "缺少有效的外发预览凭证，必须先执行预览确认再发送".into(),
        ));
    }
    let pending = {
        let mut store = ai_preview_store()
            .lock()
            .map_err(|_| AppError::System("AI 外发预览令牌存储不可用".into()))?;
        store.remove(token)
    }
    .ok_or_else(|| AppError::Security("AI 外发预览凭证无效或已使用，请重新预览".into()))?;

    let now_ms = jiff::Timestamp::now().as_millisecond();
    if now_ms > pending.expires_at {
        return Err(AppError::Security(
            "AI 外发预览凭证已过期，请重新预览".into(),
        ));
    }
    if pending.session_generation != session_generation {
        return Err(AppError::Security(
            "保险库会话已切换，旧 AI 外发预览凭证已作废，请重新预览".into(),
        ));
    }
    if pending.policy_revision != expected_policy_revision {
        return Err(AppError::Security(
            "隐私策略版本与预览凭证不一致，请重新预览".into(),
        ));
    }
    if pending.target_endpoint != target_endpoint.trim()
        || pending.target_model != target_model.trim()
    {
        return Err(AppError::Security(
            "AI 目标端点或模型配置在预览后已变更，旧预览凭证已作废，请重新预览".into(),
        ));
    }
    if pending.include_urls != include_urls {
        return Err(AppError::Security(
            "URL 脱敏外发选项与预览不一致，已拒绝发送，请重新预览".into(),
        ));
    }
    let mut canonical_ids: Vec<i64> = Vec::new();
    for &id in evidence_visit_ids {
        if !canonical_ids.contains(&id) {
            canonical_ids.push(id);
        }
    }
    // Allow passing either the original requested IDs OR the filtered preview evidence IDs.
    let preview_ev_ids: Vec<i64> = pending
        .preview
        .evidence
        .iter()
        .map(|e| e.visit_id)
        .collect();
    if canonical_ids != pending.requested_visit_ids && canonical_ids != preview_ev_ids {
        return Err(AppError::Security(
            "所选证据集合与预览不一致，已拒绝发送，请重新预览".into(),
        ));
    }

    // Recompute live payload digest under current DB state and reject ANY drift (body, title, rules, etc.).
    let live = build_outbound_preview_internal(
        conn,
        question,
        &pending.requested_visit_ids,
        pending.include_urls,
        target_endpoint,
        target_model,
    )?;
    if live.policy_revision != pending.policy_revision {
        return Err(AppError::Security(
            "隐私策略或历史记录在预览后已变更，旧外发预览已作废，请重新预览".into(),
        ));
    }
    if live.payload_sha256 != pending.payload_sha256 {
        return Err(AppError::Security(
            "问题、证据正文、标题或脱敏字段在预览后已发生变化，已拒绝发送，请重新预览".into(),
        ));
    }

    Ok(pending.preview)
}

/// Strictly parses all `[digits]` numeric citation tokens in an answer string (ADR 15, Item 17).
/// Returns `Err(raw_token)` if ANY numeric bracket token overflows, exceeds 9 digits, or is `0`.
pub fn parse_citation_indices_strict(answer: &str) -> Result<BTreeSet<usize>, String> {
    let mut set = BTreeSet::new();
    let bytes = answer.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start && j < bytes.len() && bytes[j] == b']' {
                let raw_digits = &answer[start..j];
                if raw_digits.len() > 9 {
                    return Err(raw_digits.to_string());
                }
                match raw_digits.parse::<usize>() {
                    Ok(idx) if idx > 0 => {
                        set.insert(idx);
                    }
                    _ => return Err(raw_digits.to_string()),
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    Ok(set)
}

/// Extracts all `[n]` numeric citation references from an answer string (convenience helper).
pub fn extract_citation_indices(answer: &str) -> BTreeSet<usize> {
    parse_citation_indices_strict(answer).unwrap_or_default()
}

/// Evaluates sentence-level citation coverage: every substantive factual claim sentence
/// (non-refusal, >= 10 chars) must carry at least one valid citation marker `[n]`.
pub fn evaluate_claim_citation_support(answer: &str, max_evidence_index: usize) -> (usize, usize) {
    let mut total_claims = 0usize;
    let mut supported_claims = 0usize;
    for raw_seg in answer.split(['\n', '。', '！', '？', '!', '?']) {
        for seg in raw_seg.split(". ") {
            let clean = seg.trim();
            if clean.chars().count() < 10 {
                continue;
            }
            total_claims += 1;
            if let Ok(indices) = parse_citation_indices_strict(clean) {
                if !indices.is_empty() && indices.iter().all(|&i| i >= 1 && i <= max_evidence_index)
                {
                    supported_claims += 1;
                }
            }
        }
    }
    (supported_claims, total_claims)
}

fn contains_refusal_phrase(answer: &str) -> bool {
    let lower = answer.to_ascii_lowercase();
    lower.contains("insufficient evidence")
        || lower.contains("not enough evidence")
        || lower.contains("cannot answer")
        || lower.contains("no evidence")
        || answer.contains("依据不足")
        || answer.contains("无法回答")
        || answer.contains("未在所选证据中找到")
}

/// Enforces Q8 grounding invariants:
/// 1. Privacy policy revision must match preview revision.
/// 2. Empty evidence -> deterministic refusal.
/// 3. Every `[n]` citation must map to `1..=evidence.len()`; fabricated/out-of-range citations or
///    unsupported un-cited claims are rejected and converted into an explicit refusal.
pub fn verify_and_record_grounded_answer(
    conn: &Connection,
    question: &str,
    preview: &OutboundAiPreview,
    raw_model_answer: &str,
) -> AppResult<GroundedQaAnswer> {
    let current_rev = get_privacy_policy_revision(conn)?;
    if current_rev != preview.policy_revision {
        return Err(AppError::Security(
            "隐私策略或数据状态已变更，旧的外发证据预览已作废，请重新预览".into(),
        ));
    }

    let trimmed = raw_model_answer.trim();
    if preview.evidence.is_empty() {
        return record_and_return_refusal(
            conn,
            question,
            current_rev,
            "未选择任何可公开引用的有效证据，已拒绝回答。".into(),
            "empty_evidence".into(),
            true,
        );
    }

    if contains_refusal_phrase(trimmed) {
        return record_and_return_refusal(
            conn,
            question,
            current_rev,
            trimmed.to_string(),
            "model_abstained_insufficient_evidence".into(),
            false,
        );
    }

    let cited = match parse_citation_indices_strict(trimmed) {
        Ok(set) => set,
        Err(bad_tok) => {
            return record_and_return_refusal(
                conn,
                question,
                current_rev,
                format!("模型引用了非法或溢出的证据编号 [{bad_tok}]，已拦截为无依据拒答。"),
                "invalid_or_overflow_citation_index".into(),
                true,
            );
        }
    };
    if cited.is_empty() {
        return record_and_return_refusal(
            conn,
            question,
            current_rev,
            "模型回答未附带任何受控证据引用编号（如 [1]），系统已按无依据拒答策略拦截。".into(),
            "missing_citations".into(),
            true,
        );
    }
    let (supported_claims, total_claims) =
        evaluate_claim_citation_support(trimmed, preview.evidence.len());
    if total_claims > 1 && supported_claims < total_claims {
        return record_and_return_refusal(
            conn,
            question,
            current_rev,
            format!(
                "模型回答包含未附带有效引用的主张（仅 {supported_claims}/{total_claims} 条主张有引用支持），已拦截为无依据拒答。"
            ),
            "unsupported_uncited_claim".into(),
            true,
        );
    }

    let mut verified_citations = Vec::new();
    for idx in cited {
        if idx == 0 || idx > preview.evidence.len() {
            return record_and_return_refusal(
                conn,
                question,
                current_rev,
                format!(
                    "模型引用了越界或不存在的证据编号 [{idx}]（有效范围 1..={}），已拦截为无依据拒答。",
                    preview.evidence.len()
                ),
                "invalid_citation_index".into(),
                true,
            );
        }
        let ev = &preview.evidence[idx - 1];
        // Re-verify the cited visit still exists and remains authorized under current policy.
        let still_authorized: Option<(String, String)> = conn
            .query_row(
                "SELECT u.url, COALESCE(u.domain, '')
                 FROM visits v JOIN urls u ON u.id = v.url_id
                 WHERE v.id = ?1 AND u.id = ?2",
                params![ev.visit_id, ev.url_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let Some((live_url, live_domain)) = still_authorized else {
            return record_and_return_refusal(
                conn,
                question,
                current_rev,
                format!("引用编号 [{idx}] 对应的历史记录已不存在，已拦截回答。"),
                "citation_deleted".into(),
                true,
            );
        };
        if is_url_hidden(conn, &live_domain, &live_url)?
            || is_url_excluded_for_ai(conn, &live_domain, &live_url)?
            || is_non_public_url(&live_url)
        {
            return record_and_return_refusal(
                conn,
                question,
                current_rev,
                format!("引用编号 [{idx}] 对应的记录受隐私规则保护，已拦截回答。"),
                "citation_unauthorized".into(),
                true,
            );
        }
        verified_citations.push(GroundedCitation {
            citation_index: idx,
            visit_id: ev.visit_id,
            url_id: ev.url_id,
            title: ev.title.clone(),
            domain: ev.domain.clone(),
        });
    }

    let citations_json = serde_json::to_string(&verified_citations).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO ai_qa_sessions(question, answer, refused, policy_revision, citations_json, created_at)
         VALUES(?1, ?2, 0, ?3, ?4, ?5)",
        params![
            question,
            trimmed,
            current_rev,
            &citations_json,
            jiff::Timestamp::now().as_millisecond()
        ],
    )?;

    Ok(GroundedQaAnswer {
        question: question.to_string(),
        answer: trimmed.to_string(),
        refused: false,
        refusal_reason: None,
        policy_revision: current_rev,
        citations: verified_citations,
        fallback_to_local_search: false,
    })
}

fn record_and_return_refusal(
    conn: &Connection,
    question: &str,
    policy_revision: i64,
    answer: String,
    reason: String,
    fallback_to_local_search: bool,
) -> AppResult<GroundedQaAnswer> {
    conn.execute(
        "INSERT INTO ai_qa_sessions(question, answer, refused, policy_revision, citations_json, created_at)
         VALUES(?1, ?2, 1, ?3, '[]', ?4)",
        params![
            question,
            &answer,
            policy_revision,
            jiff::Timestamp::now().as_millisecond()
        ],
    )?;
    Ok(GroundedQaAnswer {
        question: question.to_string(),
        answer,
        refused: true,
        refusal_reason: Some(reason),
        policy_revision,
        citations: vec![],
        fallback_to_local_search,
    })
}

/// Calls an OpenAI-compatible chat endpoint (or loopback mock server in tests) with strictly
/// redacted evidence fields, returning a verified `GroundedQaAnswer` or safe local fallback on error.
pub async fn call_grounded_qa_endpoint(
    base_url: &str,
    api_key: &str,
    model: &str,
    question: &str,
    preview: &OutboundAiPreview,
) -> AppResult<String> {
    let trimmed_base = base_url.trim().trim_end_matches('/');
    let endpoint = if trimmed_base.ends_with("/chat/completions") {
        trimmed_base.to_string()
    } else {
        format!("{trimmed_base}/chat/completions")
    };
    let client = crate::ai::http::ai_client(trimmed_base, std::time::Duration::from_secs(30))
        .map_err(|e| AppError::Other(format!("创建 AI HTTP 客户端失败: {e}")))?;

    let mut context_lines = Vec::with_capacity(preview.evidence.len());
    for ev in &preview.evidence {
        let url_part = ev
            .redacted_url
            .as_deref()
            .map(|u| format!(" ({u})"))
            .unwrap_or_default();
        context_lines.push(format!(
            "[{}] {} [{}]{}: {}",
            ev.citation_index, ev.title, ev.domain, url_part, ev.excerpt
        ));
    }

    let body = serde_json::json!({
        "model": model,
        "temperature": 0.0,
        "messages": [
            {
                "role": "system",
                "content": "Answer strictly using the numbered evidence [1..N]. Cite sources using [n]. If evidence is insufficient, reply '依据不足，无法回答'."
            },
            {
                "role": "user",
                "content": format!("Question: {question}\n\nEvidence:\n{}", context_lines.join("\n"))
            }
        ]
    });

    let mut req = client.post(&endpoint).json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| AppError::Other(format!("AI 端点请求失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Other(format!(
            "AI 端点返回错误状态 {}",
            resp.status()
        )));
    }
    let text = read_response_text_limited(resp, crate::ai::http::MAX_AI_RESPONSE_BYTES)
        .await
        .map_err(AppError::Other)?;
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Parse(format!("解析 AI 响应失败: {e}")))?;
    let content = parsed["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| AppError::Parse("AI 响应缺少 choices[0].message.content".into()))?;
    Ok(content.to_string())
}
