//! One-click local addon importer for migrating from Stremio Desktop (v4 / v5)
//! or Stremio Web (Chromium browsers) into RustyStreams.
//!
//! Privacy & zero-account guarantees:
//! - Reads only local LevelDB files on disk — never signs into Stremio servers
//!   and never copies `auth`, emails, or session tokens.
//! - Extracts only the `addons` descriptors (`manifest` + `transportUrl` + `flags`)
//!   so configured community and Debrid addons (e.g. Torrentio RD, Comet,
//!   MediaFusion, AIOStreams, OpenSubtitles) work immediately after switching.
//! - Never logs `transportUrl` values (which may contain embedded Debrid keys).

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use stremio_core::types::{
    addon::Descriptor,
    library::{LibraryBucket, LibraryItem},
};
use url::Url;

const LEVELDB_TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const LEVELDB_LOG_BLOCK_SIZE: usize = 32_768;
const MAX_DECOMPRESSED_BLOCK_BYTES: usize = 32 * 1024 * 1024;
const MAX_LEVELDB_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DiscoveredStremioAddons {
    pub source_label: String,
    pub descriptors: Vec<Descriptor>,
    /// Manifest URLs whose cached manifest JSON failed strict deserialization
    /// and should be fetched over HTTPS as a fallback.
    pub fallback_manifest_urls: Vec<Url>,
}

#[derive(Debug, Clone)]
pub struct DiscoveredStremioLibrary {
    pub source_label: String,
    pub bucket: LibraryBucket,
    pub bookmarked_count: usize,
    pub in_progress_count: usize,
    pub total_count: usize,
}

#[derive(Debug, Clone)]
struct CandidateSource {
    label: &'static str,
    priority: u8,
    require_stremio_origin: bool,
    leveldb_dir: PathBuf,
}

#[derive(Debug)]
struct LevelDbEntry {
    user_key: Vec<u8>,
    seq: u64,
    is_put: bool,
    value: Vec<u8>,
}

/// Discover the freshest local Stremio addon collection on this machine.
///
/// Safe to call from a blocking worker thread even while Stremio or a browser
/// is currently open.
pub fn discover_local_stremio_addons() -> Option<DiscoveredStremioAddons> {
    let sources = candidate_sources();
    discover_from_sources(&sources)
}

/// Discover the freshest local Stremio library (bookmarks, watched episodes,
/// Continue Watching shows, and exact millisecond playback progress).
///
/// Strips Stremio's `uid` to `None` so everything stays 100% local and account-free.
pub fn discover_local_stremio_library() -> Option<DiscoveredStremioLibrary> {
    let sources = candidate_sources();
    discover_library_from_sources(&sources)
}

type BestLibraryCandidate = ((usize, usize, Reverse<u8>, u64), DiscoveredStremioLibrary);
type BestAddonsCandidate = (
    (bool, bool, Reverse<u8>, usize, usize, u64),
    DiscoveredStremioAddons,
);
type BestProfileCandidate = (
    (bool, bool, usize, usize, u64),
    ParsedProfileAddons,
    u64,
    bool,
);

fn discover_library_from_sources(sources: &[CandidateSource]) -> Option<DiscoveredStremioLibrary> {
    let mut best: Option<BestLibraryCandidate> = None;

    for source in sources {
        if !source.leveldb_dir.is_dir() {
            continue;
        }
        let Some((bucket, seq)) =
            read_latest_library_from_leveldb(&source.leveldb_dir, source.require_stremio_origin)
        else {
            continue;
        };

        let total_count = bucket.items.len();
        if total_count == 0 {
            continue;
        }
        let bookmarked_count = bucket
            .items
            .values()
            .filter(|item| !item.removed && !item.temp)
            .count();
        let in_progress_count = bucket
            .items
            .values()
            .filter(|item| item.state.time_offset > 0 || item.state.times_watched > 0)
            .count();

        let score = (
            total_count,
            bookmarked_count + in_progress_count,
            Reverse(source.priority),
            seq,
        );
        let candidate = DiscoveredStremioLibrary {
            source_label: source.label.to_owned(),
            bucket,
            bookmarked_count,
            in_progress_count,
            total_count,
        };

        let replace = match &best {
            None => true,
            Some((best_score, _)) => score > *best_score,
        };
        if replace {
            best = Some((score, candidate));
        }
    }

    best.map(|(_, found)| found)
}

pub fn format_library_import_summary(
    source_label: &str,
    bookmarked_count: usize,
    in_progress_count: usize,
    total_count: usize,
) -> String {
    if total_count == 0 {
        return format!("No library items found in {source_label}.");
    }
    let mut details = Vec::new();
    if bookmarked_count > 0 {
        details.push(format!("{bookmarked_count} bookmarked"));
    }
    if in_progress_count > 0 {
        details.push(format!("{in_progress_count} with watch progress"));
    }
    if details.is_empty() {
        format!("Imported {total_count} library items from {source_label}.")
    } else {
        format!(
            "Imported {total_count} items from {source_label} ({}).",
            details.join(", ")
        )
    }
}

