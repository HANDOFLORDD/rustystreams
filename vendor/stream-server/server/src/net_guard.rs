//! Shared SSRF & outbound HTTP validation for `stream-server` routes.
//!
//! Prevents proxy, archive, subtitle, and NZB endpoints from reaching
//! loopback, private LAN, link-local / cloud metadata, or non-HTTP targets,
//! including via DNS rebinding or HTTP redirects.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::{Method, Response, StatusCode};
use url::Url;

const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum FetchError {
    Blocked(String),
    Upstream(String),
}

impl FetchError {
    pub fn status_code(&self) -> axum::http::StatusCode {
        match self {
            Self::Blocked(_) => axum::http::StatusCode::FORBIDDEN,
            Self::Upstream(_) => axum::http::StatusCode::BAD_GATEWAY,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Blocked(msg) | Self::Upstream(msg) => msg,
        }
    }
}

/// Returns `true` if `ip` must not be contacted by outbound server fetches.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
        // 0.0.0.0/8 ("this network")
        || a == 0
        // 100.64.0.0/10 (RFC 6598 CGNAT / Tailscale / internal mesh)
        || (a == 100 && (64..=127).contains(&b))
        // 192.0.0.0/24 (IETF protocol assignments)
        || (a == 192 && b == 0 && c == 0)
        // 198.18.0.0/15 (benchmarking / internal testing)
        || (a == 198 && (b == 18 || b == 19))
        // 240.0.0.0/4 (reserved / Class E)
        || a >= 240
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped_v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped_v4);
    }
    let segments = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local addresses (fc00::/7)
        || (segments[0] & 0xfe00) == 0xfc00
        // Link-local unicast (fe80::/10)
        || (segments[0] & 0xffc0) == 0xfe80
        // Site-local deprecated (fec0::/10)
        || (segments[0] & 0xffc0) == 0xfec0
        // Documentation range (2001:db8::/32)
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        // IPv4-compatible legacy ::x.x.x.x
        || (segments[0..6] == [0, 0, 0, 0, 0, 0] && (segments[6] != 0 || segments[7] > 1))
}

fn is_blocked_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".localdomain")
        || lower == "metadata.google.internal"
}

/// Validates scheme (`http`/`https`) and host syntax before DNS lookup.
pub fn validate_url_syntax(url: &Url) -> Result<(String, u16), FetchError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FetchError::Blocked(format!(
            "Unsupported URL scheme: {}",
            url.scheme()
        )));
    }

    let host = url
        .host_str()
        .ok_or_else(|| FetchError::Blocked("URL is missing a host".to_string()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| FetchError::Blocked("URL has no valid port".to_string()))?;

    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(FetchError::Blocked(format!(
                "Access to non-public IP address {ip} is blocked"
            )));
        }
        return Ok((unbracketed.to_string(), port));
    }

    if is_blocked_hostname(unbracketed) {
        return Err(FetchError::Blocked(format!(
            "Access to local/internal host {unbracketed} is blocked"
        )));
    }

    Ok((unbracketed.to_string(), port))
}

/// Resolves DNS for `url` and guarantees that every returned IP is globally routable.
pub async fn resolve_and_validate_url(url: &Url) -> Result<(String, SocketAddr), FetchError> {
    let (host, port) = validate_url_syntax(url)?;

    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok((host, SocketAddr::new(ip, port)));
    }

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| FetchError::Upstream(format!("DNS resolution failed: {e}")))?
        .collect();

    if addrs.is_empty() {
        return Err(FetchError::Upstream(
            "DNS resolution returned no addresses".to_string(),
        ));
    }

    for addr in &addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(FetchError::Blocked(format!(
                "Host {host} resolved to blocked address {}",
                addr.ip()
            )));
        }
    }

    Ok((host, addrs[0]))
}

