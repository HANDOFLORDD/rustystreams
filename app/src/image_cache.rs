use futures::StreamExt;
use moka::sync::Cache;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::{HashSet, VecDeque},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::Semaphore;
use url::Url;

type ImageEntry = SharedPixelBuffer<Rgba8Pixel>;

/// Size class a decoded image is prepared for.
///
/// Posters, episode thumbnails, logos and avatars are only ever shown in small
/// UI cards; decoding them at their source resolution (frequently 2000×3000)
/// and holding that RGBA buffer in the texture cache wastes tens of megabytes.
/// Backdrops are shown full-width but never need more than a 720p class on a
/// desktop window.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ImageVariant {
    Poster,
    Backdrop,
    SpoilerBlur,
}

impl ImageVariant {
    const fn max_width(self) -> u32 {
        match self {
            Self::Poster | Self::SpoilerBlur => 320,
            Self::Backdrop => 1280,
        }
    }

    const fn max_height(self) -> u32 {
        match self {
            Self::Poster | Self::SpoilerBlur => 480,
            Self::Backdrop => 720,
        }
    }
}

/// Decoded-image cache key: source URL plus the size class it was decoded for.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ImageKey {
    pub url: String,
    pub variant: ImageVariant,
}

impl ImageKey {
    pub fn poster(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            variant: ImageVariant::Poster,
        }
    }

    pub fn backdrop(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            variant: ImageVariant::Backdrop,
        }
    }

    pub fn spoiler_blur(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            variant: ImageVariant::SpoilerBlur,
        }
    }
}

type RefreshFn = Arc<dyn Fn(Vec<ImageKey>) + Send + Sync>;

#[derive(Clone)]
enum DownloadState {
    InProgress,
    Failed { attempts: u32, retry_at: Instant },
}

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static IMAGE_CACHE: OnceLock<Cache<ImageKey, ImageEntry>> = OnceLock::new();
static REQUIRED_IMAGE_CACHE: OnceLock<Cache<ImageKey, ImageEntry>> = OnceLock::new();
static DOWNLOAD_STATE: OnceLock<Cache<ImageKey, DownloadState>> = OnceLock::new();
static FETCH_QUEUE: OnceLock<Mutex<FetchQueue>> = OnceLock::new();
static NETWORK_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static DISK_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static DECODE_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static REFRESH_CALLBACK: OnceLock<RefreshFn> = OnceLock::new();
static REFRESH_URLS: OnceLock<Mutex<HashSet<ImageKey>>> = OnceLock::new();
static READY_CACHE_DIRS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);
static MAINTENANCE_STARTED: AtomicBool = AtomicBool::new(false);

