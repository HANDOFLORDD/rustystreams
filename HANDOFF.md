# RustyStreams — Engineering Handoff

RustyStreams is a hard fork of [`stremio-native`](https://github.com/stremio-native/stremio-native)
v1.0.6 (GPL-3.0-only) focused on Windows: lazy media engines, an on-demand
torrent backend, bounded memory, zero console flashes, bounded shutdown, and a
clean rebrand that keeps full Stremio Addon Protocol / `stremio-core`
account-sync compatibility.

Upstream attribution lives in [`NOTICE`](NOTICE). This file covers the
engineering changes, measured benchmarks, and the map the UI designer needs for
an Obsidian-OLED visual overhaul.

---

## 1. Benchmarks — Before vs After

**Test machine:** Windows 11 x64, 16 logical CPUs, 33.4 GB RAM, NVIDIA GeForce
RTX 3070 (driver 616.64). Release builds, 12 s idle wait after startup, the
main process plus its crash-monitor child summed. Measured with
[`scripts/measure_app.ps1`](scripts/measure_app.ps1)
(`Get-Process` `WorkingSet64` + `PrivateMemorySize64`).
"Cold" = first launch with an empty data directory; "warm" = second launch.

| Metric | Before (`stremio-native.exe`, upstream v1.0.6) | After (`rustystreams.exe`) | Change |
| --- | --- | --- | --- |
| Startup (first log line → `background application startup completed`) | 515.8 ms cold / 328.8 ms warm | ~466 ms cold (first-run onboarding) / 194–224 ms warm (3 runs, median 200 ms) | −55% cold / −39% warm |
| Window visible (`MainWindowHandle` ≠ 0) | 815 ms cold / 154 ms warm | 726 ms cold / 150–154 ms warm | same/faster |
| **Main process Working Set (idle)** | **805.7 MB cold / 774.8 MB warm** | **166.5–169.8 MB** (median 168.7 MB) | **−78%** |
| **Main process Private bytes (idle)** | **774.8 MB cold / 759.4 MB warm** | **261.0–266.6 MB** (median 261.4 MB) | **−66%** |
| **Process-tree Working Set (idle)** | **824.4 MB cold / 793.4 MB warm** | **185.2–188.5 MB** (median 187.6 MB) | **−76%** |
| **Process-tree Private bytes (idle)** | **795.5 MB cold / 780.1 MB warm** | **281.7–287.3 MB** (median 282.1 MB) | **−64%** |
| Process count | 2 (app + crash monitor) | 2 (app + crash monitor) | 0 |
| Graceful close via `WM_CLOSE` | 328–334 ms | 208–221 ms (median 215 ms) | −35% |
| Leftover processes after close | 0 | 0 | clean |

Raw measurement snapshots used for this table are reproducible with
`scripts/measure_app.ps1` (pass `-Exe target\release\rustystreams.exe
-LogPath %LOCALAPPDATA%\RustyStreams\logs\rustystreams.log`).

### Where the memory goes now

`RUSTYSTREAMS_MEM_TRACE=1` prints process memory at startup milestones
(`app/src/process.rs::trace_memory`); `scripts/mem_timeline.ps1` samples the
process every 20 ms. On the test machine a warm idle run breaks down as:

| Milestone | Working Set | Private bytes |
| --- | --- | --- |
| After logger / crash monitor up | 26 MB | 29 MB |
| After `MainWindow::new()` (no libmpv, no render targets, no server) | 45 MB | 61 MB |
| After first window paint / GL context (Auth shell) | 114–130 MB | 199–210 MB |
| After startup completes, before any catalog data | 124 MB | 208 MB |
| Idle after 12 s (catalogs + posters decoded, caches bounded) | **~169 MB** | **~261 MB** |

What is left is the Slint/Skia OpenGL shell and the NVIDIA driver's commit
for that context (a minimal 1280×720 Slint+Skia window with one gradient uses
~82 MB private on this machine; the rest is the real UI, the 28 MiB bounded
poster/backdrop caches, and the loaded catalog models).

**Honest note on the `<150 MB` target:** the upstream issue's ~580 MB was
almost entirely the three eager libmpv instances, the eager double-buffered
video targets, and the eager libtorrent stream-server; those are gone and no
libmpv instance or torrent engine exists while browsing. Working Set dropped
from ~805 MB to ~169 MB (main) / ~188 MB (tree). Private bytes remain
~261 MB (main) / ~282 MB (tree) because the Slint Skia-OpenGL renderer +
NVIDIA driver alone commit ~140–160 MB before any application data (a bare
Slint window reproduces most of it), so getting the *private bytes* below
150 MB on this GPU would require
changing the UI renderer (e.g. software/femtovg backend) rather than more
engine laziness. The UI-renderer cost grows with GPU texturing of oversized
images — which is why bundling `intro-background.png` at 1920×1080 alone cost
+75 MB private (measured with a minimal harness) until it was pre-scaled to
1280×720.

---

### Pass 2 benchmark update (final binary after the post-audit pass)

Same test machine, `scripts/measure_app.ps1`, 12 s idle after startup, warm
runs 1–4 of the final `target\release\rustystreams.exe` (first launch after
replacing the exe is slower: 584 ms to window / 696 ms wall, Defender/cold
shell; runs 2–4 are the steady-state numbers cited below).

| Metric | Before (upstream v1.0.6 warm) | Pass 1 (`7037ae9`, warm) | Pass 2 final (warm) | Pass 2 vs Before |
| --- | --- | --- | --- | --- |
| Startup (log start → startup complete) | 328.8 ms | 194–224 ms (median 200 ms) | **185.8–194.5 ms (median 190.7 ms)** | −42% |
| Window visible (`MainWindowHandle` ≠ 0) | 154 ms | 150–154 ms | **147–157 ms** (runs 2–4; run 1 after rebuild 584 ms) | ≈same |
| **Main process Working Set (idle)** | **774.8 MB** | **168.7 MB** (166.5–169.8) | **61.4 MB** (58.8–69.5) | **−92%** |
| **Main process Private bytes (idle)** | **759.4 MB** | **261.4 MB** (261.0–266.6) | **233.2 MB** (227.9–237.7) | **−69%** |
| **Process-tree Working Set (idle)** | **793.4 MB** | **187.6 MB** (185.2–188.5) | **62.7 MB** (60.1–70.9) | **−92%** |
| **Process-tree Private bytes (idle)** | **780.1 MB** | **282.1 MB** (281.7–287.3) | **240.5 MB** (235.5–245.2) | **−69%** |
| Crash-monitor helper (WS / Private) | — | ~18.6 / ~20.7 MB | **1.33 / 7.56 MB** | — |
| Process count | 2 | 2 | 2 | 0 |
| Graceful close via `WM_CLOSE` | 328–334 ms | 208–221 ms | **215–222 ms (median 215 ms)** | −35% |
| Leftover processes after close | 0 | 0 | 0 | clean |

**Read the Working Set number carefully:** Pass 2 adds an explicit
`EmptyWorkingSet` / `SetProcessWorkingSetSizeEx(-1,-1)` trim (`process::
trim_working_set`) after startup, after the player parks and after the idle
server stops. Idle pages are therefore paged out (WS ~60 MB), while **private
commit is ~233 MB** — that is the honest steady-state memory footprint; pages
fault back into the working set as the user interacts. Private commit still
dropped ~28 MB from Pass 1 (11%) mostly by removing the eager `libmpv-2.dll`
import and capping Skia's GPU resource cache. The crash helper's WS dropped
from ~18.6 MB to 1.3 MB once it trims itself in its idle loop.

**Playback measurements (real 10 s 1280×720 MP4 served over local HTTP):**

- First playback after a fresh build (cold libmpv DLL load + mpv init):
  engine start ~4.35–4.41 s on the background `mpv-start` thread, first video
  frame ~4.5–4.7 s; UI stayed responsive throughout (`Responding` sampled
  every 100 ms during startup: 0 failures, max query 16–37 ms). The gpu
  pre-warm thread/device no longer blocks the UI thread (dedicated worker,
  release on close).
- Warm playback: engine start 10–12 ms, GPU pre-warm 119–131 ms, `Load` →
  `FileLoaded` 195–215 ms, first video frame **234–253 ms**. Closing the
  player (Esc) and opening a second video (park → restart) took **262 ms** to
  first frame with the same event pump and persistent player preferences
  intact. Previously a second open never delivered events at all (see 2.6).
- Player-open memory while decoding: ~625–710 MB WS / ~586–671 MB private
  (Pass 1 smoke used a fake magnet that never decoded video: 730.5 / 711.1 MB).
- After closing the player (+5 s): WS trimmed to **4.6–11.6 MB**, private
  ~260–390 MB (D3D11/NVIDIA driver pools linger), threads 108–114 → 49–51,
  `libmpv-2.dll` unloaded. With the magnet smoke test + idle server auto-park
  (test override `RUSTYSTREAMS_SERVER_IDLE_SECONDS=5`, production default
  180 s): player-open 625.2 MB WS / 585.8 MB private / 141 threads → 9 s after
  player close **6.3 MB WS / 277 MB private / 51 threads** with log line
  `stopping idle embedded stream-server after playback inactivity idle_seconds=5`.
- `dumpbin /DEPENDENTS target\release\rustystreams.exe`: 50 DLLs, **no
  `libmpv-2.dll`**. Copying the exe alone to an empty folder starts the app
  normally and a play attempt reports the friendly error
  `libmpv-2.dll was not found next to the RustyStreams executable…` (shown in
  the player after one recovery retry) instead of a delay-load crash.
- Idle 27 s log: 26 lines, no tray icon (`system tray icon disabled in
  settings`), no updater check, no core error events, no lazy-engine markers.
  Real playback log: **0 WARN/ERROR, 0 `MPV command failed` / `-9` warnings**,
  no recovery error on player close, no `UserNotLoggedIn` noise.
- `cargo test --workspace`: **376 passed, 0 failed** (1 ignored in upstream
  stream-server), exit 0.

---

## 2. What changed

### 2.1 Build, repo & provenance

- Fresh standalone git history (no upstream remote/branches), `LICENSE` intact,
  new `NOTICE` with GPL-3.0 §5 attribution to `perpetus` / `stremio-native`,
  `stremio-core`, `stream-server` (MIT) and ThumbFast (MPL-2.0 design
  reference), listing the RustyStreams modifications.
- `Cargo.toml`: workspace package `app` renamed to `rustystreams` (binary
  `target/release/rustystreams.exe`), workspace `authors` keeps upstream +
  contributors, `stream-server` now resolved from the vendored path
  `vendor/stream-server/server` instead of git.
- `vendor/stream-server/`: upstream `stremio-native/stream-server` at pinned
  rev `f585ab6` copied in and patched for Windows hidden subprocesses (see 2.4).
- `mpv.lock.json`: upstream pinned `20260610` release asset is no longer
  available on `shinchiro/mpv-winbuild-cmake` (HTTP 404). Updated the lock to
  the still-available pinned release `20261210`
  (`mpv-dev-x86_64-v3-20261210-git-afd386480c.7z`, mpv
  `v0.42.0-269-gafd386480`, client API 2.5, import lib hash unchanged), with
  archive/DLL/header/license hashes verified. The build script still downloads
  and SHA-256-verifies every artifact.
- `playback-mpv/build.rs`: fixed profile-directory detection. Cargo's current
  build layout is `<target>/<profile>/build/<pkg>/<hash>/out`; the old code
  walked up a fixed three levels and deployed `libmpv-2.dll` into
  `target/release/build/` instead of next to the executable. It now finds the
  `build` ancestor and deploys the DLL + `licenses/mpv/*` beside the binary as
  intended. (This was the reason `rustystreams.exe` needed the DLL copied
  manually for the baseline run.)
- `.gitignore`: tracks `README.md` again; new `README.md` with build steps.
- Local build prerequisites installed on this machine (not in the repo):
  rustup toolchain `nightly-2026-07-31` (per `rust-toolchain.toml`), LLVM 23
  (`LIBCLANG_PATH=C:\Program Files\LLVM\bin`), vcpkg at the manifest baseline
  with `x64-windows-v3-static-md-release` + repo triplets/port overlays
  (`vendor/libtorrent` 2.1.1, OpenSSL 3.6.0). See README for the exact command.

### 2.2 Lazy engines (Phase 2)

**Main libmpv (`app/src/mpv_integration.rs`, `playback-mpv`)**

- New lazy `PlaybackController` (defined in `mpv_integration.rs`, same
  `send()` surface as before). No `PlaybackRuntime` is started at app launch.
  Cosmetic commands issued at startup (subtitle scale/position, shader preset,
  spatial audio/Omniphony config) are queued (bounded to 64) and replayed when
  the first real playback command (`Load` / seek / pause / capture) starts the
  engine. `Stop` before any playback is a no-op.
- `NativePlayback::start` no longer creates any mpv instance, render target or
  decoder worker. It builds the shader coordinator, the lazy controller,
  `ThumbnailPreview`, `PreviewPlayer`, the event pump, and the renderer
  notifier only.
- `install_renderer` rewritten:
  - No MPV render context, no Skia/GL video textures and no GPU pre-warm at
    startup. The `RenderingSetup` callback does nothing.
  - When the player becomes visible: GPU pre-warm is spawned once, the render
    context is created against the window (shader capability probing runs
    then), and double-buffered textures are allocated at window size.
  - When the player is hidden/closed: the `RenderContext` is dropped (frees the
    double-buffered video textures), `PlaybackController::park()` stops the
    libmpv actor and releases the engine (decoders + buffers). The engine is
    started again on the next playback.
  - Rendering teardown drops the context and resets state as before.
- `PlaybackRuntime::shutdown` still joins the actor; on window close
  `NativePlayback::shutdown` releases thumbnail/preview workers and shuts down
  the engine; `AppSession::shutdown` bounds that join with a 2 s timeout.
- Startup log confirms the absence of `starting libmpv playback engine on
  demand` while browsing.

**Thumbnail & hover-trailer decoders (`thumbnail_preview.rs`,
`preview_player.rs`)**

- Both types refactored so the runtime lives behind a lazy starter closure and
  is owned by the controller object (`Arc` cycle avoided: the worker event sink
  holds only a `Weak` to the shared state).
- `ThumbnailPreview`: `prewarm()` (on `FileLoaded`) only records the source
  (`SourceState::Deferred`). The `mpv-thumbnail` worker is started on the first
  timeline hover; the source is loaded then, and the hover request is delivered
  in order. `unload()` (leaving the player) and `set_enabled(false)` shut the
  worker down and free its buffers; `shutdown()` does the same on app exit.
- `PreviewPlayer`: the `mpv-preview` worker is created on the first card hover
  that has a trailer; `dismiss()` stops playback and shuts the worker down so
  the decoder memory returns while browsing.
- Settings toggles (`thumbnail_previews_enabled`,
  `hover_trailer_previews_enabled`) continue to gate both.

**Embedded stream-server / libtorrent (`app/src/stream_server_host.rs`,
`app/src/mpv_integration.rs`, `app/src/main.rs`)**

- New `LocalServerHost`: holds an `AtomicBool` enable flag, the launch config
  (loopback `127.0.0.1:<torrent_port>`, streaming config/cache dirs), the
  optional running `ServerHandle`, cached base URL, a start mutex, and a
  start-in-flight debounce. `ensure_started()` starts
  `stream_server::start(ServerConfig::embedded())` via `spawn_blocking` with a
  20 s guard; `shutdown_blocking(timeout)` signals shutdown and reaps the
  server thread with a hard timeout.
- `finish_startup` no longer starts the server. `ProfileSettings
  .streaming_server_url` is set to the loopback URL as before, so core stream
  conversion still produces localhost URLs for torrents/archives/proxied
  streams, but nothing listens until needed. UI server status shows
  `On demand` (or `Direct only` when disabled).
- `NativePlaybackBridge::sync_player`: direct `http(s)://` URLs (and YouTube
  watch URLs via yt-dlp) go straight to libmpv. Only if the resolved URL points
  at the local torrent listener (`LocalServerHost::is_local_url`) and the
  server is not running does it call `request_local_server_start()`:
  - if the engine setting is disabled → player error explaining that this
    stream needs the local torrent engine;
  - otherwise start it asynchronously (debounced), dispatch core
    `ActionStreamingServer::Reload` so `streaming_server.base_url` and cast
    devices refresh, update `server_url`/`server_status`, then re-run
    `sync_player` from the latest model so the pending `Load` proceeds.
- This covers every playback entry point (play button, episode navigation,
  deep links, magnet drop/import) because they all pass through `sync_player`.
- New setting **Local torrent engine** (`config.local_torrent_engine_enabled`,
  default `true`): when toggled off, `LocalServerHost::set_enabled(false)`
  tears down a running server in the background and refuses future starts —
  "Direct HTTP(S) only" mode. Wired in `app.slint` (`settings-torrent-engine-enabled`),
  `pages/settings.slint` (`torrent-engine-enabled`, `change-torrent-engine-enabled`),
  and `models/settings.rs`.

**Tray & OS media controls**

- `app/src/tray/windows.rs`: the Slint `TrayPanel` popup window is no longer
  created at startup. `create()` only stores callbacks and creates the
  notification-area icon (message-only host window). `ensure_panel()` builds
  the panel on the first icon click and wires actions then. `TrayView` now
  holds an `Arc<TrayViewShared>` that caches update state/version flags and
  attaches to the panel when it is created. (Second Slint window = second
  Skia/GL surface.)
- `app/src/media_session.rs`: `MediaSession::attach(hwnd)` now only stores the
  HWND. Souvlaki `MediaControls::new` + `.attach(handler)` run lazily in
  `ensure_controls()` on the first metadata/playback update, so WinRT SMTC is
  not initialized for browsing-only sessions. Behaviour during playback is
  unchanged (title, album/cover art prepared as PNG, play/pause/seek, timeline,
  `keepawake` sleep inhibitor), and SMTC events still drive the player through
  the existing UI callbacks.

### 2.3 Image memory (`app/src/image_cache.rs`, `models/mod.rs`,
`models/details.rs`, `navigation.rs`, `app/ui/assets/images/*`)

