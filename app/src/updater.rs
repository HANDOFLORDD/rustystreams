use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use self_update::{backends::github::ReleaseList, update::Release};
use sha2::{Digest, Sha256};
use slint::{ComponentHandle, Weak};
use tokio::task::JoinHandle;
use url::Url;

use crate::{MainWindow, tray};

/// Live GitHub Releases polling (manual "Check now" + silent startup check)
/// targeting the published `HANDOFLORDD/rustystreams` repository.
const UPDATES_ENABLED: bool = true;
const REPOSITORY_OWNER: &str = "HANDOFLORDD";
const REPOSITORY_NAME: &str = "rustystreams";
#[cfg(target_os = "windows")]
const WINDOWS_ASSET_IDENTIFIER: &str = "rustystreams";
#[cfg(target_os = "windows")]
const WINDOWS_INSTALLER_ENTRY: &str = "rustystreams-installer.exe";
const MAX_CHECKSUMS_BYTES: usize = 64 * 1024;
const MAX_UPDATE_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone)]
struct AvailableUpdate {
    release: Release,
    can_install: bool,
}

#[derive(Clone, Copy)]
enum CheckKind {
    Automatic,
    Manual,
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum SettingsUpdateState {
    Current,
    Checking,
    Available,
    UpToDate,
    Failed,
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum SettingsUpdateAction {
    CheckNow,
    Checking,
    ViewUpdate,
    CheckAgain,
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum DialogStatus {
    None,
    Downloading,
    OpenReleaseFailed,
    InstallFailed,
}

struct Updater {
    available: RwLock<Option<AvailableUpdate>>,
    busy: Arc<AtomicBool>,
    installer_request: InstallerRequest,
}

struct BusyGuard(Arc<AtomicBool>);

pub(crate) struct InstallerRequest(mpsc::SyncSender<PathBuf>);

pub(crate) struct InstallerLauncher(mpsc::Receiver<PathBuf>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct UpdaterHandle {
    scheduled_check: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct UpdateViews {
    ui: Weak<MainWindow>,
    tray: Option<tray::TrayView>,
}

impl InstallerRequest {
    fn queue(&self, installer: PathBuf) -> Result<()> {
        self.0
            .try_send(installer)
            .context("failed to queue the staged installer for shutdown")
    }
}

impl InstallerLauncher {
    fn take_pending(self) -> Option<PathBuf> {
        self.0.try_recv().ok()
    }

    pub(crate) fn launch_pending(self) -> Result<()> {
        let Some(installer) = self.take_pending() else {
            return Ok(());
        };

        tracing::info!(
            path = %installer.display(),
            "launching staged application installer after shutdown"
        );
        launch_installer(&installer)
    }
}

impl UpdaterHandle {
    pub fn shutdown(&self) {
        if let Some(task) = &self.scheduled_check {
            task.abort();
        }
    }
}

impl Drop for UpdaterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn installer_handoff() -> (InstallerRequest, InstallerLauncher) {
    let (sender, receiver) = mpsc::sync_channel(1);
    (InstallerRequest(sender), InstallerLauncher(receiver))
}

pub(crate) fn setup(
    ui: &MainWindow,
    tray: Option<&tray::Tray>,
    installer_request: InstallerRequest,
) -> UpdaterHandle {
    ui.set_settings_update_state(SettingsUpdateState::Current as i32);
    ui.set_settings_update_version(env!("CARGO_PKG_VERSION").into());
    ui.set_settings_update_checked_at("".into());
    ui.set_settings_update_action_kind(SettingsUpdateAction::CheckNow as i32);
    ui.set_settings_update_action_enabled(UPDATES_ENABLED);
    let tray_view = tray.map(tray::Tray::view);
    if let Some(tray) = tray_view.as_ref() {
        tray.set_update_state(SettingsUpdateState::Current as i32);
        tray.set_update_version(env!("CARGO_PKG_VERSION").into());
        tray.set_update_can_install(false);
        tray.set_update_installing(false);
    }

    let updater = Arc::new(Updater {
        available: RwLock::new(None),
        busy: Arc::new(AtomicBool::new(false)),
        installer_request,
    });
    let views = UpdateViews {
        ui: ui.as_weak(),
        tray: tray_view,
    };

    let action_updater = updater.clone();
    let action_views = views.clone();
    ui.on_settings_update_action(move || {
        let updater = action_updater.clone();
        let views = action_views.clone();
        tokio::spawn(async move {
            if let Some(update) = updater.available_update() {
                project_available_update(views, update, true);
            } else {
                updater.check(views, CheckKind::Manual).await;
            }
        });
    });

    let install_updater = updater.clone();
    let install_views = views.clone();
    ui.on_update_install(move || {
        let updater = install_updater.clone();
        let views = install_views.clone();
        tokio::spawn(async move {
            updater.install(views).await;
        });
    });

    let dismiss_ui = ui.as_weak();
    ui.on_update_dismiss(move || {
        if let Some(ui) = dismiss_ui.upgrade() {
            ui.set_update_dialog_open(false);
        }
    });

    let scheduled_updater = updater;
    let scheduled_views = views;
    let scheduled_check = UPDATES_ENABLED.then(|| {
        tokio::spawn(async move {
            // Avoid adding network work to first paint and stream-server startup.
            tokio::time::sleep(Duration::from_secs(20)).await;
            scheduled_updater
                .check(scheduled_views, CheckKind::Automatic)
                .await;
        })
    });

    UpdaterHandle { scheduled_check }
}

impl Updater {
    fn try_begin(&self) -> Option<BusyGuard> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| BusyGuard(self.busy.clone()))
    }

    fn available_update(&self) -> Option<AvailableUpdate> {
        self.available
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_available(&self, update: Option<AvailableUpdate>) {
        *self
            .available
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = update;
    }

    async fn check(&self, views: UpdateViews, kind: CheckKind) {
        if !UPDATES_ENABLED {
            tracing::debug!("application update checks are disabled in this build");
            return;
        }
        let Some(_busy) = self.try_begin() else {
            return;
        };

        let started = std::time::Instant::now();
        project_settings(
            views.clone(),
            SettingsUpdateState::Checking,
            "",
            "",
            SettingsUpdateAction::Checking,
            false,
        );

        let result = tokio::task::spawn_blocking(fetch_latest_stable)
            .await
            .context("update-check task failed")
            .and_then(|result| result);

        // Give manual checks a brief minimum visual pulse so clicking "Check now"
        // or "Check again" always gives unmistakable live feedback even on fast links.
        if matches!(kind, CheckKind::Manual) {
            let min_feedback = Duration::from_millis(350);
            if let Some(remaining) = min_feedback.checked_sub(started.elapsed()) {
                tokio::time::sleep(remaining).await;
            }
        }
        let checked_at = chrono::Local::now().format("%H:%M:%S").to_string();

        match result {
            Ok(Some(update)) => {
                tracing::info!(
                    version = %update.release.version(),
                    can_install = update.can_install,
                    "GitHub application update is available"
                );
                self.set_available(Some(update.clone()));
                project_settings(
                    views.clone(),
                    SettingsUpdateState::Available,
                    display_version(update.release.version()),
                    &checked_at,
                    SettingsUpdateAction::ViewUpdate,
                    true,
                );
                // Only pop the modal immediately when the user explicitly clicked
                // Check now; automatic checks surface the non-intrusive banner instead.
                let open_dialog = matches!(kind, CheckKind::Manual);
                project_available_update(views, update, open_dialog);
            }
            Ok(None) => {
                self.set_available(None);
                project_settings(
                    views,
                    SettingsUpdateState::UpToDate,
                    env!("CARGO_PKG_VERSION"),
                    &checked_at,
                    SettingsUpdateAction::CheckAgain,
                    true,
                );
            }
            Err(error) => {
                tracing::warn!(%error, "GitHub application update check failed");
                let state = match kind {
                    CheckKind::Automatic => SettingsUpdateState::Current,
                    CheckKind::Manual => SettingsUpdateState::Failed,
                };
                let detail = match kind {
                    CheckKind::Automatic => "",
                    CheckKind::Manual => checked_at.as_str(),
                };
                project_settings(
                    views,
                    state,
                    env!("CARGO_PKG_VERSION"),
                    detail,
                    SettingsUpdateAction::CheckAgain,
                    true,
                );
            }
        }
    }

    async fn install(&self, views: UpdateViews) {
        let Some(_busy) = self.try_begin() else {
            return;
        };
        let Some(update) = self.available_update() else {
            return;
        };

        if !update.can_install {
            let version = update.release.version().to_owned();
            let result = tokio::task::spawn_blocking(move || {
                open::that(release_page_url(&version))
                    .context("failed to open the GitHub release page")
            })
            .await
            .context("release-page task failed")
            .and_then(|result| result);
            if let Err(error) = result {
                tracing::warn!(%error, "failed to open GitHub release page");
                project_install_error(views, DialogStatus::OpenReleaseFailed);
            } else {
                close_update_dialog(views);
            }
            return;
        }

        project_installing(views.clone(), update.release.version());
        let version = update.release.version().to_owned();
        let result = stage_installer(&version)
            .await
            .and_then(|installer| self.installer_request.queue(installer));

        match result {
            Ok(()) => {
                tracing::info!(
                    version = %update.release.version(),
                    "application installer staged; shutting down before launch"
                );
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }
            Err(error) => {
                tracing::error!(%error, "application update failed");
                project_install_error(views, DialogStatus::InstallFailed);
            }
        }
    }
}

fn fetch_latest_stable() -> Result<Option<AvailableUpdate>> {
    let releases = ReleaseList::configure()
        .repo_owner(REPOSITORY_OWNER)
        .repo_name(REPOSITORY_NAME)
        .build()
        .context("invalid GitHub release configuration")?
        .fetch()
        .context("failed to fetch GitHub releases")?;

    let release = latest_stable_release(releases, env!("CARGO_PKG_VERSION"));

    Ok(release.map(|release| AvailableUpdate {
        can_install: has_native_installer(&release),
        release,
    }))
}

fn latest_stable_release(
    releases: impl IntoIterator<Item = Release>,
    current_version: &str,
) -> Option<Release> {
    releases
        .into_iter()
        .filter(|release| {
            is_stable(release.version())
                && self_update::version::bump_is_greater(current_version, release.version())
                    .unwrap_or(false)
        })
        .reduce(|latest, candidate| {
            if self_update::version::bump_is_greater(latest.version(), candidate.version())
                .unwrap_or(false)
            {
                candidate
            } else {
                latest
            }
        })
}

fn is_stable(version: &str) -> bool {
    is_valid_stable_version(version)
}

/// Strictly validates a stable `MAJOR.MINOR.PATCH` version string (with optional
/// leading `v`/`V`), preventing path traversal or malformed tag injection.
fn is_valid_stable_version(version: &str) -> bool {
    let clean = version.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    [major, minor, patch]
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_allowed_github_download_url(url: &Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    )
}

fn parse_sha256sums(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let name = raw_name.trim_start_matches('*');
        if !name.is_empty() {
            map.insert(name.to_owned(), hash.to_ascii_lowercase());
        }
    }
    map
}

fn constant_time_eq_ascii(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(target_os = "windows")]
fn build_update_http_client() -> Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("too many update redirects")
        } else if !is_allowed_github_download_url(attempt.url()) {
            attempt.error("update redirect targeted a disallowed host or non-HTTPS scheme")
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(policy)
        .user_agent(concat!("RustyStreams/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build HTTPS update client")
}

#[cfg(any(target_os = "windows", test))]
fn extract_and_verify_installer(
    zip_path: &Path,
    dest_exe: &Path,
    expected_exe_sha256: &str,
) -> Result<()> {
    let file = std::fs::File::open(zip_path)
        .with_context(|| format!("failed to open downloaded archive {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("downloaded update is not a valid ZIP")?;

    let mut matched_idx = None;
    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .context("failed to read ZIP entry metadata")?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Some(safe_path) = entry.enclosed_name() else {
            bail!("update archive contains an unsafe path traversal entry");
        };
        if safe_path == Path::new("rustystreams-installer.exe") {
            if entry.size() > MAX_UPDATE_ARCHIVE_BYTES {
                bail!("installer entry inside update archive exceeds size limit");
            }
            matched_idx = Some(idx);
            break;
        }
    }

    let idx = matched_idx
        .ok_or_else(|| anyhow::anyhow!("update archive is missing rustystreams-installer.exe"))?;
    let mut entry = archive
        .by_index(idx)
        .context("failed to open installer entry in update archive")?;

    let mut out = std::fs::File::create(dest_exe)
        .with_context(|| format!("failed to create {}", dest_exe.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;

    let copy_result: Result<()> = (|| {
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_UPDATE_ARCHIVE_BYTES {
                bail!("extracted installer exceeds size limit");
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        out.flush()?;
        Ok(())
    })();

    if let Err(err) = copy_result {
        drop(out);
        let _ = std::fs::remove_file(dest_exe);
        return Err(err);
    }
    drop(out);

    let actual_sha256 = hex::encode(hasher.finalize());
    if !constant_time_eq_ascii(&actual_sha256, &expected_exe_sha256.to_ascii_lowercase()) {
        let _ = std::fs::remove_file(dest_exe);
        bail!(
            "installer SHA-256 mismatch: expected {}, got {}",
            expected_exe_sha256,
            actual_sha256
        );
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn has_native_installer(release: &Release) -> bool {
    release
        .asset_for(self_update::get_target(), Some(WINDOWS_ASSET_IDENTIFIER))
        .is_some()
}

#[cfg(not(target_os = "windows"))]
fn has_native_installer(_release: &Release) -> bool {
    false
}

#[cfg(target_os = "windows")]
async fn stage_installer(version: &str) -> Result<PathBuf> {
    if !is_valid_stable_version(version) {
        bail!("refusing to stage update with invalid version string");
    }
    let clean_ver = display_version(version);
    let release_tag = canonical_release_tag(clean_ver);
    let update_dir = crate::paths::get().updates().join(clean_ver);
    tokio::fs::create_dir_all(&update_dir)
        .await
        .with_context(|| format!("failed to create {}", update_dir.display()))?;

    let installer = update_dir.join(WINDOWS_INSTALLER_ENTRY);
    if installer.exists() {
        tokio::fs::remove_file(&installer)
            .await
            .with_context(|| format!("failed to remove stale {}", installer.display()))?;
    }

    let client = build_update_http_client()?;

    // 1. Fetch & parse SHA256SUMS.txt from the exact GitHub release tag.
    let sums_url = format!(
        "https://github.com/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/download/{release_tag}/SHA256SUMS.txt"
    );
    let sums_parsed = Url::parse(&sums_url).context("invalid SHA256SUMS URL")?;
    if !is_allowed_github_download_url(&sums_parsed) {
        bail!("disallowed SHA256SUMS URL");
    }
    let mut sums_resp = client
        .get(sums_parsed)
        .send()
        .await
        .context("failed to download SHA256SUMS.txt")?
        .error_for_status()
        .context("SHA256SUMS.txt is missing from this release; refusing unverified update")?;
    let mut sums_bytes = Vec::new();
    while let Some(chunk) = sums_resp
        .chunk()
        .await
        .context("failed reading SHA256SUMS.txt")?
    {
        if sums_bytes.len().saturating_add(chunk.len()) > MAX_CHECKSUMS_BYTES {
            bail!("SHA256SUMS.txt exceeds size limit");
        }
        sums_bytes.extend_from_slice(&chunk);
    }
    let sums_text =
        String::from_utf8(sums_bytes).context("SHA256SUMS.txt is not valid UTF-8")?;
    let checksums = parse_sha256sums(&sums_text);

    let zip_asset_name = format!(
        "{WINDOWS_ASSET_IDENTIFIER}-{release_tag}-{}.zip",
        self_update::get_target()
    );
    let setup_asset_name = format!("RustyStreamsSetup-{release_tag}-x64.exe");
    let expected_zip_hash = checksums
        .get(&zip_asset_name)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("SHA256SUMS.txt is missing entry for {zip_asset_name}"))?;
    let expected_exe_hash = checksums
        .get(&setup_asset_name)
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!("SHA256SUMS.txt is missing entry for {setup_asset_name}")
        })?;

    // 2. Download the release ZIP with streaming size cap + SHA-256 verification.
    let zip_url = format!(
        "https://github.com/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/download/{release_tag}/{zip_asset_name}"
    );
    let zip_parsed = Url::parse(&zip_url).context("invalid update archive URL")?;
    if !is_allowed_github_download_url(&zip_parsed) {
        bail!("disallowed update archive URL");
    }
    let mut zip_resp = client
        .get(zip_parsed)
        .send()
        .await
        .context("failed to download update archive")?
        .error_for_status()
        .context("GitHub returned an error while downloading update archive")?;
    if zip_resp
        .content_length()
        .is_some_and(|len| len > MAX_UPDATE_ARCHIVE_BYTES)
    {
        bail!("update archive exceeds maximum allowed size");
    }

    let zip_temp_path = update_dir.join("updater-archive.zip.part");
    if zip_temp_path.exists() {
        let _ = tokio::fs::remove_file(&zip_temp_path).await;
    }

    let download_res: Result<String> = async {
        use tokio::io::AsyncWriteExt;
        let mut out = tokio::fs::File::create(&zip_temp_path)
            .await
            .with_context(|| format!("failed to create {}", zip_temp_path.display()))?;
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        while let Some(chunk) = zip_resp
            .chunk()
            .await
            .context("interrupted while downloading update archive")?
        {
            total = total.saturating_add(chunk.len() as u64);
            if total > MAX_UPDATE_ARCHIVE_BYTES {
                bail!("update archive exceeded maximum allowed size");
            }
            hasher.update(&chunk);
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(hex::encode(hasher.finalize()))
    }
    .await;

    let actual_zip_hash = match download_res {
        Ok(hash) => hash,
        Err(err) => {
            let _ = tokio::fs::remove_file(&zip_temp_path).await;
            return Err(err);
        }
    };

    if !constant_time_eq_ascii(&actual_zip_hash, &expected_zip_hash) {
        let _ = tokio::fs::remove_file(&zip_temp_path).await;
        bail!(
            "update archive SHA-256 mismatch: expected {}, got {}",
            expected_zip_hash,
            actual_zip_hash
        );
    }

    // 3. Extract ONLY rustystreams-installer.exe and verify its SHA-256 against SHA256SUMS.txt.
    let zip_for_extract = zip_temp_path.clone();
    let installer_for_extract = installer.clone();
    let extract_res = tokio::task::spawn_blocking(move || {
        extract_and_verify_installer(&zip_for_extract, &installer_for_extract, &expected_exe_hash)
    })
    .await
    .context("update extraction worker failed")
    .and_then(|r| r);

    let _ = tokio::fs::remove_file(&zip_temp_path).await;
    extract_res?;

    tracing::info!(
        version = %clean_ver,
        sha256 = %actual_zip_hash,
        "verified update archive and installer SHA-256 checksums"
    );
    Ok(installer)
}

#[cfg(target_os = "windows")]
fn launch_installer(installer: &std::path::Path) -> Result<()> {
    let mut command = crate::process::hidden_command(installer);
    command
        .args([
            "/SP-",
            "/SILENT",
            "/SUPPRESSMSGBOXES",
            "/CLOSEAPPLICATIONS",
            "/RESTARTAPPLICATIONS",
            "/RELAUNCH=1",
            "/LOG",
        ])
        .spawn()
        .with_context(|| format!("failed to launch {}", installer.display()))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
async fn stage_installer(_version: &str) -> Result<PathBuf> {
    bail!("automatic installation is not available on this platform")
}

#[cfg(not(target_os = "windows"))]
fn launch_installer(_installer: &std::path::Path) -> Result<()> {
    bail!("automatic installation is not available on this platform")
}

fn display_version(version: &str) -> &str {
    version.trim().trim_start_matches(['v', 'V'])
}

fn canonical_release_tag(version: &str) -> String {
    format!("v{}", display_version(version))
}

fn release_page_url(version: &str) -> String {
    let tag = canonical_release_tag(version);
    format!(
        "https://github.com/{REPOSITORY_OWNER}/{REPOSITORY_NAME}/releases/tag/{}",
        percent_encoding::utf8_percent_encode(&tag, percent_encoding::NON_ALPHANUMERIC)
    )
}

fn release_notes_text(release: &Release) -> String {
    let notes = release
        .body()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
        .unwrap_or("This update includes fixes and improvements.");

    let mut chars = notes.chars();
    let shortened = chars.by_ref().take(6_000).collect::<String>();
    if chars.next().is_some() {
        format!("{shortened}\n\n…")
    } else {
        shortened
    }
}

fn release_notes(release: &Release) -> slint::StyledText {
    let notes = release_notes_text(release);

    slint::StyledText::from_markdown(&notes)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(&notes))
}

fn project_settings(
    views: UpdateViews,
    state: SettingsUpdateState,
    version: &str,
    checked_at: &str,
    action: SettingsUpdateAction,
    enabled: bool,
) {
    let version = version.to_owned();
    let checked_at = checked_at.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = views.ui.upgrade() {
            ui.set_settings_update_state(state as i32);
            ui.set_settings_update_version(version.as_str().into());
            ui.set_settings_update_checked_at(checked_at.as_str().into());
            ui.set_settings_update_action_kind(action as i32);
            ui.set_settings_update_action_enabled(enabled);
        }
        if let Some(tray) = views.tray.as_ref() {
            tray.set_update_state(state as i32);
            tray.set_update_version(version.as_str().into());
            if !matches!(state, SettingsUpdateState::Available) {
                tray.set_update_can_install(false);
            }
        }
    });
}

fn project_available_update(views: UpdateViews, update: AvailableUpdate, open_dialog: bool) {
    let version = display_version(update.release.version()).to_owned();
    let notes = release_notes(&update.release);
    let can_install = update.can_install;
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = views.ui.upgrade() {
            ui.set_update_dialog_version(version.into());
            ui.set_update_dialog_notes(notes);
            ui.set_update_dialog_can_install(can_install);
            ui.set_update_dialog_status_state(DialogStatus::None as i32);
            ui.set_update_installing(false);
            if open_dialog {
                ui.set_update_dialog_open(true);
            }
        }
        if let Some(tray) = views.tray.as_ref() {
            tray.set_update_can_install(can_install);
            tray.set_update_installing(false);
        }
    });
}

fn project_installing(views: UpdateViews, version: &str) {
    let version = display_version(version).to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = views.ui.upgrade() {
            ui.set_update_dialog_version(version.into());
            ui.set_update_installing(true);
            ui.set_update_dialog_status_state(DialogStatus::Downloading as i32);
        }
        if let Some(tray) = views.tray.as_ref() {
            tray.set_update_installing(true);
        }
    });
}

fn project_install_error(views: UpdateViews, status: DialogStatus) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = views.ui.upgrade() {
            ui.set_update_installing(false);
            ui.set_update_dialog_status_state(status as i32);
        }
        if let Some(tray) = views.tray.as_ref() {
            tray.set_update_installing(false);
        }
    });
}