/// Base decoded-image cache (6 MiB) plus a short-lived working set (6 MiB)
/// for the images the current screen is actually using. Together they cap the
/// decoded RGBA textures held in RAM at 12 MiB (and therefore also the GPU
/// textures Slint derives from them). A 320×480 poster is ~600 KiB and a
/// 1280×720 backdrop is ~3.5 MiB, so 12 MiB still covers a full visible row
/// plus the active details hero without pop-in.
const MEMORY_CAPACITY_BYTES: u64 = 6 * 1024 * 1024;
const REQUIRED_IMAGE_CAPACITY_BYTES: u64 = 6 * 1024 * 1024;
const REQUIRED_IMAGE_IDLE_TTL: Duration = Duration::from_secs(45);
const DISK_CAPACITY_BYTES: u64 = 1536 * 1024 * 1024;
const DISK_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Per-image decoder allocation ceiling (compressed source, decoded bitmap and
/// resize scratch combined). Prevents a decompression bomb from spiking RAM by
/// hundreds of megabytes while still fitting an 8K 8-bit RGBA image.
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CONCURRENT_DOWNLOADS: usize = 8;
const MAX_CONCURRENT_DISK_READS: usize = 4;
/// Oversized art decodes at full source resolution before being downscaled;
/// two concurrent decoders bound the transient decode spike while keeping
/// visible cards filling in quickly.
const MAX_CONCURRENT_DECODES: usize = 2;
/// Matches [`MAX_CONCURRENT_DOWNLOADS`]: extra fetch tasks would only park on
/// the network semaphore while retaining their queued keys and buffers.
const MAX_FETCH_WORKERS: usize = 8;
const MAX_RETRY_ATTEMPTS: u32 = 3;
/// Bound for negative-result bookkeeping (failed URLs waiting for backoff).
const DOWNLOAD_STATE_CAPACITY: u64 = 4_096;

struct FetchJob {
    key: ImageKey,
    previous_attempts: u32,
}

#[derive(Default)]
struct FetchQueue {
    jobs: VecDeque<FetchJob>,
    active_workers: usize,
}

pub fn set_refresh_callback(f: impl Fn(Vec<ImageKey>) + Send + Sync + 'static) {
    let _ = REFRESH_CALLBACK.set(Arc::new(f));
}

pub fn get_poster_image(
    url: &Option<Url>,
    _ui_weak: &slint::Weak<crate::MainWindow>,
) -> slint::Image {
    get_poster_image_ref(url.as_ref(), _ui_weak)
}

/// Returns either a crisp episode thumbnail or a smoothly Gaussian-blurred
/// spoiler-safe copy (`ImageVariant::SpoilerBlur`) without flashing unblurred
/// frames on screen.
pub fn get_episode_thumbnail(
    url: &Option<Url>,
    blur_spoiler: bool,
    ui_weak: &slint::Weak<crate::MainWindow>,
) -> slint::Image {
    if blur_spoiler {
        let Some(url) = url else {
            return slint::Image::default();
        };
        get_image(ImageKey::spoiler_blur(url.as_str()), true)
    } else {
        get_poster_image(url, ui_weak)
    }
}

#[cfg_attr(feature = "profiling", hotpath::measure)]
pub fn get_poster_image_ref(
    url: Option<&Url>,
    _ui_weak: &slint::Weak<crate::MainWindow>,
) -> slint::Image {
    let Some(url) = url else {
        return slint::Image::default();
    };

    get_image(ImageKey::poster(url.as_str()), true)
}

/// Returns a downscaled backdrop-class image for the full-width details hero.
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub fn get_backdrop_image_ref(
    url: Option<&Url>,
    _ui_weak: &slint::Weak<crate::MainWindow>,
) -> slint::Image {
    let Some(url) = url else {
        return slint::Image::default();
    };

    get_image(ImageKey::backdrop(url.as_str()), true)
}

/// Drops all decoded RGBA buffers from both in-memory image caches (disk cache
/// stays warm for instant reload). Called when entering fullscreen video
/// playback or minimizing to tray so unused poster bitmaps don't linger in RAM.
///
/// Also releases the secondary in-memory bookkeeping that would otherwise stay
/// allocated for the rest of the session: failed-download backoff entries are
/// evicted (in-flight markers are kept so an active fetch is never duplicated),
/// and the fetch queue and pending-refresh set shrink their backing allocations.
pub fn clear_memory_caches() {
    if let Some(cache) = REQUIRED_IMAGE_CACHE.get() {
        cache.invalidate_all();
        cache.run_pending_tasks();
    }
    if let Some(cache) = IMAGE_CACHE.get() {
        cache.invalidate_all();
        cache.run_pending_tasks();
    }
    if let Some(state) = DOWNLOAD_STATE.get() {
        trim_download_state(state);
    }
    if let Some(queue) = FETCH_QUEUE.get() {
        let mut queue = queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.jobs.shrink_to_fit();
    }
    if let Some(urls) = REFRESH_URLS.get() {
        urls.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shrink_to_fit();
    }
}

/// Drops failed/backoff entries from the download-state cache and flushes
/// moka's pending maintenance so their keys are freed immediately. Entries
/// marked [`DownloadState::InProgress`] are kept because an active fetch still
/// relies on them to suppress duplicate requests.
fn trim_download_state(state: &Cache<ImageKey, DownloadState>) {
    let stale: Vec<ImageKey> = state
        .iter()
        .filter_map(|(key, value)| match value {
            DownloadState::InProgress => None,
            DownloadState::Failed { .. } => Some(key.as_ref().clone()),
        })
        .collect();
    for key in stale {
        state.invalidate(&key);
    }
    state.run_pending_tasks();
}

/// Drops the decoded backdrop copy of `url` from both memory caches. Called
/// when the details page is left so off-screen hero art does not linger.
pub fn release_backdrop(url: &str) {
    if url.is_empty() {
        return;
    }
    let key = ImageKey::backdrop(url);
    if let Some(cache) = IMAGE_CACHE.get() {
        cache.invalidate(&key);
    }
    if let Some(cache) = REQUIRED_IMAGE_CACHE.get() {
        cache.invalidate(&key);
    }
    if let Some(cache) = DOWNLOAD_STATE.get() {
        cache.invalidate(&key);
    }
}

/// Returns an already-decoded image without initiating I/O. This is used while
/// building virtualized models; the visible Slint delegates request misses.
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub fn get_cached_image(url: &Option<Url>) -> slint::Image {
    let Some(url) = url else {
        return slint::Image::default();
    };

    get_image(ImageKey::poster(url.as_str()), false)
}

/// Read-only lookup of an already-decoded image for `key` (no I/O).
pub fn get_cached(key: &ImageKey) -> slint::Image {
    get_image(key.clone(), false)
}

pub fn get_cached_image_url(url: &str) -> slint::Image {
    if url.is_empty() {
        slint::Image::default()
    } else {
        get_image(ImageKey::poster(url), false)
    }
}

pub fn request_image(url: &str) {
    if !url.is_empty() {
        let _ = get_image(ImageKey::poster(url), true);
    }
}

fn get_image(key: ImageKey, request_on_miss: bool) -> slint::Image {
    if let Some(buffer) = required_image_cache().get(&key) {
        crate::performance::counters().record_image_memory_hit();
        return slint::Image::from_rgba8(buffer);
    }
    if let Some(buffer) = image_cache().get(&key) {
        crate::performance::counters().record_image_memory_hit();
        if request_on_miss {
            required_image_cache().insert(key.clone(), buffer.clone());
        }
        return slint::Image::from_rgba8(buffer);
    }

    // Fast zero-I/O path: if the crisp Poster variant is already decoded in RAM,
    // blur it directly in memory (~0.3ms) so toggling Spoiler Blur is instant!
    if key.variant == ImageVariant::SpoilerBlur {
        let poster_key = ImageKey::poster(key.url.as_str());
        if let Some(poster_buf) = required_image_cache()
            .get(&poster_key)
            .or_else(|| image_cache().get(&poster_key))
        {
            let blurred = blur_pixel_buffer(&poster_buf, 12);
            image_cache().insert(key.clone(), blurred.clone());
            if request_on_miss {
                required_image_cache().insert(key, blurred.clone());
            }
            return slint::Image::from_rgba8(blurred);
        }
    }

    if request_on_miss {
        schedule_fetch(key);
    }

    slint::Image::default()
}

/// Holds the currently requested decoded working set. It starts empty and
/// grows beyond the 16 MiB base cache only while images continue to be used.
fn required_image_cache() -> &'static Cache<ImageKey, ImageEntry> {
    REQUIRED_IMAGE_CACHE.get_or_init(|| {
        Cache::builder()
            .max_capacity(REQUIRED_IMAGE_CAPACITY_BYTES)
            .weigher(|_key: &ImageKey, value: &ImageEntry| {
                value
                    .width()
                    .saturating_mul(value.height())
                    .saturating_mul(4)
            })
            .time_to_idle(REQUIRED_IMAGE_IDLE_TTL)
            .build()
    })
}