fn discover_from_sources(sources: &[CandidateSource]) -> Option<DiscoveredStremioAddons> {
    let mut best: Option<BestAddonsCandidate> = None;

    for source in sources {
        if !source.leveldb_dir.is_dir() {
            continue;
        }
        let Some((profile, seq, auth_present)) =
            read_latest_profile_from_leveldb(&source.leveldb_dir, source.require_stremio_origin)
        else {
            continue;
        };

        let total = profile.descriptors.len() + profile.fallback_manifest_urls.len();
        if total == 0 {
            continue;
        }
        let custom_count = profile
            .descriptors
            .iter()
            .filter(|d| !d.flags.official)
            .count()
            + profile.fallback_manifest_urls.len();

        let score = (
            custom_count > 0,
            auth_present,
            Reverse(source.priority),
            custom_count,
            total,
            seq,
        );

        let candidate = DiscoveredStremioAddons {
            source_label: source.label.to_owned(),
            descriptors: profile.descriptors,
            fallback_manifest_urls: profile.fallback_manifest_urls,
        };

        let replace = match &best {
            None => true,
            Some((best_score, _)) => score > *best_score,
        };
        if replace {
            best = Some((score, candidate));
        }
    }

    best.map(|(_, found)| found)
}

/// Normalize a manifest URL for duplicate detection (`stremio://` -> `https://`,
/// trimmed trailing slash).
pub fn normalize_transport_url(url: &str) -> String {
    let trimmed = url.trim();
    let normalized = if let Some(rest) = trimmed.strip_prefix("stremio://") {
        format!("https://{rest}")
    } else {
        trimmed.to_owned()
    };
    normalized.trim_end_matches('/').to_owned()
}

/// Filter discovered addons down to those not already installed in RustyStreams,
/// preserving Stremio's original order.
pub fn filter_new_addons(
    installed: &[Descriptor],
    discovered: &DiscoveredStremioAddons,
) -> (Vec<Descriptor>, Vec<Url>, usize) {
    let mut seen: HashSet<String> = installed
        .iter()
        .map(|d| normalize_transport_url(d.transport_url.as_str()))
        .collect();

    let mut new_descriptors = Vec::new();
    let mut already_installed = 0usize;

    for descriptor in &discovered.descriptors {
        let key = normalize_transport_url(descriptor.transport_url.as_str());
        if seen.contains(&key) {
            already_installed += 1;
        } else {
            seen.insert(key);
            new_descriptors.push(descriptor.clone());
        }
    }

    let mut new_fallbacks = Vec::new();
    for url in &discovered.fallback_manifest_urls {
        let key = normalize_transport_url(url.as_str());
        if seen.contains(&key) {
            already_installed += 1;
        } else {
            seen.insert(key);
            new_fallbacks.push(url.clone());
        }
    }

    (new_descriptors, new_fallbacks, already_installed)
}

/// Build a concise, human-friendly summary of imported addons (names only — never URLs).
pub fn format_import_summary(
    source_label: &str,
    imported_names: &[String],
    already_installed: usize,
) -> String {
    if imported_names.is_empty() {
        if already_installed > 0 {
            return format!(
                "All {already_installed} addons from {source_label} are already installed."
            );
        }
        return format!("No addons found in {source_label}.");
    }

    let count = imported_names.len();
    let preview: Vec<&str> = imported_names.iter().take(4).map(String::as_str).collect();
    let preview_text = if count > 4 {
        format!("{} (+{} more)", preview.join(", "), count - 4)
    } else {
        preview.join(", ")
    };

    let noun = if count == 1 { "addon" } else { "addons" };
    format!("Imported {count} {noun} from {source_label}: {preview_text}")
}

