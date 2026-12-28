use chrono::{DateTime, Utc};
use futures::{FutureExt, future};
use http::Request;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, LazyLock, Mutex, OnceLock, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender, TrySendError},
};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::{
    MappedMutexGuard as AsyncMappedMutexGuard, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard,
};

use stremio_core::{
    constants::PROFILE_STORAGE_KEY,
    models::{ctx::Ctx, streaming_server::StreamingServer},
    runtime::{Env, EnvError, EnvFuture, TryEnvFuture},
};

mod http_cache;

pub use http_cache::clear_hot_cache;

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static LOOPBACK_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static TOKIO_HANDLE: OnceLock<Handle> = OnceLock::new();
#[cfg(feature = "in-process")]
static IN_PROCESS_ROUTER: OnceLock<axum::Router> = OnceLock::new();
type SequentialFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
const SEQUENTIAL_QUEUE_CAPACITY: usize = 64;
const SEQUENTIAL_WORKER_STACK_BYTES: usize = 512 * 1024;
static SEQUENTIAL_EXECUTOR: OnceLock<SyncSender<SequentialFuture>> = OnceLock::new();
static SEQUENTIAL_SATURATED: AtomicBool = AtomicBool::new(false);
static LOCAL_SERVER_AVAILABLE: AtomicBool = AtomicBool::new(true);
static LOOPBACK_CIRCUIT_GENERATION: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_CIRCUIT_FAILURES: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const LOOPBACK_CIRCUIT_BREAK_DURATION: Duration = Duration::from_secs(3);
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const LOOPBACK_REQUEST_TIMEOUT: Duration = Duration::from_secs(4);

/// Updates whether the lazily-started local streaming server is currently
/// available. The default is `true` so callers that never invoke this hook
/// keep working. Marking the server available again also immediately clears
/// any negative loopback circuit-breaker state.
pub fn set_local_server_available(available: bool) {
    LOCAL_SERVER_AVAILABLE.store(available, Ordering::Release);
    if available {
        LOOPBACK_CIRCUIT_GENERATION.fetch_add(1, Ordering::AcqRel);
        LOOPBACK_CIRCUIT_FAILURES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

fn default_http_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Origin",
        reqwest::header::HeaderValue::from_static("https://app.strem.io"),
    );
    headers.insert(
        "Referer",
        reqwest::header::HeaderValue::from_static("https://app.strem.io/"),
    );
    headers
}

fn http_client_builder(include_browser_origin: bool) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Stremio/4.4.168 Chrome/110.0.0.0 Safari/537.36")
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(15)))
        .pool_max_idle_per_host(4)
        // Cloudflare and residential NAT gateways often drop idle keep-alive
        // sockets after 15-30s; expiring pooled sockets after 10s avoids
        // reusing half-open connections that stall until the request timeout.
        .pool_idle_timeout(Duration::from_secs(10))
        .http2_keep_alive_interval(Some(Duration::from_secs(10)))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(false);
    if include_browser_origin {
        builder = builder.default_headers(default_http_headers());
    }
    builder
}

fn build_http_client(
    connect_timeout: Duration,
    request_timeout: Duration,
    include_browser_origin: bool,
) -> reqwest::Client {
    match http_client_builder(include_browser_origin)
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "failed to build HTTP client; using default client");
            reqwest::Client::new()
        }
    }
}

fn get_http_client() -> &'static reqwest::Client {
    HTTP_CLIENT
        .get_or_init(|| build_http_client(Duration::from_secs(3), Duration::from_secs(8), true))
}

fn get_loopback_http_client() -> &'static reqwest::Client {
    LOOPBACK_HTTP_CLIENT.get_or_init(|| {
        // Loopback requests to the embedded stream-server must NOT send browser
        // `Origin` headers (which the server rejects to prevent web CSRF).
        build_http_client(LOOPBACK_CONNECT_TIMEOUT, LOOPBACK_REQUEST_TIMEOUT, false)
    })
}

