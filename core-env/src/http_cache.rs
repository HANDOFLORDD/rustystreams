use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::{
        Arc, LazyLock, Mutex, OnceLock, RwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use base64::Engine as _;
use http::{HeaderMap, Method, request::Parts};
use serde::Deserialize;
use stremio_core::runtime::EnvError;
use tokio::sync::watch;

use crate::{get_db_conn, sanitized_url_for_log, spawn_on_runtime};

const MAX_CACHE_BYTES: i64 = 256 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 8 * 1024 * 1024;
const MAX_AGE_SECONDS: i64 = 30 * 24 * 60 * 60;
const REVALIDATE_AFTER_SECONDS: i64 = 60;
const MAINTENANCE_WRITE_INTERVAL: usize = 64;
const CATALOG_MAX_RETRIES: usize = 2;
const CATALOG_RETRY_BASE_DELAY_MS: u64 = 200;
const ACCESS_TOUCH_INTERVAL_SECONDS: i64 = 300;
const CACHE_READ_TIMEOUT: Duration = Duration::from_millis(120);
const REQUEST_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
const IN_FLIGHT_WAIT_TIMEOUT: Duration = Duration::from_secs(20);
const HOT_CACHE_MAX_ENTRIES: usize = 256;
const HOT_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Drops cached HTTP response bodies from RAM (the Turso/disk cache stays warm).
/// Called when opening the video player so browsing metadata doesn't sit in RAM
/// during 4K playback.
pub fn clear_hot_cache() {
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.clear();
    cache.shrink_to_fit();
}

type InFlightOutcome = Result<Arc<NetworkResponse>, String>;
type InFlightSender = Arc<watch::Sender<Option<Arc<InFlightOutcome>>>>;

static REVALIDATING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static WRITES_SINCE_MAINTENANCE: AtomicUsize = AtomicUsize::new(0);
static HOT_CACHE: LazyLock<RwLock<HashMap<String, MemoryCacheEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static HOT_CACHE_TICK: AtomicU64 = AtomicU64::new(1);
static IN_FLIGHT: LazyLock<Mutex<HashMap<String, (u64, InFlightSender)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_IN_FLIGHT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceKind {
    Manifest,
    Catalog,
    AddonCatalog,
    Meta,
    LegacyCatalog,
    LegacyMeta,
}

impl ResourceKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::Catalog => "catalog",
            Self::AddonCatalog => "addon_catalog",
            Self::Meta => "meta",
            Self::LegacyCatalog => "legacy_catalog",
            Self::LegacyMeta => "legacy_meta",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CacheRequest {
    cache_key: String,
    resource_kind: ResourceKind,
    url: String,
    headers: HeaderMap,
}

impl CacheRequest {
    pub(crate) fn classify(parts: &Parts) -> Option<Self> {
        if parts.method != Method::GET
            || parts.headers.contains_key(http::header::AUTHORIZATION)
            || parts.headers.contains_key(http::header::COOKIE)
        {
            return None;
        }

        let mut url = url::Url::parse(&parts.uri.to_string()).ok()?;
        if !matches!(url.scheme(), "http" | "https") || is_loopback(&url) {
            return None;
        }
        url.set_fragment(None);

        let resource_kind = classify_path(&url)?;
        let canonical_url = url.to_string();
        let cache_key = cache_key(&canonical_url, &parts.headers);
        Some(Self {
            cache_key,
            resource_kind,
            url: canonical_url,
            headers: parts.headers.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HttpCacheEntry {
    resource_kind: String,
    status: i64,
    body: Vec<u8>,
    etag: Option<String>,
    last_modified: Option<String>,
    stored_at: i64,
    validated_at: i64,
    accessed_at: i64,
}

impl HttpCacheEntry {
    fn validation_time(&self) -> i64 {
        if self.validated_at == 0 {
            self.stored_at
        } else {
            self.validated_at
        }
    }

    fn is_expired(&self, now: i64) -> bool {
        now.saturating_sub(self.validation_time()) > MAX_AGE_SECONDS
    }

    fn should_revalidate(&self, now: i64) -> bool {
        self.validated_at == 0 || now.saturating_sub(self.validated_at) >= REVALIDATE_AFTER_SECONDS
    }
}

#[derive(Clone, Debug)]
struct MemoryCacheEntry {
    resource_kind: String,
    status: i64,
    body: Arc<Vec<u8>>,
    etag: Option<String>,
    last_modified: Option<String>,
    stored_at: i64,
    validated_at: i64,
    accessed_at: i64,
    last_used: u64,
}

impl MemoryCacheEntry {
    fn from_http_entry(entry: &HttpCacheEntry, last_used: u64) -> Self {
        Self {
            resource_kind: entry.resource_kind.clone(),
            status: entry.status,
            body: Arc::new(entry.body.clone()),
            etag: entry.etag.clone(),
            last_modified: entry.last_modified.clone(),
            stored_at: entry.stored_at,
            validated_at: entry.validated_at,
            accessed_at: entry.accessed_at,
            last_used,
        }
    }

    fn validation_time(&self) -> i64 {
        if self.validated_at == 0 {
            self.stored_at
        } else {
            self.validated_at
        }
    }

    fn is_expired(&self, now: i64) -> bool {
        now.saturating_sub(self.validation_time()) > MAX_AGE_SECONDS
    }

    fn should_revalidate(&self, now: i64) -> bool {
        self.validated_at == 0 || now.saturating_sub(self.validated_at) >= REVALIDATE_AFTER_SECONDS
    }
}

#[derive(Debug)]
struct NetworkResponse {
    status: u16,
    body: Arc<Vec<u8>>,
    etag: Option<String>,
    last_modified: Option<String>,
    no_store: bool,
    no_cache: bool,
    vary_star: bool,
}

pub(crate) fn payload_is_meaningfully_cacheable(kind: ResourceKind, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    match kind {
        ResourceKind::Catalog | ResourceKind::LegacyCatalog => {
            let metas = value
                .get("metas")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|metas| !metas.is_empty());
            let metas_detailed = value
                .get("metasDetailed")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|metas| !metas.is_empty());
            metas || metas_detailed
        }
        ResourceKind::Meta | ResourceKind::LegacyMeta => {
            value.get("meta").is_some_and(|meta| !meta.is_null())
        }
        ResourceKind::AddonCatalog => value
            .get("addons")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|addons| !addons.is_empty()),
        ResourceKind::Manifest => value.get("id").is_some_and(|id| !id.is_null()),
    }
}

pub(crate) async fn fetch<OUT>(
    request: CacheRequest,
    client: reqwest::Client,
) -> Result<OUT, EnvError>
where
    for<'de> OUT: Deserialize<'de> + Send + 'static,
{
    let now = chrono::Utc::now().timestamp();

    if let Some(entry) = hot_cache_get(&request.cache_key) {
        if entry.resource_kind == request.resource_kind.as_str()
            && (200..300).contains(&entry.status)
            && !entry.is_expired(now)
        {
            match serde_json::from_slice::<OUT>(entry.body.as_slice()) {
                Ok(value) => {
                    schedule_access_touch(request.cache_key.clone(), now, entry.accessed_at);
                    if entry.should_revalidate(now) {
                        schedule_revalidation::<OUT>(
                            request,
                            entry.etag,
                            entry.last_modified,
                            entry.validated_at,
                            client,
                        );
                    }
                    return Ok(value);
                }
                Err(error) => {
                    tracing::debug!(%error, "discarding corrupt hot cached JSON response");
                    schedule_delete_entry(request.cache_key.clone());
                }
            }
        } else {
            schedule_delete_entry(request.cache_key.clone());
        }
    }

    let cached = match tokio::time::timeout(CACHE_READ_TIMEOUT, read_entry(&request.cache_key))
        .await
    {
        Ok(Ok(entry)) => entry,
        Ok(Err(error)) => {
            tracing::debug!(%error, "HTTP cache read unavailable; using network");
            None
        }
        Err(_) => {
            tracing::debug!("HTTP cache read timed out; using network");
            None
        }
    };

    if let Some(entry) = cached {
        if !payload_is_meaningfully_cacheable(request.resource_kind, &entry.body)
            || entry.resource_kind != request.resource_kind.as_str()
            || !(200..300).contains(&entry.status)
            || entry.is_expired(now)
        {
            schedule_delete_entry(request.cache_key.clone());
        } else {
            match serde_json::from_slice::<OUT>(&entry.body) {
                Ok(value) => {
                    let memory_entry =
                        MemoryCacheEntry::from_http_entry(&entry, next_hot_tick());
                    hot_cache_insert(request.cache_key.clone(), memory_entry);
                    schedule_access_touch(request.cache_key.clone(), now, entry.accessed_at);
                    if entry.should_revalidate(now) {
                        schedule_revalidation::<OUT>(
                            request,
                            entry.etag,
                            entry.last_modified,
                            entry.validated_at,
                            client,
                        );
                    }
                    return Ok(value);
                }
                Err(error) => {
                    tracing::debug!(%error, "discarding corrupt cached JSON response");
                    schedule_delete_entry(request.cache_key.clone());
                }
            }
        }
    }

    let (response, is_leader) = fetch_network_shared(&client, &request).await?;
    if !(200..300).contains(&response.status) {
        return Err(EnvError::Fetch(http_status_message(response.status)));
    }
    let value = serde_json::from_slice::<OUT>(response.body.as_slice())
        .map_err(|error| EnvError::Fetch(error.to_string()))?;

    if response_is_storable(request.resource_kind, &response) {
        let stored_at = chrono::Utc::now().timestamp();
        insert_hot_response(
            &request.cache_key,
            request.resource_kind,
            &response,
            stored_at,
        );
        if is_leader {
            spawn_on_runtime(async move {
                if let Err(error) = write_response(&request, &response, stored_at).await {
                    tracing::warn!(%error, "HTTP cache write failed");
                }
            });
        }
    }

    Ok(value)
}

fn schedule_revalidation<OUT>(
    request: CacheRequest,
    etag: Option<String>,
    last_modified: Option<String>,
    previous_validated_at: i64,
    client: reqwest::Client,
) where
    for<'de> OUT: Deserialize<'de> + Send + 'static,
{
    let Some(guard) = RevalidationGuard::acquire(request.cache_key.clone()) else {
        return;
    };

    spawn_on_runtime(async move {
        let _guard = guard;
        let validators = Validators {
            etag: etag.clone(),
            last_modified: last_modified.clone(),
        };
        let response = match send_request(&client, &request, Some(&validators), false).await {
            Ok(response) => response,
            Err(error) => {
                tracing::debug!(%error, "HTTP cache background revalidation failed");
                return;
            }
        };
        let now = chrono::Utc::now().timestamp();

        if response.no_store || response.vary_star {
            if let Err(error) = delete_entry(&request.cache_key).await {
                tracing::debug!(%error, "HTTP cache removal after cache-control failed");
            }
            return;
        }

        if response.status == reqwest::StatusCode::NOT_MODIFIED.as_u16() {
            let validated_at =
                if previous_validated_at == 0 || response.no_cache {
                    0
                } else {
                    now
                };
            if let Err(error) = mark_validated(
                &request.cache_key,
                validated_at,
                now,
                response.etag.as_deref(),
                response.last_modified.as_deref(),
            )
            .await
            {
                tracing::warn!(%error, "HTTP cache validation timestamp update failed");
            }
            return;
        }

        if !response_is_storable(request.resource_kind, &response)
            || serde_json::from_slice::<OUT>(response.body.as_slice()).is_err()
        {
            return;
        }

        if let Err(error) = write_response(&request, &response, now).await {
            tracing::warn!(%error, "HTTP cache revalidation write failed");
        }
    });
}

struct InFlightGuard {
    cache_key: String,
    id: u64,
    sender: InFlightSender,
    completed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            let outcome: InFlightOutcome =
                Err("in-flight HTTP request was cancelled".to_owned());
            let _ = self.sender.send_replace(Some(Arc::new(outcome)));
        }
        let mut in_flight = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if in_flight
            .get(&self.cache_key)
            .is_some_and(|(id, _)| *id == self.id)
        {
            in_flight.remove(&self.cache_key);
        }
    }
}