fn candidate_sources() -> Vec<CandidateSource> {
    let mut sources = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let roaming = std::env::var_os("APPDATA").map(PathBuf::from);

        if let Some(ref local) = local {
            // Stremio v5 (WebView2 / stremio-shell-ng)
            for rel in [
                r"Programs\Stremio\stremio-shell-ng.exe.WebView2\EBWebView\Default\Local Storage\leveldb",
                r"Stremio\stremio-shell-ng.exe.WebView2\EBWebView\Default\Local Storage\leveldb",
                r"stremio-shell-ng\EBWebView\Default\Local Storage\leveldb",
            ] {
                sources.push(CandidateSource {
                    label: "Stremio Desktop",
                    priority: 0,
                    require_stremio_origin: false,
                    leveldb_dir: local.join(rel),
                });
            }

            // Stremio v4 (QtWebEngine)
            for rel in [
                r"Smart Code ltd\Stremio\QtWebEngine\Default\Local Storage\leveldb",
                r"Programs\LNV\Stremio-4\QtWebEngine\Default\Local Storage\leveldb",
            ] {
                sources.push(CandidateSource {
                    label: "Stremio Desktop (v4)",
                    priority: 1,
                    require_stremio_origin: false,
                    leveldb_dir: local.join(rel),
                });
            }

            // Browser Stremio Web fallbacks (strictly filtered to stremio origins)
            let browsers = [
                ("Brave (Stremio Web)", r"BraveSoftware\Brave-Browser\User Data"),
                ("Chrome (Stremio Web)", r"Google\Chrome\User Data"),
                ("Edge (Stremio Web)", r"Microsoft\Edge\User Data"),
                ("Vivaldi (Stremio Web)", r"Vivaldi\User Data"),
                ("Chromium (Stremio Web)", r"Chromium\User Data"),
            ];
            for (label, user_data_rel) in browsers {
                let user_data = local.join(user_data_rel);
                for profile_dir in browser_profile_dirs(&user_data) {
                    sources.push(CandidateSource {
                        label,
                        priority: 2,
                        require_stremio_origin: true,
                        leveldb_dir: profile_dir.join("Local Storage").join("leveldb"),
                    });
                }
            }
        }

        if let Some(ref roaming) = roaming {
            sources.push(CandidateSource {
                label: "Stremio Desktop",
                priority: 0,
                require_stremio_origin: false,
                leveldb_dir: roaming
                    .join(r"stremio-shell-ng\EBWebView\Default\Local Storage\leveldb"),
            });
            for rel in [
                r"Smart Code ltd\Stremio\QtWebEngine\Default\Local Storage\leveldb",
                r"stremio\Local Storage\leveldb",
            ] {
                sources.push(CandidateSource {
                    label: "Stremio Desktop (v4)",
                    priority: 1,
                    require_stremio_origin: false,
                    leveldb_dir: roaming.join(rel),
                });
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            let app_support = home.join("Library/Application Support");
            sources.push(CandidateSource {
                label: "Stremio Desktop",
                priority: 0,
                require_stremio_origin: false,
                leveldb_dir: app_support
                    .join("Smart Code ltd/Stremio/QtWebEngine/Default/Local Storage/leveldb"),
            });
            for (label, rel) in [
                ("Brave (Stremio Web)", "BraveSoftware/Brave-Browser"),
                ("Chrome (Stremio Web)", "Google/Chrome"),
                ("Edge (Stremio Web)", "Microsoft Edge"),
            ] {
                for profile_dir in browser_profile_dirs(&app_support.join(rel)) {
                    sources.push(CandidateSource {
                        label,
                        priority: 2,
                        require_stremio_origin: true,
                        leveldb_dir: profile_dir.join("Local Storage/leveldb"),
                    });
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = dirs::home_dir() {
            for (label, path, priority) in [
                (
                    "Stremio Desktop",
                    home.join(".local/share/Smart Code ltd/Stremio/QtWebEngine/Default/Local Storage/leveldb"),
                    0u8,
                ),
                (
                    "Stremio Desktop (Flatpak)",
                    home.join(".var/app/com.stremio.Stremio/data/Smart Code ltd/Stremio/QtWebEngine/Default/Local Storage/leveldb"),
                    1u8,
                ),
            ] {
                sources.push(CandidateSource {
                    label,
                    priority,
                    require_stremio_origin: false,
                    leveldb_dir: path,
                });
            }
            let config = home.join(".config");
            for (label, rel) in [
                ("Brave (Stremio Web)", "BraveSoftware/Brave-Browser"),
                ("Chrome (Stremio Web)", "google-chrome"),
                ("Chromium (Stremio Web)", "chromium"),
            ] {
                for profile_dir in browser_profile_dirs(&config.join(rel)) {
                    sources.push(CandidateSource {
                        label,
                        priority: 2,
                        require_stremio_origin: true,
                        leveldb_dir: profile_dir.join("Local Storage/leveldb"),
                    });
                }
            }
        }
    }

    sources
}

fn browser_profile_dirs(user_data: &Path) -> Vec<PathBuf> {
    if !user_data.is_dir() {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    let default_dir = user_data.join("Default");
    if default_dir.is_dir() {
        dirs.push(default_dir);
    }
    if let Ok(read_dir) = fs::read_dir(user_data) {
        let mut profiles: Vec<PathBuf> = read_dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("Profile "))
            })
            .collect();
        profiles.sort();
        dirs.extend(profiles.into_iter().take(5));
    }
    dirs
}

struct ParsedProfileAddons {
    descriptors: Vec<Descriptor>,
    fallback_manifest_urls: Vec<Url>,
}

fn read_latest_profile_from_leveldb(
    leveldb_dir: &Path,
    require_stremio_origin: bool,
) -> Option<(ParsedProfileAddons, u64, bool)> {
    let read_dir = fs::read_dir(leveldb_dir).ok()?;

    // Track the highest (seq, file_number) entry per user_key.
    let mut latest_by_key: HashMap<Vec<u8>, (u64, u64, bool, Vec<u8>)> = HashMap::new();

    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let is_table = matches!(ext.as_deref(), Some("ldb" | "sst"));
        let is_log = matches!(ext.as_deref(), Some("log"));
        if !is_table && !is_log {
            continue;
        }

        if let Ok(meta) = fs::metadata(&path)
            && meta.len() > MAX_LEVELDB_FILE_BYTES
        {
            continue;
        }

        let file_num = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);

        let Ok(bytes) = read_file_shared(&path) else {
            continue;
        };

        let entries = if is_table {
            parse_leveldb_sstable(&bytes)
        } else {
            parse_leveldb_log(&bytes)
        };

        for item in entries {
            if !is_stremio_profile_key(&item.user_key, require_stremio_origin) {
                continue;
            }
            let rank = (item.seq, file_num);
            let replace = match latest_by_key.get(&item.user_key) {
                None => true,
                Some((prev_seq, prev_file, _, _)) => rank >= (*prev_seq, *prev_file),
            };
            if replace {
                latest_by_key.insert(
                    item.user_key,
                    (item.seq, file_num, item.is_put, item.value),
                );
            }
        }
    }

    let mut best: Option<BestProfileCandidate> = None;

    for (_key, (seq, _file_num, is_put, raw_val)) in latest_by_key {
        if !is_put || raw_val.is_empty() {
            continue;
        }
        let Some(json_str) = decode_chromium_storage_value(&raw_val) else {
            continue;
        };
        let Some((parsed, auth_present)) = parse_profile_addons_json(&json_str) else {
            continue;
        };
        let total = parsed.descriptors.len() + parsed.fallback_manifest_urls.len();
        if total == 0 {
            continue;
        }
        let custom_count = parsed
            .descriptors
            .iter()
            .filter(|d| !d.flags.official)
            .count()
            + parsed.fallback_manifest_urls.len();
        let score = (custom_count > 0, auth_present, custom_count, total, seq);
        let replace = match &best {
            None => true,
            Some((best_score, _, _, _)) => score > *best_score,
        };
        if replace {
            best = Some((score, parsed, seq, auth_present));
        }
    }

    best.map(|(_, parsed, seq, auth_present)| (parsed, seq, auth_present))
}