fn loopback_authority_key(uri: &http::Uri) -> Option<String> {
    let host = uri.host()?;
    let normalized = host.trim_matches(['[', ']']);
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || normalized
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if !is_loopback {
        return None;
    }
    let default_port = if uri.scheme_str() == Some("https") {
        443
    } else {
        80
    };
    Some(format!(
        "{}:{}",
        host.to_ascii_lowercase(),
        uri.port_u16().unwrap_or(default_port)
    ))
}

fn loopback_circuit_open(authority: &str) -> bool {
    let mut failures = LOOPBACK_CIRCUIT_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(failed_at) = failures.get(authority).copied() else {
        return false;
    };
    if failed_at.elapsed() < LOOPBACK_CIRCUIT_BREAK_DURATION {
        return true;
    }
    failures.remove(authority);
    false
}

fn record_loopback_failure(authority: &str, generation: u64) {
    if LOOPBACK_CIRCUIT_GENERATION.load(Ordering::Acquire) != generation {
        return;
    }
    let now = Instant::now();
    let mut failures = LOOPBACK_CIRCUIT_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if LOOPBACK_CIRCUIT_GENERATION.load(Ordering::Acquire) != generation {
        return;
    }
    failures.retain(|_, failed_at| {
        now.saturating_duration_since(*failed_at) < LOOPBACK_CIRCUIT_BREAK_DURATION
    });
    failures.insert(authority.to_owned(), now);
}

/// Registers the application runtime so core work can be scheduled safely from
/// native callback threads such as the libmpv actor.
pub fn install_runtime_handle(handle: Handle) {
    let _ = TOKIO_HANDLE.set(handle.clone());
    let _ = SEQUENTIAL_EXECUTOR.get_or_init(|| start_sequential_executor(&handle));
}

pub fn spawn_on_runtime(future: impl Future<Output = ()> + Send + 'static) {
    if let Some(handle) = TOKIO_HANDLE.get() {
        drop(handle.spawn(future));
    } else if let Ok(handle) = Handle::try_current() {
        drop(handle.spawn(future));
    } else {
        tracing::error!("cannot schedule core future because no Tokio runtime is registered");
    }
}

fn start_sequential_executor(handle: &Handle) -> SyncSender<SequentialFuture> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(SEQUENTIAL_QUEUE_CAPACITY);
    let handle = handle.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("stremio-core-sequential".to_owned())
        .stack_size(SEQUENTIAL_WORKER_STACK_BYTES)
        .spawn(move || run_sequential(&handle, receiver))
    {
        tracing::error!(%error, "could not start sequential core executor");
    }
    sender
}

fn sequential_executor() -> Option<&'static SyncSender<SequentialFuture>> {
    if let Some(sender) = SEQUENTIAL_EXECUTOR.get() {
        return Some(sender);
    }

    let handle = TOKIO_HANDLE
        .get()
        .cloned()
        .or_else(|| Handle::try_current().ok())?;
    Some(SEQUENTIAL_EXECUTOR.get_or_init(|| start_sequential_executor(&handle)))
}

fn run_sequential(handle: &Handle, receiver: Receiver<SequentialFuture>) {
    while let Ok(future) = receiver.recv() {
        handle.block_on(future);
    }
}

fn submit_sequential(
    sender: &SyncSender<SequentialFuture>,
    future: SequentialFuture,
) -> Result<(), SequentialFuture> {
    match sender.try_send(future) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(future)) => {
            if SEQUENTIAL_SATURATED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                tracing::warn!(
                    capacity = SEQUENTIAL_QUEUE_CAPACITY,
                    "sequential core executor saturated; applying producer backpressure"
                );
            }
            let result = sender.send(future).map_err(|error| error.0);
            SEQUENTIAL_SATURATED.store(false, Ordering::Release);
            result
        }
        Err(TrySendError::Disconnected(future)) => Err(future),
    }
}

pub(crate) fn sanitized_url_for_log(raw: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw) else {
        return "<invalid-url>".to_owned();
    };
    let origin = parsed.origin().ascii_serialization();
    if parsed.path() == "/" {
        format!("{origin}/")
    } else {
        format!("{origin}/<redacted>")
    }
}

pub struct DesktopEnv;