fn image_cache() -> &'static Cache<ImageKey, ImageEntry> {
    IMAGE_CACHE.get_or_init(|| {
        Cache::builder()
            .max_capacity(MEMORY_CAPACITY_BYTES)
            .weigher(|_key: &ImageKey, value: &ImageEntry| {
                value
                    .width()
                    .saturating_mul(value.height())
                    .saturating_mul(4)
            })
            .time_to_idle(Duration::from_secs(10 * 60))
            .build()
    })
}

fn download_state() -> &'static Cache<ImageKey, DownloadState> {
    DOWNLOAD_STATE.get_or_init(|| {
        Cache::builder()
            .max_capacity(DOWNLOAD_STATE_CAPACITY)
            .time_to_idle(Duration::from_secs(30 * 60))
            .build()
    })
}

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Origin",
            "https://app.strem.io".parse().expect("valid Origin"),
        );
        headers.insert(
            "Referer",
            "https://app.strem.io/".parse().expect("valid Referer"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            "image/avif,image/webp,image/apng,image/*,*/*;q=0.8"
                .parse()
                .expect("valid Accept"),
        );

        reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
            .default_headers(headers)
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(8))
            // Keep at most two warm keep-alive sockets per CDN shard and drop
            // them quickly when browsing pauses: each idle TLS connection holds
            // read/write buffers and a socket that a lean app has no use for.
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default()
    })
}

fn network_semaphore() -> &'static Arc<Semaphore> {
    NETWORK_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS)))
}

fn disk_semaphore() -> &'static Arc<Semaphore> {
    DISK_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_DISK_READS)))
}

fn decode_semaphore() -> &'static Arc<Semaphore> {
    DECODE_SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_DECODES)))
}

fn schedule_fetch(key: ImageKey) {
    let now = Instant::now();
    let previous_attempts = match download_state().get(&key) {
        Some(DownloadState::InProgress) => return,
        Some(DownloadState::Failed { retry_at, .. }) if retry_at > now => return,
        Some(DownloadState::Failed { attempts, .. }) => attempts,
        None => 0,
    };

    download_state().insert(key.clone(), DownloadState::InProgress);
    start_disk_maintenance_once();

    let workers_to_start = {
        let mut queue = fetch_queue()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.jobs.push_back(FetchJob {
            key,
            previous_attempts,
        });
        let available_workers = MAX_FETCH_WORKERS.saturating_sub(queue.active_workers);
        let workers_to_start = available_workers.min(queue.jobs.len());
        queue.active_workers += workers_to_start;
        workers_to_start
    };
    for _ in 0..workers_to_start {
        tokio::spawn(fetch_worker());
    }
}

fn fetch_queue() -> &'static Mutex<FetchQueue> {
    FETCH_QUEUE.get_or_init(|| Mutex::new(FetchQueue::default()))
}

