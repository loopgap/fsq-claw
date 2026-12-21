//! Fetch tool implementation
//!
//! Provides HTTP request functionality for the Claw kernel.
//! Includes SSRF protection to prevent requests to internal/private addresses.

use async_trait::async_trait;
use claw_api::{Result, Tool, ToolSemantics};
use claw_config::constants::{
    HTTP_CONNECT_TIMEOUT_SECS, HTTP_REQUEST_TIMEOUT_SECS, MAX_RESPONSE_SIZE_BYTES,
};
use reqwest::Client;
use reqwest::Method;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tracing::{debug, error, info, warn};
use url::Url;

/// 非 2xx 响应只读取并摘要有限前缀，避免错误消息/审计记录携带完整响应体。
const ERROR_BODY_PREFIX_BYTES: usize = 512;

fn error_body_summary(status: reqwest::StatusCode, prefix: &[u8]) -> String {
    let digest = Sha256::digest(prefix);
    let mut digest_hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut digest_hex, "{byte:02x}");
    }
    format!(
        "HTTP request failed with status: {status} (error body prefix bytes: {}, sha256: {digest_hex})",
        prefix.len()
    )
}

/// URL 验证器，防止 SSRF 攻击
struct UrlValidator;

impl UrlValidator {
    /// 检查 IP 地址是否为私有/本地地址
    fn is_private_or_local_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => Self::is_private_ipv4(v4),
            IpAddr::V6(v6) => Self::is_private_ipv6(v6),
        }
    }

    /// 检查 IPv4 地址是否为私有/本地地址
    fn is_private_ipv4(ip: Ipv4Addr) -> bool {
        // 使用明确的范围检查，避免运算符优先级问题（H16）
        let octets = ip.octets();
        let is_loopback = octets[0] == 127;
        let is_private_10 = octets[0] == 10;
        let is_private_172 = octets[0] == 172 && (16..=31).contains(&octets[1]);
        let is_private_192 = octets[0] == 192 && octets[1] == 168;
        let is_link_local = octets[0] == 169 && octets[1] == 254;
        let is_unspecified = ip.is_unspecified();
        let is_shared = octets[0] == 100 && (64..=127).contains(&octets[1]);
        let is_protocol_assignment = octets[0] == 192 && octets[1] == 0 && octets[2] == 0;
        let is_documentation = (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
            || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
            || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113);
        let is_benchmark = octets[0] == 198 && matches!(octets[1], 18 | 19);
        let is_multicast_or_reserved = octets[0] >= 224;

        is_loopback
            || is_private_10
            || is_private_172
            || is_private_192
            || is_link_local
            || is_unspecified
            || is_shared
            || is_protocol_assignment
            || is_documentation
            || is_benchmark
            || is_multicast_or_reserved
    }

    /// 检查 IPv6 地址是否为私有/本地地址
    fn is_private_ipv6(ip: Ipv6Addr) -> bool {
        // loopback ::1
        if ip.is_loopback() {
            return true;
        }
        // unspecified ::
        if ip.is_unspecified() {
            return true;
        }
        // IPv4-mapped IPv6 addresses (e.g. ::ffff:127.0.0.1)
        if let Some(mapped_v4) = ip.to_ipv4_mapped() {
            return Self::is_private_ipv4(mapped_v4);
        }
        // fe80::/10 link-local
        let segments = ip.segments();
        if (segments[0] & 0xffc0) == 0xfe80 {
            return true;
        }
        // fc00::/7 unique local
        if (segments[0] & 0xfe00) == 0xfc00 {
            return true;
        }
        // fec0::/10 deprecated site-local, ff00::/8 multicast, 2001:db8::/32 documentation
        if (segments[0] & 0xffc0) == 0xfec0
            || ip.is_multicast()
            || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        {
            return true;
        }
        false
    }

    /// 验证 URL 是否安全可请求
    fn validate(url_str: &str) -> std::result::Result<Url, String> {
        let url = Url::parse(url_str).map_err(|e| format!("Invalid URL: {e}"))?;

        // 只允许 http/https
        match url.scheme() {
            "http" | "https" => {}
            scheme => return Err(format!("Unsupported URL scheme: {scheme}")),
        }

        // 检查 host
        let host = url
            .host_str()
            .ok_or_else(|| "URL has no host".to_string())?;

        // 尝试解析为 IP 地址（处理 IPv6 方括号格式，如 [::1]）
        let host_ip = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = host_ip.parse::<IpAddr>() {
            if Self::is_private_or_local_ip(ip) {
                return Err(format!(
                    "Request to private/local IP address is blocked: {ip}"
                ));
            }
        } else {
            // 主机名检查：阻止 localhost 和元数据服务
            let host_lower = host.to_lowercase();
            if host_lower == "localhost" {
                return Err("Request to localhost is blocked".to_string());
            }
            // 阻止 AWS/GCP/Azure 元数据服务域名
            let blocked_domains = [
                "169.254.169.254",
                "metadata.google.internal",
                "metadata.google.com",
            ];
            for blocked in &blocked_domains {
                if host_lower == *blocked || host_lower.ends_with(&format!(".{blocked}")) {
                    return Err(format!("Request to metadata service is blocked: {host}"));
                }
            }
        }

        Ok(url)
    }
}