impl DesktopEnv {
    #[allow(unused)]
    async fn fetch_in_process<IN, OUT>(request: Request<IN>) -> Result<OUT, EnvError>
    where
        IN: Serialize + Send + 'static,
        for<'de> OUT: Deserialize<'de> + Send + 'static,
    {
        #[cfg(feature = "in-process")]
        {
            use tower::ServiceExt;

            let router = in_process_router()?;

            // Construct the Tower request
            let (parts, body) = request.into_parts();
            let body_bytes = if matches!(parts.method, http::Method::GET | http::Method::HEAD) {
                Vec::new()
            } else {
                serde_json::to_vec(&body).map_err(|e| EnvError::Serde(e.to_string()))?
            };
            let axum_req = Request::from_parts(parts, axum::body::Body::from(body_bytes));

            // Call the router in-memory
            let response = router
                .oneshot(axum_req)
                .await
                .map_err(|e| EnvError::Fetch(e.to_string()))?;
            let status = response.status();
            if !status.is_success() {
                return Err(EnvError::Fetch(http_cache::http_status_message(
                    status.as_u16(),
                )));
            }

            // Extract the body
            let body_data = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .map_err(|e| EnvError::Fetch(e.to_string()))?;

            let result: OUT =
                serde_json::from_slice(&body_data).map_err(|e| EnvError::Serde(e.to_string()))?;

            Ok(result)
        }
        #[cfg(not(feature = "in-process"))]
        {
            Err(EnvError::Other(
                "in-process feature is not enabled".to_string(),
            ))
        }
    }

    async fn fetch_http<IN, OUT>(request: Request<IN>) -> Result<OUT, EnvError>
    where
        IN: Serialize + Send + 'static,
        for<'de> OUT: Deserialize<'de> + Send + 'static,
    {
        let (parts, body) = request.into_parts();
        let loopback_authority = loopback_authority_key(&parts.uri);
        if let Some(authority) = loopback_authority.as_deref() {
            if !LOCAL_SERVER_AVAILABLE.load(Ordering::Acquire) {
                return Err(EnvError::Fetch(format!(
                    "local server at {authority} is unavailable"
                )));
            }
            if loopback_circuit_open(authority) {
                return Err(EnvError::Fetch(format!(
                    "local server at {authority} is temporarily unavailable after a recent connection refusal"
                )));
            }
        }
        let loopback_generation = loopback_authority
            .as_ref()
            .map(|_| LOOPBACK_CIRCUIT_GENERATION.load(Ordering::Acquire));
        let client = if loopback_authority.is_some() {
            get_loopback_http_client()
        } else {
            get_http_client()
        };
        if let Some(cache_request) = http_cache::CacheRequest::classify(&parts) {
            return http_cache::fetch(cache_request, client.clone()).await;
        }
        let method = match parts.method {
            http::Method::GET => reqwest::Method::GET,
            http::Method::POST => reqwest::Method::POST,
            http::Method::PUT => reqwest::Method::PUT,
            http::Method::DELETE => reqwest::Method::DELETE,
            http::Method::HEAD => reqwest::Method::HEAD,
            _ => reqwest::Method::GET,
        };

        let url_str = parts.uri.to_string();
        let log_url = sanitized_url_for_log(&url_str);
        tracing::debug!(method = ?parts.method, url = %log_url, "Sending Core API request");

        let mut req_builder = client.request(method, &url_str);

        for (key, val) in parts.headers.iter() {
            req_builder = req_builder.header(key.as_str(), val.as_bytes());
        }

        if parts.method != http::Method::GET {
            req_builder = req_builder.json(&body);
        }

        let start = std::time::Instant::now();
        let resp = match req_builder.send().await {
            Ok(resp) => resp,
            Err(error) => {
                if let (Some(authority), Some(generation)) =
                    (loopback_authority.as_deref(), loopback_generation)
                {
                    record_loopback_failure(authority, generation);
                }
                let error = error.without_url();
                tracing::error!(
                    url = %log_url,
                    is_timeout = error.is_timeout(),
                    is_connect = error.is_connect(),
                    error = %error,
                    detail = ?error,
                    "Core API request failed"
                );
                return Err(EnvError::Fetch(error.to_string()));
            }
        };

        let elapsed = start.elapsed().as_millis();
        let status = resp.status();
        if elapsed > 300 {
            tracing::warn!(
                url = %log_url,
                %status,
                elapsed_ms = elapsed,
                "Core API request took longer than threshold"
            );
        } else {
            tracing::debug!(
                url = %log_url,
                %status,
                elapsed_ms = elapsed,
                "Core API request completed"
            );
        }

        if !status.is_success() {
            return Err(EnvError::Fetch(http_cache::http_status_message(
                status.as_u16(),
            )));
        }

        let val: OUT = resp
            .json()
            .await
            .map_err(|error| EnvError::Fetch(error.without_url().to_string()))?;

        Ok(val)
    }
}