async fn fetch_worker() {
    loop {
        let job = {
            let mut queue = fetch_queue()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match queue.jobs.pop_front() {
                Some(job) => job,
                None => {
                    queue.active_workers = queue.active_workers.saturating_sub(1);
                    return;
                }
            }
        };
        process_fetch(job).await;
    }
}

async fn process_fetch(job: FetchJob) {
    let result = match load_from_disk(&job.key).await {
        Some(buffer) => {
            crate::performance::counters().record_image_disk_hit();
            Ok(buffer)
        }
        None => download_and_cache(&job.key).await,
    };

    match result {
        Ok(buffer) => {
            required_image_cache().insert(job.key.clone(), buffer.clone());
            image_cache().insert(job.key.clone(), buffer);
            download_state().invalidate(&job.key);
            notify_ui_refresh(job.key);
        }
        Err(error) => {
            crate::performance::counters().record_image_failure();
            let attempts = job.previous_attempts.saturating_add(1);
            let backoff_seconds = 2_u64.saturating_pow(attempts.min(6)).max(2);
            download_state().insert(
                job.key.clone(),
                DownloadState::Failed {
                    attempts,
                    retry_at: Instant::now() + Duration::from_secs(backoff_seconds),
                },
            );
            tracing::warn!(
                url = %sanitized_url_for_log(&job.key.url),
                variant = ?job.key.variant,
                %error,
                attempts,
                "image request failed"
            );
        }
    }
}

fn sanitized_url_for_log(raw: &str) -> String {
    url::Url::parse(raw)
        .map(|parsed| format!("{}/<redacted>", parsed.origin().ascii_serialization()))
        .unwrap_or_else(|_| "<invalid-url>".to_owned())
}

#[tracing::instrument(skip_all)]
async fn load_from_disk(key: &ImageKey) -> Option<ImageEntry> {
    let _permit = disk_semaphore().clone().acquire_owned().await.ok()?;
    let path = cache_path(&key.url);
    let bytes = tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::open(&path).ok()?;
        let metadata = file.metadata().ok()?;
        let age = metadata.modified().ok()?.elapsed().ok()?;
        if age > DISK_TTL || metadata.len() > MAX_RESPONSE_BYTES as u64 {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return None;
        }
        let length = usize::try_from(metadata.len()).ok()?;
        let mut bytes = Vec::with_capacity(length);
        file.read_to_end(&mut bytes).ok()?;
        Some(bytes)
    })
    .await
    .ok()
    .flatten()?;

    let variant = key.variant;
    decode(bytes, variant)
        .await
        .ok()
        .map(|(decoded, _bytes)| decoded)
}

#[tracing::instrument(skip_all)]
async fn download_and_cache(key: &ImageKey) -> Result<ImageEntry, String> {
    let url = &key.url;
    let variant = key.variant;
    let _permit = network_semaphore()
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "image network queue closed".to_owned())?;
    let bytes = download_with_retry(url).await?;
    crate::performance::counters().record_image_download();

    let (decoded, bytes) = decode(bytes, variant).await?;
    let path = cache_path(url);
    match tokio::task::spawn_blocking(move || write_cache_file(&path, &bytes)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "image cache write failed"),
        Err(error) => tracing::warn!(%error, "image cache writer stopped"),
    }
    Ok(decoded)
}

async fn download_with_retry(url: &str) -> Result<Vec<u8>, String> {
    let mut last_error = "request was not attempted".to_owned();

    for attempt in 0..MAX_RETRY_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250 * 2_u64.pow(attempt - 1))).await;
        }

        let response = match client().get(url).send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = error.without_url().to_string();
                continue;
            }
        };

        if !response.status().is_success() {
            last_error = format!("HTTP {}", response.status());
            if response.status().is_client_error() {
                break;
            }
            continue;
        }

        if response
            .content_length()
            .is_some_and(|size| size > MAX_RESPONSE_BYTES as u64)
        {
            return Err(format!("image exceeds {MAX_RESPONSE_BYTES} byte limit"));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if content_type.contains("text/html") || content_type.contains("svg") {
            return Err(format!("unsupported image content type: {content_type}"));
        }

        let mut body = Vec::with_capacity(response.content_length().unwrap_or(0) as usize);
        let mut stream = response.bytes_stream();
        let mut failed = None;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) if body.len().saturating_add(chunk.len()) <= MAX_RESPONSE_BYTES => {
                    body.extend_from_slice(&chunk);
                }
                Ok(_) => {
                    failed = Some(format!("image exceeds {MAX_RESPONSE_BYTES} byte limit"));
                    break;
                }
                Err(error) => {
                    failed = Some(error.without_url().to_string());
                    break;
                }
            }
        }
        if let Some(error) = failed {
            last_error = error;
            continue;
        }
        if !body.is_empty() {
            return Ok(body);
        }
        last_error = "empty image response".to_owned();
    }

    Err(last_error)
}

