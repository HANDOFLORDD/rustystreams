use crate::net_guard;
use crate::state::AppState;
use axum::{
    Router,
    extract::{Path, Query},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::Method;
use std::collections::HashMap;
use url::Url;

const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        // Media streaming proxy: GET and HEAD only (never POST/PUT/DELETE).
        .route("/{*rest}", get(proxy_handler).head(proxy_handler))
}

/// Request headers that callers are forbidden from overriding via `h=`.
fn is_blocked_custom_req_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "host"
            | "cookie"
            | "proxy-authorization"
            | "connection"
            | "transfer-encoding"
            | "content-length"
            | "te"
            | "upgrade"
            | "forwarded"
    ) || lower.starts_with("x-forwarded-")
        || lower.starts_with("sec-")
        || lower.starts_with("proxy-")
}

/// Safe response headers that callers may hint via `r=`.
fn is_allowed_custom_res_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type" | "content-disposition" | "accept-ranges" | "cache-control"
    )
}

pub async fn proxy_handler(
    Path(rest): Path<String>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
    method: Method,
) -> impl IntoResponse {
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, "Only GET and HEAD are supported").into_response();
    }

    let mut target_url = String::new();
    let mut custom_headers = HashMap::new();
    let mut custom_response_headers = HashMap::new();
    let mut is_path_format = false;

    if let Some(d) = params.get("d") {
        target_url = d.clone();
    } else {
        is_path_format = true;
        let (query_seg, path_seg) = match rest.split_once('/') {
            Some((q, p)) => (q, p),
            None => (rest.as_str(), ""),
        };

        for (key, val) in url::form_urlencoded::parse(query_seg.as_bytes()) {
            match key.as_ref() {
                "d" => target_url = val.into_owned(),
                "h" => {
                    if let Some((name, value)) = val.split_once(':') {
                        custom_headers.insert(name.trim().to_string(), value.trim().to_string());
                    }
                }
                "r" => {
                    if let Some((name, value)) = val.split_once(':') {
                        custom_response_headers
                            .insert(name.trim().to_string(), value.trim().to_string());
                    }
                }
                _ => {}
            }
        }

        if !target_url.is_empty() {
            if !path_seg.is_empty() {
                if !target_url.ends_with('/') {
                    target_url.push('/');
                }
                target_url.push_str(path_seg);
            }
        } else {
            target_url = rest.clone();
        }
    }

    let mut url = match Url::parse(&target_url) {
        Ok(u) => u,
        Err(_) => return (StatusCode::BAD_REQUEST, "Invalid target URL").into_response(),
    };

    if is_path_format && let Some(q) = raw_query {
        url.set_query(Some(&q));
    }

    let mut upstream_headers = reqwest::header::HeaderMap::new();
    let allowed_req_headers = [
        "accept",
        "accept-encoding",
        "accept-language",
        "range",
        "if-range",
        "user-agent",
    ];
    for name in allowed_req_headers {
        if let Some(value) = headers.get(name)
            && let Ok(val_str) = value.to_str()
        {
            net_guard::insert_checked_header(&mut upstream_headers, name, val_str);
        }
    }
    for (name, value) in custom_headers {
        if !is_blocked_custom_req_header(&name) {
            net_guard::insert_checked_header(&mut upstream_headers, &name, &value);
        }
    }

    let (response, final_url) =
        match net_guard::send_validated_request(method, url, &upstream_headers).await {
            Ok(pair) => pair,
            Err(err) => {
                return (err.status_code(), format!("Proxy error: {}", err.message()))
                    .into_response();
            }
        };

    let status = response.status();
    let mut res_builder = Response::builder().status(status);

    let allowed_res_headers = [
        "accept-ranges",
        "content-type",
        "content-length",
        "content-range",
        "last-modified",
        "etag",
        "date",
    ];

    let res_headers = response.headers().clone();
    let content_type = res_headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let is_playlist = final_url.path().ends_with(".m3u8")
        || final_url.path().ends_with(".m3u")
        || content_type.contains("mpegurl");

    for name in allowed_res_headers {
        // Rewritten playlists change length, so never forward upstream Content-Length.
        if is_playlist && name == "content-length" {
            continue;
        }
        if let Some(value) = res_headers.get(name)
            && let Ok(hn) = HeaderName::from_bytes(name.as_bytes())
            && let Ok(hv) = HeaderValue::from_bytes(value.as_bytes())
        {
            res_builder = res_builder.header(hn, hv);
        }
    }

    for (name, value) in custom_response_headers {
        if is_allowed_custom_res_header(&name)
            && !value.contains('\r')
            && !value.contains('\n')
            && let Ok(hn) = HeaderName::from_bytes(name.as_bytes())
            && let Ok(hv) = HeaderValue::from_str(&value)
        {
            res_builder = res_builder.header(hn, hv);
        }
    }

    if is_playlist {
        if res_headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            .is_some_and(|len| len > MAX_PLAYLIST_BYTES)
        {
            return (StatusCode::PAYLOAD_TOO_LARGE, "Playlist exceeds size limit").into_response();
        }
        let body = match read_bounded_text(response, MAX_PLAYLIST_BYTES).await {
            Ok(text) => text,
            Err(status) => return (status, "Failed to read playlist body").into_response(),
        };
        let rewritten = rewrite_playlist(&body, &final_url);
        return res_builder
            .body(axum::body::Body::from(rewritten))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let stream = response.bytes_stream();
    res_builder
        .body(axum::body::Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn read_bounded_text(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<String, StatusCode> {
    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_GATEWAY)?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn rewrite_playlist(body: &str, base_url: &Url) -> String {
    let mut rewritten = String::new();
    for line in body.lines() {
        if line.is_empty() {
            rewritten.push('\n');
            continue;
        }
        if line.starts_with('#') {
            if let Some(start) = line.find("URI=\"") {
                let rest = &line[start + 5..];
                if let Some(end) = rest.find('"') {
                    let uri = &rest[..end];
                    let absolute_uri = if uri.contains("://") {
                        uri.to_string()
                    } else {
                        base_url
                            .join(uri)
                            .map(|u: Url| u.to_string())
                            .unwrap_or_else(|_| uri.to_string())
                    };
                    let proxy_uri = format!("/proxy/?d={}", urlencoding::encode(&absolute_uri));
                    rewritten.push_str(&line[..start + 5]);
                    rewritten.push_str(&proxy_uri);
                    rewritten.push_str(&rest[end..]);
                    rewritten.push('\n');
                    continue;
                }
            }
            rewritten.push_str(line);
            rewritten.push('\n');
        } else {
            let absolute_uri = if line.contains("://") {
                line.to_string()
            } else {
                base_url
                    .join(line)
                    .map(|u: Url| u.to_string())
                    .unwrap_or_else(|_| line.to_string())
            };
            let proxy_uri = format!("/proxy/?d={}", urlencoding::encode(&absolute_uri));
            rewritten.push_str(&proxy_uri);
            rewritten.push('\n');
        }
    }
    rewritten
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_header_filters_block_dangerous_headers() {
        assert!(is_blocked_custom_req_header("Host"));
        assert!(is_blocked_custom_req_header("Cookie"));
        assert!(is_blocked_custom_req_header("X-Forwarded-For"));
        assert!(is_blocked_custom_req_header("Proxy-Authorization"));
        assert!(!is_blocked_custom_req_header("Referer"));
        assert!(!is_blocked_custom_req_header("User-Agent"));

        assert!(!is_allowed_custom_res_header("Set-Cookie"));
        assert!(!is_allowed_custom_res_header("Access-Control-Allow-Origin"));
        assert!(!is_allowed_custom_res_header("Location"));
        assert!(is_allowed_custom_res_header("Content-Type"));
    }
}
