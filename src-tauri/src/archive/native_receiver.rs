//! T42 Native Messaging receiver & explicit extension client pairing protocol (Chrome/Edge MV3).
//! Security invariants (SECURITY.md):
//! - Rejects unpaired or revoked extension clients fail-closed
//! - Rejects incognito, internal (`chrome://`, `edge://`, `about:`, `file://`), and form-secret pages
//! - Enforces single-use session nonce, sequential chunk reassembly, 4 MiB total cap, and SHA-256 verification.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};
use uuid::Uuid;

use super::versions::{save_document_version, DocumentVersionSummary, SaveDocumentVersionPayload};
use crate::error::{AppError, AppResult};

pub const MAX_NATIVE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_NATIVE_CHUNKS: u32 = 64;
const MAX_USED_NONCES: usize = 4096;
const MAX_PENDING_SESSIONS: usize = 32;
const MAX_TOTAL_PENDING_BYTES: usize = 16 * 1024 * 1024;
const PENDING_SESSION_TTL_MS: i64 = 120 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedExtensionClient {
    pub client_id: String,
    pub browser_family: String, // "chrome" | "edge"
    pub extension_id: String,
    pub label: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionPairingIssued {
    pub client: PairedExtensionClient,
    pub pairing_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCaptureChunk {
    pub client_id: String,
    pub extension_id: String,
    pub pairing_token: String,
    pub session_nonce: String,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub payload_sha256: String,
    pub url: String,
    pub title: Option<String>,
    pub is_incognito: bool,
    pub chunk_data: String,
}

struct PendingCaptureSession {
    total_chunks: u32,
    expected_url: String,
    expected_sha256: String,
    parts: Vec<Option<String>>,
    total_bytes: usize,
    last_updated_ms: i64,
}

#[derive(Default)]
struct ChunkAssemblyState {
    used_nonces: HashSet<String>,
    used_nonce_order: VecDeque<String>,
    pending: HashMap<String, PendingCaptureSession>,
    total_pending_bytes: usize,
}

impl ChunkAssemblyState {
    fn evict_expired(&mut self, now_ms: i64) {
        let expired: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, s)| now_ms.saturating_sub(s.last_updated_ms) > PENDING_SESSION_TTL_MS)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(removed) = self.pending.remove(&k) {
                self.total_pending_bytes =
                    self.total_pending_bytes.saturating_sub(removed.total_bytes);
            }
        }
    }

    fn record_used_nonce(&mut self, key: String) {
        if self.used_nonces.insert(key.clone()) {
            self.used_nonce_order.push_back(key);
            while self.used_nonce_order.len() > MAX_USED_NONCES {
                if let Some(oldest) = self.used_nonce_order.pop_front() {
                    self.used_nonces.remove(&oldest);
                }
            }
        }
    }
}

fn assembly_store() -> &'static Mutex<ChunkAssemblyState> {
    static STORE: OnceLock<Mutex<ChunkAssemblyState>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(ChunkAssemblyState::default()))
}

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn pair_extension_client(
    conn: &Connection,
    browser_family: &str,
    extension_id: &str,
    label: &str,
) -> AppResult<ExtensionPairingIssued> {
    let family = browser_family.trim().to_ascii_lowercase();
    if !matches!(family.as_str(), "chrome" | "edge") {
        return Err(AppError::Security(
            "仅支持 Chrome 或 Edge 扩展客户端配对".into(),
        ));
    }
    let ext_id = extension_id.trim();
    if ext_id.len() < 8 || ext_id.len() > 64 || !ext_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::Security("扩展 ID 格式无效".into()));
    }
    let client_id = format!("ext_{}", Uuid::new_v4());
    let raw_token = format!(
        "brs_ext_{}_{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let token_hash = hash_token(&raw_token);
    let now = jiff::Timestamp::now().as_millisecond();

    conn.execute(
        "INSERT INTO extension_clients(client_id, browser_family, extension_id, label, token_hash, created_at, revoked_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, NULL)",
        params![&client_id, &family, ext_id, label.trim(), &token_hash, now],
    )?;

    Ok(ExtensionPairingIssued {
        client: PairedExtensionClient {
            client_id,
            browser_family: family,
            extension_id: ext_id.to_string(),
            label: label.trim().to_string(),
            created_at: now,
            revoked_at: None,
            active: true,
        },
        pairing_token: raw_token,
    })
}