/// Executes an outbound HTTP/HTTPS request with strict TLS verification,
/// DNS-pinned SSRF prevention, and validated redirect handling.
pub async fn send_validated_request(
    method: Method,
    initial_url: Url,
    headers: &HeaderMap,
) -> Result<(Response, Url), FetchError> {
    let mut current_url = initial_url;
    let mut current_method = method;
    let mut current_headers = headers.clone();

    for hop in 0..=MAX_REDIRECTS {
        let (host, resolved_addr) = resolve_and_validate_url(&current_url).await?;

        let mut builder = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());

        if host.parse::<IpAddr>().is_err() {
            builder = builder.resolve(&host, resolved_addr);
        }

        let client = builder
            .build()
            .map_err(|e| FetchError::Upstream(format!("Failed to build HTTP client: {e}")))?;

        let response = client
            .request(current_method.clone(), current_url.clone())
            .headers(current_headers.clone())
            .send()
            .await
            .map_err(|e| FetchError::Upstream(format!("Upstream request failed: {e}")))?;

        if is_redirect_status(response.status()) {
            if hop == MAX_REDIRECTS {
                return Err(FetchError::Upstream("Too many redirects".to_string()));
            }
            let Some(location) = response.headers().get(LOCATION) else {
                return Ok((response, current_url));
            };
            let loc_str = location
                .to_str()
                .map_err(|_| FetchError::Blocked("Invalid redirect Location header".to_string()))?;
            let next_url = current_url
                .join(loc_str)
                .map_err(|_| FetchError::Blocked("Malformed redirect target URL".to_string()))?;

            // Strip credentials if redirecting across origins.
            if next_url.origin() != current_url.origin() {
                current_headers.remove(AUTHORIZATION);
                current_headers.remove(COOKIE);
            }
            if response.status() == StatusCode::SEE_OTHER && current_method != Method::HEAD {
                current_method = Method::GET;
            }
            current_url = next_url;
            continue;
        }

        return Ok((response, current_url));
    }

    Err(FetchError::Upstream("Too many redirects".to_string()))
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Convenience helper for adding a validated header pair to a `HeaderMap`.
pub fn insert_checked_header(map: &mut HeaderMap, name: &str, value: &str) -> bool {
    if name.contains('\r')
        || name.contains('\n')
        || value.contains('\r')
        || value.contains('\n')
    {
        return false;
    }
    let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
        return false;
    };
    let Ok(header_value) = HeaderValue::from_str(value) else {
        return false;
    };
    map.insert(header_name, header_value);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_loopback_private_link_local_and_mapped_ips() {
        let blocked = [
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:192.168.0.1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().expect("valid IP");
            assert!(is_blocked_ip(ip), "expected {raw} to be blocked");
        }
    }

    #[test]
    fn allows_public_ips() {
        let allowed = ["1.1.1.1", "8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"];
        for raw in allowed {
            let ip: IpAddr = raw.parse().expect("valid IP");
            assert!(!is_blocked_ip(ip), "expected {raw} to be allowed");
        }
    }

    #[test]
    fn url_syntax_blocks_schemes_and_local_hosts() {
        for bad in [
            "file:///C:/Windows/win.ini",
            "ftp://example.com/movie.mkv",
            "http://localhost:11470/settings",
            "http://sub.localhost/a",
            "http://router.local/admin",
            "http://127.0.0.1:11470/diagnostics/logs",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]:11470/",
            "http://[::ffff:127.0.0.1]:11470/",
        ] {
            let url = Url::parse(bad).expect("parse url");
            assert!(
                validate_url_syntax(&url).is_err(),
                "expected {bad} to be rejected"
            );
        }
    }

    #[test]
    fn url_syntax_allows_public_https() {
        let url = Url::parse("https://example.com/stream/video.m3u8").unwrap();
        let (host, port) = validate_url_syntax(&url).expect("allowed");
        assert_eq!(host, "example.com");
        assert_eq!(port, 443);
    }
}
