use std::fs;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use anyhow::{Context, bail};
use base64::Engine;
use hyper::Method;
use hyper::header::{self, HeaderMap};
use subtle::ConstantTimeEq;
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Authentication {
    Bearer,
    Browser,
}

pub(super) fn load_tls(
    certificate_path: Option<&str>,
    private_key_path: Option<&str>,
) -> anyhow::Result<Option<TlsAcceptor>> {
    let certificate_path = certificate_path.filter(|path| !path.is_empty());
    let private_key_path = private_key_path.filter(|path| !path.is_empty());
    let (Some(certificate_path), Some(private_key_path)) = (certificate_path, private_key_path)
    else {
        if certificate_path.is_none() && private_key_path.is_none() {
            return Ok(None);
        }
        bail!("FSQ_GATEWAY_TLS_CERT and FSQ_GATEWAY_TLS_KEY must be configured together");
    };

    let certificate_metadata = fs::metadata(certificate_path)
        .with_context(|| format!("could not inspect TLS certificate {certificate_path}"))?;
    if !certificate_metadata.is_file() || certificate_metadata.len() == 0 {
        bail!("FSQ_GATEWAY_TLS_CERT must be a non-empty regular file");
    }

    let key_metadata = fs::symlink_metadata(private_key_path)
        .with_context(|| format!("could not inspect TLS private key {private_key_path}"))?;
    if !key_metadata.file_type().is_file() {
        bail!("FSQ_GATEWAY_TLS_KEY must be a regular file");
    }
    if key_metadata.permissions().mode() & 0o077 != 0 {
        bail!("FSQ_GATEWAY_TLS_KEY permissions must exclude group and other access");
    }
    if key_metadata.len() == 0 {
        bail!("FSQ_GATEWAY_TLS_KEY must be a non-empty regular file");
    }

    let certificates = CertificateDer::pem_file_iter(certificate_path)
        .context("could not read TLS certificate chain")?
        .collect::<Result<Vec<_>, _>>()?;
    if certificates.is_empty() {
        bail!("FSQ_GATEWAY_TLS_CERT contains no certificates");
    }
    let private_key =
        PrivateKeyDer::from_pem_file(private_key_path).context("could not read TLS private key")?;
    #[expect(
        deprecated,
        reason = "The embedded gateway shares reqwest's ring backend until both can migrate together"
    )]
    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(ring::default_provider()));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("could not enable the default TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(certificates, private_key)
        .context("TLS certificate and private key do not form a valid server identity")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some(TlsAcceptor::from(Arc::new(config))))
}

pub(super) fn validate_listener(address: SocketAddr, tls: bool) -> anyhow::Result<()> {
    let ip = address.ip();
    if ip.is_loopback() {
        return Ok(());
    }
    if !is_private_lan(ip) {
        bail!("FSQ_GATEWAY_LISTEN must be loopback or an explicit private LAN address");
    }
    if !tls {
        bail!("TLS is required for a non-loopback FSQ_GATEWAY_LISTEN address");
    }
    Ok(())
}

fn is_private_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => address.is_private(),
        IpAddr::V6(address) => address.segments()[0] & 0xfe00 == 0xfc00,
    }
}

pub(super) fn authenticate(
    headers: &HeaderMap,
    principal: &str,
    token: &str,
) -> Option<Authentication> {
    if token.is_empty() {
        return None;
    }
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, credentials) = value.split_once(' ')?;
    if credentials.is_empty() || credentials.contains(char::is_whitespace) {
        return None;
    }

    if scheme.eq_ignore_ascii_case("bearer") {
        return secret_matches(credentials.as_bytes(), token).then_some(Authentication::Bearer);
    }
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(credentials.as_bytes())
        .ok()?;
    let separator = decoded.iter().position(|byte| *byte == b':')?;
    let (username, password_with_separator) = decoded.split_at(separator);
    let password = &password_with_separator[1..];
    (username == principal.as_bytes() && secret_matches(password, token))
        .then_some(Authentication::Browser)
}

fn secret_matches(candidate: &[u8], expected: &str) -> bool {
    candidate.len() == expected.len() && bool::from(candidate.ct_eq(expected.as_bytes()))
}

pub(super) fn browser_request_allowed(method: &Method, headers: &HeaderMap, tls: bool) -> bool {
    if !origin_matches(headers, tls) || !fetch_metadata_allows(headers) {
        return false;
    }
    if method == Method::GET || method == Method::HEAD {
        return true;
    }
    if !matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
        return false;
    }

    let marker = headers
        .get("x-claw-console")
        .and_then(|value| value.to_str().ok());
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    marker == Some("1")
        && content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json"))
}