static DB: OnceLock<RwLock<Option<turso::Database>>> = OnceLock::new();
static DB_CONNECTION: LazyLock<AsyncMutex<Option<turso::Connection>>> =
    LazyLock::new(|| AsyncMutex::new(None));
static CREDENTIAL_STORE: OnceLock<Arc<dyn credential_store::CredentialStore>> = OnceLock::new();
static ACTIVE_PROFILE_ID: LazyLock<RwLock<String>> =
    LazyLock::new(|| RwLock::new("default".to_owned()));
const AUTH_VAULT_SENTINEL: &str = "__STREMIO_NATIVE_OS_VAULT__";

pub fn install_credential_store(store: Arc<dyn credential_store::CredentialStore>) {
    let _ = CREDENTIAL_STORE.set(store);
}

pub fn set_active_profile_scope(profile_id: impl Into<String>) {
    *ACTIVE_PROFILE_ID
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = profile_id.into();
}

pub async fn load_profile_scope(
    profile_id: &str,
) -> Result<Option<stremio_core::types::profile::Profile>, EnvError> {
    let mut conn = get_db_conn().await?;
    let mut rows = conn
        .query(
            "SELECT value FROM profile_core_storage WHERE profile_id = ? AND key = ?",
            (profile_id, PROFILE_STORAGE_KEY),
        )
        .await
        .map_err(|error| EnvError::StorageReadError(error.to_string()))?;
    let value = rows
        .next()
        .await
        .map_err(|error| EnvError::StorageReadError(error.to_string()))?
        .map(|row| row.get::<String>(0))
        .transpose()
        .map_err(|error| EnvError::StorageReadError(error.to_string()))?;
    drop(rows);
    let Some(value) = value else {
        return Ok(None);
    };
    let mut raw: serde_json::Value =
        serde_json::from_str(&value).map_err(|error| EnvError::Serde(error.to_string()))?;
    rehydrate_profile_from_vault(&mut conn, profile_id, &mut raw).await?;
    serde_json::from_value(raw)
        .map(Some)
        .map_err(|error| EnvError::Serde(error.to_string()))
}

fn active_profile_scope() -> String {
    ACTIVE_PROFILE_ID
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn credential_store() -> &'static Arc<dyn credential_store::CredentialStore> {
    CREDENTIAL_STORE.get_or_init(|| Arc::new(credential_store::PlatformCredentialStore::default()))
}

fn profile_auth_key(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
    value
        .as_object_mut()?
        .get_mut("auth")?
        .as_object_mut()?
        .get_mut("key")
}

fn credential_error(operation: &str, error: credential_store::CredentialError) -> EnvError {
    let message = match error {
        credential_store::CredentialError::Missing => "profile credential is missing",
        credential_store::CredentialError::Locked => "operating-system credential vault is locked",
        credential_store::CredentialError::Unavailable => {
            "operating-system credential vault is unavailable"
        }
        _ => "operating-system credential vault operation failed",
    };
    EnvError::Other(format!("{operation}: {message}"))
}

fn vault_reference(profile_id: &str) -> Result<credential_store::CredentialRef, EnvError> {
    credential_store::CredentialRef::stremio_auth(profile_id)
        .map_err(|error| credential_error("credential reference", error))
}

pub async fn delete_profile_credential(profile_id: &str) -> Result<(), EnvError> {
    let reference = vault_reference(profile_id)?;
    match credential_store().delete(&reference).await {
        Ok(()) | Err(credential_store::CredentialError::Missing) => Ok(()),
        Err(error) => Err(credential_error("delete profile credential", error)),
    }
}