async fn fetch_network_shared(
    client: &reqwest::Client,
    request: &CacheRequest,
) -> Result<(Arc<NetworkResponse>, bool), EnvError> {
    let (is_leader, id, sender) = {
        let mut in_flight = IN_FLIGHT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, sender)) = in_flight.get(&request.cache_key) {
            (false, 0_u64, Arc::clone(sender))
        } else {
            let id = NEXT_IN_FLIGHT_ID.fetch_add(1, Ordering::Relaxed);
            let (sender, _receiver) = watch::channel::<Option<Arc<InFlightOutcome>>>(None);
            let sender = Arc::new(sender);
            in_flight.insert(
                request.cache_key.clone(),
                (id, Arc::clone(&sender)),
            );
            (true, id, sender)
        }
    };

    if !is_leader {
        let mut receiver = sender.subscribe();
        let outcome = match tokio::time::timeout(
            IN_FLIGHT_WAIT_TIMEOUT,
            receiver.wait_for(|value| value.is_some()),
        )
        .await
        {
            Ok(Ok(value)) => (*value).clone(),
            Ok(Err(_)) => None,
            Err(_) => {
                return Err(EnvError::Fetch(
                    "timed out waiting for in-flight HTTP request".to_owned(),
                ));
            }
        };
        let Some(outcome) = outcome else {
            return Err(EnvError::Fetch(
                "in-flight HTTP request completed without a result".to_owned(),
            ));
        };
        return match outcome.as_ref() {
            Ok(response) => Ok((Arc::clone(response), false)),
            Err(message) => Err(EnvError::Fetch(message.clone())),
        };
    }

    let mut guard = InFlightGuard {
        cache_key: request.cache_key.clone(),
        id,
        sender: Arc::clone(&sender),
        completed: false,
    };
    let outcome: InFlightOutcome = match send_request_with_retry(client, request, None).await {
        Ok(response) => Ok(Arc::new(response)),
        Err(error) => Err(match error {
            EnvError::Fetch(message) => message,
            other => other.to_string(),
        }),
    };
    let shared = Arc::new(outcome);
    sender.send_replace(Some(Arc::clone(&shared)));
    guard.completed = true;
    drop(guard);
    match shared.as_ref() {
        Ok(response) => Ok((Arc::clone(response), true)),
        Err(message) => Err(EnvError::Fetch(message.clone())),
    }
}

