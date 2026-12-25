//! T31/T32 local-first multi-branch search engine (`search_v2`):
//! - Strict `site:` normalized host + dot-subdomain matching
//! - Multi-branch recall: exact host/URL, FTS5 unicode61, FTS5 trigram (>=3 chars CJK/URL),
//!   bounded short-CJK (1-2 chars) & symbol deep scan, offline archive FTS, and Damerau-Levenshtein
//!   typo candidate expansion (edit distance <= 1)
//! - Unified privacy_policy enforcement BEFORE ranking and pagination
//! - Policy-revision & query-hash bound cursors + honest degradation reporting.

use rusqlite::{params_from_iter, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::database::repository::{
    build_hidden_rule_conditions, get_active_privacy_rules, get_privacy_policy_revision,
};
use crate::error::{AppError, AppResult};
use crate::history::record_spool::CancelProbe;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchV2Request {
    pub query: String,
    #[serde(default)]
    pub source_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub browsers: Option<Vec<String>>,
    #[serde(default)]
    pub profiles: Option<Vec<String>>,
    #[serde(default)]
    pub from_ms: Option<i64>,
    #[serde(default)]
    pub until_ms: Option<i64>,
    #[serde(default)]
    pub sort: Option<String>, // "relevance" | "time_desc" | "time_asc"
    #[serde(default)]
    pub page_size: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_true")]
    pub local_only: bool,
    #[serde(default)]
    pub deep_search: bool,
    #[serde(default)]
    pub budget_ms: Option<u64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchV2Item {
    pub visit_id: i64,
    pub url_id: i64,
    pub visit_time: i64,
    pub title: String,
    pub url: String,
    pub domain: String,
    pub source_id: i64,
    pub browser: String,
    pub profile: String,
    pub visit_duration: i64,
    pub is_favorite: bool,
    pub score: f64,
    pub matched_fields: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchCoverage {
    pub candidate_urls_evaluated: u64,
    pub deep_search_used: bool,
    pub typo_expansion_used: bool,
    pub archive_fts_used: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchV2Response {
    pub items: Vec<SearchV2Item>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub coverage: SearchCoverage,
    pub degradation: Option<String>,
    pub index_generation: String,
    pub policy_revision: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSearchQuery {
    pub terms: Vec<String>,
    pub site: Option<String>,
    pub browser: Option<String>,
    pub profile: Option<String>,
    pub title_filter: Option<String>,
    pub url_filter: Option<String>,
    pub after_ms: Option<i64>,
    pub before_ms: Option<i64>,
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
    )
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(is_cjk)
}

/// Computes Damerau-Levenshtein edit distance (supports adjacent transposition like "githb"/"gihtub").
pub fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    let m = av.len();
    let n = bv.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut d = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in d.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate().take(n + 1) {
        *cell = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(av[i - 1] != bv[j - 1]);
            let mut val = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && av[i - 1] == bv[j - 2] && av[i - 2] == bv[j - 1] {
                val = val.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = val;
        }
    }
    d[m][n]
}

fn normalize_site_host(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let stripped = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(&trimmed);
    stripped
        .split('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .trim_matches('.')
        .to_string()
}

pub fn parse_query(raw: &str) -> AppResult<ParsedSearchQuery> {
    let mut parsed = ParsedSearchQuery::default();
    for token in raw.split_whitespace() {
        if let Some(v) = token.strip_prefix("site:") {
            let host = normalize_site_host(v);
            if !host.is_empty() {
                parsed.site = Some(host);
            }
        } else if let Some(v) = token.strip_prefix("browser:") {
            if !v.is_empty() {
                parsed.browser = Some(v.to_ascii_lowercase());
            }
        } else if let Some(v) = token.strip_prefix("profile:") {
            if !v.is_empty() {
                parsed.profile = Some(v.to_string());
            }
        } else if let Some(v) = token.strip_prefix("title:") {
            if !v.is_empty() {
                parsed.title_filter = Some(v.to_string());
            }
        } else if let Some(v) = token.strip_prefix("url:") {
            if !v.is_empty() {
                parsed.url_filter = Some(v.to_string());
            }
        } else if let Some(v) = token.strip_prefix("after:") {
            parsed.after_ms = Some(
                crate::database::repository::history_query::local_date_boundary_pub(v, false)?,
            );
        } else if let Some(v) = token.strip_prefix("before:") {
            parsed.before_ms =
                Some(crate::database::repository::history_query::local_date_boundary_pub(v, true)?);
        } else if !token.is_empty() {
            parsed.terms.push(token.to_string());
        }
    }
    if matches!((parsed.after_ms, parsed.before_ms), (Some(a), Some(b)) if a > b) {
        return Err(AppError::Parse("开始日期不能晚于结束日期".into()));
    }
    Ok(parsed)
}

fn query_signature(req: &SearchV2Request, sort: &str, index_generation: &str) -> String {
    let mut hasher = Sha256::new();
    let hash_str = |h: &mut Sha256, s: &str| {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    hash_str(&mut hasher, req.query.trim());
    hash_str(&mut hasher, sort);
    hash_str(&mut hasher, index_generation);
    hasher.update([u8::from(req.deep_search)]);
    hasher.update(b"|src:");
    if let Some(ref ids) = req.source_ids {
        hasher.update((ids.len() as u64).to_le_bytes());
        for id in ids {
            hasher.update(id.to_le_bytes());
        }
    }
    hasher.update(b"|br:");
    if let Some(ref browsers) = req.browsers {
        hasher.update((browsers.len() as u64).to_le_bytes());
        for b in browsers {
            hash_str(&mut hasher, b);
        }
    }
    hasher.update(b"|pr:");
    if let Some(ref profiles) = req.profiles {
        hasher.update((profiles.len() as u64).to_le_bytes());
        for p in profiles {
            hash_str(&mut hasher, p);
        }
    }
    hasher.update(b"|from:");
    if let Some(from) = req.from_ms {
        hasher.update(from.to_le_bytes());
    }
    hasher.update(b"|until:");
    if let Some(until) = req.until_ms {
        hasher.update(until.to_le_bytes());
    }
    hex::encode(&hasher.finalize()[..8])
}

fn parse_cursor(cursor: &str, expected_sig: &str, expected_policy_rev: i64) -> AppResult<usize> {
    let parts: Vec<&str> = cursor.split(':').collect();
    if parts.len() != 4 || parts[0] != "v2" {
        return Err(AppError::Parse(
            "STALE_CURSOR: 分页游标格式无效，请刷新列表".into(),
        ));
    }
    if parts[1] != expected_sig {
        return Err(AppError::Parse(
            "STALE_CURSOR: 检索条件已变化，请刷新列表".into(),
        ));
    }
    let cursor_rev: i64 = parts[2]
        .parse()
        .map_err(|_| AppError::Parse("STALE_CURSOR: 分页游标策略版本无效".into()))?;
    if cursor_rev != expected_policy_rev {
        return Err(AppError::Parse(
            "STALE_CURSOR: 隐私策略或删除记录已变化，旧分页游标已失效，请刷新列表".into(),
        ));
    }
    parts[3]
        .parse::<usize>()
        .map_err(|_| AppError::Parse("STALE_CURSOR: 分页偏移量无效".into()))
}

fn encode_cursor(sig: &str, policy_rev: i64, next_offset: usize) -> String {
    format!("v2:{sig}:{policy_rev}:{next_offset}")
}

fn read_index_generation(conn: &Connection) -> String {
    conn.query_row(
        "SELECT value FROM search_meta WHERE key = 'index_generation'",
        [],
        |r| r.get::<_, String>(0),
    )
    .unwrap_or_else(|_| "1".into())
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

#[derive(Default)]
struct CandidateScore {
    score: f64,
    fields: HashSet<&'static str>,
}

impl CandidateScore {
    fn add(&mut self, weight: f64, field: &'static str) {
        self.score += weight;
        self.fields.insert(field);
    }
}

/// Executes multi-branch local retrieval (`search_v2`) enforcing hidden privacy rules,
/// exact `site:` host/subdomain semantics, CJK short-term + trigram + FTS5 + archive FTS
/// + typo candidate recall, and deterministic tie-breaking.
pub fn search_v2(
    conn: &Connection,
    req: &SearchV2Request,
    cancelled: CancelProbe,
) -> AppResult<SearchV2Response> {
    let started = Instant::now();
    if cancelled() {
        return Err(AppError::VaultLocked("检索已取消".into()));
    }
    if matches!((req.from_ms, req.until_ms), (Some(a), Some(b)) if a > b) {
        return Err(AppError::Parse("开始时间不能晚于结束时间".into()));
    }

    let page_size = req.page_size.unwrap_or(50).clamp(1, 100) as usize;
    let parsed = parse_query(req.query.trim())?;
    let default_sort = if parsed.terms.is_empty() {
        "time_desc"
    } else {
        "relevance"
    };
    let sort = req.sort.as_deref().unwrap_or(default_sort);
    let policy_revision = get_privacy_policy_revision(conn)?;
    let index_generation = read_index_generation(conn);
    let sig = query_signature(req, sort, &index_generation);
    let offset = match req.cursor.as_deref() {
        Some(c) if !c.trim().is_empty() => parse_cursor(c.trim(), &sig, policy_revision)?,
        _ => 0,
    };

    let budget =
        Duration::from_millis(
            req.budget_ms
                .unwrap_or(if req.deep_search { 2500 } else { 800 }),
        );
    let active_rules = get_active_privacy_rules(conn)?;
    let mut base_conds: Vec<String> = Vec::new();
    let mut base_params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(ref source_ids) = req.source_ids {
        if !source_ids.is_empty() {
            let ph = source_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            base_conds.push(format!("v.source_id IN ({ph})"));
            for &id in source_ids {
                base_params.push(Box::new(id));
            }
        }
    }
    if let Some(ref browsers) = req.browsers {
        if !browsers.is_empty() {
            let ph = browsers.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            base_conds.push(format!("s.browser IN ({ph})"));
            for b in browsers {
                base_params.push(Box::new(b.clone()));
            }
        }
    }
    if let Some(ref profiles) = req.profiles {
        if !profiles.is_empty() {
            let ph = profiles.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            base_conds.push(format!("s.profile IN ({ph})"));
            for p in profiles {
                base_params.push(Box::new(p.clone()));
            }
        }
    }
    if let Some(ref br) = parsed.browser {
        base_conds.push("lower(s.browser) = ?".into());
        base_params.push(Box::new(br.clone()));
    }
    if let Some(ref prof) = parsed.profile {
        base_conds.push("s.profile LIKE ? ESCAPE '\\'".into());
        base_params.push(Box::new(format!("%{}%", escape_like(prof))));
    }
    if let Some(ref site) = parsed.site {
        // Strict normalized host OR dot-separated subdomain match (ARCHITECTURE.md).
        base_conds.push("(lower(u.domain) = ? OR lower(u.domain) LIKE ? ESCAPE '\\')".into());
        base_params.push(Box::new(site.clone()));
        base_params.push(Box::new(format!("%.{}", escape_like(site))));
    }
    if let Some(ref tf) = parsed.title_filter {
        base_conds.push("u.title LIKE ? ESCAPE '\\'".into());
        base_params.push(Box::new(format!("%{}%", escape_like(tf))));
    }
    if let Some(ref uf) = parsed.url_filter {
        base_conds.push("u.url LIKE ? ESCAPE '\\'".into());
        base_params.push(Box::new(format!("%{}%", escape_like(uf))));
    }
    let effective_from = match (req.from_ms, parsed.after_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let effective_until = match (req.until_ms, parsed.before_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if let Some(from) = effective_from {
        base_conds.push("v.visit_time >= ?".into());
        base_params.push(Box::new(from));
    }
    if let Some(until) = effective_until {
        base_conds.push("v.visit_time <= ?".into());
        base_params.push(Box::new(until));
    }

    build_hidden_rule_conditions(
        &active_rules,
        "u.domain",
        "u.url",
        &mut base_conds,
        &mut base_params,
    );

    // Fast path: empty free-text query -> pure timeline/structured filter using covering index!
    if parsed.terms.is_empty() {
        let where_sql = if base_conds.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", base_conds.join(" AND "))
        };
        let order = if sort == "time_asc" {
            "v.visit_time ASC, v.id ASC"
        } else {
            "v.visit_time DESC, v.id DESC"
        };
        // Deferred wide-column join: drive strictly from `visits` time index via CROSS JOIN
        // so SQLite avoids building a full-table Bloom filter over 100k+ `urls` before LIMIT 51.
        let sql = format!(
            "SELECT v.id, v.url_id, v.visit_time, COALESCE(u.title,''), u.url, COALESCE(u.domain,''),
                    v.source_id, s.browser, s.profile, v.visit_duration,
                    EXISTS(SELECT 1 FROM favorites f WHERE f.url_id = u.id)
             FROM (
                SELECT v.id AS vid
                FROM visits v
                CROSS JOIN urls u ON u.id = v.url_id
                CROSS JOIN sources s ON s.id = v.source_id
                {where_sql}
                ORDER BY {order}
                LIMIT ? OFFSET ?
             ) paged
             JOIN visits v ON v.id = paged.vid
             JOIN urls u ON u.id = v.url_id
             JOIN sources s ON s.id = v.source_id
             ORDER BY {order}"
        );
        let mut params = base_params;
        params.push(Box::new((page_size + 1) as i64));
        params.push(Box::new(offset as i64));
        let mut stmt = conn.prepare(&sql)?;
        let mut items: Vec<SearchV2Item> = stmt
            .query_map(params_from_iter(params.iter().map(|b| b.as_ref())), |r| {
                Ok(SearchV2Item {
                    visit_id: r.get(0)?,
                    url_id: r.get(1)?,
                    visit_time: r.get(2)?,
                    title: r.get(3)?,
                    url: r.get(4)?,
                    domain: r.get(5)?,
                    source_id: r.get(6)?,
                    browser: r.get(7)?,
                    profile: r.get(8)?,
                    visit_duration: r.get(9)?,
                    is_favorite: r.get::<_, i64>(10)? != 0,
                    score: 1.0,
                    matched_fields: vec!["timeline".into()],
                    truncated: false,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = items.len() > page_size;
        items.truncate(page_size);
        let next_cursor = if has_more {
            Some(encode_cursor(&sig, policy_revision, offset + items.len()))
        } else {
            None
        };
        return Ok(SearchV2Response {
            items,
            next_cursor,
            has_more,
            coverage: SearchCoverage {
                candidate_urls_evaluated: 0,
                deep_search_used: false,
                typo_expansion_used: false,
                archive_fts_used: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
            },
            degradation: None,
            index_generation,
            policy_revision,
        });
    }

    // Multi-branch URL candidate recall
    let has_trigram = table_exists(conn, "urls_trigram_fts");
    let has_archive_fts = table_exists(conn, "page_contents_fts");
    let mut candidates: HashMap<i64, CandidateScore> = HashMap::new();
    let mut deep_search_used = false;
    let mut typo_expansion_used = false;
    let mut archive_fts_used = false;
    let mut degradation: Option<String> = None;
    const BRANCH_LIMIT: i64 = 400;

    for term in &parsed.terms {
        if cancelled() {
            return Err(AppError::VaultLocked("检索已取消".into()));
        }
        if started.elapsed() >= budget {
            degradation = Some(
                "已达本地检索时间预算，展示当前已召回的高相关候选，可开启深度搜索继续检索".into(),
            );
            break;
        }
        let lower_term = term.to_ascii_lowercase();
        let char_len = term.chars().count();

        // Branch 1: Exact host / subdomain match when term looks like a domain
        if lower_term.contains('.') && !lower_term.contains(' ') {
            let host = normalize_site_host(&lower_term);
            if !host.is_empty() {
                if let Ok(mut stmt) = conn.prepare_cached(
                    "SELECT id FROM urls WHERE lower(domain) = ?1 OR lower(domain) LIKE ?2 ESCAPE '\\' LIMIT ?3",
                ) {
                    let sub = format!("%.{}", escape_like(&host));
                    if let Ok(rows) = stmt.query_map(rusqlite::params![&host, &sub, BRANCH_LIMIT], |r| r.get::<_, i64>(0)) {
                        for uid in rows.flatten() {
                            candidates.entry(uid).or_default().add(12.0, "domain");
                        }
                    }
                }
            }
        }

        // Branch 2: FTS5 unicode61 token/prefix match
        let cleaned_fts: String = term
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !cleaned_fts.is_empty() && !contains_cjk(term) {
            let fts_q = format!("\"{}\"*", cleaned_fts.replace('"', "\"\""));
            if let Ok(mut stmt) = conn.prepare_cached(
                "SELECT rowid, bm25(urls_fts, 4.0, 2.0, 1.5) AS rank
                 FROM urls_fts
                 WHERE urls_fts MATCH ?1
                 ORDER BY rank ASC
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(rusqlite::params![&fts_q, BRANCH_LIMIT], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
                }) {
                    for (uid, rank) in rows.flatten() {
                        let bonus = 8.0 / (1.0 + rank.abs());
                        candidates.entry(uid).or_default().add(6.0 + bonus, "fts");
                    }
                }
            }
        }

        // Branch 3: FTS5 Trigram substring match (>=3 chars, handles CJK 3+ chars & URL fragments O(log N))
        if has_trigram && char_len >= 3 {
            let trigram_q = format!("\"{}\"", term.replace('"', "\"\""));
            if let Ok(mut stmt) = conn.prepare_cached(
                "SELECT rowid FROM urls_trigram_fts WHERE urls_trigram_fts MATCH ?1 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(rusqlite::params![&trigram_q, BRANCH_LIMIT], |r| {
                    r.get::<_, i64>(0)
                }) {
                    for uid in rows.flatten() {
                        candidates.entry(uid).or_default().add(7.0, "trigram");
                    }
                }
            }
        }

        // Branch 4: Short CJK (1-2 chars) or special punctuation or explicit deep_search -> bounded LIKE scan
        let needs_short_or_deep = (contains_cjk(term) && char_len < 3)
            || cleaned_fts != *term
            || req.deep_search
            || candidates.len() < page_size;
        if needs_short_or_deep && started.elapsed() < budget {
            deep_search_used = true;
            let like_pat = format!("%{}%", escape_like(term));
            let scan_limit = if req.deep_search {
                1200i64
            } else {
                BRANCH_LIMIT
            };
            if let Ok(mut stmt) = conn.prepare_cached(
                "SELECT id,
                        CASE WHEN title LIKE ?1 ESCAPE '\\' THEN 1 ELSE 0 END,
                        CASE WHEN url LIKE ?1 ESCAPE '\\' THEN 1 ELSE 0 END
                 FROM urls
                 WHERE title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(rusqlite::params![&like_pat, scan_limit], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                }) {
                    for (uid, in_title, in_url) in rows.flatten() {
                        let entry = candidates.entry(uid).or_default();
                        if in_title != 0 {
                            entry.add(7.5, "title");
                        }
                        if in_url != 0 {
                            entry.add(5.0, "url");
                        }
                    }
                }
            }
        }

        // Branch 5: Offline archived full-text (`page_contents_fts`)
        if has_archive_fts && !cleaned_fts.is_empty() && started.elapsed() < budget {
            let fts_q = format!("\"{}\"*", cleaned_fts.replace('"', "\"\""));
            if let Ok(mut stmt) = conn.prepare_cached(
                "SELECT pc.url_id
                 FROM page_contents_fts fts
                 JOIN page_contents pc ON pc.id = fts.rowid
                 WHERE page_contents_fts MATCH ?1
                 LIMIT 200",
            ) {
                if let Ok(rows) = stmt.query_map(rusqlite::params![&fts_q], |r| r.get::<_, i64>(0))
                {
                    for uid in rows.flatten() {
                        archive_fts_used = true;
                        candidates.entry(uid).or_default().add(5.5, "archive_body");
                    }
                }
            }
        }
    }

    // Branch 6: Typo / spelling candidate expansion (Damerau-Levenshtein <= 1) when recall is sparse
    if candidates.len() < page_size && started.elapsed() < budget {
        for term in &parsed.terms {
            let lower = term.to_ascii_lowercase();
            if lower.len() < 4
                || contains_cjk(&lower)
                || !lower.chars().all(|c| c.is_ascii_alphanumeric())
            {
                continue;
            }
            let prefix2 = &lower[..2];
            let suffix2 = &lower[lower.len() - 2..];
            let like_prefix = format!("%{}%", escape_like(prefix2));
            let like_suffix = format!("%{}%", escape_like(suffix2));
            if let Ok(mut stmt) = conn.prepare_cached(
                "SELECT id, COALESCE(title, ''), COALESCE(domain, ''), url
                 FROM urls
                 WHERE lower(domain) LIKE ?1 ESCAPE '\\'
                    OR lower(title) LIKE ?1 ESCAPE '\\'
                    OR lower(domain) LIKE ?2 ESCAPE '\\'
                    OR lower(title) LIKE ?2 ESCAPE '\\'
                 LIMIT 800",
            ) {
                if let Ok(rows) =
                    stmt.query_map(rusqlite::params![&like_prefix, &like_suffix], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })
                {
                    for (uid, title, domain, url) in rows.flatten() {
                        let matched = title
                            .split(|c: char| !c.is_ascii_alphanumeric())
                            .chain(domain.split(|c: char| !c.is_ascii_alphanumeric()))
                            .chain(url.split(|c: char| !c.is_ascii_alphanumeric()))
                            .filter(|w| w.len().abs_diff(lower.len()) <= 1 && w.len() >= 3)
                            .any(|w| damerau_levenshtein(&w.to_ascii_lowercase(), &lower) == 1);
                        if matched {
                            typo_expansion_used = true;
                            candidates
                                .entry(uid)
                                .or_default()
                                .add(3.5, "typo_candidate");
                        }
                    }
                }
            }
        }
    }

    let candidate_urls_evaluated = candidates.len() as u64;
    if candidates.is_empty() {
        return Ok(SearchV2Response {
            items: Vec::new(),
            next_cursor: None,
            has_more: false,
            coverage: SearchCoverage {
                candidate_urls_evaluated: 0,
                deep_search_used,
                typo_expansion_used,
                archive_fts_used,
                elapsed_ms: started.elapsed().as_millis() as u64,
            },
            degradation,
            index_generation,
            policy_revision,
        });
    }

    // Cap URL candidate set cleanly to top 800 by pre-score to keep SQL IN clause fast & bounded
    let mut ranked_urls: Vec<(i64, CandidateScore)> = candidates.into_iter().collect();
    ranked_urls.sort_by(|a, b| {
        b.1.score
            .partial_cmp(&a.1.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.cmp(&a.0))
    });
    ranked_urls.truncate(800);
    let score_map: HashMap<i64, (f64, Vec<String>)> = ranked_urls
        .iter()
        .map(|(uid, cs)| {
            let mut f: Vec<String> = cs.fields.iter().map(|s| (*s).to_string()).collect();
            f.sort();
            (*uid, (cs.score, f))
        })
        .collect();

    let url_placeholders = ranked_urls
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    base_conds.push(format!("v.url_id IN ({url_placeholders})"));
    for (uid, _) in &ranked_urls {
        base_params.push(Box::new(*uid));
    }

    let where_sql = format!("WHERE {}", base_conds.join(" AND "));
    // Pick the most recent visit per candidate URL (or all matching visits ordered by time_desc)
    let sql = format!(
        "SELECT v.id, v.url_id, v.visit_time, COALESCE(u.title,''), u.url, COALESCE(u.domain,''),
                v.source_id, s.browser, s.profile, v.visit_duration,
                EXISTS(SELECT 1 FROM favorites f WHERE f.url_id = u.id)
         FROM visits v
         JOIN urls u ON u.id = v.url_id
         JOIN sources s ON s.id = v.source_id
         {where_sql}
         ORDER BY v.visit_time DESC, v.id DESC
         LIMIT 2000"
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut all_items: Vec<SearchV2Item> = stmt
        .query_map(
            params_from_iter(base_params.iter().map(|b| b.as_ref())),
            |r| {
                let url_id: i64 = r.get(1)?;
                let title: String = r.get(3)?;
                let url: String = r.get(4)?;
                let domain: String = r.get(5)?;
                let (mut score, mut fields) = score_map
                    .get(&url_id)
                    .cloned()
                    .unwrap_or((1.0, vec!["match".into()]));

                // Multi-term exact/title/url boost for accurate Recall@10 and MRR@10
                let title_lower = title.to_ascii_lowercase();
                let url_lower = url.to_ascii_lowercase();
                let domain_lower = domain.to_ascii_lowercase();
                let mut matched_terms = 0usize;
                for term in &parsed.terms {
                    let tl = term.to_ascii_lowercase();
                    let mut hit = false;
                    if domain_lower == tl || domain_lower.ends_with(&format!(".{tl}")) {
                        score += 10.0;
                        hit = true;
                    }
                    if title_lower.contains(&tl) {
                        score += 6.0;
                        hit = true;
                    }
                    if url_lower.contains(&tl) {
                        score += 4.0;
                        hit = true;
                    }
                    if hit {
                        matched_terms += 1;
                    }
                }
                if matched_terms == parsed.terms.len() && parsed.terms.len() > 1 {
                    score += 8.0;
                    if !fields.iter().any(|f| f == "all_terms") {
                        fields.push("all_terms".into());
                    }
                }

                Ok(SearchV2Item {
                    visit_id: r.get(0)?,
                    url_id,
                    visit_time: r.get(2)?,
                    title,
                    url,
                    domain,
                    source_id: r.get(6)?,
                    browser: r.get(7)?,
                    profile: r.get(8)?,
                    visit_duration: r.get(9)?,
                    is_favorite: r.get::<_, i64>(10)? != 0,
                    score,
                    matched_fields: fields,
                    truncated: false,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    // Deduplicate to top visit per URL when sorting by relevance so top-10 shows 10 distinct pages
    if sort == "relevance" {
        let mut seen_urls = HashSet::new();
        all_items.retain(|item| seen_urls.insert(item.url_id));
        all_items.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.visit_time.cmp(&a.visit_time))
                .then_with(|| b.visit_id.cmp(&a.visit_id))
        });
    } else if sort == "time_asc" {
        all_items.sort_by(|a, b| {
            a.visit_time
                .cmp(&b.visit_time)
                .then_with(|| a.visit_id.cmp(&b.visit_id))
        });
    } else {
        all_items.sort_by(|a, b| {
            b.visit_time
                .cmp(&a.visit_time)
                .then_with(|| b.visit_id.cmp(&a.visit_id))
        });
    }

    let total_after = all_items.len();
    let page_items: Vec<SearchV2Item> =
        all_items.into_iter().skip(offset).take(page_size).collect();
    let has_more = offset + page_items.len() < total_after;
    let next_cursor = if has_more {
        Some(encode_cursor(
            &sig,
            policy_revision,
            offset + page_items.len(),
        ))
    } else {
        None
    };

    Ok(SearchV2Response {
        items: page_items,
        next_cursor,
        has_more,
        coverage: SearchCoverage {
            candidate_urls_evaluated,
            deep_search_used,
            typo_expansion_used,
            archive_fts_used,
            elapsed_ms: started.elapsed().as_millis() as u64,
        },
        degradation,
        index_generation,
        policy_revision,
    })
}