#[tracing::instrument(skip_all, fields(size = bytes.len()))]
async fn decode(
    bytes: Vec<u8>,
    variant: ImageVariant,
) -> Result<(ImageEntry, Vec<u8>), String> {
    let _permit = decode_semaphore()
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "image decode queue closed".to_owned())?;
    tokio::task::spawn_blocking(move || {
        let decoded = decode_image(&bytes, variant)?;
        Ok((decoded, bytes))
    })
    .await
    .map_err(|error| format!("image decoder stopped: {error}"))?
}

fn decode_image(bytes: &[u8], variant: ImageVariant) -> Result<ImageEntry, String> {
    let decoded = decode_image_raw(bytes, variant)?;
    if variant == ImageVariant::SpoilerBlur {
        Ok(blur_pixel_buffer(&decoded, 12))
    } else {
        Ok(decoded)
    }
}

/// Fast 3-pass separable box-blur (smooth Gaussian approximation) on small
/// decoded RGBA thumbnails. Runs in ~0.3ms on <=320px frames with zero extra
/// allocations outside two flat ping-pong buffers.
pub(crate) fn blur_pixel_buffer(
    src: &SharedPixelBuffer<Rgba8Pixel>,
    radius: usize,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let width = src.width() as usize;
    let height = src.height() as usize;
    if width <= 1 || height <= 1 || radius == 0 {
        return src.clone();
    }

    // Scale radius slightly with thumbnail size so tiny & wide thumbs blur evenly.
    let eff_radius = radius.min(width.max(height) / 2).max(1);
    let mut buf_a = src.as_bytes().to_vec();
    let mut buf_b = vec![0u8; buf_a.len()];

    for _ in 0..3 {
        box_blur_horizontal(&buf_a, &mut buf_b, width, height, eff_radius);
        box_blur_vertical(&buf_b, &mut buf_a, width, height, eff_radius);
    }

    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&buf_a, src.width(), src.height())
}

fn box_blur_horizontal(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    let diameter = (radius * 2 + 1) as u32;
    let max_x = width - 1;
    for y in 0..height {
        let row = y * width * 4;
        let mut sums = [0u32; 4];
        for k in -(radius as isize)..=(radius as isize) {
            let sx = k.clamp(0, max_x as isize) as usize;
            let idx = row + sx * 4;
            for c in 0..4 {
                sums[c] += u32::from(src[idx + c]);
            }
        }
        for x in 0..width {
            let out = row + x * 4;
            for c in 0..4 {
                dst[out + c] = (sums[c] / diameter) as u8;
            }
            let remove_x = x.saturating_sub(radius);
            let add_x = (x + radius + 1).min(max_x);
            let rem_idx = row + remove_x * 4;
            let add_idx = row + add_x * 4;
            for c in 0..4 {
                sums[c] = sums[c] + u32::from(src[add_idx + c]) - u32::from(src[rem_idx + c]);
            }
        }
    }
}

fn box_blur_vertical(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    let diameter = (radius * 2 + 1) as u32;
    let max_y = height - 1;
    let stride = width * 4;
    for x in 0..width {
        let col = x * 4;
        let mut sums = [0u32; 4];
        for k in -(radius as isize)..=(radius as isize) {
            let sy = k.clamp(0, max_y as isize) as usize;
            let idx = sy * stride + col;
            for c in 0..4 {
                sums[c] += u32::from(src[idx + c]);
            }
        }
        for y in 0..height {
            let out = y * stride + col;
            for c in 0..4 {
                dst[out + c] = (sums[c] / diameter) as u8;
            }
            let remove_y = y.saturating_sub(radius);
            let add_y = (y + radius + 1).min(max_y);
            let rem_idx = remove_y * stride + col;
            let add_idx = add_y * stride + col;
            for c in 0..4 {
                sums[c] = sums[c] + u32::from(src[add_idx + c]) - u32::from(src[rem_idx + c]);
            }
        }
    }
}

/// Creates an image reader with a bounded decoder allocation budget so a
/// hostile or malformed poster cannot balloon transient RAM with a
/// decompression bomb.
fn bounded_image_reader(bytes: &[u8]) -> Result<image::ImageReader<Cursor<&[u8]>>, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    Ok(reader)
}