#[derive(Debug)]
struct Validators {
    etag: Option<String>,
    last_modified: Option<String>,
}

async fn send_request_with_retry(
    client: &reqwest::Client,
    request: &CacheRequest,
    validators: Option<&Validators>,
) -> Result<NetworkResponse, EnvError> {
    let max_retries = match request.resource_kind {
        ResourceKind::Catalog | ResourceKind::LegacyCatalog => CATALOG_MAX_RETRIES,
        _ => 0,
    };
    let mut retries = 0;

    loop {
        let force_fresh_connection = retries > 0;
        match send_request(client, request, validators, force_fresh_connection).await {
            Ok(response) if max_retries > 0 && is_transient_http_status(response.status) => {
                if retries == max_retries {
                    return Err(EnvError::Fetch(http_status_message(response.status)));
                }
                retries += 1;
                log_catalog_retry(request, retries, Some(response.status), None);
            }
            Ok(response) => return Ok(response),
            Err(error) if retries < max_retries => {
                retries += 1;
                log_catalog_retry(request, retries, None, Some(&error));
            }
            Err(error) => return Err(error),
        }

        tokio::time::sleep(catalog_retry_delay(retries)).await;
    }
}

fn is_transient_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

fn catalog_retry_delay(retry: usize) -> std::time::Duration {
    let multiplier = 1_u64 << retry.saturating_sub(1).min(CATALOG_MAX_RETRIES - 1);
    std::time::Duration::from_millis(CATALOG_RETRY_BASE_DELAY_MS * multiplier)
}

pub(crate) fn http_status_message(status: u16) -> String {
    reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|parsed_status| {
            parsed_status
                .canonical_reason()
                .map(|reason| format!("HTTP {status} {reason}"))
        })
        .unwrap_or_else(|| format!("HTTP {status}"))
}

fn log_catalog_retry(
    request: &CacheRequest,
    retry: usize,
    status: Option<u16>,
    error: Option<&EnvError>,
) {
    tracing::warn!(
        url = %sanitized_url_for_log(&request.url),
        retry,
        max_retries = CATALOG_MAX_RETRIES,
        status,
        error = error.map(ToString::to_string),
        "addon catalog request failed; retrying"
    );
}