fn close_update_dialog(views: UpdateViews) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = views.ui.upgrade() {
            ui.set_update_dialog_open(false);
        }
        if let Some(tray) = views.tray.as_ref() {
            tray.set_update_installing(false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_release_filter_rejects_prereleases_and_traversal() {
        assert!(is_stable("v1.2.3"));
        assert!(is_stable("1.0.12"));
        assert!(!is_stable("v1.2.3-beta.1"));
        assert!(!is_stable("../../evil"));
        assert!(!is_stable("1.2.3/../../evil"));
        assert!(!is_stable("1.2.3\\evil"));
        assert!(!is_stable("1.2"));
        assert!(!is_stable(""));
    }

    #[test]
    fn sha256sums_parser_and_host_allowlist_validate_strictly() {
        let valid_hash = "a".repeat(64);
        let text = format!(
            "{valid_hash}  RustyStreamsSetup-v1.0.12-x64.exe\nbadhash  other.exe\n# comment\n"
        );
        let parsed = parse_sha256sums(&text);
        assert_eq!(
            parsed
                .get("RustyStreamsSetup-v1.0.12-x64.exe")
                .map(String::as_str),
            Some(valid_hash.as_str())
        );
        assert!(!parsed.contains_key("other.exe"));

        assert!(is_allowed_github_download_url(
            &Url::parse(
                "https://github.com/HANDOFLORDD/rustystreams/releases/download/v1.0.12/SHA256SUMS.txt"
            )
            .unwrap()
        ));
        assert!(is_allowed_github_download_url(
            &Url::parse(
                "https://objects.githubusercontent.com/github-production-release-asset/123"
            )
            .unwrap()
        ));
        assert!(!is_allowed_github_download_url(
            &Url::parse("http://github.com/HANDOFLORDD/rustystreams").unwrap()
        ));
        assert!(!is_allowed_github_download_url(
            &Url::parse("https://github.com.evil.example/a.exe").unwrap()
        ));
    }

    #[test]
    fn extract_and_verify_installer_accepts_matching_hash_and_rejects_tampering() {
        let dir = std::env::temp_dir().join(format!(
            "rustystreams-updater-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("update.zip");
        let exe_path = dir.join("rustystreams-installer.exe");
        let payload = b"MZ-fake-installer-payload-for-sha256-test";
        let expected_hash = hex::encode(Sha256::digest(payload));

        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file(
                    "rustystreams-installer.exe",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(payload).unwrap();
            writer.finish().unwrap();
        }

        // Valid hash succeeds and writes the verified payload.
        extract_and_verify_installer(&zip_path, &exe_path, &expected_hash).unwrap();
        assert_eq!(std::fs::read(&exe_path).unwrap(), payload);

        // Wrong hash fails and deletes the staged file.
        let wrong_hash = "0".repeat(64);
        assert!(extract_and_verify_installer(&zip_path, &exe_path, &wrong_hash).is_err());
        assert!(!exe_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn latest_stable_release_is_selected_independently_of_api_order() {
        let releases = ["1.1.0", "1.3.0-beta.1", "1.2.0"].into_iter().map(|version| {
            Release::builder()
                .version(version)
                .build()
                .expect("valid release")
        });

        let release = latest_stable_release(releases, "1.0.0").expect("new release");
        assert_eq!(release.version(), "1.2.0");
    }

    #[test]
    fn release_urls_and_api_lookups_use_the_versioned_tag() {
        assert_eq!(canonical_release_tag("1.2.3"), "v1.2.3");
        assert_eq!(canonical_release_tag("v1.2.3"), "v1.2.3");
        assert!(release_page_url("1.2.3").ends_with("/v1%2E2%2E3"));
    }

    #[test]
    fn updater_targets_the_published_repository() {
        const { assert!(UPDATES_ENABLED) };
        assert_eq!(REPOSITORY_OWNER, "HANDOFLORDD");
        assert_eq!(REPOSITORY_NAME, "rustystreams");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_release_zip_matches_native_installer_probe() {
        use self_update::update::ReleaseAsset;
        let release = Release::builder()
            .version("1.0.11")
            .assets(vec![ReleaseAsset::new(
                "rustystreams-v1.0.11-x86_64-pc-windows-msvc.zip",
                "https://example.invalid/rustystreams-v1.0.11-x86_64-pc-windows-msvc.zip",
            )])
            .build()
            .expect("valid release");
        assert!(has_native_installer(&release));
    }

    #[test]
    fn release_notes_are_bounded() {
        let release = Release::builder()
            .version("1.0.0")
            .body("x".repeat(7_000))
            .build()
            .expect("valid release");
        assert!(release_notes_text(&release).chars().count() < 6_010);
    }

    #[test]
    fn installer_handoff_preserves_the_staged_path() {
        let (request, launcher) = installer_handoff();
        request
            .queue(PathBuf::from("rustystreams-installer.exe"))
            .unwrap();

        assert_eq!(
            launcher.take_pending(),
            Some(PathBuf::from("rustystreams-installer.exe"))
        );
    }
}