fn origin_matches(headers: &HeaderMap, tls: bool) -> bool {
    let origins = headers.get_all(header::ORIGIN);
    let mut values = origins.iter();
    let Some(value) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(origin_text) = value.to_str() else {
        return false;
    };
    if origin_text == "null" {
        return false;
    }
    let Some(host) = single_header(headers, header::HOST) else {
        return false;
    };
    let scheme = if tls { "https" } else { "http" };
    let Ok(origin) = Url::parse(origin_text) else {
        return false;
    };
    let Ok(request) = Url::parse(&format!("{scheme}://{host}/")) else {
        return false;
    };
    valid_origin_url(&origin) && valid_origin_url(&request) && origin.origin() == request.origin()
}

fn single_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn valid_origin_url(url: &Url) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

fn fetch_metadata_allows(headers: &HeaderMap) -> bool {
    let fetch_names = [
        "sec-fetch-site",
        "sec-fetch-mode",
        "sec-fetch-dest",
        "sec-fetch-user",
    ];
    if !fetch_names.iter().any(|name| headers.contains_key(*name)) {
        return true;
    }
    matches!(
        headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok()),
        Some("same-origin" | "none")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn basic_headers(username: &str, password: &str) -> HeaderMap {
        let value =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Basic {value}")).unwrap(),
        );
        headers
    }

    #[test]
    fn accepts_bearer_and_browser_basic_with_exact_credentials() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert_eq!(
            authenticate(&headers, "principal", "secret"),
            Some(Authentication::Bearer)
        );
        assert_eq!(authenticate(&headers, "principal", "other"), None);
        assert_eq!(
            authenticate(&basic_headers("principal", "secret"), "principal", "secret"),
            Some(Authentication::Browser)
        );
        assert_eq!(
            authenticate(&basic_headers("operator", "secret"), "principal", "secret"),
            None
        );
        assert_eq!(
            authenticate(&basic_headers("principal", "wrong"), "principal", "secret"),
            None
        );
    }

    #[test]
    fn rejects_ambiguous_or_malformed_authorization_headers() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert_eq!(authenticate(&headers, "principal", "secret"), None);
        headers.clear();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret extra"),
        );
        assert_eq!(authenticate(&headers, "principal", "secret"), None);
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic %%%"));
        assert_eq!(authenticate(&headers, "principal", "secret"), None);
    }

    #[test]
    fn binds_plaintext_only_to_loopback_and_tls_only_to_private_lan() {
        assert!(validate_listener("127.0.0.1:8080".parse().unwrap(), false).is_ok());
        assert!(validate_listener("[::1]:8080".parse().unwrap(), false).is_ok());
        assert!(validate_listener("192.168.1.20:8080".parse().unwrap(), true).is_ok());
        assert!(validate_listener("[fd00::20]:8080".parse().unwrap(), true).is_ok());
        assert!(validate_listener("192.168.1.20:8080".parse().unwrap(), false).is_err());
        assert!(validate_listener("0.0.0.0:8080".parse().unwrap(), true).is_err());
        assert!(validate_listener("203.0.113.20:8080".parse().unwrap(), true).is_err());
        assert!(validate_listener("[2001:db8::20]:8080".parse().unwrap(), true).is_err());
    }

    fn same_origin_headers(tls: bool) -> HeaderMap {
        let scheme = if tls { "https" } else { "http" };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("radxa.local:8443"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_str(&format!("{scheme}://radxa.local:8443")).unwrap(),
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers
    }

    #[test]
    fn allows_only_same_origin_console_mutations_with_json_marker() {
        let mut headers = same_origin_headers(true);
        assert!(browser_request_allowed(&Method::GET, &headers, true));
        assert!(!browser_request_allowed(&Method::POST, &headers, true));
        headers.insert("x-claw-console", HeaderValue::from_static("1"));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(browser_request_allowed(&Method::POST, &headers, true));
        assert!(!browser_request_allowed(&Method::OPTIONS, &headers, true));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!browser_request_allowed(&Method::POST, &headers, true));
    }

    #[test]
    fn rejects_origin_scheme_host_and_fetch_metadata_mismatches() {
        let mut headers = same_origin_headers(true);
        assert!(!browser_request_allowed(&Method::GET, &headers, false));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://other.local:8443"),
        );
        assert!(!browser_request_allowed(&Method::GET, &headers, true));
        headers.remove(header::ORIGIN);
        headers.insert("sec-fetch-mode", HeaderValue::from_static("cors"));
        assert!(browser_request_allowed(&Method::GET, &headers, true));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!browser_request_allowed(&Method::GET, &headers, true));
    }

    #[test]
    fn browser_mutation_can_use_native_client_without_browser_metadata() {
        let mut headers = HeaderMap::new();
        headers.insert("x-claw-console", HeaderValue::from_static("1"));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert!(browser_request_allowed(&Method::POST, &headers, true));
    }

    #[test]
    fn rejects_non_http_origin_components() {
        let mut headers = same_origin_headers(true);
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://user@radxa.local:8443"),
        );
        assert!(!browser_request_allowed(&Method::GET, &headers, true));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://radxa.local:8443/path"),
        );
        assert!(!browser_request_allowed(&Method::GET, &headers, true));
    }
}
