<div align="center">

# RustyStreams

**Ultra-lightweight, zero-login, zero-telemetry native desktop media client for the Stremio Addon Protocol — built in Rust + Slint + libmpv.**

[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-orange.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Slint-f97316.svg)](#building-on-windows)
[![Platform: Windows x64](https://img.shields.io/badge/Platform-Windows%20x64-0ea5e9.svg)](#install)

</div>

RustyStreams is a Windows-first, open-source desktop client derived from [stremio-native](https://github.com/stremio-native/stremio-native) (GPL-3.0) and powered by [stremio-core](https://github.com/Stremio/stremio-core). It boots straight into your media library with **no login wall, no account requirement, and zero telemetry**, while keeping full compatibility with Stremio community addons, Debrid resolvers (Real-Debrid, AllDebrid, TorBox, Premiumize, etc.), subtitles, and `stremio://` / `magnet:` links.

> **Disclaimer:** RustyStreams ships with no content sources. You install addons yourself or import your existing local Stremio setup offline.

---

## Why RustyStreams?

- **Zero accounts, zero login wall, zero telemetry** — opens straight into the app; no Stremio sign-in required, no analytics, and no unsolicited startup calls to Stremio promotional APIs.
- **1-Click Offline Stremio Migration** — import your configured Stremio addons (including Debrid keys) and your full Stremio library (bookmarks, watched episodes, and exact playback progress) directly from Stremio Desktop (v4/v5) or Stremio Web's local storage **100% offline** — never touches or copies account tokens or emails.
- **Ultra-Low Idle Footprint (~61 MB Working Set)** — `libmpv-2.dll`, the Skia/OpenGL video render targets, timeline thumbnails, hover trailer previews, Windows SMTC, and the embedded `stream-server` (libtorrent) are all loaded **strictly on demand** and torn down when idle.
- **Direct HTTP(S) First** — Debrid and direct HTTP(S) streams go straight to `libmpv` without ever starting the local torrent engine. The embedded torrent server spins up only for magnet/torrent/archive streams (and can be disabled completely in Settings).
- **Obsidian Forge & True Zero OLED UI** — ships with an original forged Rust-orange & pitch-black OLED default theme (`Obsidian Forge`), a pure `#000000` monochrome `True Zero OLED` preset, a full live Theme Studio, and a refined edge-to-edge cinema player HUD.
- **Smart Stream Ranking & Clean Details Drawer** — rank streams by Smart, Quality, Smallest, or Seeders with crisp Debrid/resolution/codec metadata and zero UI overlap.
- **Hardened & Production-Ready Playback Engine** —
  - Embedded `libmpv` with `spline36`/`mitchell` scaling, perceptual HDR gamut mapping, 200% audio headroom, spatial audio/Omniphony support, and `demuxer-donate-buffer=no` bounded caches.
  - **TheIntroDB v4 + MKV/MP4 chapter skip** for Skip Intro, Skip Recap, Skip Credits, and Skip Preview.
  - **Software OpenGL safety fallback** (`gpu-dumb-mode=yes`) for VMs, RDP, and older GPUs.
  - **Untrusted addon hardening**: strict `http://`/`https://` validation on external links and `ytdl` restricted exclusively to verified YouTube URLs.
- **1-Click Local Backup & Restore** — export your addons, library, watch progress, and settings to a local ZIP archive under `%LOCALAPPDATA%\RustyStreams\backups\` (with optional Argon2 + XChaCha20-Poly1305 encrypted secrets).
- **Clean Windows Hygiene** — zero console flashes (`CREATE_NO_WINDOW` on every helper subprocess), opt-in tray icon (disabled by default), Windows SMTC media controls, Picture-in-Picture, sleep timer, and instant clean shutdown with zero leftover processes.

---

## Benchmarks (Windows 11 x64)

Measured on warm launches with 12 s idle wait (`scripts/measure_app.ps1`):

| Metric | Upstream `stremio-native` v1.0.6 | **RustyStreams** | Improvement |
| --- | --- | --- | --- |
| Warm startup (`log start` → ready) | 328.8 ms | **~191 ms** | **−42%** |
| Window visible | 154 ms | **~150 ms** | Faster |
| Idle Working Set (process tree) | 793.4 MB | **~62.7 MB** | **−92%** |
| Idle Private Commit (process tree) | 780.1 MB | **~240.5 MB** | **−69%** |
| Graceful shutdown (`WM_CLOSE`) | 331 ms | **~215 ms** | **−35%** |
| Leftover processes after exit | 0 | **0** | Clean |

---

## Install

Download the latest Windows x64 build from **GitHub Releases**:

- **Installer (`RustyStreamsSetup-v1.0.6-x64.exe`)** — per-user install into `%LOCALAPPDATA%\Programs\RustyStreams` (no admin rights required; bundles `libmpv-2.dll`, MSVC runtime, and mpv licenses).
- **Portable (`.zip`)** — extract anywhere and run `rustystreams.exe`.

> Builds are currently unsigned, so Windows SmartScreen may show an initial warning on first run.

---

## Building on Windows

### Prerequisites

1. **Rust toolchain** pinned by `rust-toolchain.toml` (`nightly-2026-07-31`) via `rustup`.
2. **Visual Studio 2022 Build Tools** (Desktop development with C++ workload + Windows SDK).
3. **LLVM (`libclang.dll`)** for `autocxx-bindgen`. Set `LIBCLANG_PATH` to your LLVM `bin` folder (e.g. `C:\Program Files\LLVM\bin`).
4. **vcpkg** at the baseline commit pinned in `vcpkg.json`:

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

### Build & Run

```powershell
cargo build --release
```

The output binary is `target\release\rustystreams.exe`. `playback-mpv/build.rs` automatically downloads and SHA-256-verifies the pinned `libmpv-2.dll` and deploys mpv's license files beside the binary.

To build the Inno Setup installer:

```powershell
setup\create_setup.cmd
```

---

## Repository Layout

| Path | Purpose |
| --- | --- |
| `app/` | Slint desktop UI (`app/ui/**`), Rust application logic (`app/src/**`), assets |
| `playback-mpv/` | Safe dynamic `libmpv` wrapper: playback actor, OpenGL render context, thumbnails, previews, spatial audio |
| `core-env/` | `stremio-core` `Env` implementation: Turso SQLite storage, HTTP cache, credentials |
| `stream-ranking/` | Deterministic stream quality/codec/Debrid parser & ranker (Smart / Quality / Smallest / Seeders) |
| `server-connector/` | In-process/HTTP client for the on-demand local `stream-server` |
| `credential-store/`, `debrid/`, `media-integrations/` | Local OS credential vault, Debrid helpers, and media integrations |
| `vendor/stream-server/` | Vendored `stream-server` workspace (MIT), patched for hidden Windows subprocesses |
| `vendor/i-slint-core/`, `vendor/i-slint-renderer-skia/` | Vendored Slint scroll physics & highest-desktop-OpenGL patches |
| `setup/` | Per-user Inno Setup 6 Windows installer (`RustyStreams.iss`) |
| `mpv.lock.json` | SHA-256-pinned optimized `libmpv` runtime manifest |

---

## Data Locations

- App data, Turso DB, HTTP cache, logs, backups, mpv config: `%LOCALAPPDATA%\RustyStreams\`
- Main log: `%LOCALAPPDATA%\RustyStreams\logs\rustystreams.log`
- Local backups: `%LOCALAPPDATA%\RustyStreams\backups\`
- OS credential vault service: `RustyStreams`
- AppUserModelID: `com.rustystreams.desktop`

RustyStreams never modifies official Stremio or `stremio-native` directories (the optional 1-click importer only reads local LevelDB snapshots in read-only shared mode).

---

## License & Attribution

Licensed under **GNU General Public License v3.0 only (`GPL-3.0-only`)** — see [`LICENSE`](LICENSE).  
Full upstream attribution and modification notices (including `stremio-native`, `stremio-core`, `stream-server`, `libmpv`, and `ThumbFast`) are documented in [`NOTICE`](NOTICE).