- `ImageVariant { Poster, Backdrop }` size classes; cache keys are
  `ImageKey { url, variant }`.
  - `Poster` (catalog cards, episode thumbs, logos, avatars, events): decoded
    box ≤ **320×480**.
  - `Backdrop` (details hero): decoded box ≤ **1280×720**.
  - Images within the box keep the zero-copy fast path (decode straight into
    the Slint pixel buffer; RGB8 widened in one pass). Larger images are
    decoded then downscaled (`FilterType::Triangle`, aspect preserved) before
    they reach Slint.
- Caches: base `IMAGE_CACHE` 12 MiB + working set `REQUIRED_IMAGE_CACHE`
  16 MiB (45 s idle TTL) = **28 MiB cap total** (was 32 + 64 = 96 MiB).
  Weight = width × height × 4. Fetch queue/backoff state is keyed per variant.
  Refresh callbacks now pass `ImageKey`s; `models::refresh_cached_media_images`
  patches posters/logos/thumbnails from `Poster` keys and the detail hero from
  `Backdrop` keys.
- `get_backdrop_image_ref()` is used for `detail_background`;
  `image_cache::release_backdrop(url)` invalidates both caches for that URL and
  is called from `NavigationController::dispatch_and_project` whenever the
  details route is left or switches to a different media id.