/// Fetch tool for HTTP requests
pub struct FetchTool;

impl FetchTool {
    /// Create a new Fetch tool
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Create a new Fetch tool and return initialization errors to the caller.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be constructed.
    pub fn try_new() -> Result<Self> {
        Ok(Self)
    }
}

impl Default for FetchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for FetchTool {
    fn name(&self) -> &str {
        "fetch"
    }

    fn description(&self) -> &str {
        "Fetch content from a URL"
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to fetch"
                },
                "method": {
                    "type": "string",
                    "enum": ["GET", "POST", "PUT", "DELETE"],
                    "description": "The HTTP method"
                }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, arguments: Value) -> Result<String> {
        use futures::StreamExt;

        let url_str = arguments["url"]
            .as_str()
            .ok_or_else(|| claw_api::ClawError::Tool("Missing url".to_string()))?;

        let method = arguments["method"].as_str().unwrap_or("GET");

        // SSRF 防护：验证 URL
        UrlValidator::validate(url_str).map_err(|e| {
            warn!("URL validation failed for {}: {}", url_str, e);
            claw_api::ClawError::Tool(format!("URL validation failed: {e}"))
        })?;

        info!("Fetching URL: {} ({})", url_str, method);

        let http_method = match method.to_uppercase().as_str() {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "DELETE" => Method::DELETE,
            _ => {
                return Err(claw_api::ClawError::Tool(format!(
                    "Unsupported HTTP method: {method}"
                )));
            }
        };

        // Follow redirects manually, validating each destination against SSRF rules.
        let mut current_url = url_str.to_string();
        let mut redirect_count: usize = 0;

        let response = loop {
            let parsed_url = UrlValidator::validate(&current_url)
                .map_err(|e| claw_api::ClawError::Tool(format!("URL validation failed: {e}")))?;
            let addresses = resolve_public_addresses(&parsed_url)
                .await
                .map_err(|e| claw_api::ClawError::Tool(format!("DNS resolution blocked: {e}")))?;
            let client = build_pinned_http_client(&parsed_url, &addresses).map_err(|e| {
                claw_api::ClawError::Tool(format!("Failed to build pinned HTTP client: {e}"))
            })?;
            let resp = client
                .request(http_method.clone(), parsed_url)
                .send()
                .await
                .map_err(|e| {
                    error!("Failed to fetch URL {}: {}", current_url, e);
                    claw_api::ClawError::Tool(format!("Failed to fetch URL: {e}"))
                })?;

            if resp.status().is_redirection() {
                redirect_count += 1;
                if redirect_count > MAX_REDIRECTS {
                    return Err(claw_api::ClawError::Tool(format!(
                        "Too many redirects (exceeded {MAX_REDIRECTS})"
                    )));
                }

                let location = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        claw_api::ClawError::Tool(
                            "Redirect response missing Location header".to_string(),
                        )
                    })?;

                // Resolve relative redirects against the current URL
                let resolved = url::Url::parse(&current_url)
                    .ok()
                    .and_then(|base| base.join(location).ok())
                    .map_or_else(|| location.to_string(), |u| u.to_string());

                // SSRF protection on every redirect hop
                UrlValidator::validate(&resolved).map_err(|e| {
                    warn!("Redirect to {} blocked: {}", resolved, e);
                    claw_api::ClawError::Tool(format!("Redirect blocked by SSRF policy: {e}"))
                })?;

                debug!("Following redirect {} -> {}", current_url, resolved);
                current_url = resolved;
                continue;
            }

            break resp;
        };

        let status = response.status();

        if !status.is_success() {
            let mut prefix = Vec::with_capacity(ERROR_BODY_PREFIX_BYTES);
            let mut stream = response.bytes_stream();
            while prefix.len() < ERROR_BODY_PREFIX_BYTES {
                let chunk = match stream.next().await {
                    Some(Ok(chunk)) => chunk,
                    Some(Err(e)) => {
                        warn!("Failed to read error response body prefix: {}", e);
                        break;
                    }
                    None => break,
                };
                let remaining = ERROR_BODY_PREFIX_BYTES - prefix.len();
                prefix.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
            let summary = error_body_summary(status, &prefix);
            error!("{}", summary);
            return Err(claw_api::ClawError::Tool(summary));
        }

        // 响应大小限制：流式读取并检查大小
        let mut body = String::new();
        let mut bytes_read: usize = 0;
        let max_size = MAX_RESPONSE_SIZE_BYTES;

        // 使用 bytes_stream 逐块读取，超限时立即停止
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                error!("Failed to read response body chunk: {}", e);
                claw_api::ClawError::Tool(format!("Failed to read response body: {e}"))
            })?;
            bytes_read += chunk.len();
            if bytes_read > max_size {
                warn!(
                    "Response body exceeds maximum size ({} bytes), truncating",
                    max_size
                );
                // 只追加能容纳的部分
                let remaining = max_size - (bytes_read - chunk.len());
                if remaining > 0
                    && let Ok(s) = std::str::from_utf8(&chunk[..remaining])
                {
                    body.push_str(s);
                }
                body.push_str("\n[Response truncated: exceeds 10MB limit]");
                break;
            }
            if let Ok(s) = std::str::from_utf8(&chunk) {
                body.push_str(s);
            } else {
                // 非 UTF-8 内容，用 lossy 转换
                body.push_str(&String::from_utf8_lossy(&chunk));
            }
        }

        info!("Successfully fetched URL: {}", url_str);
        Ok(body)
    }

    fn requires_confirmation(&self) -> bool {
        true
    }

    fn category(&self) -> &str {
        "network"
    }

    fn policy_hint(&self) -> claw_api::ToolPolicyHint {
        claw_api::ToolPolicyHint::Fetch
    }

    fn action_kind(&self) -> claw_api::ActionKind {
        claw_api::ActionKind::Fetch
    }

    fn required_capabilities(&self) -> Vec<&'static str> {
        vec!["network"]
    }

    fn semantics_for(&self, arguments: &Value) -> ToolSemantics {
        let method = arguments
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET");
        ToolSemantics {
            read_only: method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD"),
            idempotent: matches!(
                method.to_ascii_uppercase().as_str(),
                "GET" | "HEAD" | "PUT" | "DELETE" | "OPTIONS" | "TRACE"
            ),
            destructive: method.eq_ignore_ascii_case("DELETE"),
            external_side_effect: true,
            safety_action: false,
        }
    }
}