fn decode_image_raw(bytes: &[u8], variant: ImageVariant) -> Result<ImageEntry, String> {
    use image::ImageDecoder as _;

    let decoder = bounded_image_reader(bytes)?
        .into_decoder()
        .map_err(|error| error.to_string())?;
    let (width, height) = decoder.dimensions();
    let (max_width, max_height) = (variant.max_width(), variant.max_height());

    // Decode images that already fit their display size class straight into
    // Slint's backing allocation instead of building an intermediate
    // `DynamicImage` and copying out of it.
    if width <= max_width && height <= max_height {
        match decoder.color_type() {
            image::ColorType::Rgba8 => {
                let mut decoded = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                decoder
                    .read_image(decoded.make_mut_bytes())
                    .map_err(|error| error.to_string())?;
                return Ok(decoded);
            }
            // Opaque art — the common case, including lossy WebP/JPEG posters —
            // decodes as RGB. Read it into a tight RGB buffer and widen to RGBA in
            // one pass, avoiding the generic decode path's alpha-conversion and its
            // extra full-image copy.
            image::ColorType::Rgb8 => {
                let mut rgb = vec![0u8; width as usize * height as usize * 3];
                decoder
                    .read_image(&mut rgb)
                    .map_err(|error| error.to_string())?;
                let mut decoded = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
                let (rgb_pixels, rgb_remainder) = rgb.as_chunks::<3>();
                debug_assert!(rgb_remainder.is_empty());
                let (rgba_pixels, rgba_remainder) = decoded.make_mut_bytes().as_chunks_mut::<4>();
                debug_assert!(rgba_remainder.is_empty());
                for (src, dst) in rgb_pixels.iter().zip(rgba_pixels) {
                    dst[..3].copy_from_slice(src);
                    dst[3] = 255;
                }
                return Ok(decoded);
            }
            _ => {}
        }
    }

    // Oversized source: decode, then downscale to fit the display size class
    // (aspect ratio preserved) before the image ever reaches a Skia texture or
    // an in-memory cache.
    let image = bounded_image_reader(bytes)?
        .decode()
        .map_err(|error| error.to_string())?;
    let image = if image.width() > max_width || image.height() > max_height {
        image.resize(
            max_width,
            max_height,
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    let rgba = image.into_rgba8();
    Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
    ))
}

fn cache_root() -> PathBuf {
    crate::paths::get().image_cache().to_path_buf()
}

pub fn cache_path(url: &str) -> PathBuf {
    let hash = blake3::hash(url.as_bytes()).to_hex();
    cache_root().join(&hash[..2]).join(format!("{hash}.jpg"))
}

fn cover_art_path(url: &str) -> PathBuf {
    let hash = blake3::hash(url.as_bytes()).to_hex();
    // Share the sharded poster directory so disk maintenance prunes these too.
    cache_root()
        .join(&hash[..2])
        .join(format!("{hash}.smtc.png"))
}

/// Returns an already-generated OS-media-controls cover for `url`, if present.
/// Cheap synchronous existence check for the fast path.
pub fn cover_art_cached(url: &str) -> Option<PathBuf> {
    let path = cover_art_path(url);
    path.exists().then_some(path)
}

/// Produces a cover image for `url` in a format the OS media controls can always
/// decode, returning its path.
///
/// Posters are cached in whatever the server sent — often WebP or AVIF, which
/// Windows SMTC (decoding thumbnails through WIC) cannot render without optional
/// codecs. This decodes the poster and re-encodes it as PNG in the shared cache.
/// Returns `None` if the image cannot be fetched or decoded.
pub async fn cover_art_file(url: String) -> Option<PathBuf> {
    let png_path = cover_art_path(&url);
    if png_path.exists() {
        return Some(png_path);
    }

    // Reuse the poster bytes already on disk when possible; otherwise fetch them.
    let source = match read_file_bytes(cache_path(&url)).await {
        Some(bytes) => bytes,
        None => download_with_retry(&url).await.ok()?,
    };

    let output = png_path.clone();
    tokio::task::spawn_blocking(move || -> Option<()> {
        use image::ImageEncoder as _;
        let decoded = decode_image(&source, ImageVariant::Poster).ok()?;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                decoded.as_bytes(),
                decoded.width(),
                decoded.height(),
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
        write_cache_file(&output, &png).ok()
    })
    .await
    .ok()
    .flatten()?;

    Some(png_path)
}

async fn read_file_bytes(path: PathBuf) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || std::fs::read(&path).ok())
        .await
        .ok()
        .flatten()
}

fn write_cache_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    ensure_cache_dir(parent)?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(_error) if path.exists() => {
            let _ = std::fs::remove_file(temporary);
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_file(temporary);
            Err(error)
        }
    }
}

fn ensure_cache_dir(path: &Path) -> std::io::Result<()> {
    let ready_dirs = READY_CACHE_DIRS.get_or_init(|| Mutex::new(HashSet::new()));
    if ready_dirs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(path)
    {
        return Ok(());
    }

    std::fs::create_dir_all(path)?;
    ready_dirs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(path.to_owned());
    Ok(())
}

fn start_disk_maintenance_once() {
    if MAINTENANCE_STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    tokio::task::spawn_blocking(|| {
        if let Err(error) = maintain_disk_cache() {
            tracing::warn!(%error, "image cache maintenance failed");
        }
    });
}

