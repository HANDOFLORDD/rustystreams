use std::{
    env,
    ffi::{CStr, c_char, c_void},
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Instant,
};

use libloading::Library;

static CACHED_ORENDER_PROBE: OnceLock<Result<OrenderProbe, String>> = OnceLock::new();

const ORENDER_ABI_MAJOR: u32 = 0;
/// Actionable suffix included in every failed probe report.
const ORENDER_HINT: &str =
    "install Omniphony or set ORENDER_LIBRARY to a compatible liborender shared library";

type VersionFn = unsafe extern "C" fn() -> u32;
type BuildIdFn = unsafe extern "C" fn() -> *const c_char;
type SpatialQueryFn = unsafe extern "C" fn(*const c_void) -> i32;

/// Result of a successful `liborender` probe.
///
/// The probe owns the validated module handle (through `_module`) so the
/// library stays mapped for the process lifetime:
///
/// * libmpv loads the same library again when `ad-orender-library` is applied;
///   keeping our reference means the OS loader only bumps the module refcount
///   instead of running `DllMain` a second time.
/// * Audio track switches never unload/reload the decoder plugin.
/// * Exactly one handle is retained per process (inside [`CACHED_ORENDER_PROBE`]);
///   failed probes drop their library immediately, so nothing leaks.
#[derive(Clone)]
pub(crate) struct OrenderProbe {
    pub path: PathBuf,
    pub minor: u32,
    pub build_id: Option<String>,
    pub spatial_query: &'static str,
    /// Keeps the validated module mapped; intentionally write-only.
    _module: Arc<Library>,
}

impl fmt::Debug for OrenderProbe {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OrenderProbe")
            .field("path", &self.path)
            .field("minor", &self.minor)
            .field("build_id", &self.build_id)
            .field("spatial_query", &self.spatial_query)
            .finish_non_exhaustive()
    }
}

/// Probes for a compatible Omniphony `liborender` runtime once per process and
/// returns the cached result.
///
/// The probe never blocks on network or user input: it only checks candidate
/// paths and loads an existing shared library. When Omniphony is not installed
/// every path-like candidate is rejected with a single `is_file` check (no
/// loader call at all); bare library names fall back to the OS loader, which
/// fails in microseconds when the library is absent. The outcome (success or
/// failure) is cached in a `OnceLock`, so repeated engine starts are free.
pub(crate) fn probe_orender() -> Result<OrenderProbe, String> {
    CACHED_ORENDER_PROBE
        .get_or_init(probe_orender_uncached)
        .clone()
}

fn probe_orender_uncached() -> Result<OrenderProbe, String> {
    let started = Instant::now();
    let result = probe_orender_inner();
    match &result {
        Ok(probe) => tracing::debug!(
            path = %probe.path.display(),
            abi_minor = probe.minor,
            elapsed_ms = started.elapsed().as_millis(),
            "liborender probe succeeded"
        ),
        Err(error) => tracing::debug!(
            elapsed_ms = started.elapsed().as_millis(),
            %error,
            "liborender probe found no usable runtime"
        ),
    }
    result
}

fn probe_orender_inner() -> Result<OrenderProbe, String> {
    if let Some(explicit) = env::var_os("ORENDER_LIBRARY").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(explicit);
        return inspect_library(&path)
            .map_err(|error| format!("ORENDER_LIBRARY={}: {error}", path.display()));
    }

    let candidates = library_candidates();
    let mut failures = Vec::with_capacity(candidates.len());
    for candidate in &candidates {
        if candidate_requires_existing_file(candidate) && !candidate.is_file() {
            failures.push(format!("{}: file not found", candidate.display()));
            continue;
        }
        match inspect_library(candidate) {
            Ok(probe) => return Ok(probe),
            Err(error) => failures.push(format!("{}: {error}", candidate.display())),
        }
    }
    if failures.is_empty() {
        Err(format!(
            "no liborender candidates were available ({ORENDER_HINT})"
        ))
    } else {
        Err(format!(
            "no usable liborender ({ORENDER_HINT}): {}",
            failures.join("; ")
        ))
    }
}