- SMTC cover-art generation reuses the poster class.
- Bundled UI images with oversized sources were pre-scaled to their display
  size (lossless PNG re-encode, no UI layout change):
  `intro-background.png` 1920×1080 → 1280×720 (was 220 KB / 7.9 MB decoded),
  `default_avatar.png` 1398×1398 → 256×256, `anonymous.png` 792×792 → 256×256,
  `logo.png` 670×195 → 335×98. This alone removed ~75 MB of Skia/GPU memory for
  the auth/loading background.
- Other `moka` caches audited: `community_addons` (8 MiB, TTL 15 min),
  `ratings` (500 entries, 1 h), `debrid` (4096, 5 min), `media-integrations`
  response cache, `core-env` HTTP cache (DB-backed, 256 MiB disk/DB bound) are
  all bounded; no unbounded poster/backdrop maps were found.

### 2.4 Windows bug fixes (Phase 3)

**Zero console windows (`CREATE_NO_WINDOW = 0x0800_0000`)**

- App: new `app/src/process.rs` (`hide_console_window`,
  `hide_tokio_console_window`, `hidden_command`) and applied to every runtime
  spawn: `updater.rs` installer launch, `crash_handler.rs` restart, the
  crash-monitor helper (already had `configure_background_process`),
  `lock_handler.rs` `taskkill` (via `hidden_command`; `lsof`/`kill` are Unix
  only), `models/settings.rs` `explorer` open-logs. `crash_handler` restart and
  others use the shared helper.