fn maintain_disk_cache() -> std::io::Result<()> {
    let root = cache_root();
    std::fs::create_dir_all(&root)?;
    let mut files = Vec::new();
    let now = SystemTime::now();

    for shard in std::fs::read_dir(&root)?.flatten() {
        if !shard.path().is_dir() {
            continue;
        }
        for file in std::fs::read_dir(shard.path())?.flatten() {
            let path = file.path();
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if now.duration_since(modified).unwrap_or_default() > DISK_TTL {
                let _ = std::fs::remove_file(path);
            } else {
                files.push((modified, metadata.len(), path));
            }
        }
    }

    let mut total = files.iter().map(|(_, size, _)| *size).sum::<u64>();
    if total <= DISK_CAPACITY_BYTES {
        return Ok(());
    }
    files.sort_unstable_by_key(|(modified, _, _)| *modified);
    for (_, size, path) in files {
        if total <= DISK_CAPACITY_BYTES {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
    Ok(())
}

fn notify_ui_refresh(key: ImageKey) {
    REFRESH_URLS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key);

    if REFRESH_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        dispatch_ui_refresh();
    });
}

fn dispatch_ui_refresh() {
    let urls = drain_refresh_urls();
    if urls.is_empty() {
        finish_ui_refresh();
        return;
    }
    let Some(callback) = REFRESH_CALLBACK.get().cloned() else {
        finish_ui_refresh();
        return;
    };
    let result = slint::invoke_from_event_loop(move || {
        callback(urls);
        finish_ui_refresh();
    });
    if let Err(error) = result {
        tracing::error!(%error, "could not enqueue image refresh on the Slint event loop");
        finish_ui_refresh();
    }
}

fn drain_refresh_urls() -> Vec<ImageKey> {
    REFRESH_URLS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .drain()
        .collect()
}

