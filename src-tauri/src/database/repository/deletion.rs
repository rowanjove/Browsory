//! Atomic forget-page preview and commit with session-, policy-, and content-bound tokens.
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

use crate::database::models::{ForgetCommitResult, ForgetPreview};
use crate::database::repository::{
    bump_privacy_policy_revision, get_privacy_policy_revision, is_url_hidden,
};
use crate::error::{AppError, AppResult};

const PREVIEW_TTL_MS: i64 = 5 * 60 * 1000;
const MAX_PENDING_TOKENS: usize = 64;

#[derive(Clone)]
struct PendingForgetToken {
    session_generation: u64,
    policy_revision: i64,
    root_url_id: i64,
    include_variants: bool,
    delete_retained_references: bool,
    target_url_ids: Vec<i64>,
    content_fingerprint: String,
    expires_at: i64,
}

fn token_store() -> &'static Mutex<HashMap<String, PendingForgetToken>> {
    static STORE: OnceLock<Mutex<HashMap<String, PendingForgetToken>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn resolve_target_url_ids(
    conn: &Connection,
    url_id: i64,
    include_variants: bool,
) -> AppResult<(String, Vec<i64>)> {
    let row: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT url, normalized_url, COALESCE(domain, '') FROM urls WHERE id = ?1",
            params![url_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((url, normalized_url, domain)) = row else {
        return Err(AppError::Other("未找到要遗忘的网页记录".into()));
    };
    if is_url_hidden(conn, &domain, &url)? {
        return Err(AppError::Other("未找到要遗忘的网页记录".into()));
    }

    let mut ids = vec![url_id];
    if include_variants {
        if let Some(norm) = normalized_url.filter(|s| !s.trim().is_empty()) {
            let mut stmt = conn.prepare(
                "SELECT id, url, COALESCE(domain, '') FROM urls WHERE normalized_url = ?1 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![norm], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            ids.clear();
            for item in rows {
                let (vid, vurl, vdomain) = item?;
                if !is_url_hidden(conn, &vdomain, &vurl)? {
                    ids.push(vid);
                }
            }
            if !ids.contains(&url_id) {
                ids.push(url_id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok((url, ids))
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update([1u8]);
            hash_bytes(hasher, text.as_bytes());
        }
        None => hasher.update([0u8]),
    }
}

fn hash_opt_bytes(hasher: &mut Sha256, value: Option<&[u8]>) {
    match value {
        Some(bytes) => {
            hasher.update([1u8]);
            hash_bytes(hasher, bytes);
        }
        None => hasher.update([0u8]),
    }
}

fn hash_opt_i64(hasher: &mut Sha256, value: Option<i64>) {
    match value {
        Some(n) => {
            hasher.update([1u8]);
            hasher.update(n.to_le_bytes());
        }
        None => hasher.update([0u8]),
    }
}

struct UrlMetaRow {
    url: String,
    normalized: Option<String>,
    title: Option<String>,
    domain: Option<String>,
}

struct ArchiveFingerprintRow {
    id: i64,
    page_uuid: String,
    level: String,
    rel_path: String,
    title: Option<String>,
    domain: Option<String>,
    has_md: i64,
    has_html: i64,
    has_shot: i64,
    size_bytes: i64,
    archived_at: i64,
    markdown_content: Option<String>,
    snapshot_html_compressed: Option<Vec<u8>>,
}

struct PageContentFingerprintRow {
    id: i64,
    title: Option<String>,
    author: Option<String>,
    desc: Option<String>,
    markdown: Option<String>,
    plain_text: String,
    word_count: Option<i64>,
    extracted_at: i64,
}

fn compute_content_fingerprint(conn: &Connection, url_ids: &[i64]) -> AppResult<String> {
    let mut hasher = Sha256::new();
    hasher.update((url_ids.len() as u64).to_le_bytes());

    for &uid in url_ids {
        hasher.update(b"url:");
        hasher.update(uid.to_le_bytes());

        // 1. Core URL metadata
        let url_meta = conn
            .query_row(
                "SELECT url, normalized_url, title, domain FROM urls WHERE id = ?1",
                params![uid],
                |r| {
                    Ok(UrlMetaRow {
                        url: r.get(0)?,
                        normalized: r.get(1)?,
                        title: r.get(2)?,
                        domain: r.get(3)?,
                    })
                },
            )
            .optional()?;
        match url_meta {
            Some(meta) => {
                hasher.update([1u8]);
                hash_bytes(&mut hasher, meta.url.as_bytes());
                hash_opt_str(&mut hasher, meta.normalized.as_deref());
                hash_opt_str(&mut hasher, meta.title.as_deref());
                hash_opt_str(&mut hasher, meta.domain.as_deref());
            }
            None => hasher.update([0u8]),
        }

        // 2. Visits
        let mut v_stmt = conn.prepare_cached(
            "SELECT id, event_hash, visit_time FROM visits WHERE url_id = ?1 ORDER BY id ASC",
        )?;
        let v_rows = v_stmt.query_map(params![uid], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in v_rows {
            let (vid, hash, visit_time) = row?;
            hasher.update(b"v:");
            hasher.update(vid.to_le_bytes());
            hash_bytes(&mut hasher, hash.as_bytes());
            hasher.update(visit_time.to_le_bytes());
        }

        // 3. Favorites
        let fav_created: Option<i64> = conn
            .query_row(
                "SELECT created_at FROM favorites WHERE url_id = ?1",
                params![uid],
                |r| r.get(0),
            )
            .optional()?;
        hasher.update(b"f:");
        hash_opt_i64(&mut hasher, fav_created);

        // 4. Tag links
        let mut t_stmt = conn.prepare_cached(
            "SELECT tag_id, created_at FROM url_tags WHERE url_id = ?1 ORDER BY tag_id ASC",
        )?;
        let t_rows = t_stmt.query_map(params![uid], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in t_rows {
            let (tag_id, created_at) = row?;
            hasher.update(b"t:");
            hasher.update(tag_id.to_le_bytes());
            hasher.update(created_at.to_le_bytes());
        }

        // 5. Offline archives (full metadata + markdown & compressed HTML body)
        let mut a_stmt = conn.prepare_cached(
            "SELECT id, page_uuid, archive_level, relative_path, title, domain,
                    has_markdown, has_snapshot_html, has_screenshot, size_bytes, archived_at,
                    markdown_content, snapshot_html_compressed
             FROM offline_archives
             WHERE url_id = ?1
             ORDER BY id ASC",
        )?;
        let mut archive_uuids = Vec::new();
        let a_rows = a_stmt.query_map(params![uid], |r| {
            Ok(ArchiveFingerprintRow {
                id: r.get(0)?,
                page_uuid: r.get(1)?,
                level: r.get(2)?,
                rel_path: r.get(3)?,
                title: r.get(4)?,
                domain: r.get(5)?,
                has_md: r.get(6)?,
                has_html: r.get(7)?,
                has_shot: r.get(8)?,
                size_bytes: r.get(9)?,
                archived_at: r.get(10)?,
                markdown_content: r.get(11)?,
                snapshot_html_compressed: r.get(12)?,
            })
        })?;
        for row in a_rows {
            let item = row?;
            hasher.update(b"a:");
            hasher.update(item.id.to_le_bytes());
            hash_bytes(&mut hasher, item.page_uuid.as_bytes());
            hash_bytes(&mut hasher, item.level.as_bytes());
            hash_bytes(&mut hasher, item.rel_path.as_bytes());
            hash_opt_str(&mut hasher, item.title.as_deref());
            hash_opt_str(&mut hasher, item.domain.as_deref());
            hasher.update(item.has_md.to_le_bytes());
            hasher.update(item.has_html.to_le_bytes());
            hasher.update(item.has_shot.to_le_bytes());
            hasher.update(item.size_bytes.to_le_bytes());
            hasher.update(item.archived_at.to_le_bytes());
            hash_opt_str(&mut hasher, item.markdown_content.as_deref());
            hash_opt_bytes(&mut hasher, item.snapshot_html_compressed.as_deref());
            archive_uuids.push(item.page_uuid);
        }

        // 6. Migrated archive attachments owned by these archives
        let mut att_stmt = conn.prepare_cached(
            "SELECT relative_name, sha256, size_bytes
             FROM legacy_archive_files
             WHERE page_uuid = ?1
             ORDER BY relative_name ASC",
        )?;
        for page_uuid in archive_uuids {
            hasher.update(b"att_owner:");
            hash_bytes(&mut hasher, page_uuid.as_bytes());
            let att_rows = att_stmt.query_map(params![page_uuid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in att_rows {
                let (name, sha256, size_bytes) = row?;
                hasher.update(b"att:");
                hash_bytes(&mut hasher, name.as_bytes());
                hash_bytes(&mut hasher, sha256.as_bytes());
                hasher.update(size_bytes.to_le_bytes());
            }
        }

        // 7. Extracted page contents
        let mut pc_stmt = conn.prepare_cached(
            "SELECT id, title, author, description, markdown, plain_text, word_count, extracted_at
             FROM page_contents
             WHERE url_id = ?1
             ORDER BY id ASC",
        )?;
        let pc_rows = pc_stmt.query_map(params![uid], |r| {
            Ok(PageContentFingerprintRow {
                id: r.get(0)?,
                title: r.get(1)?,
                author: r.get(2)?,
                desc: r.get(3)?,
                markdown: r.get(4)?,
                plain_text: r.get(5)?,
                word_count: r.get(6)?,
                extracted_at: r.get(7)?,
            })
        })?;
        for row in pc_rows {
            let item = row?;
            hasher.update(b"pc:");
            hasher.update(item.id.to_le_bytes());
            hash_opt_str(&mut hasher, item.title.as_deref());
            hash_opt_str(&mut hasher, item.author.as_deref());
            hash_opt_str(&mut hasher, item.desc.as_deref());
            hash_opt_str(&mut hasher, item.markdown.as_deref());
            hash_bytes(&mut hasher, item.plain_text.as_bytes());
            hash_opt_i64(&mut hasher, item.word_count);
            hasher.update(item.extracted_at.to_le_bytes());
        }

        // 8. Embeddings
        let mut emb_stmt = conn.prepare_cached(
            "SELECT id, model, text_sample, dimension, created_at
             FROM page_embeddings
             WHERE url_id = ?1
             ORDER BY id ASC",
        )?;
        let emb_rows = emb_stmt.query_map(params![uid], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for row in emb_rows {
            let (eid, model, text_sample, dim, created_at) = row?;
            hasher.update(b"e:");
            hasher.update(eid.to_le_bytes());
            hash_bytes(&mut hasher, model.as_bytes());
            hash_bytes(&mut hasher, text_sample.as_bytes());
            hasher.update(dim.to_le_bytes());
            hasher.update(created_at.to_le_bytes());
        }

        // 9. Topic links
        let mut top_stmt = conn.prepare_cached(
            "SELECT topic_id, confidence FROM url_topics WHERE url_id = ?1 ORDER BY topic_id ASC",
        )?;
        let top_rows = top_stmt.query_map(params![uid], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
        })?;
        for row in top_rows {
            let (topic_id, confidence) = row?;
            hasher.update(b"tp:");
            hasher.update(topic_id.to_le_bytes());
            hasher.update(confidence.to_bits().to_le_bytes());
        }

        // 10. Link health
        let health: Option<(Option<i64>, i64, i64, Option<String>)> = conn
            .query_row(
                "SELECT status_code, is_alive, last_checked_at, error_message
                 FROM link_health
                 WHERE url_id = ?1",
                params![uid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        hasher.update(b"lh:");
        match health {
            Some((code, is_alive, checked_at, err)) => {
                hasher.update([1u8]);
                hash_opt_i64(&mut hasher, code);
                hasher.update(is_alive.to_le_bytes());
                hasher.update(checked_at.to_le_bytes());
                hash_opt_str(&mut hasher, err.as_deref());
            }
            None => hasher.update([0u8]),
        }

        // 11. v21 Documents (by url_id OR canonical_url) + immutable versions + version assets/blobs
        let mut doc_uuids: Vec<String> = Vec::new();
        {
            let url_str_opt: Option<String> = conn
                .query_row("SELECT url FROM urls WHERE id = ?1", params![uid], |r| {
                    r.get(0)
                })
                .optional()?;
            let mut d_stmt = conn.prepare_cached(
                "SELECT doc_uuid, url_id, canonical_url, title, domain, current_version_id, updated_at
                 FROM documents
                 WHERE url_id = ?1 OR (?2 IS NOT NULL AND canonical_url = ?2)
                 ORDER BY doc_uuid ASC",
            )?;
            let d_rows = d_stmt.query_map(params![uid, url_str_opt.as_deref()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })?;
            for row in d_rows {
                let (doc_uuid, d_uid, canonical, title, domain, cur_ver, updated_at) = row?;
                hasher.update(b"doc:");
                hash_bytes(&mut hasher, doc_uuid.as_bytes());
                hash_opt_i64(&mut hasher, d_uid);
                hash_bytes(&mut hasher, canonical.as_bytes());
                hash_opt_str(&mut hasher, title.as_deref());
                hash_opt_str(&mut hasher, domain.as_deref());
                hash_opt_i64(&mut hasher, cur_ver);
                hasher.update(updated_at.to_le_bytes());
                doc_uuids.push(doc_uuid);
            }
        }

        let mut version_ids: Vec<i64> = Vec::new();
        for doc_uuid in &doc_uuids {
            let mut dv_stmt = conn.prepare_cached(
                "SELECT id, version_number, content_sha256, markdown_text, plain_text,
                        sanitized_html_compressed, word_count, capture_method, captured_at, integrity_status
                 FROM document_versions
                 WHERE doc_uuid = ?1
                 ORDER BY id ASC",
            )?;
            let dv_rows = dv_stmt.query_map(params![doc_uuid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<Vec<u8>>>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, String>(9)?,
                ))
            })?;
            for row in dv_rows {
                let (vid, vnum, sha, md, pt, html, wc, method, cap_at, status) = row?;
                hasher.update(b"dv:");
                hasher.update(vid.to_le_bytes());
                hasher.update(vnum.to_le_bytes());
                hash_bytes(&mut hasher, sha.as_bytes());
                hash_opt_str(&mut hasher, md.as_deref());
                hash_bytes(&mut hasher, pt.as_bytes());
                hash_opt_bytes(&mut hasher, html.as_deref());
                hasher.update(wc.to_le_bytes());
                hash_bytes(&mut hasher, method.as_bytes());
                hasher.update(cap_at.to_le_bytes());
                hash_bytes(&mut hasher, status.as_bytes());
                version_ids.push(vid);
            }
        }

        for &vid in &version_ids {
            let mut va_stmt = conn.prepare_cached(
                "SELECT asset_name, blob_sha256, mime_type, size_bytes, status, missing_reason
                 FROM version_assets
                 WHERE version_id = ?1
                 ORDER BY asset_name ASC",
            )?;
            let va_rows = va_stmt.query_map(params![vid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            for row in va_rows {
                let (name, sha, mime, size, status, reason) = row?;
                hasher.update(b"va:");
                hasher.update(vid.to_le_bytes());
                hash_bytes(&mut hasher, name.as_bytes());
                hash_bytes(&mut hasher, sha.as_bytes());
                hash_bytes(&mut hasher, mime.as_bytes());
                hasher.update(size.to_le_bytes());
                hash_bytes(&mut hasher, status.as_bytes());
                hash_opt_str(&mut hasher, reason.as_deref());
            }
        }

        // 12. v21 Workspace items referencing this URL, its documents, or its pinned versions
        {
            let mut ws_stmt = conn.prepare_cached(
                "SELECT id, workspace_id, url_id, doc_uuid, pinned_version_id, quote_anchor, quote_text, note, tags_json, updated_at
                 FROM workspace_items
                 WHERE url_id = ?1
                    OR doc_uuid IN (SELECT doc_uuid FROM documents WHERE url_id = ?1)
                    OR pinned_version_id IN (
                        SELECT dv.id FROM document_versions dv
                        JOIN documents d ON d.doc_uuid = dv.doc_uuid
                        WHERE d.url_id = ?1
                    )
                 ORDER BY id ASC",
            )?;
            let ws_rows = ws_stmt.query_map(params![uid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            })?;
            for row in ws_rows {
                let (wid, wsid, wuid, wdoc, wver, qanchor, qtext, note, tags, updated) = row?;
                hasher.update(b"ws:");
                hasher.update(wid.to_le_bytes());
                hasher.update(wsid.to_le_bytes());
                hash_opt_i64(&mut hasher, wuid);
                hash_opt_str(&mut hasher, wdoc.as_deref());
                hash_opt_i64(&mut hasher, wver);
                hash_opt_str(&mut hasher, qanchor.as_deref());
                hash_opt_str(&mut hasher, qtext.as_deref());
                hash_opt_str(&mut hasher, note.as_deref());
                hash_opt_str(&mut hasher, tags.as_deref());
                hasher.update(updated.to_le_bytes());
            }
        }

        // 13. v22 Topic suggestions
        {
            let mut ts_stmt = conn.prepare_cached(
                "SELECT id, topic_name, reason, confidence, status, applied_tag_id, updated_at
                 FROM topic_suggestions
                 WHERE url_id = ?1
                 ORDER BY id ASC",
            )?;
            let ts_rows = ts_stmt.query_map(params![uid], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })?;
            for row in ts_rows {
                let (sid, name, reason, conf, status, app_tag, updated) = row?;
                hasher.update(b"ts:");
                hasher.update(sid.to_le_bytes());
                hash_bytes(&mut hasher, name.as_bytes());
                hash_bytes(&mut hasher, reason.as_bytes());
                hasher.update(conf.to_bits().to_le_bytes());
                hash_bytes(&mut hasher, status.as_bytes());
                hash_opt_i64(&mut hasher, app_tag);
                hasher.update(updated.to_le_bytes());
            }
        }

        // 14. v22 Model-fingerprinted embeddings
        {
            let mut ev2_stmt = conn.prepare_cached(
                "SELECT model_fingerprint, text_sha256, dimension, updated_at
                 FROM embedding_vectors_v2
                 WHERE url_id = ?1
                 ORDER BY model_fingerprint ASC",
            )?;
            let ev2_rows = ev2_stmt.query_map(params![uid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in ev2_rows {
                let (fp, sha, dim, updated) = row?;
                hasher.update(b"ev2:");
                hash_bytes(&mut hasher, fp.as_bytes());
                hash_bytes(&mut hasher, sha.as_bytes());
                hasher.update(dim.to_le_bytes());
                hasher.update(updated.to_le_bytes());
            }
        }
    }

    // 15. v22 AI QA sessions citing any target URL ID
    let qa_ids = find_referencing_qa_session_ids(conn, url_ids)?;
    hasher.update(b"qa_count:");
    hasher.update((qa_ids.len() as u64).to_le_bytes());
    for qid in qa_ids {
        let row: Option<(String, String, i64, String, i64)> = conn
            .query_row(
                "SELECT question, answer, refused, citations_json, created_at FROM ai_qa_sessions WHERE id = ?1",
                params![qid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((q, a, refused, citations, created)) = row {
            hasher.update(b"qa:");
            hasher.update(qid.to_le_bytes());
            hash_bytes(&mut hasher, q.as_bytes());
            hash_bytes(&mut hasher, a.as_bytes());
            hasher.update(refused.to_le_bytes());
            hash_bytes(&mut hasher, citations.as_bytes());
            hasher.update(created.to_le_bytes());
        }
    }

    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn find_referencing_qa_session_ids(
    conn: &Connection,
    url_ids: &[i64],
) -> AppResult<Vec<i64>> {
    if url_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt =
        conn.prepare_cached("SELECT id, citations_json FROM ai_qa_sessions ORDER BY id ASC")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut matched = Vec::new();
    for row in rows {
        let (id, json_str) = row?;
        if let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(&json_str) {
            let references_target = items.iter().any(|item| {
                item.get("url_id")
                    .and_then(|v| v.as_i64())
                    .map(|u| url_ids.contains(&u))
                    .unwrap_or(false)
            });
            if references_target {
                matched.push(id);
            }
        }
    }
    Ok(matched)
}

fn collect_canonical_urls_and_meta(
    conn: &Connection,
    url_ids: &[i64],
) -> AppResult<Vec<(String, String, String)>> {
    if url_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = url_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let params_ref: Vec<&dyn rusqlite::ToSql> = url_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let mut stmt = conn.prepare(&format!(
        "SELECT url, COALESCE(normalized_url, url), COALESCE(domain, '')
         FROM urls
         WHERE id IN ({placeholders})
         ORDER BY id ASC"
    ))?;
    let rows = stmt.query_map(params_ref.as_slice(), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn count_in_table(conn: &Connection, table: &str, url_ids: &[i64]) -> AppResult<u64> {
    if url_ids.is_empty() {
        return Ok(0);
    }
    let placeholders = url_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE url_id IN ({placeholders})");
    let params_ref: Vec<&dyn rusqlite::ToSql> = url_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let count: i64 = conn.query_row(&sql, params_ref.as_slice(), |r| r.get(0))?;
    Ok(count.max(0) as u64)
}

pub fn preview_forget_page(
    conn: &Connection,
    url_id: i64,
    include_variants: bool,
    session_generation: u64,
) -> AppResult<ForgetPreview> {
    preview_forget_page_with_options(conn, url_id, include_variants, true, session_generation)
}

pub fn preview_forget_page_with_options(
    conn: &Connection,
    url_id: i64,
    include_variants: bool,
    delete_retained_references: bool,
    session_generation: u64,
) -> AppResult<ForgetPreview> {
    let (url, target_url_ids) = resolve_target_url_ids(conn, url_id, include_variants)?;
    let policy_revision = get_privacy_policy_revision(conn)?;
    let content_fingerprint = compute_content_fingerprint(conn, &target_url_ids)?;
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let expires_at = now_ms.saturating_add(PREVIEW_TTL_MS);

    let visit_count = count_in_table(conn, "visits", &target_url_ids)?;
    let tag_link_count = count_in_table(conn, "url_tags", &target_url_ids)?;
    let favorite_count = count_in_table(conn, "favorites", &target_url_ids)?;
    let archive_count = count_in_table(conn, "offline_archives", &target_url_ids)?;
    let embedding_count = count_in_table(conn, "page_embeddings", &target_url_ids)?;
    let topic_link_count = count_in_table(conn, "url_topics", &target_url_ids)?;
    let link_health_count = count_in_table(conn, "link_health", &target_url_ids)?;
    let topic_suggestion_count = count_in_table(conn, "topic_suggestions", &target_url_ids)?;
    let embedding_v2_count = count_in_table(conn, "embedding_vectors_v2", &target_url_ids)?;

    let placeholders = target_url_ids
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let id_params: Vec<&dyn rusqlite::ToSql> = target_url_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();
    let canonical_meta = collect_canonical_urls_and_meta(conn, &target_url_ids)?;
    let canonical_urls: Vec<String> = canonical_meta.iter().map(|(u, _, _)| u.clone()).collect();
    let canon_placeholders = canonical_urls
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let mut doc_params: Vec<&dyn rusqlite::ToSql> = id_params.clone();
    for u in &canonical_urls {
        doc_params.push(u as &dyn rusqlite::ToSql);
    }

    let document_version_count: u64 = if !canonical_urls.is_empty() {
        let c: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM document_versions dv
                 JOIN documents d ON d.doc_uuid = dv.doc_uuid
                 WHERE d.url_id IN ({placeholders}) OR d.canonical_url IN ({canon_placeholders})"
            ),
            doc_params.as_slice(),
            |r| r.get(0),
        )?;
        c.max(0) as u64
    } else {
        0
    };
    let asset_blob_count: u64 = if !canonical_urls.is_empty() {
        let c: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(DISTINCT va.blob_sha256)
                 FROM version_assets va
                 JOIN document_versions dv ON dv.id = va.version_id
                 JOIN documents d ON d.doc_uuid = dv.doc_uuid
                 WHERE d.url_id IN ({placeholders}) OR d.canonical_url IN ({canon_placeholders})"
            ),
            doc_params.as_slice(),
            |r| r.get(0),
        )?;
        c.max(0) as u64
    } else {
        0
    };
    let workspace_item_count: u64 = {
        let mut ws_params: Vec<&dyn rusqlite::ToSql> = id_params.clone();
        ws_params.extend(id_params.iter().copied());
        ws_params.extend(canonical_urls.iter().map(|u| u as &dyn rusqlite::ToSql));
        ws_params.extend(id_params.iter().copied());
        ws_params.extend(canonical_urls.iter().map(|u| u as &dyn rusqlite::ToSql));
        let c: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM workspace_items
                 WHERE url_id IN ({placeholders})
                    OR doc_uuid IN (
                        SELECT doc_uuid FROM documents
                        WHERE url_id IN ({placeholders}) OR canonical_url IN ({canon_placeholders})
                    )
                    OR pinned_version_id IN (
                        SELECT dv.id FROM document_versions dv
                        JOIN documents d ON d.doc_uuid = dv.doc_uuid
                        WHERE d.url_id IN ({placeholders}) OR d.canonical_url IN ({canon_placeholders})
                    )"
            ),
            ws_params.as_slice(),
            |r| r.get(0),
        )?;
        c.max(0) as u64
    };
    let qa_reference_count = find_referencing_qa_session_ids(conn, &target_url_ids)?.len() as u64;

    let preview_token = Uuid::new_v4().to_string();
    {
        let mut store = token_store()
            .lock()
            .map_err(|_| AppError::System("遗忘预览令牌存储不可用".into()))?;
        store.retain(|_, entry| entry.expires_at > now_ms);
        if store.len() >= MAX_PENDING_TOKENS {
            if let Some(oldest_key) = store
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
            {
                store.remove(&oldest_key);
            }
        }
        store.insert(
            preview_token.clone(),
            PendingForgetToken {
                session_generation,
                policy_revision,
                root_url_id: url_id,
                include_variants,
                delete_retained_references,
                target_url_ids: target_url_ids.clone(),
                content_fingerprint,
                expires_at,
            },
        );
    }

    Ok(ForgetPreview {
        preview_token,
        url_id,
        url,
        include_variants,
        url_count: target_url_ids.len() as u64,
        visit_count,
        tag_link_count,
        favorite_count,
        archive_count,
        embedding_count,
        topic_link_count,
        link_health_count,
        document_version_count,
        asset_blob_count,
        topic_suggestion_count,
        embedding_v2_count,
        workspace_item_count,
        qa_reference_count,
        delete_retained_references,
        expires_at,
    })
}

pub fn commit_forget_page(
    conn: &mut Connection,
    preview_token: &str,
    session_generation: u64,
) -> AppResult<ForgetCommitResult> {
    commit_forget_page_checked(conn, preview_token, session_generation, None, None)
}

pub fn commit_forget_page_checked(
    conn: &mut Connection,
    preview_token: &str,
    session_generation: u64,
    expected_url_id: Option<i64>,
    expected_include_variants: Option<bool>,
) -> AppResult<ForgetCommitResult> {
    commit_forget_page_with_options(
        conn,
        preview_token,
        session_generation,
        expected_url_id,
        expected_include_variants,
        None,
    )
}

pub fn commit_forget_page_with_options(
    conn: &mut Connection,
    preview_token: &str,
    session_generation: u64,
    expected_url_id: Option<i64>,
    expected_include_variants: Option<bool>,
    expected_delete_retained_references: Option<bool>,
) -> AppResult<ForgetCommitResult> {
    let expected_uid = expected_url_id.ok_or_else(|| {
        AppError::Security("提交遗忘必须显式指定目标网页 ID，已拒绝未绑定范围的提交".into())
    })?;
    let expected_variants = expected_include_variants.ok_or_else(|| {
        AppError::Security("提交遗忘必须显式指定网址变体范围，已拒绝未绑定范围的提交".into())
    })?;

    let pending = {
        let mut store = token_store()
            .lock()
            .map_err(|_| AppError::System("遗忘预览令牌存储不可用".into()))?;
        store.remove(preview_token)
    }
    .ok_or_else(|| AppError::Security("遗忘预览令牌无效或已使用，请重新预览".into()))?;

    let now_ms = jiff::Timestamp::now().as_millisecond();
    if now_ms > pending.expires_at {
        return Err(AppError::Security("遗忘预览令牌已过期，请重新预览".into()));
    }
    if pending.session_generation != session_generation {
        return Err(AppError::Security(
            "保险库会话已切换，旧遗忘预览令牌已失效，请重新预览".into(),
        ));
    }
    if pending.root_url_id != expected_uid {
        return Err(AppError::Security(
            "目标网页与遗忘预览令牌不匹配，已拒绝提交，请重新预览".into(),
        ));
    }
    if pending.include_variants != expected_variants {
        return Err(AppError::Security(
            "网址变体删除范围与遗忘预览令牌不匹配，已拒绝提交，请重新预览".into(),
        ));
    }
    if let Some(expected_del_refs) = expected_delete_retained_references {
        if pending.delete_retained_references != expected_del_refs {
            return Err(AppError::Security(
                "留存引文/问答删除选项与遗忘预览令牌不匹配，已拒绝提交，请重新预览".into(),
            ));
        }
    }

    let tx = conn.transaction()?;
    let current_policy_revision = get_privacy_policy_revision(&tx)?;
    if current_policy_revision != pending.policy_revision {
        return Err(AppError::Security(
            "隐私策略或历史记录已变化，旧遗忘预览令牌已失效，请重新预览".into(),
        ));
    }
    let (_, current_target_ids) =
        resolve_target_url_ids(&tx, pending.root_url_id, pending.include_variants)?;
    if current_target_ids != pending.target_url_ids {
        return Err(AppError::Security(
            "目标网页或同规范化网址变体集合已变化，旧遗忘预览令牌已失效，请重新预览".into(),
        ));
    }
    let current_fingerprint = compute_content_fingerprint(&tx, &current_target_ids)?;
    if current_fingerprint != pending.content_fingerprint {
        return Err(AppError::Security(
            "目标网页关联内容已变化，旧遗忘预览令牌已失效，请重新预览".into(),
        ));
    }

    let canonical_meta = collect_canonical_urls_and_meta(&tx, &pending.target_url_ids)?;
    let canonical_urls: Vec<String> = canonical_meta.iter().map(|(u, _, _)| u.clone()).collect();

    let placeholders = pending
        .target_url_ids
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let id_params: Vec<&dyn rusqlite::ToSql> = pending
        .target_url_ids
        .iter()
        .map(|id| id as &dyn rusqlite::ToSql)
        .collect();

    // 1. Write minimal exclusion credentials for every visit of the forgotten URLs.
    let numbered = pending
        .target_url_ids
        .iter()
        .enumerate()
        .map(|(idx, _)| format!("?{}", idx + 2))
        .collect::<Vec<_>>()
        .join(",");
    let mut exclusion_params: Vec<&dyn rusqlite::ToSql> = vec![&now_ms];
    exclusion_params.extend(id_params.iter().copied());
    let exclusions_recorded = tx.execute(
        &format!(
            "INSERT OR IGNORE INTO visit_exclusions(
                event_hash, source_id, source_visit_id, deleted_at,
                source_uuid, epoch, native_id, normalized_url, visit_time
             )
             SELECT v.event_hash, v.source_id, v.source_visit_id, ?1,
                    st.source_uuid, COALESCE(st.epoch, 1), v.source_visit_id,
                    u.normalized_url, v.visit_time
             FROM visits v
             LEFT JOIN source_state st ON st.source_id = v.source_id
             LEFT JOIN urls u ON u.id = v.url_id
             WHERE v.url_id IN ({numbered})"
        ),
        exclusion_params.as_slice(),
    )? as u64;

    // 1b. Persist durable page-level forget tombstones so restoring an older backup replays full-page forget (ADR 15).
    let include_variants_flag: i64 = if pending.include_variants { 1 } else { 0 };
    for (canonical_url, normalized_url, domain) in &canonical_meta {
        tx.execute(
            "INSERT INTO page_forget_tombstones(canonical_url, normalized_url, domain, include_variants, forgotten_at)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(canonical_url, normalized_url, include_variants) DO UPDATE SET
                 domain = excluded.domain,
                 forgotten_at = MAX(page_forget_tombstones.forgotten_at, excluded.forgotten_at)",
            params![canonical_url, normalized_url, domain, include_variants_flag, now_ms],
        )?;
    }

    // 2. Handle retained workspace citations and AI QA references according to user's previewed choice.
    let canon_placeholders = canonical_urls
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let workspace_items_affected: u64 = {
        let mut ws_params: Vec<&dyn rusqlite::ToSql> = id_params.clone();
        ws_params.extend(id_params.iter().copied());
        ws_params.extend(canonical_urls.iter().map(|u| u as &dyn rusqlite::ToSql));
        ws_params.extend(id_params.iter().copied());
        ws_params.extend(canonical_urls.iter().map(|u| u as &dyn rusqlite::ToSql));
        if pending.delete_retained_references {
            tx.execute(
                &format!(
                    "DELETE FROM workspace_items
                     WHERE url_id IN ({placeholders})
                        OR doc_uuid IN (
                            SELECT doc_uuid FROM documents
                            WHERE url_id IN ({placeholders}) OR canonical_url IN ({canon_placeholders})
                        )
                        OR pinned_version_id IN (
                            SELECT dv.id FROM document_versions dv
                            JOIN documents d ON d.doc_uuid = dv.doc_uuid
                            WHERE d.url_id IN ({placeholders}) OR d.canonical_url IN ({canon_placeholders})
                        )"
                ),
                ws_params.as_slice(),
            )? as u64
        } else {
            tx.execute(
                &format!(
                    "UPDATE workspace_items
                     SET url_id = NULL, doc_uuid = NULL, pinned_version_id = NULL
                     WHERE url_id IN ({placeholders})
                        OR doc_uuid IN (
                            SELECT doc_uuid FROM documents
                            WHERE url_id IN ({placeholders}) OR canonical_url IN ({canon_placeholders})
                        )
                        OR pinned_version_id IN (
                            SELECT dv.id FROM document_versions dv
                            JOIN documents d ON d.doc_uuid = dv.doc_uuid
                            WHERE d.url_id IN ({placeholders}) OR d.canonical_url IN ({canon_placeholders})
                        )"
                ),
                ws_params.as_slice(),
            )? as u64
        }
    };

    let qa_ids = find_referencing_qa_session_ids(&tx, &pending.target_url_ids)?;
    let mut qa_sessions_deleted = 0u64;
    if pending.delete_retained_references {
        for qid in qa_ids {
            qa_sessions_deleted +=
                tx.execute("DELETE FROM ai_qa_sessions WHERE id = ?1", params![qid])? as u64;
        }
    }

    // 3. Delete visits, tags, favorites, archives, contents, embeddings, topics, link_health, documents, and URLs.
    let visits_deleted = tx.execute(
        &format!("DELETE FROM visits WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )? as u64;
    let _ = tx.execute(
        &format!("DELETE FROM url_tags WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let _ = tx.execute(
        &format!("DELETE FROM favorites WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let mut archive_uuids = Vec::new();
    {
        let mut uuid_stmt = tx.prepare(&format!(
            "SELECT page_uuid FROM offline_archives WHERE url_id IN ({placeholders})"
        ))?;
        let uuid_rows = uuid_stmt.query_map(id_params.as_slice(), |r| r.get::<_, String>(0))?;
        for item in uuid_rows {
            archive_uuids.push(item?);
        }
    }
    for page_uuid in &archive_uuids {
        let _ = tx.execute(
            "DELETE FROM legacy_archive_files WHERE page_uuid = ?1",
            params![page_uuid],
        )?;
    }
    let archives_deleted = tx.execute(
        &format!("DELETE FROM offline_archives WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )? as u64;
    let _ = tx.execute(
        &format!("DELETE FROM page_contents WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let embeddings_deleted = tx.execute(
        &format!("DELETE FROM page_embeddings WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )? as u64;
    let _ = tx.execute(
        &format!("DELETE FROM url_topics WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let _ = tx.execute(
        &format!("DELETE FROM topic_suggestions WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let _ = tx.execute(
        &format!("DELETE FROM embedding_vectors_v2 WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let _ = tx.execute(
        &format!("DELETE FROM link_health WHERE url_id IN ({placeholders})"),
        id_params.as_slice(),
    )?;
    let document_versions_deleted =
        crate::archive::versions::delete_documents_for_urls_and_canonicals(
            &tx,
            &pending.target_url_ids,
            &canonical_urls,
        )?;
    for url_str in &canonical_urls {
        let _ = tx.execute(
            "UPDATE sync_visit_events SET deleted_at = ?1, title = '', canonical_url = ''
             WHERE canonical_url = ?2 AND deleted_at IS NULL",
            params![now_ms, url_str],
        )?;
    }
    let urls_deleted = tx.execute(
        &format!("DELETE FROM urls WHERE id IN ({placeholders})"),
        id_params.as_slice(),
    )? as u64;

    // 4. Bump privacy policy revision so in-flight AI/search/index work is invalidated.
    bump_privacy_policy_revision(&tx)?;
    tx.commit()?;

    Ok(ForgetCommitResult {
        urls_deleted,
        visits_deleted,
        exclusions_recorded,
        archives_deleted,
        embeddings_deleted,
        document_versions_deleted,
        workspace_items_affected,
        qa_sessions_deleted,
    })
}