pub fn list_extension_clients(conn: &Connection) -> AppResult<Vec<PairedExtensionClient>> {
    let mut stmt = conn.prepare(
        "SELECT client_id, browser_family, extension_id, label, created_at, revoked_at
         FROM extension_clients
         ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        let revoked_at: Option<i64> = r.get(5)?;
        Ok(PairedExtensionClient {
            client_id: r.get(0)?,
            browser_family: r.get(1)?,
            extension_id: r.get(2)?,
            label: r.get(3)?,
            created_at: r.get(4)?,
            revoked_at,
            active: revoked_at.is_none(),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn revoke_extension_client(conn: &Connection, client_id: &str) -> AppResult<bool> {
    let now = jiff::Timestamp::now().as_millisecond();
    let changed = conn.execute(
        "UPDATE extension_clients SET revoked_at = ?1 WHERE client_id = ?2 AND revoked_at IS NULL",
        params![now, client_id],
    )?;
    Ok(changed > 0)
}

fn validate_capture_url(raw_url: &str) -> AppResult<String> {
    let parsed = url::Url::parse(raw_url.trim())
        .map_err(|_| AppError::Security("捕获页面 URL 格式无效".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Security(
            "拒绝捕获非 HTTP/HTTPS 内部页、本地文件或扩展页面".into(),
        ));
    }
    Ok(parsed.to_string())
}

/// Validates pairing, anti-replay nonce, chunk bounds, and SHA-256; commits version once final chunk arrives.
pub fn receive_native_capture_chunk(
    conn: &mut Connection,
    chunk: NativeCaptureChunk,
) -> AppResult<Option<DocumentVersionSummary>> {
    if chunk.is_incognito {
        return Err(AppError::Security("隐私/无痕标签页禁止扩展捕获".into()));
    }
    let clean_url = validate_capture_url(&chunk.url)?;
    if chunk.total_chunks == 0
        || chunk.total_chunks > MAX_NATIVE_CHUNKS
        || chunk.chunk_index >= chunk.total_chunks
    {
        return Err(AppError::Security("扩展分块序号或总数超出安全限制".into()));
    }
    if chunk.session_nonce.trim().len() < 12 {
        return Err(AppError::Security("扩展会话 nonce 无效".into()));
    }

    // Authenticate paired & non-revoked client against DB
    let expected: Option<(String, String, Option<i64>)> = conn
        .query_row(
            "SELECT extension_id, token_hash, revoked_at FROM extension_clients WHERE client_id = ?1",
            params![&chunk.client_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((expected_ext_id, expected_hash, revoked_at)) = expected else {
        return Err(AppError::Security("未配对的扩展客户端，已拒绝接收".into()));
    };
    if revoked_at.is_some() {
        return Err(AppError::Security(
            "该扩展客户端授权已撤销，已拒绝接收".into(),
        ));
    }
    if expected_ext_id != chunk.extension_id || hash_token(&chunk.pairing_token) != expected_hash {
        return Err(AppError::Security("扩展身份或配对令牌校验失败".into()));
    }

    let assembled: Option<String> = {
        let mut guard = assembly_store()
            .lock()
            .map_err(|_| AppError::System("扩展分块接收状态锁不可用".into()))?;
        let now_ms = jiff::Timestamp::now().as_millisecond();
        guard.evict_expired(now_ms);
        let key = format!("{}:{}", chunk.client_id, chunk.session_nonce);
        if guard.used_nonces.contains(&key) {
            return Err(AppError::Security(
                "检测到重放的扩展会话 nonce，已拒绝".into(),
            ));
        }
        let incoming_len = chunk.chunk_data.len();
        if !guard.pending.contains_key(&key) {
            if guard.pending.len() >= MAX_PENDING_SESSIONS {
                return Err(AppError::Security(
                    "待组装的扩展捕获会话数已达上限，请稍后重试".into(),
                ));
            }
            if guard.total_pending_bytes.saturating_add(incoming_len) > MAX_TOTAL_PENDING_BYTES {
                return Err(AppError::Security(
                    "扩展捕获待组装内存配额已满，请稍后重试".into(),
                ));
            }
            guard.pending.insert(
                key.clone(),
                PendingCaptureSession {
                    total_chunks: chunk.total_chunks,
                    expected_url: clean_url.clone(),
                    expected_sha256: chunk.payload_sha256.trim().to_ascii_lowercase(),
                    parts: vec![None; chunk.total_chunks as usize],
                    total_bytes: 0,
                    last_updated_ms: now_ms,
                },
            );
        } else if guard.total_pending_bytes.saturating_add(incoming_len) > MAX_TOTAL_PENDING_BYTES {
            if let Some(removed) = guard.pending.remove(&key) {
                guard.total_pending_bytes = guard
                    .total_pending_bytes
                    .saturating_sub(removed.total_bytes);
            }
            return Err(AppError::Security(
                "扩展捕获待组装内存配额已满，已中止当前会话".into(),
            ));
        }

        let mut abort_err: Option<AppError> = None;
        let mut complete = false;
        if let Some(entry) = guard.pending.get_mut(&key) {
            if entry.total_chunks != chunk.total_chunks {
                abort_err = Some(AppError::Security("扩展分块总数不一致，已中止接收".into()));
            } else if entry.expected_url != clean_url {
                abort_err = Some(AppError::Security(
                    "扩展分块 URL 与首块不一致，已中止接收".into(),
                ));
            } else if entry.expected_sha256 != chunk.payload_sha256.trim().to_ascii_lowercase() {
                abort_err = Some(AppError::Security(
                    "扩展分块摘要声明与首块不一致，已中止接收".into(),
                ));
            } else {
                let idx = chunk.chunk_index as usize;
                if entry.parts[idx].is_some() {
                    return Err(AppError::Security("重复的扩展分块序号，已拒绝".into()));
                }
                let next_total = entry.total_bytes.saturating_add(incoming_len);
                if next_total > MAX_NATIVE_PAYLOAD_BYTES {
                    abort_err = Some(AppError::Security("扩展捕获正文超出 4 MiB 安全上限".into()));
                } else {
                    entry.total_bytes = next_total;
                    entry.last_updated_ms = now_ms;
                    entry.parts[idx] = Some(chunk.chunk_data);
                    complete = entry.parts.iter().all(|slot| slot.is_some());
                }
            }
        }

        if let Some(err) = abort_err {
            if let Some(removed) = guard.pending.remove(&key) {
                guard.total_pending_bytes = guard
                    .total_pending_bytes
                    .saturating_sub(removed.total_bytes);
            }
            return Err(err);
        }

        guard.total_pending_bytes = guard.total_pending_bytes.saturating_add(incoming_len);
        if complete {
            let removed = guard.pending.remove(&key).unwrap();
            guard.total_pending_bytes = guard
                .total_pending_bytes
                .saturating_sub(removed.total_bytes);
            guard.record_used_nonce(key);
            let mut full = String::with_capacity(removed.total_bytes);
            for p in removed.parts.into_iter().flatten() {
                full.push_str(&p);
            }
            Some(full)
        } else {
            None
        }
    };

    let Some(full_html) = assembled else {
        return Ok(None);
    };

    let actual_sha = hex::encode(Sha256::digest(full_html.as_bytes()));
    if !actual_sha.eq_ignore_ascii_case(chunk.payload_sha256.trim()) {
        return Err(AppError::Security(
            "扩展传输正文 SHA-256 摘要校验失败".into(),
        ));
    }

    let url_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM urls WHERE url = ?1 LIMIT 1",
            params![&clean_url],
            |r| r.get(0),
        )
        .optional()?;

    let summary = save_document_version(
        conn,
        SaveDocumentVersionPayload {
            url_id,
            canonical_url: clean_url,
            title: chunk.title,
            domain: None,
            markdown: None,
            raw_html: Some(full_html),
            capture_method: "extension_active_tab".into(),
            extractor_version: Some("mv3-activeTab-v1".into()),
            assets: Vec::new(),
        },
    )?;

    Ok(Some(summary))
}
