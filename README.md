# RustyStreams

A Windows-first, ultra-light desktop media client built in Rust with a Slint UI,
derived from [stremio-native](https://github.com/stremio-native/stremio-native)
(GPL-3.0) and powered by
[stremio-core](https://github.com/Stremio/stremio-core) for the Stremio Addon
Protocol and Stremio account login/sync.

RustyStreams keeps the Stremio ecosystem compatibility (addon manifests,
catalogs, metadata, streams, subtitles, library sync, `stremio://` and
`magnet:` deep links) while focusing on a small idle memory footprint, a clean
Windows process model, and an on-demand local torrent engine.

## Highlights

- **No eager media engines** — libmpv, the Skia/OpenGL video render context, the
  timeline thumbnail decoder, the hover trailer preview decoder, and the
  embedded `stream-server` (libtorrent) are all created on demand. Browsing the
  UI does not allocate a single libmpv instance or a 1080p video texture.
- **Direct HTTP(S) first** — direct `http://`/`https://` streams go straight to
  libmpv without starting the local torrent engine. The embedded stream-server
  only starts when a torrent/magnet/archive/proxy-header stream is played, and
  can be disabled entirely in Settings ("Local torrent engine").
- **Windows process hygiene** — every console child process (ffmpeg, ffprobe,
  curl, yt-dlp, crash monitor, installer) is created with `CREATE_NO_WINDOW`,
  so no black console windows flash on startup or playback.
- **Bounded shutdown** — closing the window tears down playback, the stream
  engine, and background tasks with hard timeouts; no zombie processes and no
  hung libtorrent teardown.
- **Bounded image memory** — posters, episode thumbnails, and logos are decoded
  to a poster size class (≤ 320×480) and backdrops to (≤ 1280×720), stored in
  strictly capped in-memory caches (12 MiB base + 16 MiB working set = 28 MiB
  total), oversized bundled UI images are pre-scaled to their display size, and
  detail backdrops are evicted when you leave the details page.
- **Graceful failures** — startup/config/OpenGL errors are written to
  `%LOCALAPPDATA%\RustyStreams\logs\rustystreams.log` and shown in a native
  error dialog instead of aborting silently.
- **TheIntroDB v4** — skip-intro/recap/credits/preview timestamps use the v4
  `/media` endpoint and fail quietly when unavailable.
- **Obsidian Forge & True Zero OLED UI** — ships with an original forged
  Rust-orange & pitch-black Obsidian OLED default theme (`Obsidian Forge`), a
  pure `#000000` monochrome `True Zero OLED` preset, classic Stremio/editor
  presets in Theme Studio, and a refined floating obsidian player HUD.
- **Dynamic `libmpv-2.dll` loading** — `rustystreams.exe` has zero static
  `libmpv-2.dll` imports; the library is loaded dynamically only when playback
  starts and unloaded when the player parks (~61 MB idle Working Set / ~233 MB
  Private commit, down 92% WS / 69% Private from upstream v1.0.6).
- **Opt-in tray icon** — disabled by default so closing the window exits
  cleanly without cluttering the Windows system tray (re-enable anytime under
  Settings → Interface).
- **Windows SMTC** — album art, title, play/pause, seek, and timeline sync via
  `souvlaki` (System Media Transport Controls) so Windows media flyouts and
  external controllers stay in sync.

## Repository layout

| Path | Purpose |
| --- | --- |
| `app/` | Slint desktop UI (`app/ui/**`), Rust GUI logic (`app/src/**`), assets |
| `playback-mpv/` | Safe libmpv wrapper: playback actor, render context, thumbnails, previews |
| `core-env/` | `stremio-core` `Env` implementation: HTTP cache, storage, in-process routing, credentials |
| `server-connector/` | In-process/HTTP client for stream-server settings, diagnostics, changelog |
| `vendor/stream-server/` | Vendored `stream-server` workspace (MIT), patched for hidden subprocesses |
| `vendor/i-slint-core/`, `vendor/i-slint-renderer-skia/` | Upstream Slint forks |
| `vendor/stremio-translations/` | Bundled translations (submodule) |
| `credential-store/`, `debrid/`, `media-integrations/`, `stream-ranking/` | Supporting workspace crates |
| `mpv.lock.json` | Pinned optimized libmpv runtime (downloaded and verified by `playback-mpv/build.rs`) |
| `HANDOFF.md` | Engineering handoff: benchmarks, changes, and UI/theme/asset map |

## Building on Windows

Prerequisites:

1. Rust toolchain pinned by `rust-toolchain.toml` (`nightly-2026-07-31`), installed via `rustup`.
2. Visual Studio 2022 Build Tools (MSVC C++ workload + Windows SDK).
3. LLVM (`libclang.dll`) for `autocxx-bindgen` (async-sevenz / async-rar). Set
   `LIBCLANG_PATH` to the folder containing `libclang.dll` (for example
   `C:\Program Files\LLVM\bin`).
4. vcpkg at the baseline commit pinned in `vcpkg.json`, with the manifest
   installed using the repository triplet and overlays:

```powershell
$env:VCPKG_ROOT = "C:\path\to\vcpkg"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
$repo = (Get-Location).Path
$env:VCPKG_INSTALLED_DIR = "$repo\vcpkg_installed"
$env:VCPKGRS_TRIPLET = "x64-windows-v3-static-md-release"
& "$env:VCPKG_ROOT\vcpkg.exe" install `
  --triplet x64-windows-v3-static-md-release `
  --x-install-root "$repo\vcpkg_installed" `
  --overlay-triplets "$repo\triplets" `
  --overlay-ports "$repo\vcpkg-overlays"
```

Build:

```powershell
cargo build --release
```

The binary is `target\release\rustystreams.exe`. `playback-mpv/build.rs`
downloads the pinned `libmpv-2.dll` and import library into the target directory
and deploys the mpv license files under `target\release\licenses\mpv\`.

## Data locations

- Application data, cache, logs, mpv config, plugins, downloads:
  `%LOCALAPPDATA%\RustyStreams\`
- Main log: `%LOCALAPPDATA%\RustyStreams\logs\rustystreams.log`
- OS credential vault service: `RustyStreams`
- AppUserModelID: `com.rustystreams.desktop`

RustyStreams never reads or writes official Stremio or `stremio-native`
directories.

## License

GPL-3.0-only. See `LICENSE`. Upstream attribution and modification notices are
in `NOTICE`.