async fn send_request(
    client: &reqwest::Client,
    request: &CacheRequest,
    validators: Option<&Validators>,
    force_fresh_connection: bool,
) -> Result<NetworkResponse, EnvError> {
    let log_url = sanitized_url_for_log(&request.url);
    let mut builder = client.get(&request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_bytes());
    }
    if force_fresh_connection {
        // Never reuse a potentially stale pooled socket when retrying.
        builder = builder.header(reqwest::header::CONNECTION, "close");
    }
    if let Some(validators) = validators {
        if let Some(etag) = validators.etag.as_deref() {
            builder = builder.header(reqwest::header::IF_NONE_MATCH, etag);
        } else if let Some(last_modified) = validators.last_modified.as_deref() {
            builder = builder.header(reqwest::header::IF_MODIFIED_SINCE, last_modified);
        }
    }

    tracing::debug!(method = "GET", url = %log_url, fresh = force_fresh_connection, "Sending Core API request");
    let start = std::time::Instant::now();
    let response = match tokio::time::timeout(REQUEST_ATTEMPT_TIMEOUT, builder.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            let error = error.without_url();
            tracing::error!(
                url = %log_url,
                elapsed_ms = start.elapsed().as_millis(),
                is_timeout = error.is_timeout(),
                is_connect = error.is_connect(),
                fresh = force_fresh_connection,
                error = %error,
                detail = ?error,
                "Core API request failed"
            );
            return Err(EnvError::Fetch(error.to_string()));
        }
        Err(_) => {
            tracing::error!(
                url = %log_url,
                elapsed_ms = start.elapsed().as_millis(),
                fresh = force_fresh_connection,
                "Core API request timed out"
            );
            return Err(EnvError::Fetch("request timed out".to_owned()));
        }
    };
    let elapsed = start.elapsed().as_millis();
    let status = response.status();
    if elapsed > 300 {
        tracing::warn!(url = %log_url, %status, elapsed_ms = elapsed, "Core API request took longer than threshold");
    } else {
        tracing::debug!(url = %log_url, %status, elapsed_ms = elapsed, "Core API request completed");
    }

    let headers = response.headers();
    let etag = header_string(headers, reqwest::header::ETAG);
    let last_modified = header_string(headers, reqwest::header::LAST_MODIFIED);
    let cache_control = header_string(headers, reqwest::header::CACHE_CONTROL)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let vary_star = headers
        .get_all(reqwest::header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim() == "*");
    let body = match tokio::time::timeout(REQUEST_ATTEMPT_TIMEOUT, response.bytes()).await {
        Ok(Ok(bytes)) => bytes.to_vec(),
        Ok(Err(error)) => {
            let error = error.without_url();
            tracing::error!(
                url = %log_url,
                elapsed_ms = start.elapsed().as_millis(),
                error = %error,
                detail = ?error,
                "Core API response body read failed"
            );
            return Err(EnvError::Fetch(error.to_string()));
        }
        Err(_) => {
            tracing::error!(
                url = %log_url,
                elapsed_ms = start.elapsed().as_millis(),
                "Core API response body read timed out"
            );
            return Err(EnvError::Fetch("response body timed out".to_owned()));
        }
    };

    Ok(NetworkResponse {
        status: status.as_u16(),
        body: Arc::new(body),
        etag,
        last_modified,
        no_store: directive_present(&cache_control, "no-store"),
        no_cache: directive_present(&cache_control, "no-cache"),
        vary_star,
    })
}

fn response_is_storable(kind: ResourceKind, response: &NetworkResponse) -> bool {
    (200..300).contains(&response.status)
        && response.body.len() <= MAX_ENTRY_BYTES
        && !response.no_store
        && !response.vary_star
        && payload_is_meaningfully_cacheable(kind, response.body.as_slice())
}

fn header_string(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn directive_present(value: &str, directive: &str) -> bool {
    value
        .split(',')
        .filter_map(|part| part.split(';').next())
        .filter_map(|part| part.trim().split('=').next())
        .any(|part| part == directive)
}

async fn read_entry(cache_key: &str) -> Result<Option<HttpCacheEntry>, String> {
    let conn = get_db_conn().await.map_err(|error| error.to_string())?;
    let mut rows = conn
        .query(
            "SELECT resource_kind, status, body, etag, last_modified, stored_at, validated_at, accessed_at
             FROM http_cache WHERE cache_key = ?",
            [cache_key],
        )
        .await
        .map_err(|error| error.to_string())?;
    let Some(row) = rows.next().await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };

    Ok(Some(HttpCacheEntry {
        resource_kind: row.get(0).map_err(|error| error.to_string())?,
        status: row.get(1).map_err(|error| error.to_string())?,
        body: row.get(2).map_err(|error| error.to_string())?,
        etag: row.get(3).map_err(|error| error.to_string())?,
        last_modified: row.get(4).map_err(|error| error.to_string())?,
        stored_at: row.get(5).map_err(|error| error.to_string())?,
        validated_at: row.get(6).map_err(|error| error.to_string())?,
        accessed_at: row.get(7).map_err(|error| error.to_string())?,
    }))
}

async fn write_response(
    request: &CacheRequest,
    response: &NetworkResponse,
    now: i64,
) -> Result<(), String> {
    let size_bytes = i64::try_from(response.body.len()).map_err(|error| error.to_string())?;
    let validated_at = if response.no_cache { 0 } else { now };
    let db_result = match get_db_conn().await {
        Ok(conn) => {
            let result = conn
                .execute(
                    "INSERT INTO http_cache (
                        cache_key, resource_kind, status, body, etag, last_modified,
                        stored_at, validated_at, accessed_at, size_bytes
                     ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(cache_key) DO UPDATE SET
                        resource_kind = excluded.resource_kind,
                        status = excluded.status,
                        body = excluded.body,
                        etag = excluded.etag,
                        last_modified = excluded.last_modified,
                        stored_at = excluded.stored_at,
                        validated_at = excluded.validated_at,
                        accessed_at = excluded.accessed_at,
                        size_bytes = excluded.size_bytes",
                    (
                        request.cache_key.clone(),
                        request.resource_kind.as_str().to_owned(),
                        i64::from(response.status),
                        response.body.as_slice().to_vec(),
                        response.etag.clone(),
                        response.last_modified.clone(),
                        now,
                        validated_at,
                        now,
                        size_bytes,
                    ),
                )
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            // Release the serialized connection lock before any secondary work.
            drop(conn);
            result
        }
        Err(error) => Err(error.to_string()),
    };

    insert_hot_response(&request.cache_key, request.resource_kind, response, now);

    if db_result.is_ok()
        && WRITES_SINCE_MAINTENANCE.fetch_add(1, Ordering::Relaxed) % MAINTENANCE_WRITE_INTERVAL
            == MAINTENANCE_WRITE_INTERVAL - 1
        && let Err(error) = maintain().await
    {
        tracing::debug!(%error, "periodic HTTP cache maintenance failed");
    }
    db_result
}

fn schedule_access_touch(cache_key: String, now: i64, accessed_at: i64) {
    if now.saturating_sub(accessed_at) < ACCESS_TOUCH_INTERVAL_SECONDS {
        return;
    }
    hot_cache_set_accessed_at(&cache_key, now);
    spawn_on_runtime(async move {
        let Ok(conn) = get_db_conn().await else {
            return;
        };
        if let Err(error) = conn
            .execute(
                "UPDATE http_cache SET accessed_at = ? WHERE cache_key = ?",
                (now, cache_key),
            )
            .await
        {
            tracing::debug!(%error, "HTTP cache access timestamp update failed");
        }
    });
}

fn schedule_delete_entry(cache_key: String) {
    hot_cache_remove(&cache_key);
    spawn_on_runtime(async move {
        if let Err(error) = delete_entry(&cache_key).await {
            tracing::debug!(%error, "background HTTP cache entry deletion failed");
        }
    });
}