fn inspect_library(path: &Path) -> Result<OrenderProbe, String> {
    // SAFETY: Loading executes the platform loader only. Every symbol is
    // validated before use and the library remains alive (moved into the
    // returned probe) while any resolved symbol could be called.
    let library = unsafe { Library::new(path) }.map_err(|error| error.to_string())?;
    // SAFETY: The Omniphony ABI contract fixes both version signatures.
    let major = unsafe { library.get::<VersionFn>(b"orender_version_major\0") }
        .map_err(|_| "missing orender_version_major".to_owned())?;
    // SAFETY: The Omniphony ABI contract fixes both version signatures.
    let minor = unsafe { library.get::<VersionFn>(b"orender_version_minor\0") }
        .map_err(|_| "missing orender_version_minor".to_owned())?;
    // SAFETY: Both symbols were resolved from this live library with their
    // frozen no-argument ABI signatures.
    let (major, minor) = unsafe { (major(), minor()) };
    if major != ORENDER_ABI_MAJOR {
        return Err(format!(
            "unsupported ABI {major}.{minor}; expected major {ORENDER_ABI_MAJOR}"
        ));
    }

    // ABI minor versions are additive. Gate the object query on symbol
    // presence, preferring the 0.6 name and accepting its 0.5 alias.
    let spatial_query = if unsafe {
        library
            .get::<SpatialQueryFn>(b"orender_has_objects\0")
            .is_ok()
    } {
        "orender_has_objects"
    } else if unsafe {
        library
            .get::<SpatialQueryFn>(b"orender_is_spatial\0")
            .is_ok()
    } {
        "orender_is_spatial"
    } else {
        return Err("missing object/spatial query symbol".to_owned());
    };

    let build_id = unsafe { library.get::<BuildIdFn>(b"orender_build_id\0") }
        .ok()
        .and_then(|build_id| {
            // SAFETY: Optional build-id uses the documented static C-string
            // return value and the library remains loaded for this copy.
            let value = unsafe { build_id() };
            (!value.is_null()).then(|| {
                // SAFETY: A non-null build-id is documented as null-terminated.
                unsafe { CStr::from_ptr(value) }
                    .to_string_lossy()
                    .into_owned()
            })
        });

    Ok(OrenderProbe {
        path: path.to_path_buf(),
        minor,
        build_id,
        spatial_query,
        _module: Arc::new(library),
    })
}

/// Human-readable reason why `SpatialAudioMode::BinauralHrtf` cannot be applied,
/// or `None` when `sofa_path` points at an existing SOFA file.
///
/// The message names the zero-file `Headphone Studio` profile so listeners
/// without a `.sofa` download immediately know what to pick instead.
// Wired into `SpatialAudioRuntime::unavailable_reason` during integration; the
// allow keeps `-D warnings` builds green if that wiring lands separately.
#[allow(dead_code)]
pub(crate) fn binaural_hrtf_unavailable_reason(sofa_path: Option<&Path>) -> Option<String> {
    match sofa_path {
        Some(path) if path.is_file() => None,
        Some(path) => Some(format!(
            "Binaural HRTF needs a SOFA file, but {} was not found (place default.sofa in the MPV config hrtf folder, set STREMIO_SOFA_PATH, or use the zero-file Headphone Studio audio profile)",
            path.display()
        )),
        None => Some(
            "Binaural HRTF needs a SOFA file (place default.sofa in the MPV config hrtf folder or set STREMIO_SOFA_PATH); the Headphone Studio audio profile provides zero-file crossfeed instead"
                .to_owned(),
        ),
    }
}

/// Status line for an active Binaural HRTF session, naming the SOFA file in use.
// Wired into `SpatialAudioRuntime::active_message` during integration; the
// allow keeps `-D warnings` builds green if that wiring lands separately.
#[allow(dead_code)]
pub(crate) fn binaural_hrtf_active_message(sofa_path: Option<&Path>) -> String {
    match sofa_path
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy())
    {
        Some(name) if !name.trim().is_empty() => format!("Binaural HRTF active ({name})"),
        _ => "Binaural HRTF active".to_owned(),
    }
}

/// True when `candidate` names a concrete file location (absolute or containing
/// a directory component), so `Path::is_file` can reject a missing candidate
/// without asking the OS loader to search. Bare library names (`orender.dll`,
/// `liborender.so.0`) are left to the platform loader.
fn candidate_requires_existing_file(candidate: &Path) -> bool {
    candidate.is_absolute()
        || candidate
            .parent()
            .is_some_and(|parent| !parent.as_os_str().is_empty())
}

fn library_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    push_studio_candidate(&mut candidates);
    if let Some(candidate) = executable_library_candidate() {
        push_unique(&mut candidates, candidate);
    }
    for name in system_library_names() {
        push_unique(&mut candidates, PathBuf::from(name));
    }
    candidates
}

fn executable_library_candidate() -> Option<PathBuf> {
    env::current_exe()
        .ok()?
        .parent()
        .map(|directory| directory.join(platform_library_name()))
}