fn finish_ui_refresh() {
    REFRESH_PENDING.store(false, Ordering::Release);
    let has_pending_urls = !REFRESH_URLS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty();
    if has_pending_urls
        && REFRESH_PENDING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        dispatch_ui_refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ImageKey, ImageVariant, MAX_RESPONSE_BYTES, MEMORY_CAPACITY_BYTES,
        REQUIRED_IMAGE_CAPACITY_BYTES, REQUIRED_IMAGE_IDLE_TTL, cache_path, decode_image,
        release_backdrop, required_image_cache, sanitized_url_for_log,
    };
    use image::ImageEncoder as _;
    use std::time::{Duration, Instant};

    #[test]
    fn cache_path_is_stable_and_sharded() {
        let _ = crate::paths::initialize();
        let first = cache_path("https://example.com/poster.jpg");
        let second = cache_path("https://example.com/poster.jpg");
        assert_eq!(first, second);
        let shard = first
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());
        assert_eq!(shard.map(str::len), Some(2));
    }

    #[test]
    fn response_limit_is_not_unbounded() {
        const { assert!(MAX_RESPONSE_BYTES <= 32 * 1024 * 1024) }
    }

    #[test]
    fn decoded_cache_has_a_small_base_and_temporary_growth_window() {
        assert_eq!(MEMORY_CAPACITY_BYTES, 6 * 1024 * 1024);
        assert_eq!(REQUIRED_IMAGE_CAPACITY_BYTES, 6 * 1024 * 1024);
        const { assert!(MEMORY_CAPACITY_BYTES + REQUIRED_IMAGE_CAPACITY_BYTES <= 12 * 1024 * 1024) }
        assert!(!REQUIRED_IMAGE_IDLE_TTL.is_zero());
    }

    #[test]
    fn fetch_and_decode_concurrency_stay_bounded() {
        const {
            assert!(super::MAX_FETCH_WORKERS <= super::MAX_CONCURRENT_DOWNLOADS);
            assert!(super::MAX_CONCURRENT_DECODES <= 2);
            assert!(super::DOWNLOAD_STATE_CAPACITY <= 4_096);
            assert!(super::MAX_DECODE_ALLOC_BYTES <= 256 * 1024 * 1024);
        }
    }

    #[test]
    fn clear_memory_caches_drops_decoded_images_and_failed_download_state() {
        let poster_key = ImageKey::poster("https://example.com/cache-clear-poster.jpg");
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(4, 4);
        required_image_cache().insert(poster_key.clone(), buffer.clone());
        super::image_cache().insert(poster_key.clone(), buffer);

        let failed_key = ImageKey::backdrop("https://example.com/cache-clear-backdrop.jpg");
        super::download_state().insert(
            failed_key.clone(),
            super::DownloadState::Failed {
                attempts: 2,
                retry_at: Instant::now() + Duration::from_secs(10),
            },
        );
        // In-flight markers must survive so the active fetch is not duplicated.
        super::download_state().insert(poster_key.clone(), super::DownloadState::InProgress);

        super::clear_memory_caches();

        assert!(required_image_cache().get(&poster_key).is_none());
        assert!(super::image_cache().get(&poster_key).is_none());
        assert!(
            !matches!(
                super::download_state().get(&failed_key),
                Some(super::DownloadState::Failed { .. })
            ),
            "failed download backoff should be dropped"
        );
        assert!(
            matches!(
                super::download_state().get(&poster_key),
                Some(super::DownloadState::InProgress)
            ),
            "in-progress fetch marker must be preserved"
        );
        super::download_state().invalidate(&poster_key);
        super::download_state().run_pending_tasks();
    }

    #[test]
    fn clear_memory_caches_shrinks_an_emptied_fetch_queue() {
        let queue = super::fetch_queue();
        {
            let mut guard = queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for index in 0..64 {
                guard.jobs.push_back(super::FetchJob {
                    key: ImageKey::poster(format!("https://example.com/queue-{index}.jpg")),
                    previous_attempts: 0,
                });
            }
            assert!(guard.jobs.capacity() >= 64);
            guard.jobs.clear();
        }

        super::clear_memory_caches();

        let guard = queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(guard.jobs.is_empty());
        assert!(
            guard.jobs.capacity() < 64,
            "clear_memory_caches must release the fetch queue's backing buffer"
        );
    }

    #[test]
    fn oversized_images_are_downscaled_to_their_display_class() {
        // 800x1600 portrait poster: must shrink to fit the 320x480 poster box.
        let (w, h) = (800u32, 1600u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&rgba, w, h, image::ExtendedColorType::Rgba8)
            .expect("encode fixture");
        let decoded = decode_image(&encoded, ImageVariant::Poster).expect("decode fixture");
        assert!(decoded.width() <= 320 && decoded.height() <= 480);
        assert!(decoded.width() > 0 && decoded.height() > 0);
        // Aspect ratio (1:2) is preserved within rounding.
        let ratio = f64::from(decoded.width()) / f64::from(decoded.height());
        assert!((ratio - 0.5).abs() < 0.02, "unexpected ratio {ratio}");
    }

    #[test]
    fn releasing_an_unknown_backdrop_is_a_no_op() {
        release_backdrop("");
        release_backdrop("https://example.com/backdrop.jpg");
    }

    #[test]
    fn required_decoded_image_cache_uses_the_balanced_policy() {
        let policy = required_image_cache().policy();

        assert_eq!(policy.max_capacity(), Some(REQUIRED_IMAGE_CAPACITY_BYTES));
        assert_eq!(policy.time_to_idle(), Some(REQUIRED_IMAGE_IDLE_TTL));
    }

    #[test]
    fn rgba_images_decode_directly_into_the_slint_buffer() {
        let source = [255, 0, 0, 255, 0, 128, 255, 64];
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&source, 2, 1, image::ExtendedColorType::Rgba8)
            .expect("encode fixture");

        let decoded = decode_image(&encoded, ImageVariant::Poster).expect("decode fixture");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(decoded.as_bytes(), source);
    }

    #[test]
    fn opaque_rgb_images_widen_to_rgba_with_full_alpha() {
        let source = [255, 0, 0, 0, 128, 255];
        let mut encoded = Vec::new();
        image::codecs::png::PngEncoder::new(&mut encoded)
            .write_image(&source, 2, 1, image::ExtendedColorType::Rgb8)
            .expect("encode fixture");

        let decoded = decode_image(&encoded, ImageVariant::Poster).expect("decode fixture");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        // RGB pixels are preserved and every alpha byte is opaque.
        assert_eq!(decoded.as_bytes(), [255, 0, 0, 255, 0, 128, 255, 255]);
    }

    #[test]
    fn spoiler_blur_smooths_sharp_contrast_preserving_dimensions() {
        let w = 32u32;
        let h = 16u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = if x < w / 2 { 255 } else { 0 };
                rgba[idx] = v;
                rgba[idx + 1] = v;
                rgba[idx + 2] = v;
                rgba[idx + 3] = 255;
            }
        }
        let src = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        let blurred = super::blur_pixel_buffer(&src, 6);
        assert_eq!((blurred.width(), blurred.height()), (w, h));
        // Sharp step at the center must transition smoothly (neither 0 nor 255).
        let mid_idx = ((8 * w + 16) * 4) as usize;
        let mid_r = blurred.as_bytes()[mid_idx];
        assert!(mid_r > 40 && mid_r < 215, "expected smooth mid transition, got {mid_r}");
        assert_eq!(blurred.as_bytes()[mid_idx + 3], 255);
    }

    #[test]
    fn logged_image_urls_hide_paths_and_queries() {
        let logged = sanitized_url_for_log(
            "https://user:secret@example.com/poster/account-id.jpg?token=private",
        );

        assert_eq!(logged, "https://example.com/<redacted>");
        assert!(!logged.contains("secret") && !logged.contains("private"));
    }
}