async fn delete_entry(cache_key: &str) -> Result<(), String> {
    hot_cache_remove(cache_key);
    let conn = get_db_conn().await.map_err(|error| error.to_string())?;
    conn.execute("DELETE FROM http_cache WHERE cache_key = ?", [cache_key])
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn mark_validated(
    cache_key: &str,
    validated_at: i64,
    accessed_at: i64,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<(), String> {
    let db_result = match get_db_conn().await {
        Ok(conn) => {
            let result = conn
                .execute(
                    "UPDATE http_cache SET
                        validated_at = ?,
                        accessed_at = ?,
                        stored_at = CASE WHEN ? = 0 THEN ? ELSE stored_at END,
                        etag = COALESCE(?, etag),
                        last_modified = COALESCE(?, last_modified)
                     WHERE cache_key = ?",
                    (
                        validated_at,
                        accessed_at,
                        validated_at,
                        accessed_at,
                        etag,
                        last_modified,
                        cache_key,
                    ),
                )
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            // Release the serialized connection lock before any secondary work.
            drop(conn);
            result
        }
        Err(error) => Err(error.to_string()),
    };

    hot_cache_mark_validated(cache_key, validated_at, accessed_at, etag, last_modified);
    db_result
}

fn next_hot_tick() -> u64 {
    HOT_CACHE_TICK.fetch_add(1, Ordering::Relaxed)
}

fn hot_cache_get(cache_key: &str) -> Option<MemoryCacheEntry> {
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = cache.get_mut(cache_key)?;
    entry.last_used = next_hot_tick();
    Some(entry.clone())
}

fn hot_cache_insert(cache_key: String, entry: MemoryCacheEntry) {
    let entry_bytes = entry.body.len();
    if entry_bytes > HOT_CACHE_MAX_BYTES {
        return;
    }
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(&cache_key);
    loop {
        let total_bytes: usize = cache.values().map(|cached| cached.body.len()).sum();
        if cache.len() < HOT_CACHE_MAX_ENTRIES
            && total_bytes.saturating_add(entry_bytes) <= HOT_CACHE_MAX_BYTES
        {
            break;
        }
        let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, cached)| cached.last_used)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        cache.remove(&oldest_key);
    }
    cache.insert(cache_key, entry);
}

fn hot_cache_remove(cache_key: &str) {
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(cache_key);
}

fn hot_cache_set_accessed_at(cache_key: &str, accessed_at: i64) {
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = cache.get_mut(cache_key) {
        entry.accessed_at = accessed_at;
        entry.last_used = next_hot_tick();
    }
}

fn hot_cache_mark_validated(
    cache_key: &str,
    validated_at: i64,
    accessed_at: i64,
    etag: Option<&str>,
    last_modified: Option<&str>,
) {
    let mut cache = HOT_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = cache.get_mut(cache_key) {
        entry.validated_at = validated_at;
        entry.accessed_at = accessed_at;
        if validated_at == 0 {
            entry.stored_at = accessed_at;
        }
        if let Some(etag) = etag {
            entry.etag = Some(etag.to_owned());
        }
        if let Some(last_modified) = last_modified {
            entry.last_modified = Some(last_modified.to_owned());
        }
        entry.last_used = next_hot_tick();
    }
}

fn insert_hot_response(
    cache_key: &str,
    kind: ResourceKind,
    response: &NetworkResponse,
    now: i64,
) {
    let validated_at = if response.no_cache { 0 } else { now };
    let entry = MemoryCacheEntry {
        resource_kind: kind.as_str().to_owned(),
        status: i64::from(response.status),
        body: Arc::clone(&response.body),
        etag: response.etag.clone(),
        last_modified: response.last_modified.clone(),
        stored_at: now,
        validated_at,
        accessed_at: now,
        last_used: next_hot_tick(),
    };
    hot_cache_insert(cache_key.to_owned(), entry);
}

