//! T53 Local Read-Only Agent / MCP Bridge (ADR 10):
//! - Short-lived, explicitly scoped grants (`mcp_grants`) with hashed bearer tokens
//! - Strictly read-only tool surface: `search` and `read_excerpt` ONLY
//! - Enforces unlocked vault guard, workspace scope, hidden/private/deleted isolation,
//!   per-call result cap (<=20), per-excerpt cap (<=2 KiB), and cumulative session byte cap (<=100 KiB)
//! - Immediate revocation & expiry rejection; JSON-RPC 2.0 MCP stdio transport handler.

use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{BufRead, Write};

use crate::database::repository::{is_url_excluded_for_ai, is_url_hidden};
use crate::error::{AppError, AppResult};
use crate::history::health::is_non_public_url;
use crate::search::{search_v2, SearchV2Request};
use crate::security::vault::VaultManager;

pub const DEFAULT_MCP_TTL_SECONDS: i64 = 600;
pub const MIN_MCP_TTL_SECONDS: i64 = 60;
pub const MAX_MCP_TTL_SECONDS: i64 = 3_600;
pub const MAX_MCP_RESULTS_PER_CALL: i64 = 20;
pub const MAX_MCP_EXCERPT_BYTES: i64 = 2_048;
pub const MAX_MCP_SESSION_BYTES: i64 = 102_400;
pub const MAX_MCP_STDIO_LINE_BYTES: usize = 65_536;
pub const ALLOWED_MCP_ACTIONS: &[&str] = &["search", "read_excerpt"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpGrantSummary {
    pub grant_id: String,
    pub client_name: String,
    pub workspace_id: Option<i64>,
    pub allowed_actions: Vec<String>,
    pub expires_at: i64,
    pub max_results_per_call: i64,
    pub max_excerpt_bytes: i64,
    pub max_session_bytes: i64,
    pub bytes_returned: i64,
    pub revoked_at: Option<i64>,
    pub created_at: i64,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpGrantIssued {
    pub grant: McpGrantSummary,
    pub bearer_token: String,
    pub warning_notice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSearchHit {
    pub url_id: i64,
    pub title: String,
    pub domain: String,
    pub last_visit_time: i64,
    pub matched_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpExcerptResult {
    pub url_id: i64,
    pub title: String,
    pub domain: String,
    pub excerpt: String,
    pub byte_len: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolCallResult {
    pub action: String,
    pub grant_id: String,
    pub bytes_charged: i64,
    pub bytes_remaining: i64,
    pub data: serde_json::Value,
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

fn parse_actions_csv(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Creates a short-lived, read-only local MCP grant. The raw bearer token is returned ONCE
/// and only its SHA-256 digest is persisted in `mcp_grants`.
#[allow(clippy::too_many_arguments)]
pub fn create_mcp_grant(
    conn: &Connection,
    client_name: &str,
    workspace_id: Option<i64>,
    allowed_actions: &[String],
    ttl_seconds: Option<i64>,
    max_results_per_call: Option<i64>,
    max_excerpt_bytes: Option<i64>,
    max_session_bytes: Option<i64>,
) -> AppResult<McpGrantIssued> {
    let clean_name = client_name.trim();
    if clean_name.is_empty() || clean_name.chars().count() > 64 {
        return Err(AppError::Security("MCP 客户端名称须为 1–64 个字符".into()));
    }

    if allowed_actions.is_empty() {
        return Err(AppError::Security(
            "MCP 授权至少需要指定一个只读动作（search 或 read_excerpt）".into(),
        ));
    }
    let mut unique_actions = Vec::new();
    for raw in allowed_actions {
        let act = raw.trim();
        if !ALLOWED_MCP_ACTIONS.contains(&act) {
            return Err(AppError::Security(format!(
                "MCP 桥接仅允许只读动作 search / read_excerpt，已拒绝: {act}"
            )));
        }
        if !unique_actions
            .iter()
            .any(|existing: &String| existing == act)
        {
            unique_actions.push(act.to_string());
        }
    }

    if let Some(wid) = workspace_id {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id = ?1)",
            params![wid],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(AppError::Other(format!("指定的研究工作区 {wid} 不存在")));
        }
    }

    let ttl = ttl_seconds
        .unwrap_or(DEFAULT_MCP_TTL_SECONDS)
        .clamp(MIN_MCP_TTL_SECONDS, MAX_MCP_TTL_SECONDS);
    let max_results = max_results_per_call
        .unwrap_or(MAX_MCP_RESULTS_PER_CALL)
        .clamp(1, MAX_MCP_RESULTS_PER_CALL);
    let max_excerpt = max_excerpt_bytes
        .unwrap_or(MAX_MCP_EXCERPT_BYTES)
        .clamp(256, MAX_MCP_EXCERPT_BYTES);
    let max_session = max_session_bytes
        .unwrap_or(MAX_MCP_SESSION_BYTES)
        .clamp(1_024, MAX_MCP_SESSION_BYTES);

    let now = jiff::Timestamp::now().as_millisecond();
    let expires_at = now + ttl * 1_000;
    let grant_id = format!("mcp_{}", uuid::Uuid::new_v4().simple());

    let mut random_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut random_bytes);
    let bearer_token = format!("brmcp_{}", hex::encode(random_bytes));
    let token_hash = sha256_hex(&bearer_token);
    let actions_csv = unique_actions.join(",");

    let scope_kind = if workspace_id.is_some() {
        "workspace"
    } else {
        "all"
    };
    conn.execute(
        "INSERT INTO mcp_grants(
            grant_id, client_name, workspace_id, scope_kind, allowed_actions, token_hash,
            expires_at, max_results_per_call, max_excerpt_bytes, max_session_bytes,
            bytes_returned, revoked_at, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, NULL, ?11)",
        params![
            &grant_id,
            clean_name,
            workspace_id,
            scope_kind,
            &actions_csv,
            &token_hash,
            expires_at,
            max_results,
            max_excerpt,
            max_session,
            now
        ],
    )?;

    let grant = McpGrantSummary {
        grant_id,
        client_name: clean_name.to_string(),
        workspace_id,
        allowed_actions: unique_actions,
        expires_at,
        max_results_per_call: max_results,
        max_excerpt_bytes: max_excerpt,
        max_session_bytes: max_session,
        bytes_returned: 0,
        revoked_at: None,
        created_at: now,
        active: true,
    };

    Ok(McpGrantIssued {
        grant,
        bearer_token,
        warning_notice: "外部 Agent 可能将返回的历史摘要发送至其云端模型服务商；请仅在必要工作区与短时窗口内授权，用完即撤回。".into(),
    })
}

pub fn list_mcp_grants(conn: &Connection) -> AppResult<Vec<McpGrantSummary>> {
    let now = jiff::Timestamp::now().as_millisecond();
    let mut stmt = conn.prepare(
        "SELECT grant_id, client_name, workspace_id, allowed_actions, expires_at,
                max_results_per_call, max_excerpt_bytes, max_session_bytes,
                bytes_returned, revoked_at, created_at
         FROM mcp_grants
         ORDER BY created_at DESC
         LIMIT 100",
    )?;
    let rows = stmt.query_map([], |r| {
        let expires_at: i64 = r.get(4)?;
        let revoked_at: Option<i64> = r.get(9)?;
        let active = revoked_at.is_none() && expires_at > now;
        Ok(McpGrantSummary {
            grant_id: r.get(0)?,
            client_name: r.get(1)?,
            workspace_id: r.get(2)?,
            allowed_actions: parse_actions_csv(&r.get::<_, String>(3)?),
            expires_at,
            max_results_per_call: r.get(5)?,
            max_excerpt_bytes: r.get(6)?,
            max_session_bytes: r.get(7)?,
            bytes_returned: r.get(8)?,
            revoked_at,
            created_at: r.get(10)?,
            active,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn revoke_mcp_grant(conn: &Connection, grant_id: &str) -> AppResult<bool> {
    let now = jiff::Timestamp::now().as_millisecond();
    let changed = conn.execute(
        "UPDATE mcp_grants SET revoked_at = ?1 WHERE grant_id = ?2 AND revoked_at IS NULL",
        params![now, grant_id.trim()],
    )?;
    Ok(changed > 0)
}

#[derive(Debug, Clone)]
struct LoadedGrant {
    grant_id: String,
    workspace_id: Option<i64>,
    scope_kind: String,
    allowed_actions: Vec<String>,
    expires_at: i64,
    max_results_per_call: i64,
    max_excerpt_bytes: i64,
    max_session_bytes: i64,
    bytes_returned: i64,
    revoked_at: Option<i64>,
}

fn load_and_verify_grant(conn: &Connection, bearer_token: &str) -> AppResult<LoadedGrant> {
    let token = bearer_token.trim();
    if token.is_empty() {
        return Err(AppError::Security("缺少 MCP 授权令牌".into()));
    }
    let token_hash = sha256_hex(token);
    let loaded: Option<LoadedGrant> = conn
        .query_row(
            "SELECT grant_id, workspace_id, COALESCE(scope_kind, CASE WHEN workspace_id IS NOT NULL THEN 'workspace' ELSE 'all' END),
                    allowed_actions, expires_at,
                    max_results_per_call, max_excerpt_bytes, max_session_bytes,
                    bytes_returned, revoked_at
             FROM mcp_grants
             WHERE token_hash = ?1",
            params![&token_hash],
            |r| {
                Ok(LoadedGrant {
                    grant_id: r.get(0)?,
                    workspace_id: r.get(1)?,
                    scope_kind: r.get(2)?,
                    allowed_actions: parse_actions_csv(&r.get::<_, String>(3)?),
                    expires_at: r.get(4)?,
                    max_results_per_call: r.get(5)?,
                    max_excerpt_bytes: r.get(6)?,
                    max_session_bytes: r.get(7)?,
                    bytes_returned: r.get(8)?,
                    revoked_at: r.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(grant) = loaded else {
        return Err(AppError::Security("无效的 MCP 授权令牌".into()));
    };
    if grant.revoked_at.is_some() {
        return Err(AppError::Security("该 MCP 授权已撤回".into()));
    }
    let now = jiff::Timestamp::now().as_millisecond();
    if grant.expires_at <= now {
        return Err(AppError::Security("该 MCP 授权已过期".into()));
    }
    Ok(grant)
}

fn load_workspace_url_ids(conn: &Connection, workspace_id: i64) -> AppResult<HashSet<i64>> {
    let mut set = HashSet::new();
    let mut stmt = conn.prepare(
        "SELECT DISTINCT url_id FROM workspace_items WHERE workspace_id = ?1 AND url_id IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![workspace_id], |r| r.get::<_, i64>(0))?;
    for row in rows {
        set.insert(row?);
    }
    Ok(set)
}

/// Executes a single authenticated read-only MCP tool call (`search` or `read_excerpt`)
/// inside a transaction that atomically enforces scope, privacy boundaries, and byte quotas.
pub fn execute_mcp_action(
    conn: &mut Connection,
    bearer_token: &str,
    action: &str,
    arguments: &serde_json::Value,
) -> AppResult<McpToolCallResult> {
    if !ALLOWED_MCP_ACTIONS.contains(&action) {
        return Err(AppError::Security(format!(
            "MCP 只读桥接拒绝未允许的操作: {action}"
        )));
    }

    let tx = conn.transaction()?;
    let grant = load_and_verify_grant(&tx, bearer_token)?;
    if !grant.allowed_actions.iter().any(|a| a == action) {
        return Err(AppError::Security(format!(
            "当前 MCP 授权未包含动作 {action}"
        )));
    }

    // ADR 15 (Item 04): distinguish explicit full-vault (`all`) from workspace-scoped grants;
    // a deleted or missing workspace MUST fail-closed and NEVER widen to full vault.
    let workspace_urls = match grant.scope_kind.as_str() {
        "all" => None,
        "workspace" => {
            let Some(wid) = grant.workspace_id else {
                return Err(AppError::Security(
                    "该 MCP 工作区授权关联的工作区已删除或缺失，已拒绝访问".into(),
                ));
            };
            let ws_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id = ?1)",
                params![wid],
                |r| r.get(0),
            )?;
            if !ws_exists {
                return Err(AppError::Security(
                    "该 MCP 工作区授权关联的工作区已不存在，已拒绝访问".into(),
                ));
            }
            Some(load_workspace_url_ids(&tx, wid)?)
        }
        other => {
            return Err(AppError::Security(format!(
                "无效的 MCP 授权范围类型: {other}"
            )));
        }
    };

    let data_value = match action {
        "search" => {
            let query = arguments
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::Parse("search 缺少非空 query 参数".into()))?;
            let req_limit = arguments
                .get("limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(grant.max_results_per_call)
                .clamp(1, grant.max_results_per_call.min(MAX_MCP_RESULTS_PER_CALL))
                as usize;

            let resp = search_v2(
                &tx,
                &SearchV2Request {
                    query: query.to_string(),
                    page_size: Some(50),
                    local_only: true,
                    deep_search: true,
                    ..Default::default()
                },
                std::sync::Arc::new(|| false),
            )?;

            let mut seen = HashSet::new();
            let mut hits = Vec::new();
            for item in resp.items {
                if hits.len() >= req_limit {
                    break;
                }
                if !seen.insert(item.url_id) {
                    continue;
                }
                if let Some(ref ws_set) = workspace_urls {
                    if !ws_set.contains(&item.url_id) {
                        continue;
                    }
                }
                if is_url_hidden(&tx, &item.domain, &item.url)?
                    || is_url_excluded_for_ai(&tx, &item.domain, &item.url)?
                    || is_non_public_url(&item.url)
                {
                    continue;
                }
                hits.push(McpSearchHit {
                    url_id: item.url_id,
                    title: item.title,
                    domain: item.domain,
                    last_visit_time: item.visit_time,
                    matched_fields: item.matched_fields,
                });
            }
            serde_json::to_value(&hits).map_err(|e| AppError::Parse(e.to_string()))?
        }
        "read_excerpt" => {
            let url_id = arguments
                .get("url_id")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| AppError::Parse("read_excerpt 缺少整数 url_id 参数".into()))?;
            if let Some(ref ws_set) = workspace_urls {
                if !ws_set.contains(&url_id) {
                    return Err(AppError::Security(
                        "目标 url_id 不在当前 MCP 授权工作区范围内".into(),
                    ));
                }
            }
            let row: Option<(String, String, String, bool, Option<String>)> = tx
                .query_row(
                    "SELECT u.url, COALESCE(u.title, ''), COALESCE(u.domain, ''),
                            EXISTS(SELECT 1 FROM visits v WHERE v.url_id = u.id),
                            COALESCE(
                                (SELECT dv.plain_text FROM documents d
                                 JOIN document_versions dv ON dv.id = d.current_version_id
                                 WHERE d.url_id = u.id LIMIT 1),
                                (SELECT pc.plain_text FROM page_contents pc WHERE pc.url_id = u.id LIMIT 1),
                                (SELECT oa.markdown_content FROM offline_archives oa WHERE oa.url_id = u.id LIMIT 1)
                            )
                     FROM urls u
                     WHERE u.id = ?1",
                    params![url_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            let Some((url, title, domain, has_visits, body)) = row else {
                return Err(AppError::Security("目标页面不存在或已被遗忘".into()));
            };
            if !has_visits
                || is_url_hidden(&tx, &domain, &url)?
                || is_url_excluded_for_ai(&tx, &domain, &url)?
                || is_non_public_url(&url)
            {
                return Err(AppError::Security(
                    "目标页面已被删除、隐藏或受隐私策略保护".into(),
                ));
            }

            let raw_text = body.unwrap_or_else(|| title.clone());
            let cap_bytes = grant.max_excerpt_bytes.min(MAX_MCP_EXCERPT_BYTES) as usize;
            let (excerpt, truncated) = truncate_utf8_bytes(&raw_text, cap_bytes);
            let res = McpExcerptResult {
                url_id,
                title,
                domain,
                byte_len: excerpt.len(),
                excerpt,
                truncated,
            };
            serde_json::to_value(&res).map_err(|e| AppError::Parse(e.to_string()))?
        }
        _ => unreachable!(),
    };

    let serialized = serde_json::to_string(&data_value).unwrap_or_default();
    let payload_bytes = serialized.len() as i64;
    let remaining_before = grant.max_session_bytes - grant.bytes_returned;
    if payload_bytes > remaining_before {
        return Err(AppError::Security(format!(
            "MCP 会话字节配额不足（本次需 {} B，剩余 {} B / 上限 {} B）",
            payload_bytes,
            remaining_before.max(0),
            grant.max_session_bytes
        )));
    }

    let updated = tx.execute(
        "UPDATE mcp_grants
         SET bytes_returned = bytes_returned + ?1
         WHERE grant_id = ?2 AND revoked_at IS NULL AND bytes_returned + ?1 <= max_session_bytes",
        params![payload_bytes, &grant.grant_id],
    )?;
    if updated == 0 {
        return Err(AppError::Security("MCP 授权已撤回或超出配额".into()));
    }
    tx.commit()?;

    Ok(McpToolCallResult {
        action: action.to_string(),
        grant_id: grant.grant_id,
        bytes_charged: payload_bytes,
        bytes_remaining: remaining_before - payload_bytes,
        data: data_value,
    })
}

fn jsonrpc_ok(id: serde_json::Value, result: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_err(id: serde_json::Value, code: i32, message: impl Into<String>) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

/// Dispatches a single MCP JSON-RPC 2.0 message bound to `VaultManager` + `bearer_token`.
/// Locking the vault immediately causes `tools/list` and `tools/call` to fail closed.
pub fn handle_mcp_jsonrpc_message(
    vault: &VaultManager,
    bearer_token: &str,
    request: &serde_json::Value,
) -> serde_json::Value {
    let id = request
        .get("id")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let Some(method) = request.get("method").and_then(|v| v.as_str()) else {
        return jsonrpc_err(id, -32600, "Invalid JSON-RPC request: missing method");
    };

    match method {
        "initialize" => jsonrpc_ok(
            id,
            serde_json::json!({
                "protocolVersion": "2025-03-26",
                "serverInfo": {
                    "name": "browsory-local-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "tools": {}
                }
            }),
        ),
        "ping" => jsonrpc_ok(id, serde_json::json!({})),
        "tools/list" => {
            let grant_res = vault.with_read_conn(|conn| load_and_verify_grant(conn, bearer_token));
            let grant = match grant_res {
                Ok(g) => g,
                Err(e) => return jsonrpc_err(id, -32001, e.to_string()),
            };
            let mut tools = Vec::new();
            if grant.allowed_actions.iter().any(|a| a == "search") {
                tools.push(serde_json::json!({
                    "name": "search",
                    "description": "Read-only bounded search over authorized Browsory history",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "query": { "type": "string" },
                            "limit": { "type": "integer", "minimum": 1, "maximum": grant.max_results_per_call }
                        },
                        "required": ["query"]
                    }
                }));
            }
            if grant.allowed_actions.iter().any(|a| a == "read_excerpt") {
                tools.push(serde_json::json!({
                    "name": "read_excerpt",
                    "description": "Read-only bounded plain-text excerpt of one authorized URL",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "url_id": { "type": "integer" }
                        },
                        "required": ["url_id"]
                    }
                }));
            }
            jsonrpc_ok(id, serde_json::json!({ "tools": tools }))
        }
        "tools/call" => {
            let params_obj = request
                .get("params")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            let Some(name) = params_obj.get("name").and_then(|v| v.as_str()) else {
                return jsonrpc_err(id, -32602, "tools/call missing params.name");
            };
            let arguments = params_obj
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            match vault
                .with_conn_mut(|conn| execute_mcp_action(conn, bearer_token, name, &arguments))
            {
                Ok(call_res) => jsonrpc_ok(
                    id,
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": serde_json::to_string(&call_res.data).unwrap_or_default()
                        }],
                        "meta": {
                            "grant_id": call_res.grant_id,
                            "bytes_charged": call_res.bytes_charged,
                            "bytes_remaining": call_res.bytes_remaining
                        }
                    }),
                ),
                Err(e) => jsonrpc_err(id, -32003, e.to_string()),
            }
        }
        other => jsonrpc_err(id, -32601, format!("Method not supported: {other}")),
    }
}

/// Runs a line-delimited MCP JSON-RPC 2.0 stdio transport loop until EOF/disconnect.
pub fn serve_mcp_stdio<R: BufRead, W: Write>(
    vault: &VaultManager,
    bearer_token: &str,
    mut reader: R,
    mut writer: W,
) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let resp = if trimmed.len() > MAX_MCP_STDIO_LINE_BYTES {
            jsonrpc_err(
                serde_json::Value::Null,
                -32600,
                "MCP JSON-RPC message exceeds 64 KiB limit",
            )
        } else {
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(req) => handle_mcp_jsonrpc_message(vault, bearer_token, &req),
                Err(e) => jsonrpc_err(serde_json::Value::Null, -32700, format!("Parse error: {e}")),
            }
        };
        serde_json::to_writer(&mut writer, &resp)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    Ok(())
}
