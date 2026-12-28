//! T40/T41 immutable document versions, content-addressed encrypted blob deduplication with
//! transactional ref-counting, strict offline HTML sanitization (0 external requests),
//! version diffing, and integrity verification on read.

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use uuid::Uuid;

use crate::database::repository::is_url_hidden;
use crate::error::{AppError, AppResult};

pub const MAX_DOC_MARKDOWN_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DOC_HTML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ASSET_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ASSETS_PER_VERSION: usize = 64;
pub const MAX_TOTAL_BLOB_QUOTA_BYTES: i64 = 2 * 1024 * 1024 * 1024; // 2 GiB

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionAssetInput {
    pub asset_name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveDocumentVersionPayload {
    pub url_id: Option<i64>,
    pub canonical_url: String,
    pub title: Option<String>,
    pub domain: Option<String>,
    pub markdown: Option<String>,
    pub raw_html: Option<String>,
    pub capture_method: String,
    pub extractor_version: Option<String>,
    #[serde(default)]
    pub assets: Vec<VersionAssetInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionAssetInfo {
    pub asset_name: String,
    pub blob_sha256: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub status: String,
    pub missing_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentVersionSummary {
    pub id: i64,
    pub doc_uuid: String,
    pub url_id: Option<i64>,
    pub canonical_url: String,
    pub title: String,
    pub version_number: i64,
    pub content_sha256: String,
    pub word_count: u64,
    pub capture_method: String,
    pub extractor_version: String,
    pub captured_at: i64,
    pub integrity_status: String,
    pub asset_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentVersionDetail {
    pub summary: DocumentVersionSummary,
    pub markdown_text: Option<String>,
    pub plain_text: String,
    pub sanitized_html: Option<String>,
    pub assets: Vec<VersionAssetInfo>,
    pub integrity_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionDiffLine {
    pub kind: String, // "added" | "removed" | "context"
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentVersionDiff {
    pub from_version_id: i64,
    pub to_version_id: i64,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub unchanged_lines: usize,
    pub lines: Vec<VersionDiffLine>,
}

/// Strictly sanitizes HTML using a proper tokenizer + strict tag/attribute/URI whitelist
/// for offline sandboxed reading (Q8, ADR 15 Item 11: 0 scripts, 0 event handlers, 0 forms,
/// 0 external network fetches, 0 javascript:/vbscript:/data: URIs).
pub fn sanitize_offline_html(raw: &str) -> String {
    const DROP_SUBTREE_TAGS: &[&str] = &[
        "script", "style", "iframe", "object", "embed", "applet", "form", "input", "button",
        "select", "textarea", "noscript", "template", "svg", "math", "head", "meta", "link",
        "base", "audio", "video", "source", "track", "canvas", "portal",
    ];
    const ALLOWED_TAGS: &[&str] = &[
        "article",
        "section",
        "main",
        "header",
        "footer",
        "nav",
        "aside",
        "div",
        "span",
        "p",
        "br",
        "hr",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "ul",
        "ol",
        "li",
        "dl",
        "dt",
        "dd",
        "blockquote",
        "pre",
        "code",
        "em",
        "strong",
        "b",
        "i",
        "u",
        "s",
        "del",
        "ins",
        "mark",
        "small",
        "sub",
        "sup",
        "abbr",
        "cite",
        "q",
        "time",
        "table",
        "thead",
        "tbody",
        "tfoot",
        "tr",
        "th",
        "td",
        "caption",
        "figure",
        "figcaption",
        "details",
        "summary",
        "a",
        "img",
    ];
    const VOID_TAGS: &[&str] = &["br", "hr", "img"];

    fn decode_basic_entities(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'&' {
                if let Some(semi_rel) = input[i..].find(';') {
                    let ent = &input[i + 1..i + semi_rel];
                    if ent.len() <= 16 {
                        if let Some(decoded) = match ent.to_ascii_lowercase().as_str() {
                            "amp" => Some('&'),
                            "lt" => Some('<'),
                            "gt" => Some('>'),
                            "quot" => Some('"'),
                            "apos" => Some('\''),
                            "colon" => Some(':'),
                            "tab" => Some('\t'),
                            "newline" => Some('\n'),
                            s if s.starts_with("#x") => u32::from_str_radix(&s[2..], 16)
                                .ok()
                                .and_then(char::from_u32),
                            s if s.starts_with('#') => {
                                s[1..].parse::<u32>().ok().and_then(char::from_u32)
                            }
                            _ => None,
                        } {
                            out.push(decoded);
                            i += semi_rel + 1;
                            continue;
                        }
                    }
                }
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn escape_attr_value(val: &str) -> String {
        let mut out = String::with_capacity(val.len());
        for ch in val.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '"' => out.push_str("&quot;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                _ => out.push(ch),
            }
        }
        out
    }

    fn sanitize_offline_href(raw_val: &str) -> Option<String> {
        let decoded = decode_basic_entities(raw_val);
        let stripped: String = decoded
            .chars()
            .filter(|c| !c.is_control() && !c.is_whitespace())
            .collect();
        if stripped.is_empty() {
            return None;
        }
        // Offline reader allows internal fragment anchors only (`#section`), blocking JS/data/external nav.
        stripped.starts_with('#').then_some(stripped)
    }

    fn sanitize_offline_img_src(raw_val: &str) -> Option<String> {
        let decoded = decode_basic_entities(raw_val);
        let stripped: String = decoded
            .chars()
            .filter(|c| !c.is_control() && !c.is_whitespace())
            .collect();
        if stripped.is_empty() {
            return None;
        }
        let lower = stripped.to_ascii_lowercase();
        // Block any URI scheme (http:, https:, data:, javascript:, file:, etc.), protocol-relative //, backslashes, or traversal ..
        if lower.contains(':')
            || lower.starts_with("//")
            || lower.contains("..")
            || stripped.contains('\\')
        {
            return None;
        }
        // Only local relative asset paths (e.g. `assets/diagram.png`)
        stripped.starts_with("assets/").then_some(stripped)
    }

    fn find_rawtext_close_tag(raw: &str, from: usize, tag_name: &str) -> Option<usize> {
        let bytes = raw.as_bytes();
        let tag_bytes = tag_name.as_bytes();
        let mut pos = from;
        while pos + 2 + tag_bytes.len() <= bytes.len() {
            if bytes[pos] == b'<' && bytes[pos + 1] == b'/' {
                let candidate = &bytes[pos + 2..pos + 2 + tag_bytes.len()];
                if candidate.eq_ignore_ascii_case(tag_bytes) {
                    let after = pos + 2 + tag_bytes.len();
                    if after < bytes.len()
                        && (bytes[after].is_ascii_whitespace()
                            || bytes[after] == b'>'
                            || bytes[after] == b'/')
                    {
                        if let Some(gt_rel) = raw[after..].find('>') {
                            return Some(after + gt_rel + 1);
                        }
                        return None;
                    }
                }
            }
            pos += 1;
        }
        None
    }

    fn parse_attributes(attr_src: &str) -> Vec<(String, String)> {
        let bytes = attr_src.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut attrs = Vec::new();
        while i < len {
            while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
                i += 1;
            }
            if i >= len {
                break;
            }
            let name_start = i;
            while i < len
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'='
                && bytes[i] != b'/'
                && bytes[i] != b'>'
            {
                i += 1;
            }
            let name = attr_src[name_start..i].to_ascii_lowercase();
            if name.is_empty() {
                i += 1;
                continue;
            }
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let mut val = String::new();
            if i < len && bytes[i] == b'=' {
                i += 1;
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let quote = bytes[i];
                    i += 1;
                    let val_start = i;
                    while i < len && bytes[i] != quote {
                        i += 1;
                    }
                    val = attr_src[val_start..i].to_string();
                    if i < len && bytes[i] == quote {
                        i += 1;
                    }
                } else {
                    let val_start = i;
                    while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    val = attr_src[val_start..i].to_string();
                }
            }
            attrs.push((name, val));
        }
        attrs
    }

    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len);
    let mut drop_stack: Vec<String> = Vec::new();

    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if drop_stack.is_empty() {
                out.push_str(&raw[start..i]);
            }
            continue;
        }

        // Comment <!-- ... --> (including HTML5 abrupt-closing <!--> and <!--->)
        if raw[i..].starts_with("<!--") {
            if raw[i..].starts_with("<!-->") {
                i += 5;
            } else if raw[i..].starts_with("<!--->") {
                i += 6;
            } else {
                let tail = &raw[i + 4..];
                let end_pos = match (tail.find("-->"), tail.find("--!>")) {
                    (Some(a), Some(b)) if a <= b => Some(a + 3),
                    (Some(_), Some(b)) => Some(b + 4),
                    (Some(a), None) => Some(a + 3),
                    (None, Some(b)) => Some(b + 4),
                    (None, None) => None,
                };
                if let Some(advance) = end_pos {
                    i = i + 4 + advance;
                } else {
                    break;
                }
            }
            continue;
        }
        // Doctype / Processing instruction / CDATA: <! ... > or <? ... >
        if i + 1 < len && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
            if let Some(gt_rel) = raw[i..].find('>') {
                i += gt_rel + 1;
            } else {
                break;
            }
            continue;
        }

        // Find end of tag respecting quoted attribute strings
        let tag_start = i;
        i += 1;
        let mut quote: Option<u8> = None;
        while i < len {
            let b = bytes[i];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => break,
                None => {}
            }
            i += 1;
        }
        if i >= len {
            // Unclosed tag at EOF -> drop safely
            break;
        }
        let tag_inner = raw[tag_start + 1..i].trim();
        i += 1; // consume '>'
        if tag_inner.is_empty() {
            continue;
        }

        let is_closing = tag_inner.starts_with('/');
        let body = if is_closing {
            tag_inner[1..].trim()
        } else {
            tag_inner
        };
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(body.len());
        let tag_name = body[..name_end].to_ascii_lowercase();
        if tag_name.is_empty() {
            continue;
        }

        if is_closing {
            if let Some(pos) = drop_stack.iter().rposition(|t| t == &tag_name) {
                drop_stack.truncate(pos);
                continue;
            }
            if drop_stack.is_empty()
                && ALLOWED_TAGS.contains(&tag_name.as_str())
                && !VOID_TAGS.contains(&tag_name.as_str())
            {
                out.push_str("</");
                out.push_str(&tag_name);
                out.push('>');
            }
            continue;
        }

        let self_closing = body.ends_with('/');
        if DROP_SUBTREE_TAGS.contains(&tag_name.as_str()) {
            if !self_closing
                && matches!(
                    tag_name.as_str(),
                    "script" | "style" | "textarea" | "noscript"
                )
            {
                if let Some(close_end) = find_rawtext_close_tag(raw, i, &tag_name) {
                    i = close_end;
                    continue;
                }
                break;
            }
            if !self_closing
                && !matches!(
                    tag_name.as_str(),
                    "input" | "meta" | "link" | "base" | "embed" | "source" | "track"
                )
            {
                drop_stack.push(tag_name);
            }
            continue;
        }

        if !drop_stack.is_empty() {
            continue;
        }
        if !ALLOWED_TAGS.contains(&tag_name.as_str()) {
            // Unknown/disallowed container tag (e.g. <html>, <body>): drop tag wrapper, keep safe inner text/children.
            continue;
        }

        let attr_src = body[name_end..].trim_end_matches('/').trim();
        let attrs = parse_attributes(attr_src);
        out.push('<');
        out.push_str(&tag_name);
        for (attr_name, attr_val) in attrs {
            // Strict attribute whitelist per tag; never permit on*, style, srcset, xlink:href, etc.
            if attr_name.starts_with("on") {
                continue;
            }
            let sanitized_val: Option<String> = match (tag_name.as_str(), attr_name.as_str()) {
                ("a", "href") => sanitize_offline_href(&attr_val),
                ("img", "src") => sanitize_offline_img_src(&attr_val),
                ("img", "alt" | "title" | "width" | "height") => Some(attr_val),
                ("td" | "th", "colspan" | "rowspan")
                    if attr_val.chars().all(|c| c.is_ascii_digit()) =>
                {
                    Some(attr_val)
                }
                ("time", "datetime") => Some(attr_val),
                (_, "title" | "lang" | "dir") => Some(attr_val),
                _ => None,
            };
            if let Some(clean_val) = sanitized_val {
                out.push(' ');
                out.push_str(&attr_name);
                out.push_str("=\"");
                out.push_str(&escape_attr_value(&clean_val));
                out.push('"');
            }
        }
        if VOID_TAGS.contains(&tag_name.as_str()) {
            out.push_str(" />");
        } else {
            out.push('>');
        }
    }
    out
}