async fn prepare_profile_for_storage(
    profile_id: &str,
    value: &mut serde_json::Value,
) -> Result<(), EnvError> {
    let reference = vault_reference(profile_id)?;
    match profile_auth_key(value) {
        Some(key) if key.as_str() == Some(AUTH_VAULT_SENTINEL) => Ok(()),
        Some(key) => {
            let secret =
                serde_json::to_vec(key).map_err(|error| EnvError::Serde(error.to_string()))?;
            credential_store()
                .put(
                    &reference,
                    credential_store::SecretKind::StremioAuth,
                    credential_store::SecretValue::new(secret),
                )
                .await
                .map_err(|error| credential_error("store profile credential", error))?;
            *key = serde_json::Value::String(AUTH_VAULT_SENTINEL.to_owned());
            Ok(())
        }
        None => credential_store()
            .delete(&reference)
            .await
            .map_err(|error| credential_error("delete profile credential", error)),
    }
}

async fn rehydrate_profile_from_vault(
    conn: &mut turso::Connection,
    profile_id: &str,
    raw: &mut serde_json::Value,
) -> Result<(), EnvError> {
    let Some(key) = profile_auth_key(raw) else {
        return Ok(());
    };
    let reference = vault_reference(profile_id)?;
    if key.as_str() == Some(AUTH_VAULT_SENTINEL) {
        let secret = credential_store()
            .get(&reference)
            .await
            .map_err(|error| credential_error("read profile credential", error))?;
        *key = serde_json::from_slice(secret.expose())
            .map_err(|error| EnvError::Serde(error.to_string()))?;
        return Ok(());
    }

    // One-time plaintext migration: write the native vault first, then replace
    // the SQLite value within a transaction before returning hydrated data.
    let plaintext = key.clone();
    let secret =
        serde_json::to_vec(&plaintext).map_err(|error| EnvError::Serde(error.to_string()))?;
    credential_store()
        .put(
            &reference,
            credential_store::SecretKind::StremioAuth,
            credential_store::SecretValue::new(secret),
        )
        .await
        .map_err(|error| credential_error("migrate profile credential", error))?;
    *key = serde_json::Value::String(AUTH_VAULT_SENTINEL.to_owned());
    let redacted =
        serde_json::to_string(raw).map_err(|error| EnvError::Serde(error.to_string()))?;
    let transaction = conn
        .transaction()
        .await
        .map_err(|error| EnvError::StorageWriteError(error.to_string()))?;
    transaction
        .execute(
            "UPDATE profile_core_storage SET value = ? WHERE profile_id = ? AND key = ?",
            (redacted.clone(), profile_id, PROFILE_STORAGE_KEY),
        )
        .await
        .map_err(|error| EnvError::StorageWriteError(error.to_string()))?;
    transaction
        .execute(
            "UPDATE core_storage SET value = ? WHERE key = ?",
            (redacted, PROFILE_STORAGE_KEY),
        )
        .await
        .map_err(|error| EnvError::StorageWriteError(error.to_string()))?;
    transaction
        .commit()
        .await
        .map_err(|error| EnvError::StorageWriteError(error.to_string()))?;
    if let Some(key) = profile_auth_key(raw) {
        *key = plaintext;
    }
    Ok(())
}

#[cfg(feature = "in-process")]
fn in_process_router() -> Result<axum::Router, EnvError> {
    if let Some(router) = IN_PROCESS_ROUTER.get() {
        return Ok(router.clone());
    }

    let app_state = {
        let guard = stream_server::GLOBAL_STATE
            .read()
            .map_err(|e| EnvError::Other(format!("Failed to read GLOBAL_STATE lock: {e}")))?;
        guard.clone().ok_or_else(|| {
            EnvError::Other("stream-server AppState is not initialized".to_owned())
        })?
    };
    let router = stream_server::build_router(app_state);
    let _ = IN_PROCESS_ROUTER.set(router);
    Ok(IN_PROCESS_ROUTER
        .get()
        .expect("in-process router was just initialized")
        .clone())
}

/// Returned when a database is installed after core storage has already
/// initialized its database handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DatabaseAlreadyInstalled;