fn read_latest_library_from_leveldb(
    leveldb_dir: &Path,
    require_stremio_origin: bool,
) -> Option<(LibraryBucket, u64)> {
    let read_dir = fs::read_dir(leveldb_dir).ok()?;
    let mut latest_by_key: HashMap<Vec<u8>, (u64, u64, bool, Vec<u8>)> = HashMap::new();

    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let is_table = matches!(ext.as_deref(), Some("ldb" | "sst"));
        let is_log = matches!(ext.as_deref(), Some("log"));
        if !is_table && !is_log {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path)
            && meta.len() > MAX_LEVELDB_FILE_BYTES
        {
            continue;
        }
        let file_num = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let Ok(bytes) = read_file_shared(&path) else {
            continue;
        };
        let entries = if is_table {
            parse_leveldb_sstable(&bytes)
        } else {
            parse_leveldb_log(&bytes)
        };
        for item in entries {
            if !is_stremio_library_key(&item.user_key, require_stremio_origin) {
                continue;
            }
            let rank = (item.seq, file_num);
            let replace = match latest_by_key.get(&item.user_key) {
                None => true,
                Some((prev_seq, prev_file, _, _)) => rank >= (*prev_seq, *prev_file),
            };
            if replace {
                latest_by_key.insert(
                    item.user_key,
                    (item.seq, file_num, item.is_put, item.value),
                );
            }
        }
    }

    let mut merged = LibraryBucket::new(None, Vec::new());
    let mut max_seq = 0u64;

    for (_key, (seq, _file_num, is_put, raw_val)) in latest_by_key {
        if !is_put || raw_val.is_empty() {
            continue;
        }
        let Some(json_str) = decode_chromium_storage_value(&raw_val) else {
            continue;
        };
        if let Some(bucket) = parse_library_bucket_json(&json_str)
            && !bucket.items.is_empty()
        {
            max_seq = max_seq.max(seq);
            merged.merge_bucket(bucket);
        }
    }

    // Ensure local zero-account ownership (`uid = None`).
    merged.uid = None;
    if merged.items.is_empty() {
        None
    } else {
        Some((merged, max_seq))
    }
}

fn is_stremio_library_key(user_key: &[u8], require_stremio_origin: bool) -> bool {
    let suffixes: &[&[u8]] = &[
        b"\x01library_recent",
        b"\x00library_recent",
        b"library_recent",
        b"\x01library",
        b"\x00library",
        b"library",
        b"\x00l\x00i\x00b\x00r\x00a\x00r\x00y\x00_\x00r\x00e\x00c\x00e\x00n\x00t",
        b"\x00l\x00i\x00b\x00r\x00a\x00r\x00y",
    ];
    if !suffixes.iter().any(|s| user_key.ends_with(s)) {
        return false;
    }

    let key_lower = String::from_utf8_lossy(user_key).to_ascii_lowercase();
    let has_stremio_origin = key_lower.contains("stremio.com") || key_lower.contains("strem.io");

    if require_stremio_origin {
        has_stremio_origin
    } else {
        has_stremio_origin
            || key_lower.contains("localhost")
            || key_lower.contains("127.0.0.1")
            || user_key == b"library_recent"
            || user_key == b"library"
    }
}

fn parse_library_bucket_json(json_str: &str) -> Option<LibraryBucket> {
    let trimmed = json_str.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    if let Ok(mut bucket) = serde_json::from_str::<LibraryBucket>(trimmed) {
        // Strip Stremio cloud uid so the bucket stays 100% local.
        bucket.uid = None;
        return Some(bucket);
    }

    // Resilient per-item fallback if one historical entry has a legacy schema quirk.
    let root: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let items_map = root.get("items")?.as_object()?;
    let mut parsed_items = Vec::with_capacity(items_map.len());
    for raw_item in items_map.values() {
        if let Ok(item) = serde_json::from_value::<LibraryItem>(raw_item.clone()) {
            parsed_items.push(item);
        }
    }
    if parsed_items.is_empty() {
        None
    } else {
        Some(LibraryBucket::new(None, parsed_items))
    }
}