- `vendor/stream-server`: new `enginefs/src/process.rs` helpers re-exported as
  `stream_server::{hide_console_window, hide_tokio_console_window}`; applied to
  `enginefs/src/engine.rs` (`ffmpeg` subtitle extraction, `ffprobe`),
  `enginefs/src/hls.rs` (`ffmpeg` probe — the two transcode paths already used
  `configure_low_impact_ffmpeg`), `server/src/routes/system.rs` (`ffmpeg`
  encoder probe + verification), `server/src/routes/casting.rs` (`ffmpeg`),
  `server/src/routes/ftp.rs` (`curl`), `server/src/ffmpeg_setup.rs`
  (`ffmpeg -version`), `server/src/ytdlp.rs` (now uses the shared helper), and
  `server/src/updater/installer.rs` (updater helper spawn).
- Removed direct `eprintln!` from `playback-mpv/src/thumbnail.rs` (GUI
  subsystem has no console); converted to `tracing::debug!`.

**Bounded clean shutdown (Issue #58)**

- `AppSession::shutdown` (`app/src/main.rs`): playback shutdown runs on a
  helper thread and is awaited at most 2 s (`SHUTDOWN_PLAYBACK_TIMEOUT`);
  `LocalServerHost::shutdown_blocking` waits at most 1.5 s
  (`SHUTDOWN_SERVER_TIMEOUT`) after signalling the embedded server; DB
  checkpoint is bounded to 1 s (`SHUTDOWN_DB_TIMEOUT`); the stream server's own
  graceful shutdown timeout is lowered to 800 ms. Failures are logged and exit
  continues.
- `main()` builds the Tokio runtime explicitly and calls
  `runtime.shutdown_timeout(2 s)` after `block_on`, so lingering blocking tasks
  cannot keep the process alive.
- Stream-server teardown reaps its thread via a helper thread + `recv_timeout`,
  and `ServerHandle::shutdown` errors from an already-stopped server are
  tolerated.

**Graceful startup error handling (Issue #61)**

- `main()` no longer returns a raw `Result` (which vanished silently for a
  `windows_subsystem` GUI). Runtime build errors and `run_application()` errors
  go through `report_fatal_startup_error()`: it appends a `FATAL STARTUP ERROR`
  line to `%LOCALAPPDATA%\RustyStreams\logs\rustystreams.log` (independent of
  the tracing logger) and shows a native `MessageBoxW` error dialog; only then
  does the process exit with code 1. Crash-helper startup failures use the same
  path.
- Removed the remaining startup-time `eprintln!` uses in `playback-mpv`.
- `RUSTYSTREAMS_MEM_TRACE` checkpoints (`process::trace_memory`) cover startup
  for future diagnostics at zero cost when unset.

**TheIntroDB API v4 (Issue #64)**

- `app/src/theintrodb.rs` now targets `https://api.theintrodb.org/v4/media`
  (v2/v3 are frozen and stop working 18 Jan 2027). Query parameters stay
  `imdb_id` / `tmdb_id` / `tvdb_id`, `season`, `episode`, `duration_ms`
  (season+episode only sent together); response schema (`intro`, `recap`,
  `credits`, `preview` with `start_ms`/`end_ms`) is unchanged. User-Agent is
  `TheIntroDB RustyStreams Client`. Request failures log at `debug` and yield
  an empty segment list instead of warning spam. URL construction was factored
  into `request_url()` with a unit test for the v4 endpoint.

**Windows SMTC (`souvlaki`)**

- Kept intact; display name `RustyStreams`, D-Bus name `rustystreams`,
  wake reverse-domain `com.rustystreams.desktop`, artist `RustyStreams`, AUMID
  `com.rustystreams.desktop`. Controls attach lazily (see 2.2) and then behave
  exactly as before: album art (PNG cached), title, play/pause, seek, timeline,
  next/previous, and the sleep inhibitor.

### 2.5 Rebrand (Phase 4)

| Item | Old | New |
| --- | --- | --- |
| Cargo package / binary | `stremio-native` / `stremio-native.exe` | `rustystreams` / `rustystreams.exe` |
| Window / tray / menu title | Stremio | RustyStreams |
| Data/cache root | `%LOCALAPPDATA%\stremio-native` | `%LOCALAPPDATA%\RustyStreams` |
| Main log | `logs\stremio.log` | `logs\rustystreams.log` |
| Crash dumps | `stremio-native-{ts}-{pid}-*.dmp` | `rustystreams-{ts}-{pid}-*.dmp` |
| Crash helper flag | `--stremio-crash-reporter` | `--rustystreams-crash-reporter` |
| AppUserModelID | `com.stremio.native` | `com.rustystreams.desktop` |
| Credential vault service | `stremio-native` | `RustyStreams` |
| Single-instance protocol magic | `STREMIO_NATIVE/1` | `RUSTYSTREAMS/1` (loopback port unchanged) |
| Tray window class / messages | `StremioTrayHost`, `StremioNativeTaskbar*` | `RustyStreamsTrayHost`, `RustyStreamsTaskbar*` |
| Capture folder | `Pictures\Stremio Native\Captures` | `Pictures\RustyStreams\Captures` |
| Updater repo / assets | `perpetus/stremio-native`, `stremio-installer.exe` | placeholder `rustystreams/rustystreams`, `rustystreams-installer.exe` |
| Onboarding changelog feed | `stremio-native/stremio-native` GitHub API | placeholder `rustystreams/rustystreams` |
| Diagnostics issue URL | `stremio-native` issues | placeholder `rustystreams` issues |
| Installer | `setup/StremioNative.iss`, `StremioSetup-v*.exe` | `setup/RustyStreams.iss`, `RustyStreamsSetup-v*.exe` |
| vcpkg manifest name | `stremio-native` | `rustystreams` |
| Resource strings (`app/build.rs`) | Stremio / stremio-native.exe / `stremio-native.po` | RustyStreams / rustystreams.exe / `rustystreams.po` |

Preserved for compatibility: `stremio://` / `stremio:` deep links, `magnet:`
handling, Stremio Addon Protocol (`manifest.json`, catalogs, meta, streams,
subtitles), `stremio-core` account login/library/sync, addon transport URLs,
and the existing UI screen structure. No personal paths, usernames, tokens or
API keys are in the tree.

**Notes / follow-ups not done here**

- The updater and onboarding changelog intentionally point at a placeholder
  `rustystreams/rustystreams` GitHub repo (no releases exist), so the
  automatic/manual update check fails quietly and onboarding shows no changelog
  until a real release repository is configured.
- `.github/workflows/*` still carries upstream CI/packaging references (not
  used by the Windows local build); `flatpak/*` IDs/metadata and
  `scripts/generate_release_notes.py` were rebranded in Pass 2.
- `cargo build --release` builds every workspace member and (because the
  vendored stream-server is a path dependency in the tree) its standalone
  `server.exe` / `settings-gui.exe` bins too; use
  `cargo build --release --package rustystreams` for a faster app-only build.
- `cargo check --release --package rustystreams` is clean (0 warnings, 0
  errors); only the pre-existing `rust-lld: duplicate symbol GetNumberOfCPU/
  GetNumberOfThreads` linker note from `async-rar` remains (same as upstream,
  suppressed via `/IGNORE:4006`; harmless, handled by `/FORCE:MULTIPLE`).

---

### 2.6 Pass 2 — audit bug fixes, memory & hygiene

**MPV `-9` warning spam (`playback-mpv/src/ffi.rs`, `actor.rs`)**
- `MpvClient::set_flag` / `set_double` now retry via `mpv_set_property_string`
  when mpv answers `MPV_ERROR_PROPERTY_FORMAT` (`-9`), so the 20261210 mpv
  build can never spam `unsupported format for accessing property` from a
  float/flag property mismatch. Non-subtitle async command-reply errors are
  debug-logged instead of surfaced as warnings; non-fatal command failures are
  labelled (`<command>: <error>`) in the warning text/log. Unit probes covered
  every `PlaybackCommand` property; real HTTP playback produces zero `-9`
  warnings.

**LazyPlayback correctness & async start (`app/src/mpv_integration.rs`)**
- Engine creation now runs on a dedicated `mpv-start` thread and never holds
  the state mutex during `PlaybackRuntime::start`; the UI render thread only
  calls `request_start()` / `render_source_if_ready()` / `set_renderer_ready()`.
  Cold start (4.4 s on a fresh build) leaves the UI responsive.
- Persistent playback preferences (subtitle scale/position/delay, secondary
  subtitle scale/position, audio delay, speed, volume/mute, video scale, HDR
  mode, spatial audio mode, Omniphony settings, shader paths) are stored in
  `PersistentPlaybackSettings` and replayed on **every** engine start, so
  `park()` no longer loses them for the next video. `park()` joins the old
  actor on an `mpv-park` thread.
- Bug A fix: any engine start replays the persistent snapshot and queued
  commands; nothing is stranded. `Load`/commands are additionally held until
  the GUI thread has created the MPV render context (`set_renderer_ready(true)`),
  eliminating the first-play `-16 no audio or video data played` failure that
  previously triggered a recovery retry. Closing the player before the render
  context exists now cancels the in-flight start on the renderer visibility
  transition.
- **Second-open fix:** `PlaybackEventInbox` no longer closes itself on
  `PlaybackEvent::Shutdown`. With parking/restarting enabled, the old
  `closed=true` killed the application event pump after the first video, so a
  second video played silently with no state updates or first-frame logs. The
  inbox now lives for the app session and the test verifies events arrive
  after `Shutdown`.
- `EndReason::Stopped`/`Quit` are treated as expected (no recovery retry or
  `"Playback failed after retrying this source"` error on player close).
- `ConfigureOmniphonyAudio` no longer writes `mpv/omniphony/config.yaml` on
  the actor thread unless the external Omniphony runtime is actually present,
  and skips unchanged content. Previously every engine start did a disk write
  on the actor thread (~3.5 s cold on this AV-protected machine), stalling
  `Load`; cold/warm playback now starts in 11 ms / ~200 ms.

**No eager `libmpv-2.dll` import + helper trim**
- `playback-mpv/build.rs` still validates/downloads the pinned runtime and
  deploys `libmpv-2.dll` beside the exe, but emits no `rustc-link-lib` on
  Windows. `playback-mpv/src/ffi.rs` gates the static `extern "C"` block and
  `MpvRuntimeModule::Linked` to non-Windows; Windows `pinned_runtime()` loads
  `libmpv-2.dll` dynamically via the existing `MpvApi::dynamic` path only when
  a player/decoder/render source actually starts. Missing DLL returns a
  friendly `MPV runtime` error (`…was not found next to the RustyStreams
  executable…`). `dumpbin /DEPENDENTS` confirms 0 libmpv imports for the app
  and crash-reporter helper.
- `crash_handler.rs` calls `process::trim_working_set()` (K32EmptyWorkingSet +
  SetProcessWorkingSetSizeEx(-1,-1)) as the `--rustystreams-crash-reporter`
  child enters its idle IPC loop; helper is now ~1.3 MB WS / 7.6 MB private.

**Skia GPU cache, GPU pre-warm, working-set trims, idle server park**
- `vendor/i-slint-renderer-skia/opengl_surface.rs`: caps `GrDirectContext` at
  24 MiB (`set_resource_cache_limit`), runs a 2 s deferred cleanup after each
  presented frame, skips rendering and frees GPU resources while minimized,
  and registers a `purge_gpu_caches()` hook (free_gpu_resources +
  perform_deferred_cleanup(0)) exposed via `i-slint-renderer-skia` and called
  on player close/teardown, window occluded/resized-to-zero, and hide-to-tray.
- `gpu_prewarm.rs`: startup-created worker thread + channel instead of
  spawning/creating D3D11 on the UI thread; the device is dropped on player
  close/teardown (`release()`) instead of leaked for process lifetime, and the
  worker trims the working set.
- `mpv_integration::park()` trims the working set after the engine finishes
  parking (`process::trim_working_set`).
- `stream_server_host.rs`: idle auto-shutdown timer — `note_playback_active()`
  cancels it while a local stream plays; `mark_playback_idle()` (called on
  `unload_player` and on non-recovery `Ended`) arms a 180 s timer (override for
  tests `RUSTYSTREAMS_SERVER_IDLE_SECONDS`, 0 disables). On expiry it shuts the
  embedded server down, releases libtorrent, and trims the working set.

**False banner, startup noise, updater**
- `models/board.rs`: “Streaming server offline” banner is only shown when the
  local engine is enabled, actually running (`stream_server_host::
  local_server_running()`), the dismissal has expired and settings are `Err`;
  lazy `On demand` (stopped) and `Direct only` modes never flash it.
- `main.rs`/`finish_startup`: the streaming-server model's initial fetch
  effects (settings/devices/network/device at `127.0.0.1:11470`) are dropped;
  `Reload` is dispatched only after the server starts on demand, removing
  startup connection-refused core errors.
- `event_loop.rs`: guest-profile `CtxError::Other(UserNotLoggedIn)` errors from
  core are debug-filtered instead of logged as warnings and shown as UI errors.
- `updater.rs`: `const UPDATES_ENABLED: bool = false;` — no automatic GitHub
  release polling at startup, check button disabled, manual check is a no-op
  (no `failed to fetch GitHub releases` warnings with the placeholder repo).

**Secondary decoders**
- `thumbnail_preview.rs` / `preview_player.rs`: re-check controller/runtime
  after acquiring the runtime mutex to prevent double-starting an MPV worker.
- `preview_player.rs`: `dismiss()` stops playback immediately, keeps the
  worker warm for a 6 s grace period, then shuts it down on a blocking-pool
  thread (`release_runtime_if_idle`, generation guarded); a new hover cancels
  the pending release and reuses the warm worker.

**Tray icon opt-in (default off)**
- New `AppConfig.show_tray_icon: bool` (serde default `false`). `main.rs`
  installs the close handler unconditionally early; `tray::setup` runs only
  when the pref is true (after config load), otherwise logs `system tray icon
  disabled in settings`. The close handler quits when no tray icon exists
  (`TRAY_ENABLED` atomic) regardless of `quit_on_close`; `Tray::drop` clears
  the flag. Settings UI: “Show system tray icon” toggle under Interface
  (`settings.slint`/`app.slint`/`models/settings.rs`, applies on next launch).
  With the default off, `MainWindow.CloseMainWindow()` exits cleanly (verified
  by `measure_app.ps1`).

**Rebrand leftovers & hygiene**
- Updated remaining strings/URLs/user agents: `Cargo.toml` repository,
  `app/Cargo.toml` deb metadata, `app/i18n/{en,pt}.ftl` app-name, diagnostics,
  customization, crash-socket prefix `snc-`→`rs-`, crash dialog
  `stremio.log`→`rustystreams.log`, community addons/downloads/network tools/
  debrid/media-integrations `Stremio-Native/1`→`RustyStreams/1`, settings
  source URL, onboarding strings, theme studio tab/comments, tray panel
  header `RUSTYSTREAMS`, release-notes script, and `flatpak/*` (renamed to
  `com.rustystreams.RustyStreams.Devel.*`, binary/icon install fixed).
- Removed ad-hoc `scripts/db_tool.cjs` from git and the leftover
  `target/slint-mini-src` folder.
- Fixed two pre-existing unit test breakages so `cargo test --workspace` is
  green: `image_cache::cache_path_is_stable_and_sharded` now initializes app
  paths, and `theme_studio::text_primary_also_refreshes_its_tints` expects the
  actual Slint `with_alpha` truncation (`#FFFFFFB2` / `#FFFFFF7F`).

---

## 3. UI Designer Map (Slint + assets, ready for an Obsidian OLED overhaul)

### 3.1 Theme tokens

- `app/ui/theme.slint` — the single `Theme` global consumed by every
  component. Tokens include:
  - Layout/typography: `root-font-size`, `font-family`, `active-preset-idx`
  - Core palette: `background`, `secondary-background`, `primary-foreground`,
    `secondary-foreground`, `primary-accent`, `secondary-accent`,
    `tertiary-accent`, `quaternary-accent`, `overlay-color`, `modal-color`,
    `placeholder-color`
  - Official component tokens: `surface-light*`, `background-dark-20/40`,
    `secondary-variant-light*`, `primary-light`
  - Semantic/effects: `main-gradient` (brush), `sidebar-background`,
    `modal-background`, `drawer-background`, `control-background`, `overlay`,
    `overlay-hover`, `overlay-pressed`, `divider`, `scrim`, `accent`,
    `accent-hover`, `success`, `warning`, `info`, `danger`, `focus`,
    `title-bar`, `card-background`, `card-border`, `text-primary`,
    `text-secondary`, `text-muted`, `skeleton-base`, `skeleton-shimmer`;
    rating brand colors (facebook, x-social, reddit, imdb, rotten-tomatoes,
    metacritic, letterboxd, anilist, kitsu, trakt…)
  - Shape/shadow tokens: `border-radius`, `corner-radius`, `shadow-color`,
    `shadow-blur`, `shadow-offset-y`, `outer-glow-blur`, `outer-glow-color`
- Runtime mirror: `AppConfig.theme` in `app/src/config.rs` (`ThemeConfig`
  fields, `ThemeConfig::default()` defaults, config migration/versioning in
  `AppConfig::migrate`) and `apply_theme()` in `app/src/main.rs` which pushes
  the config values into the `Theme` global. `app/src/color_picker.rs`,
  `theme_studio.rs`, `customization.rs` provide the in-app theme studio,
  saved colors/gradients and theme manifests. Update both `theme.slint` and
  `ThemeConfig::default()` to change shipped defaults; keep the field names or
  update `apply_theme` accordingly.
- `app/src/models/settings.rs` exposes `settings-change-torrent-engine-enabled`
  (new "Local torrent engine" toggle, property `settings-torrent-engine-enabled`
  / page property `torrent-engine-enabled` in `pages/settings.slint`).

### 3.2 `.slint` files

Root / shell:
- `app/ui/app.slint` (166 KB) — `MainWindow` root component: all `in-out`
  properties/callbacks bridged to Rust, key bindings, visual layout routing
  (`show-auth-page`, `show-main-shell`, `show-details`, `show-player`), sidebar,
  top bar, profile menu, page hosts, hover preview popup, details overlay,
  player overlay and all modals/dialogs wiring. Also defines `AppTray`
  (`SystemTrayIcon` for non-Windows; Windows uses `tray_panel.slint`).
- `app/ui/theme.slint` (5 KB) — `Theme` global (tokens above).
- `app/ui/imported_fonts.slint` — **generated** by `app/build.rs`; do not edit.
- `app/ui/crash_dialog.slint` (11 KB) — standalone crash-report window.
- `app/ui/tray_panel.slint` (9 KB) — Windows notification-area popup panel
  (`TrayPanel`, created lazily on first tray click).

Pages (`app/ui/pages/`):
- `board.slint` — Home/Board rows (`BoardPage`, `BoardSection`,
  `StreamingServerWarning`).
- `discover.slint` — Discover/Movies/Shows/Anime/Kids grids + split preview.
- `library.slint` — Library and Continue Watching.
- `search.slint` — Search page.
- `details.slint` — full Meta Details page/hero/streams/episodes/cast.
- `player.slint` — video player overlay (controls, seek bar, episode selector,
  menus, shortcuts overlay). Heavy drop-shadow usage lives here (lines ~138,
  1711, 1865, 1950).
- `addons.slint` — Installed Addons + Community Addons browser.
- `auth.slint` — Stremio account login / sign-up / guest entry (uses the
  `intro-background.png` backdrop; loading shell).
- `settings.slint` — Settings page (all toggles including the new Local torrent
  engine option, TheIntroDB key, thumbnail previews, hardware acceleration…).
- `calendar.slint` — Calendar page.
- `downloads.slint` — Downloads page.
- `theme.slint` — Theme Studio / theme page (large: palette editors, presets).

Components (`app/ui/components/`):
`action_group.slint`, `app_debug_menu.slint`, `button.slint`,
`checkbox.slint`, `chip.slint`, `color_input.slint`, `color_utils.slint`,
`event_modal.slint`, `fallback_image.slint`, `feedback.slint`,
`horizontal_nav.slint`, `horizontal_scroll.slint`, `hotkey_editor.slint`,
`integrations_manager.slint`, `loading_placeholders.slint`, `media_card.slint`,
`media_carousel.slint`, `media_rows.slint`, `meta_preview.slint`,
`meta_row.slint`, `number_input.slint`, `onboarding.slint`,
`operations_manager.slint`, `overlays.slint`, `profile_manager.slint`,
`profile_picker.slint`, `radio_button.slint`, `search.slint`, `select.slint`,
`settings_option.slint`, `share_prompt.slint`, `shortcuts.slint`,
`sidebar.slint`, `slider.slint`, `text_input.slint`, `toggle.slint`,
`trailer_popup.slint`, `transition.slint`, `types.slint`.

Rust↔Slint bridge (not UI files, but needed when renaming properties):
`app/src/callbacks.rs`, `app/src/event_loop.rs`, `app/src/models/*.rs`,
`app/src/mpv_integration.rs`, `app/src/main.rs`.

### 3.3 Assets

`app/ui/assets/images/`:
- `app_icon.png` (48×48), `logo.png` (335×98, downscaled from 670×195),
  `stremio-logo.svg`, `stremio_symbol.png` (256×256)
- `intro-background.png` (1280×720, downscaled from 1920×1080),
  `intro-background.svg`, `background_1.svg`, `background_2.svg`
- `default_avatar.png` (256×256, downscaled from 1398×1398),
  `anonymous.png` (256×256, downscaled from 792×792)

`app/ui/assets/images/icons/` — 137 monochrome SVG icons used with
`colorize`/`icon-color`:
`about, actors, add, addons, addons-outline, add-to-library, android, anilist,
anime, anime-outline, audio, audio-tracks, bin, calendar, calendar-outline,
calendar-thin, caret-down, caret-up, cast, cast-connected, channels,
channels-outline, chapters, checkmark, chevron-back, chevron-down,
chevron-forward, chevron-up, close, cloud-library, cloud-sync, delete, details,
discover, discover-outline, dot-arrow, download, drag-handle, edit, episodes,
exit, external-player, eye, eye-off, facebook, filters, filters-outline,
glasses, grid, hdr, heart, heart-outline, help, home, home-outline, hourglass,
imdb, imdb-outline, in-cinema, kitsu, language, letterboxd, library,
library-outline, link, linux, list, local-import, lock, macos, magnet-link,
maximize, megaphone, memory, metacritic, minimize, more-horizontal,
more-vertical, movies, movies-outline, network, next, notifications,
notifications-outline, open-in-browser, pause, person, person-outline,
person-outline-edit, play, play-circle, play-outline, reddit, remote, remove,
remove-from-library, replay, reset, rotate, rotten-tomatoes, scale, search,
search-outline, series, series-outline, settings, settings-outline,
settings-upscaler, share, skip-15-back, skip-15-forward, skip-back, skip-forward,
sort-up-down, speed, star, star-outline, star-rating-full, star-rating-half,
subtitles, symbol, thumbs-up, thumbs-up-outline, trailer, trakt, tv, tv-outline,
vlc, volume-high, volume-low, volume-medium, volume-mute, volume-off, warning,
windows, x, youtube`.

Other assets:
- Fonts: `app/ui/assets/fonts/PlusJakartaSans.ttf` (imported at
  `app/ui/app.slint:47`). Build-script-generated/ignored font files
  (`Lucide Regular.ttf`, `Bootstrap *.ttf`) are not present in the repo.
- Audio: `app/ui/assets/audio/onboarding.mp3` (embedded via `include_bytes!`).
- App packaging: `app/assets/app.ico` (Windows icon embedded via `winres`),
  `app/assets/preview.png` (README screenshot only).

### 3.4 Handy for the redesign

- `RUSTYSTREAMS_MEM_TRACE=1` + `scripts/mem_timeline.ps1` show the memory cost
  of any new visual effect; keep full-window raster images ≤ the window size
  and prefer vector/SVG or solid gradients over large baked PNG backdrops.
- Avoid adding heavy full-screen `drop-shadow`/blur layers to always-visible
  shells; the renderer is Skia OpenGL with no GPU budget shim. The largest
  single win found here was pre-scaling `intro-background.png` (−75 MB).
- `apply_theme()` in `app/src/main.rs` and `ThemeConfig::default()` in
  `app/src/config.rs` must stay in sync with any renames in `theme.slint`.
- New iconography can drop-in replace the SVG names above without Rust changes;
  changing asset dimensions is safe, but keep `app_icon.png` / `app.ico` square.