/// Extracts clean plain text from HTML or Markdown for FTS5 indexing and anchor location.
pub fn extract_plain_text(markdown: Option<&str>, sanitized_html: Option<&str>) -> String {
    if let Some(md) = markdown.filter(|m| !m.trim().is_empty()) {
        return md
            .lines()
            .map(|l| l.trim_start_matches(['#', '>', '-', '*', ' ']).trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(html) = sanitized_html {
        let mut out = String::with_capacity(html.len() / 2);
        let mut in_tag = false;
        for ch in html.chars() {
            match ch {
                '<' => {
                    in_tag = true;
                    if !out.ends_with(' ') && !out.ends_with('\n') {
                        out.push(' ');
                    }
                }
                '>' => in_tag = false,
                _ if !in_tag => out.push(ch),
                _ => {}
            }
        }
        return out.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    String::new()
}

fn compress_bytes(input: &[u8]) -> AppResult<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input)?;
    Ok(encoder.finish()?)
}

fn decompress_bytes(input: &[u8], limit: usize) -> AppResult<String> {
    let decoder = GzDecoder::new(input);
    let mut out = Vec::new();
    decoder.take((limit + 1) as u64).read_to_end(&mut out)?;
    if out.len() > limit {
        return Err(AppError::Security(
            "解压后的离线快照超出安全体积上限".into(),
        ));
    }
    String::from_utf8(out).map_err(|_| AppError::Parse("离线快照 UTF-8 解码失败".into()))
}

fn compute_version_digest(
    markdown: Option<&str>,
    plain_text: &str,
    sanitized_html: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    if let Some(md) = markdown {
        hasher.update(b"md:");
        hasher.update((md.len() as u64).to_le_bytes());
        hasher.update(md.as_bytes());
    }
    hasher.update(b"pt:");
    hasher.update((plain_text.len() as u64).to_le_bytes());
    hasher.update(plain_text.as_bytes());
    if let Some(html) = sanitized_html {
        hasher.update(b"ht:");
        hasher.update((html.len() as u64).to_le_bytes());
        hasher.update(html.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Saves a new immutable document version with content-addressed asset deduplication and quota checks.
/// Any error rolls back cleanly and NEVER overwrites a previous verified version (T40/T41).
pub fn save_document_version(
    conn: &mut Connection,
    payload: SaveDocumentVersionPayload,
) -> AppResult<DocumentVersionSummary> {
    let canonical = payload.canonical_url.trim().to_string();
    if canonical.is_empty() {
        return Err(AppError::Parse("文档规范 URL 不能为空".into()));
    }
    if let Some(ref md) = payload.markdown {
        if md.len() > MAX_DOC_MARKDOWN_BYTES {
            return Err(AppError::Security(
                "正文 Markdown 超出 8 MiB 安全上限".into(),
            ));
        }
    }
    if let Some(ref html) = payload.raw_html {
        if html.len() > MAX_DOC_HTML_BYTES {
            return Err(AppError::Security(
                "原始 HTML 快照超出 16 MiB 安全上限".into(),
            ));
        }
    }
    if payload.assets.len() > MAX_ASSETS_PER_VERSION {
        return Err(AppError::Security(format!(
            "单版本附件数量超出上限 ({MAX_ASSETS_PER_VERSION})"
        )));
    }
    for asset in &payload.assets {
        if asset.bytes.len() > MAX_ASSET_BYTES {
            return Err(AppError::Security("单个附件体积超出 8 MiB 安全上限".into()));
        }
    }

    let sanitized_html = payload.raw_html.as_deref().map(sanitize_offline_html);
    let plain_text = extract_plain_text(payload.markdown.as_deref(), sanitized_html.as_deref());
    let word_count = plain_text.split_whitespace().count() as u64;
    let content_sha256 = compute_version_digest(
        payload.markdown.as_deref(),
        &plain_text,
        sanitized_html.as_deref(),
    );
    let compressed_html = match sanitized_html.as_deref() {
        Some(h) => Some(compress_bytes(h.as_bytes())?),
        None => None,
    };

    let now = jiff::Timestamp::now().as_millisecond();
    let extractor = payload
        .extractor_version
        .unwrap_or_else(|| "browsory-extractor-v1".into());
    let title = payload.title.unwrap_or_else(|| canonical.clone());
    let domain = payload.domain.unwrap_or_else(|| {
        url::Url::parse(&canonical)
            .ok()
            .and_then(|u| u.host_str().map(str::to_lowercase))
            .unwrap_or_default()
    });

    if is_url_hidden(conn, &domain, &canonical)? {
        return Err(AppError::Security(
            "该网址命中隐藏隐私规则，拒绝写入离线归档".into(),
        ));
    }

    let tx = conn.transaction()?;

    if let Some(uid) = payload.url_id {
        let Some((u_url, u_domain)) = tx
            .query_row(
                "SELECT url, COALESCE(domain, '') FROM urls WHERE id = ?1",
                params![uid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Err(AppError::Other("关联网址记录不存在".into()));
        };
        if is_url_hidden(&tx, &u_domain, &u_url)? {
            return Err(AppError::Security(
                "关联网址命中隐藏隐私规则，拒绝写入离线归档".into(),
            ));
        }
        let u_norm = crate::history::normalize::normalize_url(&u_url).normalized_url;
        let c_norm = crate::history::normalize::normalize_url(&canonical).normalized_url;
        if u_url != canonical && u_norm != c_norm {
            return Err(AppError::Security(
                "文档规范 URL 与关联网址归属不一致，拒绝混合写入".into(),
            ));
        }
    }

    // Enforce global encrypted blob store quota
    let current_blob_bytes: i64 = tx.query_row(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM content_blobs",
        [],
        |r| r.get(0),
    )?;
    let incoming_bytes: i64 = payload.assets.iter().map(|a| a.bytes.len() as i64).sum();
    if current_blob_bytes.saturating_add(incoming_bytes) > MAX_TOTAL_BLOB_QUOTA_BYTES {
        return Err(AppError::System(
            "离线附件加密对象存储已达 2 GiB 配额上限".into(),
        ));
    }

    // Resolve or create document container
    let existing_doc: Option<(String, String, String)> = if let Some(uid) = payload.url_id {
        tx.query_row(
            "SELECT doc_uuid, canonical_url, COALESCE(domain, '') FROM documents WHERE url_id = ?1 OR canonical_url = ?2 LIMIT 1",
            params![uid, &canonical],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT doc_uuid, canonical_url, COALESCE(domain, '') FROM documents WHERE canonical_url = ?1 LIMIT 1",
            params![&canonical],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    };

    let doc_uuid = match existing_doc {
        Some((uuid, existing_canonical, existing_domain)) => {
            if is_url_hidden(&tx, &existing_domain, &existing_canonical)? {
                return Err(AppError::Security(
                    "目标归档文档命中隐藏隐私规则，拒绝写入新版本".into(),
                ));
            }
            uuid
        }
        None => {
            let uuid = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO documents(doc_uuid, url_id, canonical_url, title, domain, created_at, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![&uuid, payload.url_id, &canonical, &title, &domain, now],
            )?;
            uuid
        }
    };

    let next_version: i64 = tx.query_row(
        "SELECT COALESCE(MAX(version_number), 0) + 1 FROM document_versions WHERE doc_uuid = ?1",
        params![&doc_uuid],
        |r| r.get(0),
    )?;

    tx.execute(
        "INSERT INTO document_versions(
            doc_uuid, version_number, content_sha256, markdown_text, plain_text,
            sanitized_html_compressed, word_count, capture_method, extractor_version,
            captured_at, integrity_status
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'verified')",
        params![
            &doc_uuid,
            next_version,
            &content_sha256,
            payload.markdown.as_deref(),
            &plain_text,
            compressed_html.as_deref(),
            word_count as i64,
            &payload.capture_method,
            &extractor,
            now
        ],
    )?;
    let version_id = tx.last_insert_rowid();

    // Content-addressed asset deduplication with atomic ref-counting
    for asset in &payload.assets {
        let asset_sha = hex::encode(Sha256::digest(&asset.bytes));
        let size = asset.bytes.len() as i64;
        tx.execute(
            "INSERT INTO content_blobs(sha256, mime_type, size_bytes, content, ref_count, created_at)
             VALUES(?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(sha256) DO UPDATE SET ref_count = content_blobs.ref_count + 1",
            params![&asset_sha, &asset.mime_type, size, asset.bytes.as_slice(), now],
        )?;
        tx.execute(
            "INSERT INTO version_assets(version_id, asset_name, blob_sha256, mime_type, size_bytes, status)
             VALUES(?1, ?2, ?3, ?4, ?5, 'stored')",
            params![version_id, &asset.asset_name, &asset_sha, &asset.mime_type, size],
        )?;
    }

    tx.execute(
        "UPDATE documents SET current_version_id = ?1, title = ?2, updated_at = ?3 WHERE doc_uuid = ?4",
        params![version_id, &title, now, &doc_uuid],
    )?;

    tx.commit()?;

    Ok(DocumentVersionSummary {
        id: version_id,
        doc_uuid,
        url_id: payload.url_id,
        canonical_url: canonical,
        title,
        version_number: next_version,
        content_sha256,
        word_count,
        capture_method: payload.capture_method,
        extractor_version: extractor,
        captured_at: now,
        integrity_status: "verified".into(),
        asset_count: payload.assets.len() as u64,
    })
}

pub fn list_document_versions(
    conn: &Connection,
    url_id: Option<i64>,
    doc_uuid: Option<&str>,
) -> AppResult<Vec<DocumentVersionSummary>> {
    query_versions(conn, url_id, doc_uuid, None)
}

pub(crate) fn list_snapshot_pages(
    conn: &Connection,
    query: &str,
    offset: u32,
) -> AppResult<Vec<DocumentVersionSummary>> {
    query_versions(conn, None, None, Some((query, offset)))
}

fn query_versions(
    conn: &Connection,
    url_id: Option<i64>,
    doc_uuid: Option<&str>,
    catalog: Option<(&str, u32)>,
) -> AppResult<Vec<DocumentVersionSummary>> {
    let active_rules = crate::database::repository::get_active_privacy_rules(conn)?;
    let mut conditions = Vec::new();
    let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some((query, _)) = catalog {
        conditions.push("d.current_version_id = dv.id".into());
        let term = query.trim();
        if !term.is_empty() {
            conditions.push(
                "(instr(lower(d.title), lower(?)) OR instr(lower(d.canonical_url), lower(?)))"
                    .into(),
            );
            param_values.push(Box::new(term.to_owned()));
            param_values.push(Box::new(term.to_owned()));
        }
    }
    if let Some(uid) = url_id {
        conditions.push("d.url_id = ?".to_string());
        param_values.push(Box::new(uid));
    } else if let Some(du) = doc_uuid {
        conditions.push("d.doc_uuid = ?".to_string());
        param_values.push(Box::new(du.to_string()));
    }
    crate::database::repository::build_hidden_rule_conditions(
        &active_rules,
        "d.domain",
        "d.canonical_url",
        &mut conditions,
        &mut param_values,
    );
    crate::database::repository::build_hidden_rule_conditions(
        &active_rules,
        "u.domain",
        "u.url",
        &mut conditions,
        &mut param_values,
    );
    let where_sql = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let (order_sql, limit_sql) = if let Some((_, offset)) = catalog {
        param_values.push(Box::new(i64::from(offset)));
        (
            "ORDER BY dv.captured_at DESC, dv.id DESC",
            "LIMIT 51 OFFSET ?",
        )
    } else if url_id.is_some() || doc_uuid.is_some() {
        ("ORDER BY dv.version_number DESC", "")
    } else {
        ("ORDER BY dv.captured_at DESC", "LIMIT 100")
    };
    let sql = format!(
        "SELECT dv.id, dv.doc_uuid, d.url_id, d.canonical_url, COALESCE(d.title, ''),
                COALESCE(d.domain, ''), u.url, COALESCE(u.domain, ''),
                dv.version_number, dv.content_sha256, dv.word_count,
                dv.capture_method, dv.extractor_version, dv.captured_at, dv.integrity_status,
                (SELECT COUNT(*) FROM version_assets va WHERE va.version_id = dv.id)
         FROM document_versions dv
         JOIN documents d ON d.doc_uuid = dv.doc_uuid
         LEFT JOIN urls u ON u.id = d.url_id
         {where_sql}
         {order_sql}
         {limit_sql}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let params_ref: Vec<&dyn rusqlite::ToSql> = param_values.iter().map(|b| b.as_ref()).collect();

    let raw: Vec<(String, Option<String>, String, DocumentVersionSummary)> = stmt
        .query_map(params_ref.as_slice(), |r| {
            let domain: String = r.get(5)?;
            let linked_url: Option<String> = r.get(6)?;
            let linked_domain: String = r.get(7)?;
            Ok((
                domain,
                linked_url,
                linked_domain,
                DocumentVersionSummary {
                    id: r.get(0)?,
                    doc_uuid: r.get(1)?,
                    url_id: r.get(2)?,
                    canonical_url: r.get(3)?,
                    title: r.get(4)?,
                    version_number: r.get(8)?,
                    content_sha256: r.get(9)?,
                    word_count: r.get::<_, i64>(10)?.max(0) as u64,
                    capture_method: r.get(11)?,
                    extractor_version: r.get(12)?,
                    captured_at: r.get(13)?,
                    integrity_status: r.get(14)?,
                    asset_count: r.get::<_, i64>(15)?.max(0) as u64,
                },
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut visible = Vec::new();
    for (domain, linked_url, linked_domain, item) in raw {
        if is_url_hidden(conn, &domain, &item.canonical_url)? {
            continue;
        }
        if let Some(ref lu) = linked_url {
            if is_url_hidden(conn, &linked_domain, lu)? {
                continue;
            }
        }
        visible.push(item);
    }
    Ok(visible)
}

/// Reads a specific document version, enforces hidden rules, and verifies SHA-256 content + blob integrity!
pub fn get_document_version(
    conn: &Connection,
    version_id: i64,
) -> AppResult<Option<DocumentVersionDetail>> {
    type VersionRow = (
        i64,
        String,
        Option<i64>,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        String,
        Option<Vec<u8>>,
        i64,
        String,
        String,
        i64,
        String,
    );
    let row: Option<VersionRow> = conn
        .query_row(
            "SELECT dv.id, dv.doc_uuid, d.url_id, d.canonical_url, COALESCE(d.title, ''),
                    COALESCE(d.domain, ''), dv.version_number, dv.content_sha256,
                    dv.markdown_text, dv.plain_text, dv.sanitized_html_compressed,
                    dv.word_count, dv.capture_method, dv.extractor_version,
                    dv.captured_at, dv.integrity_status
             FROM document_versions dv
             JOIN documents d ON d.doc_uuid = dv.doc_uuid
             WHERE dv.id = ?1",
            params![version_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                ))
            },
        )
        .optional()?;

    let Some((
        id,
        doc_uuid,
        url_id,
        canonical_url,
        title,
        domain,
        version_number,
        stored_sha,
        markdown_text,
        plain_text,
        compressed_html,
        word_count,
        capture_method,
        extractor_version,
        captured_at,
        integrity_status,
    )) = row
    else {
        return Ok(None);
    };

    if is_url_hidden(conn, &domain, &canonical_url)? {
        return Ok(None);
    }

    if let Some(uid) = url_id {
        let linked: Option<(String, String)> = conn
            .query_row(
                "SELECT COALESCE(domain, ''), url FROM urls WHERE id = ?1",
                [uid],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((linked_domain, linked_url)) = linked {
            if is_url_hidden(conn, &linked_domain, &linked_url)? {
                return Ok(None);
            }
        }
    }

    let sanitized_html = match compressed_html {
        Some(bytes) => Some(decompress_bytes(&bytes, MAX_DOC_HTML_BYTES)?),
        None => None,
    };

    let recomputed_sha = compute_version_digest(
        markdown_text.as_deref(),
        &plain_text,
        sanitized_html.as_deref(),
    );
    let mut integrity_verified = recomputed_sha == stored_sha;

    let mut asset_stmt = conn.prepare(
        "SELECT va.asset_name, va.blob_sha256, va.mime_type, va.size_bytes, va.status, va.missing_reason, cb.content
         FROM version_assets va
         LEFT JOIN content_blobs cb ON cb.sha256 = va.blob_sha256
         WHERE va.version_id = ?1
         ORDER BY va.asset_name ASC",
    )?;
    let mut assets = Vec::new();
    let asset_rows = asset_stmt.query_map(params![id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<Vec<u8>>>(6)?,
        ))
    })?;
    for row in asset_rows {
        let (name, sha, mime, size_b, mut status, mut missing_reason, blob_opt) = row?;
        match blob_opt {
            Some(bytes) => {
                let actual = hex::encode(Sha256::digest(&bytes));
                if actual != sha {
                    integrity_verified = false;
                    status = "corrupted".into();
                    missing_reason = Some("附件 SHA-256 校验不匹配".into());
                }
            }
            None => {
                integrity_verified = false;
                status = "missing".into();
                missing_reason = Some("加密对象缺失".into());
            }
        }
        assets.push(VersionAssetInfo {
            asset_name: name,
            blob_sha256: sha,
            mime_type: mime,
            size_bytes: size_b.max(0) as u64,
            status,
            missing_reason,
        });
    }

    Ok(Some(DocumentVersionDetail {
        summary: DocumentVersionSummary {
            id,
            doc_uuid,
            url_id,
            canonical_url,
            title,
            version_number,
            content_sha256: stored_sha,
            word_count: word_count.max(0) as u64,
            capture_method,
            extractor_version,
            captured_at,
            integrity_status: if integrity_verified {
                integrity_status
            } else {
                "corrupted".into()
            },
            asset_count: assets.len() as u64,
        },
        markdown_text,
        plain_text,
        sanitized_html,
        assets,
        integrity_verified,
    }))
}

/// Computes a deterministic line-level diff between two document versions (T41).
pub fn diff_document_versions(
    conn: &Connection,
    from_version_id: i64,
    to_version_id: i64,
) -> AppResult<DocumentVersionDiff> {
    let v1 = get_document_version(conn, from_version_id)?
        .ok_or_else(|| AppError::Other("起始文档版本不存在或无权限访问".into()))?;
    let v2 = get_document_version(conn, to_version_id)?
        .ok_or_else(|| AppError::Other("目标文档版本不存在或无权限访问".into()))?;

    let a_lines: Vec<&str> = v1.plain_text.lines().collect();
    let b_lines: Vec<&str> = v2.plain_text.lines().collect();
    let a_set: std::collections::HashSet<&str> = a_lines.iter().copied().collect();
    let b_set: std::collections::HashSet<&str> = b_lines.iter().copied().collect();

    let mut lines = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut unchanged = 0usize;

    for l in &a_lines {
        if !b_set.contains(l) {
            removed += 1;
            lines.push(VersionDiffLine {
                kind: "removed".into(),
                text: (*l).to_string(),
            });
        }
    }
    for l in &b_lines {
        if a_set.contains(l) {
            unchanged += 1;
            lines.push(VersionDiffLine {
                kind: "context".into(),
                text: (*l).to_string(),
            });
        } else {
            added += 1;
            lines.push(VersionDiffLine {
                kind: "added".into(),
                text: (*l).to_string(),
            });
        }
    }

    Ok(DocumentVersionDiff {
        from_version_id,
        to_version_id,
        added_lines: added,
        removed_lines: removed,
        unchanged_lines: unchanged,
        lines,
    })
}

/// Deletes a single document version atomically, decrementing blob ref-counts and GCing unreferenced blobs,
/// and promoting the latest remaining version as `current_version_id` (T40/T41).
pub fn delete_document_version(conn: &mut Connection, version_id: i64) -> AppResult<bool> {
    let tx = conn.transaction()?;
    type DeleteVerMeta = (String, String, String, Option<String>, String);
    let meta: Option<DeleteVerMeta> = tx
        .query_row(
            "SELECT dv.doc_uuid, d.canonical_url, COALESCE(d.domain, ''),
                    u.url, COALESCE(u.domain, '')
             FROM document_versions dv
             JOIN documents d ON d.doc_uuid = dv.doc_uuid
             LEFT JOIN urls u ON u.id = d.url_id
             WHERE dv.id = ?1",
            params![version_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((doc_uuid, canonical_url, domain, linked_url, linked_domain)) = meta else {
        return Ok(false);
    };
    if is_url_hidden(&tx, &domain, &canonical_url)?
        || linked_url
            .as_deref()
            .is_some_and(|u| is_url_hidden(&tx, &linked_domain, u).unwrap_or(true))
    {
        return Err(AppError::Security(
            "该归档版本命中隐藏隐私规则，拒绝删除".into(),
        ));
    }

    let mut blob_shas = Vec::new();
    {
        let mut stmt =
            tx.prepare("SELECT blob_sha256 FROM version_assets WHERE version_id = ?1")?;
        let rows = stmt.query_map(params![version_id], |r| r.get::<_, String>(0))?;
        for r in rows {
            blob_shas.push(r?);
        }
    }

    tx.execute(
        "DELETE FROM version_assets WHERE version_id = ?1",
        params![version_id],
    )?;
    tx.execute(
        "DELETE FROM document_versions WHERE id = ?1",
        params![version_id],
    )?;

    for sha in blob_shas {
        tx.execute(
            "UPDATE content_blobs SET ref_count = MAX(ref_count - 1, 0) WHERE sha256 = ?1",
            params![&sha],
        )?;
        tx.execute(
            "DELETE FROM content_blobs WHERE sha256 = ?1 AND ref_count <= 0",
            params![&sha],
        )?;
    }

    let next_current: Option<i64> = tx
        .query_row(
            "SELECT id FROM document_versions WHERE doc_uuid = ?1 ORDER BY version_number DESC LIMIT 1",
            params![&doc_uuid],
            |r| r.get(0),
        )
        .optional()?;
    match next_current {
        Some(vid) => {
            tx.execute(
                "UPDATE documents SET current_version_id = ?1, updated_at = ?2 WHERE doc_uuid = ?3",
                params![vid, jiff::Timestamp::now().as_millisecond(), &doc_uuid],
            )?;
        }
        None => {
            tx.execute(
                "DELETE FROM documents WHERE doc_uuid = ?1",
                params![&doc_uuid],
            )?;
        }
    }

    tx.commit()?;
    Ok(true)
}

/// Deletes all documents (and cascades their versions/assets) belonging to `url_ids` or matching
/// `canonical_urls` inside an existing transaction, decrementing `content_blobs.ref_count` and
/// garbage-collecting orphaned blobs so forgotten pages leave zero recoverable encrypted assets.
pub fn delete_documents_for_urls(
    tx: &rusqlite::Transaction<'_>,
    url_ids: &[i64],
) -> AppResult<u64> {
    delete_documents_for_urls_and_canonicals(tx, url_ids, &[])
}

pub fn delete_documents_for_urls_and_canonicals(
    tx: &rusqlite::Transaction<'_>,
    url_ids: &[i64],
    canonical_urls: &[String],
) -> AppResult<u64> {
    if url_ids.is_empty() && canonical_urls.is_empty() {
        return Ok(0);
    }

    let mut doc_uuids: Vec<String> = Vec::new();
    if !url_ids.is_empty() {
        let placeholders = vec!["?"; url_ids.len()].join(", ");
        let id_params: Vec<&dyn rusqlite::ToSql> = url_ids
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let mut stmt = tx.prepare(&format!(
            "SELECT doc_uuid FROM documents WHERE url_id IN ({placeholders})"
        ))?;
        let rows = stmt.query_map(id_params.as_slice(), |r| r.get::<_, String>(0))?;
        for row in rows {
            let uuid = row?;
            if !doc_uuids.contains(&uuid) {
                doc_uuids.push(uuid);
            }
        }
    }
    if !canonical_urls.is_empty() {
        let placeholders = vec!["?"; canonical_urls.len()].join(", ");
        let url_params: Vec<&dyn rusqlite::ToSql> = canonical_urls
            .iter()
            .map(|u| u as &dyn rusqlite::ToSql)
            .collect();
        let mut stmt = tx.prepare(&format!(
            "SELECT doc_uuid FROM documents WHERE canonical_url IN ({placeholders})"
        ))?;
        let rows = stmt.query_map(url_params.as_slice(), |r| r.get::<_, String>(0))?;
        for row in rows {
            let uuid = row?;
            if !doc_uuids.contains(&uuid) {
                doc_uuids.push(uuid);
            }
        }
    }

    if doc_uuids.is_empty() {
        return Ok(0);
    }

    let placeholders = vec!["?"; doc_uuids.len()].join(", ");
    let uuid_params: Vec<&dyn rusqlite::ToSql> = doc_uuids
        .iter()
        .map(|u| u as &dyn rusqlite::ToSql)
        .collect();

    let mut blob_shas = Vec::new();
    {
        let sql = format!(
            "SELECT va.blob_sha256
             FROM version_assets va
             JOIN document_versions dv ON dv.id = va.version_id
             WHERE dv.doc_uuid IN ({placeholders})"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(uuid_params.as_slice(), |r| r.get::<_, String>(0))?;
        for row in rows {
            blob_shas.push(row?);
        }
    }

    let versions_deleted: u64 = {
        let sql =
            format!("SELECT COUNT(*) FROM document_versions WHERE doc_uuid IN ({placeholders})");
        let c: i64 = tx.query_row(&sql, uuid_params.as_slice(), |r| r.get(0))?;
        c.max(0) as u64
    };

    let _ = tx.execute(
        &format!("DELETE FROM documents WHERE doc_uuid IN ({placeholders})"),
        uuid_params.as_slice(),
    )?;

    for sha in blob_shas {
        tx.execute(
            "UPDATE content_blobs SET ref_count = MAX(ref_count - 1, 0) WHERE sha256 = ?1",
            params![&sha],
        )?;
        tx.execute(
            "DELETE FROM content_blobs WHERE sha256 = ?1 AND ref_count <= 0",
            params![&sha],
        )?;
    }

    Ok(versions_deleted)
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn catalog_pages_by_document_and_filters_hidden_pages_before_paging() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::database::migrations::run_migrations(&mut conn).unwrap();
        for n in 0..53 {
            let url = format!("https://page{n}.example.com/story");
            save_document_version(
                &mut conn,
                SaveDocumentVersionPayload {
                    url_id: None,
                    canonical_url: url,
                    title: Some(format!("Memory {n}")),
                    domain: None,
                    markdown: Some("A preserved paragraph".into()),
                    raw_html: None,
                    capture_method: "clip".into(),
                    extractor_version: None,
                    assets: vec![],
                },
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO privacy_rules(pattern, rule_type, enabled, created_at)
             VALUES('page52.example.com', 'hidden', 1, 0)",
            [],
        )
        .unwrap();
        let first = list_snapshot_pages(&conn, "", 0).unwrap();
        assert_eq!(first.len(), 51);
        assert_eq!(first[0].title, "Memory 51");
        let next = list_snapshot_pages(&conn, "", 50).unwrap();
        assert_eq!(next.len(), 2);
        assert_eq!(next[0].id, first[50].id);
        assert_eq!(list_snapshot_pages(&conn, "memory 51", 0).unwrap().len(), 1);
        assert!(list_snapshot_pages(&conn, "page52", 0).unwrap().is_empty());
    }
}
