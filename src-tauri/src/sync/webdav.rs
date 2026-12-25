use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;

use crate::error::{AppError, AppResult};

const MAX_WEBDAV_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;

fn validate_test_connection_status(status: StatusCode) -> AppResult<()> {
    if status == StatusCode::NOT_FOUND {
        Err(AppError::Other(
            "WebDAV 路径不存在 (HTTP 404)；服务器可达，但无法确认 DAV 能力或凭据，请检查服务器地址和远端目录".into(),
        ))
    } else if status.is_success() || status == StatusCode::MULTI_STATUS {
        Ok(())
    } else if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        Err(AppError::Other(
            "WebDAV 认证失败，请检查用户名与密码或应用令牌".into(),
        ))
    } else {
        Err(AppError::Other(format!(
            "WebDAV 服务器响应异常: HTTP {}",
            status
        )))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDavCapabilities {
    pub server_url: String,
    pub dav_header: String,
    pub allow_methods: Vec<String>,
    pub supports_propfind: bool,
    pub supports_mkcol: bool,
    pub supports_etag: bool,
    pub supports_if_match: bool,
    pub server_banner: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCollectionEntry {
    pub href: String,
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDavConfig {
    pub enabled: bool,
    pub server_url: String, // 例如 https://dav.jianguoyun.com/dav/
    pub username: String,
    pub password: String, // 应用授权密码 (存储在本地安全存储或加密设置中)
    #[serde(default = "default_remote_dir")]
    pub remote_dir: String, // 默认 /browsory
}

fn default_remote_dir() -> String {
    "/browsory".to_string()
}

pub struct WebDavClient {
    client: Client,
    config: WebDavConfig,
}

impl WebDavClient {
    pub fn new(config: WebDavConfig) -> AppResult<Self> {
        let is_loopback = validate_server_url(&config.server_url)?;
        if config.username.trim().is_empty() {
            return Err(AppError::Other("WebDAV 用户名不能为空".into()));
        }
        if config.password.trim().is_empty() {
            return Err(AppError::Other("WebDAV 密码或应用令牌未配置".into()));
        }
        if config
            .remote_dir
            .split(['/', '\\'])
            .any(|part| part == "..")
        {
            return Err(AppError::Parse("WebDAV 远端目录不得包含 .. 路径段".into()));
        }
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none());
        if is_loopback {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| AppError::Other(format!("构建 WebDAV HTTP 客户端失败: {}", e)))?;

        Ok(Self { client, config })
    }

    fn build_full_url(&self, relative_path: &str) -> String {
        let base = self.config.server_url.trim_end_matches('/');
        let rel = relative_path.trim_start_matches('/');
        format!("{}/{}", base, rel)
    }

    /// 测试 WebDAV 连接与鉴权
    pub async fn test_connection(&self) -> AppResult<()> {
        let url = self.build_full_url("");

        let req = self
            .client
            .request(Method::from_bytes(b"PROPFIND").unwrap(), &url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header("Depth", "0")
            .send()
            .await;

        match req {
            Ok(resp) => validate_test_connection_status(resp.status()),
            Err(err) => Err(AppError::Other(format!(
                "无法连接到 WebDAV 服务器: {}",
                err
            ))),
        }
    }

    /// 确保远端文件夹存在 (MKCOL)
    pub async fn ensure_directory(&self, rel_dir: &str) -> AppResult<()> {
        let url = self.build_full_url(rel_dir);
        let resp = self
            .client
            .request(Method::from_bytes(b"MKCOL").unwrap(), &url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await
            .map_err(|e| AppError::Other(format!("MKCOL 创建目录失败: {}", e)))?;

        let status = resp.status();
        // 201 Created, 405 Method Not Allowed (已存在), 200 OK 均视为成功
        if status == StatusCode::CREATED
            || status == StatusCode::METHOD_NOT_ALLOWED
            || status.is_success()
        {
            Ok(())
        } else {
            Err(AppError::Other(format!(
                "创建 WebDAV 远端目录失败: HTTP {}",
                status
            )))
        }
    }

    /// 上传文件 (PUT)
    pub async fn put_file(&self, rel_path: &str, content: Vec<u8>) -> AppResult<()> {
        let url = self.build_full_url(rel_path);
        let resp = self
            .client
            .put(&url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(content)
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV PUT 上传失败: {}", e)))?;

        let status = resp.status();
        if status.is_success() || status == StatusCode::CREATED || status == StatusCode::NO_CONTENT
        {
            Ok(())
        } else {
            Err(AppError::Other(format!("WebDAV 上传失败: HTTP {}", status)))
        }
    }

    /// 下载文件 (GET)
    pub async fn get_file(&self, rel_path: &str) -> AppResult<Option<Vec<u8>>> {
        let url = self.build_full_url(rel_path);
        let resp = self
            .client
            .get(&url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV GET 下载失败: {}", e)))?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !status.is_success() {
            return Err(AppError::Other(format!(
                "WebDAV 下载文件失败: HTTP {}",
                status
            )));
        }

        let bytes = crate::ai::http::read_response_body_limited(resp, MAX_WEBDAV_DOWNLOAD_BYTES)
            .await
            .map_err(AppError::Other)?;

        Ok(Some(bytes))
    }

    /// 删除文件 (DELETE)
    pub async fn delete_file(&self, rel_path: &str) -> AppResult<()> {
        let url = self.build_full_url(rel_path);
        let resp = self
            .client
            .delete(&url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV DELETE 失败: {}", e)))?;

        let status = resp.status();
        if status.is_success()
            || status == StatusCode::NOT_FOUND
            || status == StatusCode::NO_CONTENT
        {
            Ok(())
        } else {
            Err(AppError::Other(format!("WebDAV 删除失败: HTTP {}", status)))
        }
    }

    pub fn remote_dir(&self) -> &str {
        self.config.remote_dir.trim_matches('/')
    }

    pub fn join_remote_path(&self, sub_path: &str) -> String {
        let dir = self.remote_dir();
        let sub = sub_path.trim_start_matches('/');
        if dir.is_empty() {
            sub.to_string()
        } else if sub.is_empty() {
            dir.to_string()
        } else {
            format!("{dir}/{sub}")
        }
    }

    /// T60: Probes standard WebDAV RFC 4918 capabilities via OPTIONS + PROPFIND + ETag/If-Match probe.
    pub async fn probe_capabilities(&self) -> AppResult<WebDavCapabilities> {
        let root_url = self.build_full_url("");
        let opt_resp = self
            .client
            .request(Method::OPTIONS, &root_url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV OPTIONS 探测失败: {e}")))?;

        if opt_resp.status() == StatusCode::UNAUTHORIZED
            || opt_resp.status() == StatusCode::FORBIDDEN
        {
            return Err(AppError::Security("WebDAV 认证失败，拒绝能力探测".into()));
        }

        let dav_header = opt_resp
            .headers()
            .get("dav")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let allow_raw = opt_resp
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let server_banner = opt_resp
            .headers()
            .get("server")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("unknown")
            .to_string();
        let allow_methods: Vec<String> = allow_raw
            .split(',')
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .collect();

        // Confirm PROPFIND works on root
        let prop_resp = self
            .client
            .request(Method::from_bytes(b"PROPFIND").unwrap(), &root_url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header("Depth", "0")
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV PROPFIND 探测失败: {e}")))?;
        validate_test_connection_status(prop_resp.status())?;

        // Probe ETag + If-Match conditional write support using a tiny ephemeral probe object
        let probe_rel =
            self.join_remote_path(&format!(".probe_{}.tmp", uuid::Uuid::new_v4().simple()));
        let _ = self.ensure_directory(self.remote_dir()).await;
        let put_url = self.build_full_url(&probe_rel);
        let put_resp = self
            .client
            .put(&put_url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(b"probe-1".to_vec())
            .send()
            .await;

        let mut supports_etag = false;
        let mut supports_if_match = false;
        if let Ok(r) = put_resp {
            if r.status().is_success()
                || r.status() == StatusCode::CREATED
                || r.status() == StatusCode::NO_CONTENT
            {
                let etag_from_put = r
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let etag = if etag_from_put.is_some() {
                    etag_from_put
                } else {
                    self.client
                        .get(&put_url)
                        .basic_auth(&self.config.username, Some(&self.config.password))
                        .send()
                        .await
                        .ok()
                        .and_then(|gr| {
                            gr.headers()
                                .get("etag")
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string)
                        })
                };
                if etag.is_some() {
                    supports_etag = true;
                    // Deliberately send a mismatched If-Match to verify server enforces 412 Precondition Failed
                    if let Ok(cond_resp) = self
                        .client
                        .put(&put_url)
                        .basic_auth(&self.config.username, Some(&self.config.password))
                        .header("If-Match", "\"browsory-mismatch-probe\"")
                        .body(b"probe-2".to_vec())
                        .send()
                        .await
                    {
                        if cond_resp.status() == StatusCode::PRECONDITION_FAILED {
                            supports_if_match = true;
                        }
                    }
                }
                let _ = self.delete_file(&probe_rel).await;
            }
        }

        let supports_propfind = allow_methods.is_empty()
            || allow_methods.iter().any(|m| m == "PROPFIND")
            || prop_resp.status() == StatusCode::MULTI_STATUS
            || prop_resp.status().is_success();
        let supports_mkcol = allow_methods.is_empty() || allow_methods.iter().any(|m| m == "MKCOL");

        Ok(WebDavCapabilities {
            server_url: self.config.server_url.clone(),
            dav_header,
            allow_methods,
            supports_propfind,
            supports_mkcol,
            supports_etag,
            supports_if_match,
            server_banner,
        })
    }

    /// Uploads a file with optional `If-Match` conditional write protection, returning the resulting ETag.
    pub async fn put_file_checked(
        &self,
        rel_path: &str,
        content: Vec<u8>,
        if_match_etag: Option<&str>,
    ) -> AppResult<Option<String>> {
        let url = self.build_full_url(rel_path);
        let mut req = self
            .client
            .put(&url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .body(content);
        if let Some(etag) = if_match_etag {
            req = req.header("If-Match", etag);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV PUT 上传失败: {e}")))?;

        let status = resp.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(AppError::Other(
                "WebDAV 条件写入冲突 (HTTP 412 Precondition Failed)，远端已被其他设备更新".into(),
            ));
        }
        if status.is_success() || status == StatusCode::CREATED || status == StatusCode::NO_CONTENT
        {
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            Ok(etag)
        } else {
            Err(AppError::Other(format!("WebDAV 上传失败: HTTP {status}")))
        }
    }

    /// Lists entries in a remote WebDAV directory using `PROPFIND Depth: 1`.
    pub async fn list_collection(&self, rel_dir: &str) -> AppResult<Vec<RemoteCollectionEntry>> {
        let url = self.build_full_url(rel_dir);
        let resp = self
            .client
            .request(Method::from_bytes(b"PROPFIND").unwrap(), &url)
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header("Depth", "1")
            .send()
            .await
            .map_err(|e| AppError::Other(format!("WebDAV PROPFIND 列表失败: {e}")))?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() && status != StatusCode::MULTI_STATUS {
            return Err(AppError::Other(format!(
                "WebDAV 列表请求失败: HTTP {status}"
            )));
        }
        let body = crate::ai::http::read_response_text_limited(resp, 4 * 1024 * 1024)
            .await
            .map_err(AppError::Other)?;
        Ok(parse_propfind_entries(&body))
    }
}

fn find_xml_element_span(
    xml: &str,
    from: usize,
    local_name: &str,
) -> Option<(usize, usize, usize)> {
    let bytes = xml.as_bytes();
    let len = bytes.len();
    let mut pos = from;
    while pos < len {
        let lt_rel = xml[pos..].find('<')?;
        let tag_start = pos + lt_rel;
        if tag_start + 1 >= len {
            return None;
        }
        let next = bytes[tag_start + 1];
        if next == b'/' || next == b'!' || next == b'?' {
            pos = tag_start + 1;
            continue;
        }
        let gt_rel = xml[tag_start..].find('>')?;
        let tag_end = tag_start + gt_rel;
        let inner = xml[tag_start + 1..tag_end].trim();
        let self_closing = inner.ends_with('/');
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(inner.len());
        let raw_name = &inner[..name_end];
        let elem_local = raw_name
            .rsplit_once(':')
            .map(|(_, l)| l)
            .unwrap_or(raw_name);
        if elem_local.eq_ignore_ascii_case(local_name) {
            if self_closing {
                pos = tag_end + 1;
                continue;
            }
            let content_start = tag_end + 1;
            let mut scan = content_start;
            while scan < len {
                let cl_rel = xml[scan..].find("</")?;
                let close_start = scan + cl_rel;
                let cgt_rel = xml[close_start..].find('>')?;
                let close_end = close_start + cgt_rel;
                let close_name = xml[close_start + 2..close_end].trim();
                let close_local = close_name
                    .rsplit_once(':')
                    .map(|(_, l)| l)
                    .unwrap_or(close_name);
                if close_local.eq_ignore_ascii_case(local_name) {
                    return Some((content_start, close_start, close_end + 1));
                }
                scan = close_end + 1;
            }
            return None;
        }
        pos = tag_end + 1;
    }
    None
}

fn decode_xml_basic_entities(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn parse_propfind_entries(xml: &str) -> Vec<RemoteCollectionEntry> {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while let Some((content_start, close_start, next_pos)) =
        find_xml_element_span(xml, pos, "response")
    {
        let chunk = &xml[content_start..close_start];
        if let Some(href) = extract_xml_tag_text(chunk, "href") {
            let etag = extract_xml_tag_text(chunk, "getetag");
            entries.push(RemoteCollectionEntry { href, etag });
        }
        pos = next_pos;
    }
    entries
}

fn extract_xml_tag_text(xml: &str, local_name: &str) -> Option<String> {
    let (content_start, close_start, _) = find_xml_element_span(xml, 0, local_name)?;
    Some(decode_xml_basic_entities(
        xml[content_start..close_start].trim(),
    ))
}

/// WebDAV 凭据会通过 Basic Auth 发送，生产服务必须使用 HTTPS。
/// 仅允许明确的本机回环地址使用 HTTP，不能用字符串 contains 绕过。
fn validate_server_url(raw: &str) -> AppResult<bool> {
    let url =
        Url::parse(raw.trim()).map_err(|e| AppError::Other(format!("WebDAV 地址无效: {}", e)))?;
    let host = url
        .host_str()
        .ok_or_else(|| AppError::Other("WebDAV 地址缺少主机名".into()))?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(AppError::Security(
            "WebDAV 必须使用 HTTPS；仅允许 localhost/回环地址使用 HTTP".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::Security("WebDAV 地址不得内嵌用户名或密码".into()));
    }
    Ok(loopback)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(server_url: &str) -> WebDavConfig {
        WebDavConfig {
            enabled: true,
            server_url: server_url.to_string(),
            username: "user".into(),
            password: "secret".into(),
            remote_dir: "/browsory".into(),
        }
    }

    #[test]
    fn rejects_plaintext_remote_webdav() {
        assert!(WebDavClient::new(config("http://dav.example.com/dav")).is_err());
        assert!(WebDavClient::new(config("http://localhost:8080/dav")).is_ok());
        assert!(WebDavClient::new(config("http://localhost.evil.example/dav")).is_err());
        assert!(WebDavClient::new(config("https://dav.example.com/dav")).is_ok());
        assert!(WebDavClient::new(config("https://localhost.evil.example/dav")).is_ok());
    }

    #[test]
    fn missing_path_does_not_confirm_authentication() {
        assert!(validate_test_connection_status(StatusCode::MULTI_STATUS).is_ok());
        assert!(validate_test_connection_status(StatusCode::OK).is_ok());
        let error = validate_test_connection_status(StatusCode::NOT_FOUND).unwrap_err();
        assert!(error.to_string().contains("HTTP 404"));
        assert!(validate_test_connection_status(StatusCode::UNAUTHORIZED).is_err());
        assert!(validate_test_connection_status(StatusCode::METHOD_NOT_ALLOWED).is_err());
    }

    #[test]
    fn propfind_parser_handles_arbitrary_namespaces_attributes_and_entities() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <D:multistatus xmlns:D="DAV:" xmlns:lp1="DAV:">
                <D:response xmlns:custom="DAV:">
                    <D:href xml:lang="en">/browsory/backups/a.bin</D:href>
                    <D:propstat>
                        <D:prop>
                            <lp1:getetag xml:space="preserve">&quot;etag-1&quot;</lp1:getetag>
                        </D:prop>
                    </D:propstat>
                </D:response>
                <dav:response>
                    <dav:href>/browsory/backups/b.bin</dav:href>
                    <dav:propstat><dav:prop><dav:getetag/></dav:prop></dav:propstat>
                </dav:response>
            </D:multistatus>"#;
        let entries = parse_propfind_entries(xml);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].href, "/browsory/backups/a.bin");
        assert_eq!(entries[0].etag.as_deref(), Some("\"etag-1\""));
        assert_eq!(entries[1].href, "/browsory/backups/b.bin");
        assert_eq!(entries[1].etag, None);
    }
}