pub(crate) async fn maintain() -> Result<(), String> {
    let mut conn = get_db_conn().await.map_err(|error| error.to_string())?;
    let cutoff = chrono::Utc::now().timestamp() - MAX_AGE_SECONDS;
    conn.execute(
        "DELETE FROM http_cache
         WHERE (CASE WHEN validated_at = 0 THEN stored_at ELSE validated_at END) < ?",
        [cutoff],
    )
    .await
    .map_err(|error| error.to_string())?;

    let mut total_rows = conn
        .query("SELECT COALESCE(SUM(size_bytes), 0) FROM http_cache", ())
        .await
        .map_err(|error| error.to_string())?;
    let total = total_rows
        .next()
        .await
        .map_err(|error| error.to_string())?
        .map(|row| row.get::<i64>(0))
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    drop(total_rows);
    if total <= MAX_CACHE_BYTES {
        return Ok(());
    }

    let mut rows = conn
        .query(
            "SELECT cache_key, size_bytes FROM http_cache ORDER BY accessed_at ASC",
            (),
        )
        .await
        .map_err(|error| error.to_string())?;
    let mut remaining = total;
    let mut evictions = Vec::new();
    while remaining > MAX_CACHE_BYTES {
        let Some(row) = rows.next().await.map_err(|error| error.to_string())? else {
            break;
        };
        let cache_key: String = row.get(0).map_err(|error| error.to_string())?;
        let size_bytes: i64 = row.get(1).map_err(|error| error.to_string())?;
        remaining = remaining.saturating_sub(size_bytes.max(0));
        evictions.push(cache_key);
    }
    drop(rows);

    let transaction = conn
        .transaction()
        .await
        .map_err(|error| error.to_string())?;
    for cache_key in evictions {
        transaction
            .execute("DELETE FROM http_cache WHERE cache_key = ?", [cache_key])
            .await
            .map_err(|error| error.to_string())?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn cache_key(canonical_url: &str, headers: &HeaderMap) -> String {
    let mut identity = String::with_capacity(canonical_url.len() + 96);
    identity.push_str("GET\n");
    identity.push_str(canonical_url);
    for name in [http::header::ACCEPT, http::header::ACCEPT_LANGUAGE] {
        identity.push('\n');
        identity.push_str(name.as_str());
        identity.push(':');
        if let Some(value) = headers.get(&name).and_then(|value| value.to_str().ok()) {
            identity.push_str(value.trim());
        }
    }
    blake3::hash(identity.as_bytes()).to_hex().to_string()
}

fn is_loopback(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else {
        return true;
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn classify_path(url: &url::Url) -> Option<ResourceKind> {
    let path = url.path();
    if path.ends_with("/manifest.json") || path == "/manifest.json" {
        return Some(ResourceKind::Manifest);
    }
    if path.ends_with("/q.json") || path == "/q.json" {
        return classify_legacy(url);
    }
    let segments = path.split('/').filter(|segment| !segment.is_empty());
    for segment in segments {
        match segment {
            "catalog" => return Some(ResourceKind::Catalog),
            "addon_catalog" => return Some(ResourceKind::AddonCatalog),
            "meta" => return Some(ResourceKind::Meta),
            _ => {}
        }
    }
    None
}

fn classify_legacy(url: &url::Url) -> Option<ResourceKind> {
    let encoded = url
        .query_pairs()
        .find_map(|(name, value)| (name == "b").then(|| value.into_owned()))?
        .replace(' ', "+");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    match value.get("method").and_then(serde_json::Value::as_str) {
        Some("meta.find") => Some(ResourceKind::LegacyCatalog),
        Some("meta" | "meta.get") => Some(ResourceKind::LegacyMeta),
        _ => None,
    }
}

struct RevalidationGuard {
    cache_key: String,
}

impl RevalidationGuard {
    fn acquire(cache_key: String) -> Option<Self> {
        let inserted = {
            let revalidating = REVALIDATING.get_or_init(|| Mutex::new(HashSet::new()));
            let mut revalidating = revalidating
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            revalidating.insert(cache_key.clone())
        };
        // Construct `Self` lazily and strictly after releasing `REVALIDATING`,
        // because dropping `Self` re-acquires the same non-reentrant mutex.
        inserted.then(|| Self { cache_key })
    }
}

impl Drop for RevalidationGuard {
    fn drop(&mut self) {
        let Some(revalidating) = REVALIDATING.get() else {
            return;
        };
        revalidating
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.cache_key);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CATALOG_MAX_RETRIES, CacheRequest, HttpCacheEntry, ResourceKind, cache_key,
        catalog_retry_delay, fetch, http_status_message, is_transient_http_status,
        payload_is_meaningfully_cacheable, send_request_with_retry,
    };
    use base64::Engine as _;
    use http::Request;
    use std::sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::OnceCell;

    static TEST_DB: LazyLock<OnceCell<()>> = LazyLock::new(OnceCell::new);

    async fn ensure_test_db() {
        TEST_DB
            .get_or_init(|| async {
                let path = std::env::temp_dir().join(format!(
                    "core-env-http-cache-test-{}.db",
                    std::process::id()
                ));
                let db = turso::Builder::new_local(path.to_string_lossy().as_ref())
                    .build()
                    .await
                    .expect("build test database");
                let conn = db.connect().expect("connect test database");
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS http_cache (
                        cache_key TEXT PRIMARY KEY,
                        resource_kind TEXT NOT NULL,
                        status INTEGER NOT NULL,
                        body BLOB NOT NULL,
                        etag TEXT,
                        last_modified TEXT,
                        stored_at INTEGER NOT NULL,
                        validated_at INTEGER NOT NULL,
                        accessed_at INTEGER NOT NULL,
                        size_bytes INTEGER NOT NULL
                    );",
                )
                .await
                .expect("create http_cache table");
                crate::install_database(db).expect("install test database");
            })
            .await;
    }

    fn unique_cache_key(prefix: &str) -> String {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
        format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT_KEY.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build test HTTP client")
    }

    fn classify(url: &str) -> Option<ResourceKind> {
        let (parts, ()) = Request::get(url)
            .body(())
            .expect("valid request")
            .into_parts();
        CacheRequest::classify(&parts).map(|request| request.resource_kind)
    }

    #[test]
    fn classifies_only_the_selected_remote_resources() {
        assert_eq!(
            classify("https://example.com/manifest.json"),
            Some(ResourceKind::Manifest)
        );
        assert_eq!(
            classify("https://example.com/catalog/movie/top.json"),
            Some(ResourceKind::Catalog)
        );
        assert_eq!(
            classify("https://example.com/meta/series/tt1.json"),
            Some(ResourceKind::Meta)
        );
        assert_eq!(classify("https://example.com/stream/movie/tt1.json"), None);
        assert_eq!(
            classify("https://example.com/subtitles/movie/tt1.json"),
            None
        );
        assert_eq!(
            classify("http://127.0.0.1:11470/catalog/movie/top.json"),
            None
        );
    }

    #[test]
    fn authenticated_requests_bypass_cache() {
        let (parts, ()) = Request::get("https://example.com/catalog/movie/top.json")
            .header(http::header::AUTHORIZATION, "Bearer private")
            .body(())
            .expect("valid request")
            .into_parts();

        assert!(CacheRequest::classify(&parts).is_none());
    }

    #[test]
    fn legacy_classifier_accepts_meta_and_rejects_streams() {
        let meta = base64::engine::general_purpose::STANDARD
            .encode(r#"{"jsonrpc":"2.0","method":"meta.find","params":[]}"#);
        let stream = base64::engine::general_purpose::STANDARD
            .encode(r#"{"jsonrpc":"2.0","method":"stream.find","params":[]}"#);

        assert_eq!(
            classify(&format!("https://example.com/q.json?b={meta}")),
            Some(ResourceKind::LegacyCatalog)
        );
        assert_eq!(
            classify(&format!("https://example.com/q.json?b={stream}")),
            None
        );
    }

    #[test]
    fn catalog_retry_policy_is_bounded_and_transient_only() {
        assert_eq!(CATALOG_MAX_RETRIES, 2);
        assert!(is_transient_http_status(408));
        assert!(is_transient_http_status(429));
        assert!(is_transient_http_status(500));
        assert!(is_transient_http_status(504));
        assert!(is_transient_http_status(599));
        assert!(!is_transient_http_status(400));
        assert!(!is_transient_http_status(404));
        assert!(!is_transient_http_status(200));
        assert_eq!(catalog_retry_delay(1).as_millis(), 200);
        assert_eq!(catalog_retry_delay(2).as_millis(), 400);
        assert_eq!(http_status_message(504), "HTTP 504 Gateway Timeout");
    }

    #[tokio::test]
    async fn catalog_request_succeeds_after_two_transient_failures() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = attempts.clone();
        let server = tokio::spawn(async move {
            for attempt in 0..=CATALOG_MAX_RETRIES {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request).await.expect("read request");
                server_attempts.fetch_add(1, Ordering::SeqCst);
                let (status, body) = if attempt < CATALOG_MAX_RETRIES {
                    ("504 Gateway Timeout", "retry")
                } else {
                    ("200 OK", "{}")
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("write response");
            }
        });
        let request = CacheRequest {
            cache_key: "retry-test".to_owned(),
            resource_kind: ResourceKind::Catalog,
            url: format!("http://{address}/catalog/movie/top.json"),
            headers: http::HeaderMap::new(),
        };

        let response = send_request_with_retry(&test_client(), &request, None)
            .await
            .expect("retried request succeeds");
        server.await.expect("test server");

        assert_eq!(response.status, 200);
        assert_eq!(attempts.load(Ordering::SeqCst), CATALOG_MAX_RETRIES + 1);
    }

    #[test]
    fn cache_identity_is_hashed_and_representation_sensitive() {
        let mut headers = http::HeaderMap::new();
        let first = cache_key("https://example.com/meta/movie/tt1.json", &headers);
        headers.insert(http::header::ACCEPT_LANGUAGE, "fr".parse().expect("header"));
        let second = cache_key("https://example.com/meta/movie/tt1.json", &headers);

        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert!(!first.contains("example.com"));
    }

    #[test]
    fn no_cache_entries_revalidate_on_every_hit_without_immediate_expiry() {
        let entry = HttpCacheEntry {
            resource_kind: "meta".to_owned(),
            status: 200,
            body: Vec::new(),
            etag: None,
            last_modified: None,
            stored_at: 10_000,
            validated_at: 0,
            accessed_at: 10_000,
        };

        assert!(entry.should_revalidate(10_001));
        assert!(!entry.is_expired(10_001));
    }

    #[test]
    fn payload_meaningfulness_rejects_empty_and_accepts_populated_resources() {
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::Catalog,
            br#"{"metas":[]}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::Catalog,
            br#"{"metasDetailed":[]}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::Catalog,
            br#"{"metas":[],"metasDetailed":[]}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::LegacyCatalog,
            br#"{}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::LegacyCatalog,
            b"   "
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::Meta,
            br#"{"meta":null}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::LegacyMeta,
            br#"{}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::AddonCatalog,
            br#"{"addons":[]}"#
        ));
        assert!(!payload_is_meaningfully_cacheable(
            ResourceKind::Manifest,
            br#"{}"#
        ));

        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::Catalog,
            br#"{"metas":[{"id":"tt1"}]}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::Catalog,
            br#"{"metas":[],"metasDetailed":[{"id":"tt1"}]}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::LegacyCatalog,
            br#"{"metasDetailed":[{"id":"tt1"}]}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::Meta,
            br#"{"meta":{"id":"tt1"}}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::LegacyMeta,
            br#"{"meta":{"id":"tt1"}}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::AddonCatalog,
            br#"{"addons":[{"id":"org.test"}]}"#
        ));
        assert!(payload_is_meaningfully_cacheable(
            ResourceKind::Manifest,
            br#"{"id":"org.test"}"#
        ));
    }

    #[tokio::test]
    async fn poisoned_empty_catalog_row_is_evicted_before_fetching_fresh_data() {
        ensure_test_db().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let cache_key_value = unique_cache_key("poison-test");
        let now = chrono::Utc::now().timestamp();
        {
            let conn = crate::get_db_conn().await.expect("db connection");
            conn.execute(
                "INSERT OR REPLACE INTO http_cache (
                    cache_key, resource_kind, status, body, etag, last_modified,
                    stored_at, validated_at, accessed_at, size_bytes
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    cache_key_value.clone(),
                    "catalog".to_owned(),
                    200_i64,
                    br#"{"metas":[]}"#.to_vec(),
                    None::<String>,
                    None::<String>,
                    now,
                    now,
                    now,
                    br#"{"metas":[]}"#.len() as i64,
                ),
            )
            .await
            .expect("insert poisoned row");
        }

        let server_key = cache_key_value.clone();
        let fresh_body = r#"{"metas":[{"id":"tt1","name":"Fresh"}]}"#;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await;

            let conn = crate::get_db_conn()
                .await
                .expect("server db connection");
            let mut rows = conn
                .query(
                    "SELECT COUNT(*) FROM http_cache WHERE cache_key = ?",
                    [server_key.as_str()],
                )
                .await
                .expect("query poisoned row");
            let row = rows.next().await.expect("count row").expect("some row");
            let count: i64 = row.get(0).expect("count value");
            drop(rows);
            drop(conn);
            assert_eq!(
                count, 0,
                "poisoned row must be evicted before fetching from network"
            );

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{fresh_body}",
                fresh_body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });

        let request = CacheRequest {
            cache_key: cache_key_value.clone(),
            resource_kind: ResourceKind::Catalog,
            url: format!("http://{address}/catalog/movie/top.json"),
            headers: http::HeaderMap::new(),
        };
        let value: serde_json::Value = fetch(request, test_client())
            .await
            .expect("fresh catalog response");
        assert_eq!(value["metas"][0]["id"], "tt1");
        server.await.expect("server task");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            let conn = crate::get_db_conn().await.expect("db connection");
            let mut rows = conn
                .query(
                    "SELECT body FROM http_cache WHERE cache_key = ?",
                    [cache_key_value.as_str()],
                )
                .await
                .expect("query refreshed row");
            let body: Option<Vec<u8>> = rows
                .next()
                .await
                .expect("body row")
                .map(|row| row.get(0).expect("body value"));
            drop(rows);
            drop(conn);
            if body.as_deref() == Some(fresh_body.as_bytes()) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "fresh response was not written back to SQLite"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn concurrent_misses_for_same_cache_key_issue_a_single_http_request() {
        ensure_test_db().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let requests = Arc::new(AtomicUsize::new(0));
        let server_requests = Arc::clone(&requests);
        let body = r#"{"metas":[{"id":"tt42","name":"Shared"}]}"#;
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).await;
                server_requests.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(250)).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let cache_key_value = unique_cache_key("singleflight-test");
        let url = format!("http://{address}/catalog/movie/top.json");
        let client = test_client();
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let request = CacheRequest {
                cache_key: cache_key_value.clone(),
                resource_kind: ResourceKind::Catalog,
                url: url.clone(),
                headers: http::HeaderMap::new(),
            };
            let client = client.clone();
            tasks.push(tokio::spawn(async move {
                let value: serde_json::Value = fetch(request, client)
                    .await
                    .expect("concurrent fetch succeeds");
                value
            }));
        }

        let results = futures::future::join_all(tasks).await;
        for result in results {
            let value = result.expect("fetch task joins");
            assert_eq!(value["metas"][0]["id"], "tt42");
        }
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "singleflight must coalesce concurrent cache misses into one request"
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn hot_cache_serves_second_request_without_database_or_network() {
        ensure_test_db().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let requests = Arc::new(AtomicUsize::new(0));
        let server_requests = Arc::clone(&requests);
        let body = r#"{"meta":{"id":"tt7","name":"Hot"}}"#;
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).await;
                server_requests.fetch_add(1, Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let request = CacheRequest {
            cache_key: unique_cache_key("hot-cache-test"),
            resource_kind: ResourceKind::Meta,
            url: format!("http://{address}/meta/movie/tt7.json"),
            headers: http::HeaderMap::new(),
        };
        let client = test_client();
        let first: serde_json::Value = fetch(request.clone(), client.clone())
            .await
            .expect("first fetch succeeds");
        assert_eq!(first["meta"]["id"], "tt7");
        assert_eq!(requests.load(Ordering::SeqCst), 1);

        // Hold the single SQLite connection: a true hot-cache hit must not
        // acquire it or wait for its 120ms read timeout.
        let db_guard = crate::get_db_conn().await.expect("db connection guard");
        let start = std::time::Instant::now();
        let second: serde_json::Value = fetch(request, client)
            .await
            .expect("second fetch succeeds");
        let elapsed = start.elapsed();
        drop(db_guard);

        assert_eq!(second["meta"]["id"], "tt7");
        assert_eq!(
            requests.load(Ordering::SeqCst),
            1,
            "hot cache hit must not reach the network"
        );
        assert!(
            elapsed < Duration::from_millis(50),
            "hot cache hit should not contend on SQLite: {elapsed:?}"
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn fetch_reports_non_success_status_before_json_decoding() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await;
            let body = "<html>502 Bad Gateway</html>";
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });

        let request = CacheRequest {
            cache_key: unique_cache_key("non-success-test"),
            resource_kind: ResourceKind::Manifest,
            url: format!("http://{address}/manifest.json"),
            headers: http::HeaderMap::new(),
        };
        let result: Result<serde_json::Value, _> = fetch(request, test_client()).await;
        let error = result.expect_err("non-success response must fail");
        let message = error.to_string();
        assert!(
            message.contains("HTTP 502"),
            "expected clear status error, got: {message}"
        );
        assert!(
            !message.contains("expected value"),
            "must not decode error HTML as JSON: {message}"
        );
        server.await.expect("server task");
    }

    #[test]
    fn revalidation_guard_rejects_duplicate_key_without_deadlocking() {
        let key = unique_cache_key("revalidation-guard-dedup");
        let first = super::RevalidationGuard::acquire(key.clone())
            .expect("first guard acquisition succeeds");
        // Must return `None` immediately instead of constructing+dropping a
        // guard while holding `REVALIDATING` (which would self-deadlock).
        assert!(
            super::RevalidationGuard::acquire(key.clone()).is_none(),
            "duplicate acquisition while in flight must return None"
        );
        drop(first);
        assert!(
            super::RevalidationGuard::acquire(key).is_some(),
            "key must be re-acquirable after the first guard drops"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_stale_cache_hits_do_not_deadlock_on_revalidation() {
        ensure_test_db().await;
        crate::install_runtime_handle(tokio::runtime::Handle::current());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("test server address");
        let revalidation_hits = Arc::new(AtomicUsize::new(0));
        let hits_for_server = revalidation_hits.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits_for_server.clone();
                tokio::spawn(async move {
                    let mut req = [0_u8; 2048];
                    let _ = stream.read(&mut req).await;
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    let response = "HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });

        let key = unique_cache_key("stale-reval-concurrent");
        let now = chrono::Utc::now().timestamp();
        super::hot_cache_insert(
            key.clone(),
            super::MemoryCacheEntry {
                resource_kind: ResourceKind::Catalog.as_str().to_owned(),
                status: 200,
                body: Arc::new(br#"{"metas":[{"id":"tt99","type":"movie","name":"Ok"}]}"#.to_vec()),
                etag: Some("\"v1\"".to_owned()),
                last_modified: None,
                stored_at: now - 120,
                validated_at: now - 120,
                accessed_at: now,
                last_used: super::next_hot_tick(),
            },
        );

        let client = test_client();
        let start = std::time::Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let request = CacheRequest {
                cache_key: key.clone(),
                resource_kind: ResourceKind::Catalog,
                url: format!("http://{address}/catalog/movie/top.json"),
                headers: http::HeaderMap::new(),
            };
            let client = client.clone();
            tasks.push(tokio::spawn(async move {
                fetch::<serde_json::Value>(request, client).await
            }));
        }

        for task in tasks {
            let value = tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .expect("stale cache hit must not deadlock")
                .expect("task join")
                .expect("stale cache hit succeeds");
            assert_eq!(value["metas"][0]["id"], "tt99");
        }
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "all 8 concurrent stale hits should return immediately"
        );
        // Wait briefly for the single background revalidation to finish and release its guard.
        tokio::time::sleep(Duration::from_millis(220)).await;
        assert_eq!(
            revalidation_hits.load(Ordering::SeqCst),
            1,
            "revalidation should be deduplicated to a single background request"
        );
        server.abort();
        let _ = server.await;
    }
}