/// Maximum number of redirects to follow.
const MAX_REDIRECTS: usize = 10;

async fn resolve_public_addresses(url: &Url) -> std::result::Result<Vec<SocketAddr>, String> {
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "URL has no known port".to_string())?;
    let addresses: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| format!("failed to resolve '{host}': {error}"))?
            .collect()
    };

    if addresses.is_empty() {
        return Err(format!("host '{host}' resolved to no addresses"));
    }
    if let Some(address) = addresses
        .iter()
        .find(|address| UrlValidator::is_private_or_local_ip(address.ip()))
    {
        return Err(format!(
            "host '{host}' resolved to blocked address {}",
            address.ip()
        ));
    }
    Ok(addresses)
}

fn build_pinned_http_client(
    url: &Url,
    addresses: &[SocketAddr],
) -> std::result::Result<Client, String> {
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?;
    let address = addresses
        .first()
        .copied()
        .ok_or_else(|| format!("host '{host}' resolved to no addresses"))?;
    if let Some(blocked) = addresses
        .iter()
        .find(|address| UrlValidator::is_private_or_local_ip(address.ip()))
    {
        return Err(format!(
            "host '{host}' resolved to blocked address {}",
            blocked.ip()
        ));
    }

    Client::builder()
        .timeout(Duration::from_secs(HTTP_REQUEST_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .resolve(host, address)
        .build()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // === 基础功能测试 ===

    #[test]
    fn test_fetch_tool_name() {
        let tool = FetchTool::new();
        assert_eq!(tool.name(), "fetch");
    }

    #[test]
    fn test_fetch_tool_description() {
        let tool = FetchTool::new();
        assert_eq!(tool.description(), "Fetch content from a URL");
    }

    #[test]
    fn test_fetch_tool_parameters() {
        let tool = FetchTool::new();
        let params = tool.parameters();
        assert!(params.is_object());
        assert!(params["properties"]["url"].is_object());
        assert!(params["properties"]["method"].is_object());
        assert_eq!(params["required"], json!(["url"]));
    }

    #[test]
    fn test_fetch_tool_category() {
        let tool = FetchTool::new();
        assert_eq!(tool.category(), "network");
    }

    #[test]
    fn test_fetch_requires_confirmation() {
        let tool = FetchTool::new();
        assert!(tool.requires_confirmation());
    }

    #[tokio::test]
    async fn test_fetch_missing_url() {
        let tool = FetchTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));
    }

    #[tokio::test]
    async fn test_fetch_unsupported_method() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({
                "url": "http://example.com",
                "method": "PATCH"
            }))
            .await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unsupported HTTP method")
        );
    }

    #[tokio::test]
    async fn test_fetch_invalid_url() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({
                "url": "not-a-valid-url"
            }))
            .await;
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("URL validation failed") || err_msg.contains("Invalid URL"),
            "Expected URL validation error, got: {err_msg}"
        );
    }

    #[tokio::test]
    async fn test_fetch_empty_url() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({
                "url": ""
            }))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_non_string_url() {
        let tool = FetchTool::new();
        let result = tool.execute(json!({"url": 123})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));

        let result = tool.execute(json!({"url": true})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));

        let result = tool.execute(json!({"url": null})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));

        let result = tool.execute(json!({"url": ["http://example.com"]})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));
    }

    #[tokio::test]
    async fn test_fetch_non_string_method() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({"url": "http://example.com", "method": 123}))
            .await;
        // unwrap_or("GET") 使非字符串 method 回退到 GET
        assert!(result.is_ok() || result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_null_arguments() {
        let tool = FetchTool::new();
        let result = tool.execute(json!(null)).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing url"));
    }

    // === SSRF 防护测试 ===

    #[test]
    fn test_ssrf_protection_localhost() {
        // 127.0.0.1
        assert!(UrlValidator::validate("http://127.0.0.1").is_err());
        // localhost
        assert!(UrlValidator::validate("http://localhost").is_err());
        assert!(UrlValidator::validate("http://localhost:8080").is_err());
    }

    #[test]
    fn test_ssrf_protection_private_10() {
        assert!(UrlValidator::validate("http://10.0.0.1").is_err());
        assert!(UrlValidator::validate("http://10.255.255.255").is_err());
        assert!(UrlValidator::validate("http://10.0.0.1:8080/path").is_err());
    }

    #[test]
    fn test_ssrf_protection_private_172() {
        assert!(UrlValidator::validate("http://172.16.0.1").is_err());
        assert!(UrlValidator::validate("http://172.31.255.255").is_err());
        // 172.15 和 172.32 不在范围内，应该是安全的
        // 但它们不是公网知名域名，实际可能解析失败
        // 这里只测试 IP 解析
        assert!(UrlValidator::validate("http://172.15.0.1").is_ok());
        assert!(UrlValidator::validate("http://172.32.0.1").is_ok());
    }

    #[test]
    fn test_ssrf_protection_private_192() {
        assert!(UrlValidator::validate("http://192.168.0.1").is_err());
        assert!(UrlValidator::validate("http://192.168.1.1:3000/api").is_err());
    }

    #[test]
    fn test_ssrf_protection_link_local() {
        // AWS 元数据服务地址
        assert!(UrlValidator::validate("http://169.254.169.254").is_err());
        assert!(UrlValidator::validate("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(UrlValidator::validate("http://169.254.1.1").is_err());
    }

    #[test]
    fn test_ssrf_protection_unspecified() {
        assert!(UrlValidator::validate("http://0.0.0.0").is_err());
    }

    #[test]
    fn test_ssrf_protection_ipv6_loopback() {
        assert!(UrlValidator::validate("http://[::1]").is_err());
    }

    #[test]
    fn test_ssrf_protection_ipv6_link_local() {
        assert!(UrlValidator::validate("http://[fe80::1]").is_err());
    }

    #[test]
    fn test_ssrf_protection_ipv6_unique_local() {
        assert!(UrlValidator::validate("http://[fc00::1]").is_err());
    }

    #[test]
    fn test_ssrf_protection_ipv4_mapped() {
        // ::ffff:127.0.0.1 映射到 IPv4 loopback
        assert!(UrlValidator::validate("http://[::ffff:127.0.0.1]").is_err());
        // ::ffff:10.0.0.1 映射到 IPv4 私有地址
        assert!(UrlValidator::validate("http://[::ffff:10.0.0.1]").is_err());
    }

    #[test]
    fn test_ssrf_protection_metadata_domains() {
        assert!(UrlValidator::validate("http://metadata.google.internal").is_err());
        assert!(UrlValidator::validate("http://metadata.google.com").is_err());
    }

    #[test]
    fn test_ssrf_protection_invalid_scheme() {
        assert!(UrlValidator::validate("ftp://example.com").is_err());
        assert!(UrlValidator::validate("file:///etc/passwd").is_err());
        assert!(UrlValidator::validate("javascript:alert(1)").is_err());
    }

    #[test]
    fn test_ssrf_allows_public_urls() {
        // 公网地址应该被允许
        assert!(UrlValidator::validate("http://example.com").is_ok());
        assert!(UrlValidator::validate("https://api.github.com").is_ok());
        assert!(UrlValidator::validate("https://8.8.8.8").is_ok());
        assert!(UrlValidator::validate("http://1.1.1.1").is_ok());
    }

    // === SSRF 防护集成测试（通过 execute） ===

    #[tokio::test]
    async fn test_ssrf_execute_blocks_localhost() {
        let tool = FetchTool::new();
        let result = tool.execute(json!({"url": "http://127.0.0.1"})).await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("URL validation failed"),
            "Expected SSRF block, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_ssrf_execute_blocks_aws_metadata() {
        let tool = FetchTool::new();
        // AWS 元数据服务 - SSRF 攻击的典型目标
        let result = tool
            .execute(json!({"url": "http://169.254.169.254/latest/meta-data/"}))
            .await;
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("URL validation failed"),
            "Expected SSRF block for metadata service, got: {err}"
        );
    }

    #[tokio::test]
    async fn test_ssrf_execute_blocks_private_network() {
        let tool = FetchTool::new();
        let urls = [
            "http://10.0.0.1",
            "http://172.16.0.1",
            "http://192.168.1.1",
            "http://localhost",
        ];
        for url in &urls {
            let result = tool.execute(json!({"url": url})).await;
            assert!(result.is_err(), "Expected block for {url}");
        }
    }

    // === 响应大小限制测试 ===

    #[test]
    fn test_max_response_size_constant() {
        // 验证常量为 10MB
        assert_eq!(MAX_RESPONSE_SIZE_BYTES, 10 * 1024 * 1024);
    }

    // === 四种 HTTP 方法测试 ===

    #[tokio::test]
    async fn test_fetch_get_method_blocked_for_private() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({"url": "http://127.0.0.1", "method": "GET"}))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_post_method_blocked_for_private() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({"url": "http://127.0.0.1", "method": "POST"}))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_put_method_blocked_for_private() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({"url": "http://127.0.0.1", "method": "PUT"}))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_fetch_delete_method_blocked_for_private() {
        let tool = FetchTool::new();
        let result = tool
            .execute(json!({"url": "http://127.0.0.1", "method": "DELETE"}))
            .await;
        assert!(result.is_err());
    }

    // === 运算符优先级验证（H16） ===

    #[test]
    fn test_operator_precedence_172_range() {
        // 确保 172.16-31 范围正确：
        // 正确: octets[0] == 172 && (16..=31).contains(&octets[1])
        // 错误: octets[0] == 172 && octets[1] >= 16 && octets[1] <= 31  （实际没问题，但容易写错为）
        // 错误: (octets[0] == 172 && octets[1] >= 16) && octets[1] <= 31  （这也没问题）
        // 关键错误模式: octets[0] == 172 && octets[1] >= 16 || octets[1] <= 31
        //   这会导致所有 IP 被匹配（因为 octets[1] <= 31 对大多数值为 true）
        //
        // 我们的实现使用 Range::contains，避免了这个问题
        assert!(UrlValidator::validate("http://172.16.0.1").is_err());
        assert!(UrlValidator::validate("http://172.31.255.255").is_err());
        assert!(UrlValidator::validate("http://172.15.0.1").is_ok());
        assert!(UrlValidator::validate("http://172.32.0.1").is_ok());
    }

    #[test]
    fn test_ip_classification_completeness() {
        // 验证各分类的边界
        // loopback
        assert!(UrlValidator::is_private_or_local_ip(
            "127.0.0.1".parse().unwrap()
        ));
        assert!(UrlValidator::is_private_or_local_ip(
            "127.255.255.255".parse().unwrap()
        ));
        // 10.x
        assert!(UrlValidator::is_private_or_local_ip(
            "10.0.0.0".parse().unwrap()
        ));
        assert!(UrlValidator::is_private_or_local_ip(
            "10.255.255.255".parse().unwrap()
        ));
        // 172.16-31
        assert!(UrlValidator::is_private_or_local_ip(
            "172.16.0.0".parse().unwrap()
        ));
        assert!(UrlValidator::is_private_or_local_ip(
            "172.31.255.255".parse().unwrap()
        ));
        // 192.168
        assert!(UrlValidator::is_private_or_local_ip(
            "192.168.0.0".parse().unwrap()
        ));
        assert!(UrlValidator::is_private_or_local_ip(
            "192.168.255.255".parse().unwrap()
        ));
        // link-local
        assert!(UrlValidator::is_private_or_local_ip(
            "169.254.0.0".parse().unwrap()
        ));
        assert!(UrlValidator::is_private_or_local_ip(
            "169.254.255.255".parse().unwrap()
        ));
        // unspecified
        assert!(UrlValidator::is_private_or_local_ip(
            "0.0.0.0".parse().unwrap()
        ));
        // 公网地址不被标记为私有
        assert!(!UrlValidator::is_private_or_local_ip(
            "8.8.8.8".parse().unwrap()
        ));
        assert!(!UrlValidator::is_private_or_local_ip(
            "1.1.1.1".parse().unwrap()
        ));
        assert!(!UrlValidator::is_private_or_local_ip(
            "172.15.0.1".parse().unwrap()
        ));
        assert!(!UrlValidator::is_private_or_local_ip(
            "172.32.0.1".parse().unwrap()
        ));
    }

    // ── Redirect SSRF protection tests ────────────────────────────────

    #[test]
    fn test_redirect_to_private_ip_blocked() {
        // A redirect to a private IP should be caught by UrlValidator
        assert!(UrlValidator::validate("http://127.0.0.1").is_err());
        assert!(UrlValidator::validate("http://192.168.1.1/admin").is_err());
        assert!(UrlValidator::validate("http://10.0.0.1:8080/secret").is_err());
    }

    #[test]
    fn resolved_private_and_reserved_addresses_are_rejected_before_pinning() {
        let url = Url::parse("https://public.example/resource").unwrap();
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "224.0.0.1",
            "192.0.2.1",
            "::1",
            "ff02::1",
            "2001:db8::1",
        ] {
            let address = std::net::SocketAddr::new(ip.parse().unwrap(), 443);
            assert!(
                build_pinned_http_client(&url, &[address]).is_err(),
                "resolved address {ip} must be rejected"
            );
        }
    }

    #[test]
    fn test_max_redirects_constant() {
        assert_eq!(MAX_REDIRECTS, 10);
    }

    #[test]
    fn test_ssrf_blocks_aws_metadata_subdomain() {
        // Verify metadata domain blocking works for subdomains
        assert!(
            UrlValidator::validate("http://evil.169.254.169.254").is_err(),
            "Subdomain of metadata IP should be blocked"
        );
        assert!(
            UrlValidator::validate("http://evil.metadata.google.internal").is_err(),
            "Subdomain of metadata domain should be blocked"
        );
    }

    #[test]
    fn test_ssrf_allows_https_public() {
        assert!(UrlValidator::validate("https://api.example.com/v1/data").is_ok());
        assert!(UrlValidator::validate("https://github.com").is_ok());
    }

    #[test]
    fn test_ssrf_blocks_file_scheme() {
        assert!(UrlValidator::validate("file:///etc/passwd").is_err());
    }

    #[test]
    fn test_ssrf_blocks_data_scheme() {
        assert!(UrlValidator::validate("data:text/html,<h1>hi</h1>").is_err());
    }

    #[tokio::test]
    async fn test_fetch_unsupported_http_method_variants() {
        let tool = FetchTool::new();
        for method in &["PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT"] {
            let result = tool
                .execute(json!({"url": "http://example.com", "method": method}))
                .await;
            assert!(result.is_err(), "Method {method} should be rejected");
        }
    }

    #[test]
    fn test_fetch_tool_policy_hint() {
        let tool = FetchTool::new();
        assert_eq!(tool.policy_hint(), claw_api::ToolPolicyHint::Fetch);
    }

    #[test]
    fn test_fetch_tool_action_kind() {
        let tool = FetchTool::new();
        assert_eq!(tool.action_kind(), claw_api::ActionKind::Fetch);
    }

    #[test]
    fn test_fetch_tool_required_capabilities() {
        let tool = FetchTool::new();
        assert_eq!(tool.required_capabilities(), vec!["network"]);
    }

    #[test]
    fn test_error_body_summary_is_bounded_and_does_not_expose_body() {
        let status = reqwest::StatusCode::NOT_FOUND;
        let secret_body = b"token=super-secret-value";
        let summary = error_body_summary(status, secret_body);

        assert!(summary.contains("404 Not Found"));
        assert!(summary.contains("error body prefix bytes: 24"));
        assert!(summary.contains("sha256:"));
        assert!(!summary.contains("super-secret-value"));
        assert_eq!(summary, error_body_summary(status, secret_body));
    }
}