fn push_studio_candidate(candidates: &mut Vec<PathBuf>) {
    #[cfg(target_os = "windows")]
    if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
        push_unique(
            candidates,
            PathBuf::from(local_app_data)
                .join("omniphony")
                .join("lib")
                .join("orender.dll"),
        );
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = env::var_os("HOME") {
        push_unique(
            candidates,
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("omniphony")
                .join("lib")
                .join("liborender.dylib"),
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let data_home = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
        if let Some(data_home) = data_home {
            push_unique(
                candidates,
                data_home
                    .join("omniphony")
                    .join("lib")
                    .join("liborender.so.0"),
            );
        }
    }
}

fn push_unique(candidates: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !candidates.contains(&candidate) {
        candidates.push(candidate);
    }
}

#[cfg(target_os = "windows")]
fn platform_library_name() -> &'static str {
    "orender.dll"
}

#[cfg(target_os = "macos")]
fn platform_library_name() -> &'static str {
    "liborender.dylib"
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_library_name() -> &'static str {
    "liborender.so.0"
}

#[cfg(target_os = "windows")]
fn system_library_names() -> &'static [&'static str] {
    &["orender.dll"]
}

#[cfg(target_os = "macos")]
fn system_library_names() -> &'static [&'static str] {
    &["liborender.dylib"]
}

#[cfg(all(unix, not(target_os = "macos")))]
fn system_library_names() -> &'static [&'static str] {
    &["liborender.so.0", "liborender.so"]
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        binaural_hrtf_active_message, binaural_hrtf_unavailable_reason,
        candidate_requires_existing_file, executable_library_candidate, inspect_library,
        library_candidates,
    };

    #[test]
    fn candidates_should_include_liborender_beside_executable() {
        let expected = executable_library_candidate()
            .expect("the test executable should have a parent directory");

        assert!(
            library_candidates().contains(&expected),
            "missing executable-adjacent candidate: {}",
            expected.display()
        );
    }

    #[test]
    fn candidates_are_unique() {
        let candidates = library_candidates();
        let mut unique = candidates.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(candidates.len(), unique.len(), "candidates: {candidates:?}");
        assert!(!candidates.is_empty());
    }

    #[test]
    fn existence_precheck_only_applies_to_path_like_candidates() {
        assert!(!candidate_requires_existing_file(Path::new("orender.dll")));
        assert!(!candidate_requires_existing_file(Path::new(
            "liborender.so.0"
        )));
        assert!(candidate_requires_existing_file(
            &Path::new("omniphony").join("lib").join("orender.dll")
        ));
        assert!(candidate_requires_existing_file(
            &std::env::temp_dir().join("orender.dll")
        ));
    }

    #[test]
    fn inspect_library_reports_loader_error_for_missing_path() {
        let missing = std::env::temp_dir().join("rustystreams-missing-orender-probe-4f81.dll");
        assert!(!missing.exists());
        let error = inspect_library(&missing).expect_err("missing library must not load");
        assert!(!error.trim().is_empty());
    }

    #[test]
    fn binaural_hrtf_messages_are_actionable() {
        let none = binaural_hrtf_unavailable_reason(None)
            .expect("a missing SOFA path must produce a reason");
        assert!(none.contains("SOFA file"), "{none}");
        assert!(none.contains("STREMIO_SOFA_PATH"), "{none}");
        assert!(none.contains("Headphone Studio"), "{none}");

        let missing = std::env::temp_dir().join("rustystreams-missing-default.sofa");
        let missing_reason = binaural_hrtf_unavailable_reason(Some(&missing))
            .expect("a nonexistent SOFA path must produce a reason");
        assert!(missing_reason.contains("was not found"), "{missing_reason}");
        assert!(
            missing_reason.contains(&missing.display().to_string()),
            "{missing_reason}"
        );
        assert!(
            missing_reason.contains("Headphone Studio"),
            "{missing_reason}"
        );

        let existing = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("spatial_audio.rs");
        assert!(binaural_hrtf_unavailable_reason(Some(&existing)).is_none());

        assert_eq!(
            binaural_hrtf_active_message(Some(Path::new("/hrtf/default.sofa"))),
            "Binaural HRTF active (default.sofa)"
        );
        assert_eq!(binaural_hrtf_active_message(None), "Binaural HRTF active");
        assert_eq!(
            binaural_hrtf_active_message(Some(Path::new(""))),
            "Binaural HRTF active"
        );
    }
}