fn read_file_shared(path: &Path) -> io::Result<Vec<u8>> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    let mut file = opts.open(path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    Ok(buf)
}

fn is_stremio_profile_key(user_key: &[u8], require_stremio_origin: bool) -> bool {
    // Chromium LocalStorage keys look like:
    //   "_https://web.stremio.com\x00\x01profile"
    //   "_https://app.strem.io\x00\x01profile"
    //   "_https://web.stremio.com\x00\x00p\x00r\x00o\x00f\x00i\x00l\x00e" (UTF-16 key)
    let is_ascii_profile = user_key.ends_with(b"\x01profile")
        || user_key.ends_with(b"\x00profile")
        || user_key == b"profile";
    let is_utf16_profile = user_key.ends_with(b"\x00p\x00r\x00o\x00f\x00i\x00l\x00e");
    if !is_ascii_profile && !is_utf16_profile {
        return false;
    }

    let key_lower = String::from_utf8_lossy(user_key).to_ascii_lowercase();
    let has_stremio_origin = key_lower.contains("stremio.com") || key_lower.contains("strem.io");

    if require_stremio_origin {
        has_stremio_origin
    } else {
        has_stremio_origin
            || key_lower.contains("localhost")
            || key_lower.contains("127.0.0.1")
            || user_key == b"profile"
    }
}

fn decode_chromium_storage_value(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    match raw[0] {
        // 0x00 => UTF-16LE encoded string
        0x00 => {
            let payload = &raw[1..];
            if payload.len() < 2 {
                return None;
            }
            let units: Vec<u16> = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
        // 0x01 => Latin-1 / UTF-8 encoded string
        0x01 => {
            let payload = &raw[1..];
            Some(match std::str::from_utf8(payload) {
                Ok(s) => s.to_owned(),
                Err(_) => payload.iter().map(|&b| b as char).collect(),
            })
        }
        // Raw JSON fallback
        b'{' => std::str::from_utf8(raw).ok().map(str::to_owned),
        _ => None,
    }
}

fn parse_profile_addons_json(json_str: &str) -> Option<(ParsedProfileAddons, bool)> {
    let trimmed = json_str.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let root: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let obj = root.as_object()?;

    // Check only whether an auth block existed (for freshness tie-breaking) —
    // NEVER read, retain, or log any credentials/tokens/emails from it.
    let auth_present = obj.get("auth").is_some_and(|v| !v.is_null());

    let addons_arr = obj.get("addons")?.as_array()?;
    let mut descriptors = Vec::with_capacity(addons_arr.len());
    let mut fallback_manifest_urls = Vec::new();

    for raw_addon in addons_arr {
        if let Ok(mut descriptor) = serde_json::from_value::<Descriptor>(raw_addon.clone()) {
            // Normalize `stremio://` scheme to `https://` for clean desktop fetches.
            if descriptor.transport_url.scheme() == "stremio"
                && let Ok(fixed) = Url::parse(&normalize_transport_url(
                    descriptor.transport_url.as_str(),
                ))
            {
                descriptor.transport_url = fixed;
            }
            descriptors.push(descriptor);
        } else if let Some(url_str) = raw_addon
            .get("transportUrl")
            .and_then(serde_json::Value::as_str)
            && let Ok(url) = Url::parse(&normalize_transport_url(url_str))
            && matches!(url.scheme(), "https" | "http")
        {
            fallback_manifest_urls.push(url);
        }
    }

    Some((
        ParsedProfileAddons {
            descriptors,
            fallback_manifest_urls,
        },
        auth_present,
    ))
}

// ============================================================================
// Pure-Rust LevelDB SSTable (.ldb / .sst) + WAL (.log) + Snappy Decoder
// ============================================================================

fn read_varint64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let byte = buf[*pos];
        *pos += 1;
        result |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn snappy_decompress(src: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0usize;
    let uncompressed_len = usize::try_from(read_varint64(src, &mut i)?).ok()?;
    if uncompressed_len > MAX_DECOMPRESSED_BLOCK_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(uncompressed_len.min(1024 * 1024));

    while i < src.len() {
        let tag = src[i];
        i += 1;
        match tag & 0x03 {
            // Literal
            0 => {
                let len_tag = (tag >> 2) as usize;
                let len = if len_tag < 60 {
                    len_tag + 1
                } else {
                    let extra = len_tag - 59; // 1..=4
                    if i + extra > src.len() {
                        return None;
                    }
                    let mut n = 0usize;
                    for b_idx in 0..extra {
                        n |= (src[i + b_idx] as usize) << (8 * b_idx);
                    }
                    i += extra;
                    n.checked_add(1)?
                };
                if i.checked_add(len)? > src.len() || out.len().checked_add(len)? > uncompressed_len
                {
                    return None;
                }
                out.extend_from_slice(&src[i..i + len]);
                i += len;
            }
            // Copy with 1-byte offset
            1 => {
                if i >= src.len() {
                    return None;
                }
                let len = (((tag >> 2) & 0x07) as usize) + 4;
                let offset = (((tag & 0xe0) as usize) << 3) | (src[i] as usize);
                i += 1;
                snappy_copy(&mut out, offset, len, uncompressed_len)?;
            }
            // Copy with 2-byte offset
            2 => {
                if i + 2 > src.len() {
                    return None;
                }
                let len = ((tag >> 2) as usize) + 1;
                let offset = u16::from_le_bytes([src[i], src[i + 1]]) as usize;
                i += 2;
                snappy_copy(&mut out, offset, len, uncompressed_len)?;
            }
            // Copy with 4-byte offset
            _ => {
                if i + 4 > src.len() {
                    return None;
                }
                let len = ((tag >> 2) as usize) + 1;
                let offset =
                    u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]) as usize;
                i += 4;
                snappy_copy(&mut out, offset, len, uncompressed_len)?;
            }
        }
    }

    if out.len() != uncompressed_len {
        return None;
    }
    Some(out)
}