impl std::fmt::Display for DatabaseAlreadyInstalled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("core database is already installed")
    }
}

impl std::error::Error for DatabaseAlreadyInstalled {}

/// Shares the application's Turso database and its internal connection pool
/// with the Stremio core storage environment.
pub fn install_database(database: turso::Database) -> Result<(), DatabaseAlreadyInstalled> {
    DB.set(RwLock::new(Some(database)))
        .map_err(|_| DatabaseAlreadyInstalled)
}

pub(crate) async fn get_db_conn() -> Result<AsyncMappedMutexGuard<'static, turso::Connection>, EnvError> {
    let mut guard = DB_CONNECTION.lock().await;
    if guard.is_none() {
        let db = DB.get().and_then(read_database_slot).ok_or_else(|| {
            EnvError::Other(
                "application database must be installed before core storage is used".to_owned(),
            )
        })?;
        let conn = db.connect().map_err(|e| EnvError::Other(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = FILE;
             PRAGMA cache_size = -2048;
             PRAGMA mmap_size = 0;
             PRAGMA busy_timeout = 5000;",
        )
        .await
        .map_err(|e| EnvError::Other(e.to_string()))?;
        *guard = Some(conn);
    }

    AsyncMutexGuard::try_map(guard, Option::as_mut)
        .map_err(|_| EnvError::Other("core storage database connection unavailable".to_owned()))
}

fn read_database_slot<T: Clone>(slot: &RwLock<Option<T>>) -> Option<T> {
    slot.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Prevents new core-storage database work and releases its retained handles.
pub async fn shutdown_database() {
    if let Some(database) = DB.get() {
        database
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
    if let Ok(mut guard) =
        tokio::time::timeout(std::time::Duration::from_millis(350), DB_CONNECTION.lock()).await
    {
        guard.take();
    }
}

/// Runs bounded age/LRU maintenance for the shared HTTP response cache.
pub async fn maintain_http_cache() -> Result<(), EnvError> {
    http_cache::maintain().await.map_err(EnvError::Other)
}

impl Env for DesktopEnv {
    fn fetch<IN, OUT>(request: Request<IN>) -> TryEnvFuture<OUT>
    where
        IN: Serialize + Send + 'static,
        for<'de> OUT: Deserialize<'de> + Send + 'static,
    {
        let is_local = loopback_authority_key(request.uri()).is_some();

        if is_local && cfg!(feature = "in-process") {
            Self::fetch_in_process(request).boxed()
        } else {
            Self::fetch_http(request).boxed()
        }
    }

    fn get_storage<T: for<'de> Deserialize<'de> + Send + 'static>(
        key: &str,
    ) -> TryEnvFuture<Option<T>> {
        let key = key.to_owned();
        async move {
            let mut conn = get_db_conn().await?;
            let profile_id = active_profile_scope();
            let mut rows = conn
                .query(
                    "SELECT value FROM profile_core_storage WHERE profile_id = ? AND key = ?",
                    (profile_id.as_str(), key.as_str()),
                )
                .await
                .map_err(|e| EnvError::StorageReadError(e.to_string()))?;

            let value_str = if let Some(row) = rows
                .next()
                .await
                .map_err(|e| EnvError::StorageReadError(e.to_string()))?
            {
                Some(
                    row.get::<String>(0)
                        .map_err(|e| EnvError::StorageReadError(e.to_string()))?,
                )
            } else {
                None
            };
            drop(rows);
            let Some(value_str) = value_str else {
                return Ok(None);
            };
            let mut json: serde_json::Value = serde_json::from_str(&value_str)
                .map_err(|error| EnvError::Serde(error.to_string()))?;
            if key == PROFILE_STORAGE_KEY {
                rehydrate_profile_from_vault(&mut conn, &profile_id, &mut json).await?;
            }
            serde_json::from_value(json)
                .map(Some)
                .map_err(|error| EnvError::Serde(error.to_string()))
        }
        .boxed()
    }

    fn set_storage<T: Serialize>(key: &str, value: Option<&T>) -> TryEnvFuture<()> {
        let key = key.to_owned();
        let value_json = match value {
            Some(v) => match serde_json::to_value(v) {
                Ok(value) => Some(value),
                Err(e) => return future::ready(Err(EnvError::Serde(e.to_string()))).boxed(),
            },
            None => None,
        };
        async move {
            let profile_id = active_profile_scope();
            if key == PROFILE_STORAGE_KEY && value_json.is_none() {
                let reference = vault_reference(&profile_id)?;
                credential_store()
                    .delete(&reference)
                    .await
                    .map_err(|error| credential_error("delete profile credential", error))?;
            }
            let prepared_val = if let Some(mut value) = value_json {
                if key == PROFILE_STORAGE_KEY {
                    prepare_profile_for_storage(&profile_id, &mut value).await?;
                }
                Some(
                    serde_json::to_string(&value)
                        .map_err(|error| EnvError::Serde(error.to_string()))?,
                )
            } else {
                None
            };
            let conn = get_db_conn().await?;
            if let Some(val) = prepared_val {
                conn.execute(
                    "INSERT INTO profile_core_storage (profile_id, key, value) VALUES (?, ?, ?)
                     ON CONFLICT(profile_id, key) DO UPDATE SET value = excluded.value",
                    (profile_id, key, val),
                )
                .await
                .map_err(|e| EnvError::StorageWriteError(e.to_string()))?;
            } else {
                conn.execute(
                    "DELETE FROM profile_core_storage WHERE profile_id = ? AND key = ?",
                    (profile_id, key),
                )
                .await
                .map_err(|e| EnvError::StorageWriteError(e.to_string()))?;
            }
            Ok(())
        }
        .boxed()
    }

    fn exec_concurrent<F: Future<Output = ()> + Send + 'static>(future: F) {
        spawn_on_runtime(future);
    }

    fn exec_sequential<F: Future<Output = ()> + Send + 'static>(future: F) {
        let future: SequentialFuture = Box::pin(future);
        match sequential_executor() {
            Some(sender) => {
                if let Err(future) = submit_sequential(sender, future) {
                    tracing::error!(
                        "sequential core executor stopped; scheduling the pending effect directly"
                    );
                    spawn_on_runtime(future);
                }
            }
            None => {
                tracing::error!(
                    "cannot schedule sequential core future because no Tokio runtime is registered"
                );
            }
        }
    }

    fn now() -> DateTime<Utc> {
        Utc::now()
    }

    fn flush_analytics() -> EnvFuture<'static, ()> {
        future::ready(()).boxed()
    }

    fn analytics_context(
        _ctx: &Ctx,
        _streaming_server: &StreamingServer,
        _path: &str,
    ) -> serde_json::Value {
        serde_json::Value::Null
    }

    #[cfg(debug_assertions)]
    fn log(message: String) {
        tracing::info!("{}", message);
    }
}

