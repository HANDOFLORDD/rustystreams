use std::time::{Duration, Instant};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeedTestDisclosure {
    endpoint: url::Url,
}

impl SpeedTestDisclosure {
    pub fn accept(endpoint: &str) -> Result<Self, NetworkToolError> {
        let endpoint = url::Url::parse(endpoint).map_err(|_| NetworkToolError::InvalidEndpoint)?;
        if endpoint.scheme() != "https" {
            return Err(NetworkToolError::InvalidEndpoint);
        }
        Ok(Self { endpoint })
    }

    pub fn endpoint_host(&self) -> Option<&str> {
        self.endpoint.host_str()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpeedTestResult {
    pub bytes_received: u64,
    pub elapsed: Duration,
    pub bits_per_second: f64,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NetworkToolError {
    #[error("speed-test endpoint is invalid")]
    InvalidEndpoint,
    #[error("speed test is unavailable")]
    Unavailable,
    #[error("speed-test response is too large")]
    ResponseTooLarge,
}

pub async fn run_speed_test(
    disclosure: SpeedTestDisclosure,
) -> Result<SpeedTestResult, NetworkToolError> {
    const MAX_BYTES: u64 = 64 * 1024 * 1024;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("RustyStreams/1")
        .build()
        .map_err(|_| NetworkToolError::Unavailable)?;
    let started = Instant::now();
    let mut response = client
        .get(disclosure.endpoint)
        .send()
        .await
        .map_err(|_| NetworkToolError::Unavailable)?;
    if !response.status().is_success() {
        return Err(NetworkToolError::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BYTES)
    {
        return Err(NetworkToolError::ResponseTooLarge);
    }
    let mut bytes_received = 0_u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| NetworkToolError::Unavailable)?
    {
        bytes_received = bytes_received.saturating_add(chunk.len() as u64);
        if bytes_received > MAX_BYTES {
            return Err(NetworkToolError::ResponseTooLarge);
        }
    }
    let elapsed = started.elapsed().max(Duration::from_millis(1));
    Ok(SpeedTestResult {
        bytes_received,
        elapsed,
        bits_per_second: bytes_received as f64 * 8.0 / elapsed.as_secs_f64(),
    })
}

/// Validates that an untrusted external URL uses `http` or `https` with a
/// non-empty host and no control characters before handing it to the OS shell.
///
/// Prevents compromised or malicious Stremio addons from launching `file://`,
/// `javascript:`, `data:`, `ms-msdt:`, or local executables via `ShellExecuteW`.
pub fn validate_safe_http_url(raw: &str) -> anyhow::Result<url::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        anyhow::bail!("refusing to open empty or control-character URL");
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http:///") || lower.starts_with("https:///") {
        anyhow::bail!("refusing to open malformed triple-slash URL");
    }
    let parsed = url::Url::parse(trimmed)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        anyhow::bail!("refusing to open non-HTTP(S) URL scheme: {}", parsed.scheme());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        anyhow::bail!("refusing to open URL without a host");
    }
    Ok(parsed)
}

/// Safely opens an untrusted `http://` or `https://` URL in the default browser.
pub fn open_safe_http_url(raw: &str) -> anyhow::Result<()> {
    let parsed = validate_safe_http_url(raw)?;
    open::that(parsed.as_str())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclosure_rejects_non_tls_public_endpoints() {
        assert_eq!(
            SpeedTestDisclosure::accept("http://example.com/file"),
            Err(NetworkToolError::InvalidEndpoint)
        );
        assert!(SpeedTestDisclosure::accept("https://example.com/file").is_ok());
    }

    #[test]
    fn safe_http_url_rejects_dangerous_schemes_and_control_chars() {
        for bad in [
            "",
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "ms-msdt:/id PCWDiagnostic",
            "C:\\Windows\\notepad.exe",
            "https://example.com/\nfoo",
            "http:///no-host",
            "http://",
        ] {
            assert!(
                validate_safe_http_url(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert!(validate_safe_http_url("https://github.com/HANDOFLORDD/rustystreams").is_ok());
        assert!(validate_safe_http_url("http://127.0.0.1:11470/stream").is_ok());
    }
}
