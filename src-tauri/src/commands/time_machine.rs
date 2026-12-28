//! Explicit, foreground-only capture. No browser profile, proxy, cookies, redirects
//! or subresource requests. The user reviews the extracted text before saving.
use std::time::Duration;

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use tauri::{ipc::Response, State};

use super::blocking;
use crate::archive::versions::{get_document_version, list_snapshot_pages, DocumentVersionSummary};
use crate::database::repository::{get_privacy_policy_revision, is_url_excluded_for_ai};
use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::history::health::{is_safe_public_url, pinned_client};
use crate::security::session::VaultOperation;

const MAX_PAGE: usize = 4 * 1024 * 1024;

fn denied() -> AppError {
    AppError::Security("无法读取此网页，请改用本地剪藏".into())
}

fn approved_revision(conn: &Connection, id: i64, expected: &str) -> AppResult<i64> {
    let (url, domain): (String, String) = conn.query_row(
        "SELECT url, COALESCE(domain, '') FROM urls WHERE id = ?1
         AND EXISTS (SELECT 1 FROM visits WHERE url_id = ?1)",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if url != expected || is_url_excluded_for_ai(conn, &domain, &url)? {
        return Err(denied());
    }
    get_privacy_policy_revision(conn)
}

async fn authorize(
    operation: &VaultOperation,
    id: i64,
    url: &str,
    expected: Option<i64>,
) -> AppResult<i64> {
    let url = url.to_owned();
    let revision = blocking::with_operation(operation, move |op| {
        op.with_read_conn(|conn| approved_revision(conn, id, &url))
    })
    .await?;
    if expected.is_some_and(|value| value != revision) {
        return Err(denied());
    }
    Ok(revision)
}

fn accepts_html(content_type: &str, length: Option<u64>) -> bool {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    mime.eq_ignore_ascii_case("text/html") && length.is_none_or(|n| n <= MAX_PAGE as u64)
}

fn append_chunk(bytes: &mut Vec<u8>, chunk: &[u8]) -> AppResult<()> {
    if bytes.len().saturating_add(chunk.len()) > MAX_PAGE {
        return Err(denied());
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

#[tauri::command]
pub async fn preview_snapshot_page(
    url_id: i64,
    url: String,
    db: State<'_, DbState>,
) -> AppResult<Response> {
    let operation = db.begin_operation()?;
    operation
        .run(async {
            let revision = authorize(&operation, url_id, &url, None).await?;
            let parsed = is_safe_public_url(&url).map_err(|_| denied())?;
            if parsed.port().is_some() {
                return Err(denied());
            }
            let client = pinned_client(&parsed, Duration::from_secs(15))
                .await
                .map_err(|_| denied())?;
            authorize(&operation, url_id, &url, Some(revision)).await?;
            let mut response = client
                .get(parsed)
                .header(reqwest::header::ACCEPT, "text/html")
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(|_| denied())?;
            let mime = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if response.status() != reqwest::StatusCode::OK
                || !accepts_html(mime, response.content_length())
                || response
                    .headers()
                    .contains_key(reqwest::header::CONTENT_ENCODING)
            {
                return Err(denied());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| denied())? {
                operation.check()?;
                append_chunk(&mut bytes, &chunk)?;
            }
            authorize(&operation, url_id, &url, Some(revision)).await?;
            Ok(Response::new(bytes))
        })
        .await?
}

#[tauri::command]
pub async fn list_snapshot_catalog(
    query: String,
    offset: u32,
    db: State<'_, DbState>,
) -> AppResult<Vec<DocumentVersionSummary>> {
    let operation = db.begin_operation()?;
    blocking::with_operation(&operation, move |op| {
        op.with_read_conn(|conn| list_snapshot_pages(conn, &query, offset))
    })
    .await
}

#[tauri::command]
pub async fn read_snapshot_image(
    version_id: i64,
    db: State<'_, DbState>,
) -> AppResult<Response> {
    let operation = db.begin_operation()?;
    blocking::with_operation(&operation, move |op| {
        op.with_read_conn(|conn| {
            let detail = get_document_version(conn, version_id)?.ok_or_else(denied)?;
            if !detail.integrity_verified {
                return Err(denied());
            }
            let asset = detail
                .assets
                .iter()
                .find(|asset| asset.asset_name == "snapshot.png")
                .ok_or_else(denied)?;
            let bytes: Vec<u8> = conn.query_row(
                "SELECT content FROM content_blobs WHERE sha256 = ?1 AND length(content) <= ?2",
                rusqlite::params![asset.blob_sha256, MAX_PAGE as i64],
                |row| row.get(0),
            )?;
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                || hex::encode(Sha256::digest(&bytes)) != asset.blob_sha256
            {
                return Err(denied());
            }
            Ok(Response::new(bytes))
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_html_with_bounded_declared_and_streamed_size() {
        assert!(accepts_html("Text/HTML; charset=utf-8", None));
        assert!(!accepts_html("text/html+xml", None));
        assert!(!accepts_html("image/svg+xml", Some(50)));
        assert!(!accepts_html("text/html", Some(MAX_PAGE as u64 + 1)));
        let mut data = vec![0; MAX_PAGE - 2];
        append_chunk(&mut data, b"ok").unwrap();
        assert!(append_chunk(&mut data, b"!").is_err());
        assert_eq!(data.len(), MAX_PAGE);
    }
}