#[cfg(test)]
mod tests {
    use super::{SequentialFuture, run_sequential, sanitized_url_for_log, submit_sequential};
    use std::{
        sync::{Arc, Mutex, mpsc},
        time::Duration,
    };

    #[tokio::test]
    async fn sequential_executor_awaits_each_effect_in_submission_order() {
        let (sender, receiver) = mpsc::sync_channel::<SequentialFuture>(2);
        let order = Arc::new(Mutex::new(Vec::new()));
        let handle = tokio::runtime::Handle::current();
        let worker = std::thread::spawn(move || run_sequential(&handle, receiver));

        let first_order = order.clone();
        assert!(
            sender
                .send(Box::pin(async move {
                    tokio::task::yield_now().await;
                    first_order.lock().unwrap().push(1);
                }))
                .is_ok()
        );
        let second_order = order.clone();
        assert!(
            sender
                .send(Box::pin(async move {
                    second_order.lock().unwrap().push(2);
                }))
                .is_ok()
        );
        drop(sender);

        worker.join().unwrap();
        assert_eq!(*order.lock().unwrap(), vec![1, 2]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bounded_executor_blocks_the_third_producer_without_dropping_work() {
        let (sender, receiver) = mpsc::sync_channel::<SequentialFuture>(1);
        let handle = tokio::runtime::Handle::current();
        let worker = std::thread::spawn(move || run_sequential(&handle, receiver));
        let (started_sender, started_receiver) = mpsc::sync_channel(0);
        let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
        assert!(
            sender
                .send(Box::pin(async move {
                    started_sender.send(()).expect("started receiver");
                    release_receiver.await.expect("release");
                }))
                .is_ok()
        );
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("first effect started");
        assert!(sender.send(Box::pin(async {})).is_ok());

        let third_sender = sender.clone();
        let (submitted_sender, submitted_receiver) = mpsc::sync_channel(0);
        let producer = std::thread::spawn(move || {
            assert!(submit_sequential(&third_sender, Box::pin(async {})).is_ok());
            submitted_sender.send(()).expect("submission receiver");
        });

        assert!(
            submitted_receiver
                .recv_timeout(Duration::from_millis(50))
                .is_err()
        );
        release_sender.send(()).expect("release worker");
        submitted_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("producer unblocked");
        producer.join().expect("producer");
        drop(sender);
        worker.join().expect("worker");
    }

    #[tokio::test]
    async fn stopped_worker_returns_the_effect_for_direct_runtime_fallback() {
        let (sender, receiver) = mpsc::sync_channel::<SequentialFuture>(1);
        drop(receiver);
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_in_future = ran.clone();
        let future = submit_sequential(
            &sender,
            Box::pin(async move {
                ran_in_future.store(true, std::sync::atomic::Ordering::SeqCst);
            }),
        )
        .expect_err("disconnected worker");

        future.await;
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn logged_urls_hide_credentials_paths_and_queries() {
        let logged = sanitized_url_for_log(
            "https://user:secret@example.com/addon/token/manifest.json?auth=private",
        );

        assert_eq!(logged, "https://example.com/<redacted>");
        assert!(!logged.contains("secret") && !logged.contains("private"));
    }

    #[test]
    fn invalid_logged_urls_do_not_echo_input() {
        assert_eq!(
            sanitized_url_for_log("definitely not a URL"),
            "<invalid-url>"
        );
    }

    #[tokio::test]
    async fn loopback_breaker_fails_fast_and_resets_on_local_server_available() {
        use super::{DesktopEnv, set_local_server_available};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let address = listener.local_addr().expect("local address");
        drop(listener);

        set_local_server_available(true);
        let url = format!("http://{address}/manifest.json");
        let request = || {
            http::Request::get(&url)
                .body(())
                .expect("valid test request")
        };

        let first: Result<serde_json::Value, _> =
            DesktopEnv::fetch_http::<(), serde_json::Value>(request()).await;
        assert!(first.is_err(), "closed loopback port must fail");

        let start = std::time::Instant::now();
        let second: Result<serde_json::Value, _> =
            DesktopEnv::fetch_http::<(), serde_json::Value>(request()).await;
        let elapsed = start.elapsed();
        assert!(second.is_err(), "open circuit must still fail");
        assert!(
            elapsed < Duration::from_millis(50),
            "negative circuit breaker should fail fast, took {elapsed:?}"
        );

        set_local_server_available(true);
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .expect("rebind test port");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer).await;
            let body = r#"{"id":"org.example.reset-test"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });

        let third: serde_json::Value =
            DesktopEnv::fetch_http::<(), serde_json::Value>(request())
                .await
                .expect("resetting the breaker permits a fresh request");
        assert_eq!(
            third.get("id").and_then(serde_json::Value::as_str),
            Some("org.example.reset-test")
        );
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn non_success_http_status_is_reported_before_json_decoding() {
        use super::DesktopEnv;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test server");
        let address = listener.local_addr().expect("local address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer).await;
            let body = "<html>503 Service Unavailable</html>";
            let response = format!(
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });

        let url = format!("http://{address}/manifest.json");
        let result: Result<serde_json::Value, _> = DesktopEnv::fetch_http::<(), serde_json::Value>(
            http::Request::get(&url)
                .body(())
                .expect("valid test request"),
        )
        .await;
        let error = result.expect_err("non-success status must fail");
        let message = error.to_string();
        assert!(
            message.contains("HTTP 503"),
            "expected clear status error, got: {message}"
        );
        assert!(
            !message.contains("expected value"),
            "must not decode error HTML as JSON: {message}"
        );
        server.await.expect("server task");
    }
}