fn snappy_copy(out: &mut Vec<u8>, offset: usize, len: usize, limit: usize) -> Option<()> {
    if offset == 0 || offset > out.len() || out.len().checked_add(len)? > limit {
        return None;
    }
    for _ in 0..len {
        let byte = out[out.len() - offset];
        out.push(byte);
    }
    Some(())
}

fn read_sstable_block(data: &[u8], offset: u64, size: u64) -> Option<Vec<u8>> {
    let off = usize::try_from(offset).ok()?;
    let sz = usize::try_from(size).ok()?;
    let end = off.checked_add(sz)?;
    if end.checked_add(1)? > data.len() {
        return None;
    }
    let raw = &data[off..end];
    match data[end] {
        0 => Some(raw.to_vec()),
        1 => snappy_decompress(raw),
        _ => None,
    }
}

fn parse_block_kvs(block: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    if block.len() < 4 {
        return Vec::new();
    }
    let num_restarts = u32::from_le_bytes([
        block[block.len() - 4],
        block[block.len() - 3],
        block[block.len() - 2],
        block[block.len() - 1],
    ]) as usize;
    let restarts_bytes = match num_restarts.checked_mul(4).and_then(|n| n.checked_add(4)) {
        Some(n) if n <= block.len() => n,
        _ => return Vec::new(),
    };
    let end = block.len() - restarts_bytes;

    let mut pos = 0usize;
    let mut prev_key = Vec::<u8>::new();
    let mut items = Vec::new();

    while pos < end {
        let Some(shared) = read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        let Some(non_shared) =
            read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        let Some(val_len) = read_varint64(block, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        if shared > prev_key.len()
            || pos
                .checked_add(non_shared)
                .and_then(|p| p.checked_add(val_len))
                .is_none_or(|p| p > end)
        {
            break;
        }
        let mut key = Vec::with_capacity(shared + non_shared);
        key.extend_from_slice(&prev_key[..shared]);
        key.extend_from_slice(&block[pos..pos + non_shared]);
        pos += non_shared;
        let value = block[pos..pos + val_len].to_vec();
        pos += val_len;
        prev_key = key.clone();
        items.push((key, value));
    }

    items
}

fn parse_leveldb_sstable(data: &[u8]) -> Vec<LevelDbEntry> {
    if data.len() < 48 {
        return Vec::new();
    }
    let magic = u64::from_le_bytes(data[data.len() - 8..].try_into().unwrap());
    if magic != LEVELDB_TABLE_MAGIC {
        return Vec::new();
    }
    let footer = &data[data.len() - 48..data.len() - 8];
    let mut pos = 0usize;
    let Some(_meta_off) = read_varint64(footer, &mut pos) else {
        return Vec::new();
    };
    let Some(_meta_sz) = read_varint64(footer, &mut pos) else {
        return Vec::new();
    };
    let Some(idx_off) = read_varint64(footer, &mut pos) else {
        return Vec::new();
    };
    let Some(idx_sz) = read_varint64(footer, &mut pos) else {
        return Vec::new();
    };

    let Some(idx_block) = read_sstable_block(data, idx_off, idx_sz) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (_idx_key, handle) in parse_block_kvs(&idx_block) {
        let mut hp = 0usize;
        let (Some(blk_off), Some(blk_sz)) = (
            read_varint64(&handle, &mut hp),
            read_varint64(&handle, &mut hp),
        ) else {
            continue;
        };
        let Some(blk) = read_sstable_block(data, blk_off, blk_sz) else {
            continue;
        };
        for (internal_key, value) in parse_block_kvs(&blk) {
            if internal_key.len() < 8 {
                continue;
            }
            let split = internal_key.len() - 8;
            let trailer = u64::from_le_bytes(internal_key[split..].try_into().unwrap());
            let value_type = (trailer & 0xff) as u8;
            if value_type > 1 {
                continue;
            }
            out.push(LevelDbEntry {
                user_key: internal_key[..split].to_vec(),
                seq: trailer >> 8,
                is_put: value_type == 1,
                value,
            });
        }
    }
    out
}

fn parse_leveldb_log(data: &[u8]) -> Vec<LevelDbEntry> {
    let mut entries = Vec::new();
    let mut fragment = Vec::<u8>::new();
    let mut in_fragment = false;
    let mut block_start = 0usize;

    while block_start < data.len() {
        let block_end = (block_start + LEVELDB_LOG_BLOCK_SIZE).min(data.len());
        let mut offset = block_start;
        while offset + 7 <= block_end {
            let length = u16::from_le_bytes([data[offset + 4], data[offset + 5]]) as usize;
            let rec_type = data[offset + 6];
            offset += 7;
            if rec_type == 0 {
                // Zero-padded block trailer
                break;
            }
            if offset + length > block_end {
                in_fragment = false;
                fragment.clear();
                break;
            }
            let payload = &data[offset..offset + length];
            offset += length;

            match rec_type {
                // Full record
                1 => {
                    in_fragment = false;
                    fragment.clear();
                    decode_write_batch(payload, &mut entries);
                }
                // First fragment
                2 => {
                    fragment.clear();
                    fragment.extend_from_slice(payload);
                    in_fragment = true;
                }
                // Middle fragment
                3 => {
                    if in_fragment {
                        if fragment.len() + payload.len() <= MAX_DECOMPRESSED_BLOCK_BYTES {
                            fragment.extend_from_slice(payload);
                        } else {
                            in_fragment = false;
                            fragment.clear();
                        }
                    }
                }
                // Last fragment
                4 => {
                    if in_fragment {
                        if fragment.len() + payload.len() <= MAX_DECOMPRESSED_BLOCK_BYTES {
                            fragment.extend_from_slice(payload);
                            decode_write_batch(&fragment, &mut entries);
                        }
                        in_fragment = false;
                        fragment.clear();
                    }
                }
                _ => {
                    in_fragment = false;
                    fragment.clear();
                    break;
                }
            }
        }
        block_start += LEVELDB_LOG_BLOCK_SIZE;
    }

    entries
}

fn decode_write_batch(batch: &[u8], out: &mut Vec<LevelDbEntry>) {
    if batch.len() < 12 {
        return;
    }
    let base_seq = u64::from_le_bytes(batch[0..8].try_into().unwrap());
    let count = u32::from_le_bytes(batch[8..12].try_into().unwrap());
    let mut pos = 12usize;

    for idx in 0..count {
        if pos >= batch.len() {
            break;
        }
        let tag = batch[pos];
        pos += 1;
        let seq = base_seq.saturating_add(idx as u64);
        match tag {
            // Put
            1 => {
                let Some(klen) =
                    read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
                else {
                    break;
                };
                if pos.checked_add(klen).is_none_or(|p| p > batch.len()) {
                    break;
                }
                let key = batch[pos..pos + klen].to_vec();
                pos += klen;

                let Some(vlen) =
                    read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
                else {
                    break;
                };
                if pos.checked_add(vlen).is_none_or(|p| p > batch.len()) {
                    break;
                }
                let value = batch[pos..pos + vlen].to_vec();
                pos += vlen;

                out.push(LevelDbEntry {
                    user_key: key,
                    seq,
                    is_put: true,
                    value,
                });
            }
            // Delete
            0 => {
                let Some(klen) =
                    read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
                else {
                    break;
                };
                if pos.checked_add(klen).is_none_or(|p| p > batch.len()) {
                    break;
                }
                let key = batch[pos..pos + klen].to_vec();
                pos += klen;

                out.push(LevelDbEntry {
                    user_key: key,
                    seq,
                    is_put: false,
                    value: Vec::new(),
                });
            }
            _ => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    #[test]
    fn snappy_decodes_literals_and_overlapping_copies() {
        // Compress "abcabcabcabc" = literal "abc" + copy1(offset=3, len=9)
        let mut compressed = Vec::new();
        encode_varint(12, &mut compressed);
        // literal len 3 => ((3-1) << 2) | 0 = 8
        compressed.push(2 << 2);
        compressed.extend_from_slice(b"abc");
        // copy1 len=9 => ((9-4) << 2) | 1 = 21, offset=3
        compressed.push((5 << 2) | 1);
        compressed.push(3);

        let decoded = snappy_decompress(&compressed).expect("valid snappy");
        assert_eq!(decoded, b"abcabcabcabc");
    }

    #[test]
    fn decodes_chromium_utf16_and_utf8_values() {
        let sample = r#"{"auth":{"key":"secret-never-kept"},"addons":[]}"#;

        let mut utf8_raw = vec![0x01];
        utf8_raw.extend_from_slice(sample.as_bytes());
        assert_eq!(
            decode_chromium_storage_value(&utf8_raw).as_deref(),
            Some(sample)
        );

        let mut utf16_raw = vec![0x00];
        for unit in sample.encode_utf16() {
            utf16_raw.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            decode_chromium_storage_value(&utf16_raw).as_deref(),
            Some(sample)
        );
    }

    #[test]
    fn parses_profile_addons_and_ignores_auth() {
        let profile_json = r#"{
            "auth": { "key": "secret-token", "user": { "email": "user@example.com" } },
            "addons": [
                {
                    "transportUrl": "stremio://torrentio.example/manifest.json",
                    "manifest": {
                        "id": "com.example.torrentio",
                        "version": "0.0.15",
                        "name": "Torrentio RD",
                        "resources": ["stream"],
                        "types": ["movie", "series"],
                        "catalogs": []
                    },
                    "flags": { "official": false, "protected": false }
                }
            ]
        }"#;

        let (parsed, auth_present) =
            parse_profile_addons_json(profile_json).expect("valid profile json");
        assert!(auth_present);
        assert_eq!(parsed.descriptors.len(), 1);
        assert_eq!(parsed.descriptors[0].manifest.name, "Torrentio RD");
        assert_eq!(
            parsed.descriptors[0].transport_url.as_str(),
            "https://torrentio.example/manifest.json"
        );
    }

    #[test]
    fn wal_write_batch_put_and_delete_respect_sequence_order() {
        let mut batch = Vec::new();
        batch.extend_from_slice(&42u64.to_le_bytes()); // base_seq
        batch.extend_from_slice(&2u32.to_le_bytes()); // count = 2
        // Put key="k", val="v1" (seq 42)
        batch.push(1);
        encode_varint(1, &mut batch);
        batch.push(b'k');
        encode_varint(2, &mut batch);
        batch.extend_from_slice(b"v1");
        // Delete key="k" (seq 43)
        batch.push(0);
        encode_varint(1, &mut batch);
        batch.push(b'k');

        let mut log = Vec::new();
        log.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
        log.extend_from_slice(&(batch.len() as u16).to_le_bytes());
        log.push(1); // Full record
        log.extend_from_slice(&batch);

        let entries = parse_leveldb_log(&log);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].seq, 42);
        assert!(entries[0].is_put);
        assert_eq!(entries[1].seq, 43);
        assert!(!entries[1].is_put);
    }

    #[test]
    fn filters_duplicates_and_formats_names_only_summary() {
        let existing_json = r#"{
            "transportUrl": "https://cinemeta.example/manifest.json/",
            "manifest": {
                "id": "com.linvo.cinemeta",
                "version": "3.0.0",
                "name": "Cinemeta",
                "resources": ["meta"],
                "types": ["movie"],
                "catalogs": []
            }
        }"#;
        let new_json = r#"{
            "transportUrl": "https://torrentio.example/key=abc/manifest.json",
            "manifest": {
                "id": "com.stremio.torrentio",
                "version": "0.0.15",
                "name": "Torrentio RD",
                "resources": ["stream"],
                "types": ["movie"],
                "catalogs": []
            }
        }"#;
        let existing: Descriptor = serde_json::from_str(existing_json).unwrap();
        let new_addon: Descriptor = serde_json::from_str(new_json).unwrap();
        let discovered = DiscoveredStremioAddons {
            source_label: "Stremio Desktop".to_owned(),
            descriptors: vec![existing.clone(), new_addon],
            fallback_manifest_urls: Vec::new(),
        };

        let (to_install, fallbacks, skipped) = filter_new_addons(&[existing], &discovered);
        assert_eq!(to_install.len(), 1);
        assert_eq!(to_install[0].manifest.name, "Torrentio RD");
        assert!(fallbacks.is_empty());
        assert_eq!(skipped, 1);

        let summary = format_import_summary(
            &discovered.source_label,
            &[to_install[0].manifest.name.clone()],
            skipped,
        );
        assert!(summary.contains("Torrentio RD"));
        assert!(!summary.contains("key=abc"));
    }

    #[test]
    fn key_matcher_filters_browser_origins_strictly() {
        assert!(is_stremio_profile_key(
            b"_https://web.stremio.com\x00\x01profile",
            true
        ));
        assert!(is_stremio_profile_key(
            b"_https://app.strem.io\x00\x01profile",
            true
        ));
        assert!(!is_stremio_profile_key(
            b"_https://example.com\x00\x01profile",
            true
        ));
        assert!(!is_stremio_profile_key(
            b"_https://web.stremio.com\x00\x01settings",
            false
        ));
    }

    #[test]
    #[ignore = "reads local Stremio installation if present on developer machine"]
    fn local_machine_discovery_smoke() {
        if let Some(found) = discover_local_stremio_addons() {
            println!(
                "source={} descriptors={} fallbacks={}",
                found.source_label,
                found.descriptors.len(),
                found.fallback_manifest_urls.len()
            );
            for d in &found.descriptors {
                println!(
                    "  addon id={} name={} official={}",
                    d.manifest.id, d.manifest.name, d.flags.official
                );
            }
            assert!(!found.descriptors.is_empty() || !found.fallback_manifest_urls.is_empty());
        } else {
            println!("no local Stremio installation found");
        }

        if let Some(lib) = discover_local_stremio_library() {
            println!(
                "library source={} total={} bookmarked={} in_progress={}",
                lib.source_label, lib.total_count, lib.bookmarked_count, lib.in_progress_count
            );
            assert!(lib.total_count > 0);
            assert!(lib.bucket.uid.is_none());
        }
    }
}
