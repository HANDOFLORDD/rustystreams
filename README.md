<div align="center">

<img src="app/assets/logo.png" width="152" height="152" alt="RustyStreams logo" />

# RustyStreams

### The 100% Native Rust Desktop Client for Stremio Addons
**~100–155 MB RAM during active 1080p playback (~4–6× less than Stremio) · 17 ms `libmpv` engine start · Zero Electron · Zero Login · Zero Telemetry**

[![Release](https://img.shields.io/github/v/release/HANDOFLORDD/rustystreams?color=f97316&label=Download&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/HANDOFLORDD/rustystreams/total?color=0ea5e9&label=Downloads&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-f97316?style=for-the-badge)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Slint%20%2B%20libmpv-18181b?style=for-the-badge&logo=rust&logoColor=f97316)](#why-rustystreams)
[![Windows x64](https://img.shields.io/badge/Platform-Windows%20x64-0ea5e9?style=for-the-badge)](#quick-install-windows-x64)

[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/rustystreams/)

[Website](https://handoflordd.github.io/#rustystreams) · [Download Latest Release (v1.0.10)](https://github.com/HANDOFLORDD/rustystreams/releases/latest) · [Rustyard Store](https://rustyard.store/apps/rustystreams/) · [Compare vs. Stremio](#rustystreams-vs-stremio) · [1-Click Stremio Migration](#switch-from-stremio-in-10-seconds) · [Engineering Blog](https://handoflordd.github.io/blog/pure-rust-windows-apps.html)

<br />

<img src="app/assets/rustystreams-hero.png" width="96%" alt="RustyStreams — Measured Windows 11 Task Manager RAM during active 1080p playback (~100 MB vs ~639 MB Stremio) and 17 ms libmpv init" />

</div>

---

**RustyStreams** is a free, open-source, pure-Rust desktop media client built with **Rust + Slint (Skia OpenGL) + `libmpv`**, derived from [stremio-native](https://github.com/stremio-native/stremio-native) (GPL-3.0) and powered by [stremio-core](https://github.com/Stremio/stremio-core).

No Chromium. No Electron. No WebView2. No account login wall. No analytics or tracking.  
Just open the app and start watching in **~0.2–0.3 seconds** with full support for all your Stremio addons, Real-Debrid / AllDebrid / TorBox / Premiumize resolvers, subtitles, and `stremio://` / `magnet:` links.

> **Disclaimer:** RustyStreams ships completely bare with **zero content sources and zero bundled addons**. Install community addons yourself or import your existing local Stremio setup offline in one click.

---

## Quick Install (Windows x64)

Install via **[Rustyard](https://rustyard.store/apps/rustystreams/)** or head to the **[Latest Release](https://github.com/HANDOFLORDD/rustystreams/releases/latest)** and pick whichever you prefer:

1. **Rustyard Store (1-Click Install & Auto-Updates):** Install directly from **[rustyard.store/apps/rustystreams](https://rustyard.store/apps/rustystreams/)**.
2. **Windows Installer:** Download **`RustyStreamsSetup-v1.0.10-x64.exe`** → double-click → Next → Install.
   - Installs per-user into `%LOCALAPPDATA%\Programs\RustyStreams` (**no admin rights required**).
   - Bundles `libmpv-2.dll`, the MSVC runtime, Start Menu & optional Desktop shortcuts, and `stremio://` + `magnet:` protocol handlers.
3. **Portable ZIP:** Download **`RustyStreams-v1.0.10-win64-portable.zip`** → extract anywhere → run **`rustystreams.exe`**.
4. **Scoop (CLI):**
   ```powershell
   scoop bucket add handoflordd https://github.com/HANDOFLORDD/scoop-bucket
   scoop install handoflordd/rustystreams
   ```

> **First-run note:** Release binaries are currently unsigned (free indie open-source project), so Windows SmartScreen may show a one-time *"More info → Run anyway"* prompt. You can verify every download against the published `SHA256SUMS.txt` or build directly from source below.

---

## Switch from Stremio in 10 Seconds

Already use Stremio Desktop? You don't have to reconfigure a single addon or lose your watch progress:

1. Keep **Stremio Desktop open** so your latest local state is synced.
2. In RustyStreams, open **Addons → Import from Stremio** to pull every installed addon (including Real-Debrid, Torrentio, MediaFusion, Comet, etc.) in one click.
3. Open **Library → Import from Stremio** to pull your bookmarks, watched episodes, and exact resume timestamps in one click.

- **100% local & offline:** Reads Stremio's local LevelDB store in read-only shared mode — never modifies Stremio and **never touches, reads, or copies your Stremio account email or auth tokens**.

---

## RustyStreams vs. Stremio

| Feature / Metric | Official Stremio Desktop (WebView2 / Electron) | Upstream `stremio-native` v1.0.6 | **RustyStreams (v1.0.10)** |
| --- | --- | --- | --- |
| **Core Stack** | Chromium / WebView2 + Node.js server | Rust + Slint + eager libmpv/libtorrent | **100% Native Rust + Slint (Skia GL) + Lazy `libmpv`** |
| **Active 1080p Playback RAM (Task Mgr)** | ~639 MB (`434 MB` app + `205 MB` WebView2) | ~700+ MB | **~100–155 MB (~4–6× lower while actually watching!)** |
| **Idle Browsing RAM (Task Mgr)** | ~600–814 MB | ~793 MB | **~3–15 MB settled (after `mimalloc` OS decommit)** |
| **Cold / Warm Launch & `libmpv` Init** | ~1.3 s+ | ~329 ms warm | **~0.2 s UI ready · `17 ms` `libmpv` engine start** |
| **Account / Login Wall** | Required | Shown at startup | **Zero accounts — boots straight into the app** |
| **Telemetry & Tracking** | Account sync & promotional calls | Promotional events check | **Zero telemetry, zero analytics, zero phone-home** |
| **Torrent Engine (`libtorrent`)** | Always running in background | Always running in background | **Strictly on demand** (never starts for Debrid / HTTP streams; auto-parks when idle; toggleable off) |
| **Migrate from Stremio** | — | Manual sign-in | **1-Click Offline Addon & Library Importer** |
| **Shutdown Hygiene** | Background server lingers | ~331 ms | **~12 ms clean exit, 0 leftover processes** |
| **Visual Design** | Purple web UI | Classic Stremio theme | **Obsidian Forge + True Zero OLED (`#000000`) + Live Theme Studio** |

*(Measured live on Windows 11 x64 (`2560×1440`, RTX 3070) in Windows Task Manager — `Working Set - Private` — during both idle Board browsing and active 1080p episode playback with `d3d11va-copy`, 10-bit `rgb10_a2` FBOs, and `spline36` luma scaling.)*

---

## Why RustyStreams?

### Built for Speed & Low Resource Usage
- **Lazy Everything:** `libmpv-2.dll`, Skia/OpenGL video textures, timeline thumbnail workers, hover-trailer decoders, Windows SMTC, and the embedded `libtorrent` stream server stay completely unloaded until the exact moment you need them — and tear down cleanly when you finish watching.
- **Direct HTTP(S) / Debrid First:** Real-Debrid, AllDebrid, TorBox, Premiumize, and direct HTTP(S) streams go straight into `libmpv` without ever starting the local torrent engine.
- **Zero Console Flashes & Clean Exit:** Every helper subprocess uses `CREATE_NO_WINDOW`, the system tray icon is opt-in (off by default), and closing the window shuts down cleanly in ~20 ms with zero zombie background processes.

### Cinema-Grade `libmpv` Playback Engine
- **High-Precision Rendering:** `spline36`/`mitchell` scaling, perceptual HDR gamut mapping, hardware acceleration with automatic **software OpenGL safety fallback** (`gpu-dumb-mode=yes`) for VMs, RDP, and older GPUs.
- **Built-in Upscalers & Spatial Audio:** Six Anime4K modes + AMD FSR shaders, 200% audio volume headroom, and Omniphony 3D / Binaural HRTF / 7.1 Virtual Surround support.
- **Smart Skip Buttons:** **TheIntroDB v4 + MKV/MP4 embedded chapter detection** for one-click **Skip Intro**, **Skip Recap**, **Skip Credits**, and **Skip Preview**.
- **Power-User Player Controls:** Picture-in-Picture, A-B loop, sleep timer, subtitle-inclusive frame capture, primary + secondary subtitles, timeline hover thumbnails, and remappable hotkeys.
- **Hardened Against Untrusted Addons:** Strict `http://`/`https://` validation on external links (blocking `file:`, `javascript:`, `data:`, `ms-*`, and local path execution), `demuxer-donate-buffer=no` bounded memory caches, and `ytdl` isolated strictly to verified YouTube URLs.

### Crafted for OLED & Modern Desktops
- **Obsidian Forge & True Zero OLED:** Ships with a forged Rust-orange & obsidian default palette, a pure `#000000` `True Zero OLED` preset for OLED monitors, and a full live **Theme Studio**.
- **Accurate Smart Stream Ranking:** Sort streams by **Smart**, **Quality**, **Smallest**, or **Seeders** with clean Debrid/resolution/HDR/codec pills and zero layout overlap.
- **1-Click Offline Backup & Restore:** Export your addons, library, watch progress, and settings into a local ZIP archive under `%LOCALAPPDATA%\RustyStreams\backups\` (with optional Argon2id + XChaCha20-Poly1305 encrypted secrets).

---

## Building on Windows

### Prerequisites

1. **Rust toolchain** pinned by [`rust-toolchain.toml`](rust-toolchain.toml) (`nightly-2026-07-31`) via `rustup`.
2. **Visual Studio 2022 Build Tools** (Desktop development with C++ workload + Windows SDK).
3. **LLVM (`libclang.dll`)** for `autocxx-bindgen`. Set `LIBCLANG_PATH` to your LLVM `bin` folder (e.g. `C:\Program Files\LLVM\bin`).
4. **vcpkg** at the baseline commit pinned in [`vcpkg.json`](vcpkg.json):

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

### Compile & Package

```powershell
# Build release binary (auto-downloads & SHA-256-verifies pinned libmpv-2.dll)
cargo build --release --package rustystreams

# Optional: build Windows Installer via Inno Setup 6
setup\create_setup.cmd
```

---

## Repository Layout

| Path | Purpose |
| --- | --- |
| `app/` | Slint desktop UI (`app/ui/**`), Rust application logic (`app/src/**`), icons & assets |
| `playback-mpv/` | Safe dynamic `libmpv` wrapper: playback actor, OpenGL render context, thumbnails, previews, spatial audio |
| `core-env/` | `stremio-core` `Env` implementation: Turso SQLite storage, HTTP cache, credentials |
| `stream-ranking/` | Deterministic stream quality/codec/Debrid parser & ranker (Smart / Quality / Smallest / Seeders) |
| `server-connector/` | In-process/HTTP client for the on-demand local `stream-server` |
| `credential-store/`, `debrid/`, `media-integrations/` | Local OS credential vault, Debrid helpers, and metadata/rating integrations |
| `vendor/stream-server/` | Vendored `stream-server` workspace (MIT), patched for hidden Windows subprocesses |
| `vendor/i-slint-core/`, `vendor/i-slint-renderer-skia/` | Vendored Slint scroll physics & desktop-OpenGL GPU cache patches |
| `setup/` | Per-user Inno Setup 6 Windows installer (`RustyStreams.iss`) |
| `mpv.lock.json` | SHA-256-pinned optimized `libmpv` runtime manifest |

---

## Data Locations

- App data, Turso DB, HTTP cache, logs, backups, mpv config: `%LOCALAPPDATA%\RustyStreams\`
- Main log: `%LOCALAPPDATA%\RustyStreams\logs\rustystreams.log`
- Local backups: `%LOCALAPPDATA%\RustyStreams\backups\`
- OS credential vault service: `RustyStreams`
- AppUserModelID: `com.rustystreams.desktop`

RustyStreams never modifies official Stremio or `stremio-native` directories.

---

## More Pure-Rust Windows Apps (The Rusty Suite)

Replacing gigabytes of bloated Electron &amp; vendor suites with tiny, zero-telemetry GPL-3.0 Rust apps — see all three at [**handoflordd.github.io**](https://handoflordd.github.io/):

| App | What It Replaces | Highlights |
| --- | --- | --- |
| **[RustyNotch](https://github.com/HANDOFLORDD/rustynotch)** | Electron Notch Apps · EarTrumpet · Dropover | **1.9 MB** pure-Rust Direct2D Dynamic Island (`60–360 Hz`, **~15 MB RAM**) with Media Studio, Per-App WASAPI Mixer, Quick Controls, File Shelf, Focus &amp; Gaming Zero-Resource Mode |
| **[LumenRGB](https://github.com/HANDOFLORDD/lumenrgb)** | SignalRGB · Corsair iCUE · Armoury Crate · Synapse | **~2–5 MB tray RAM**, **708+ native USB HID devices** &amp; 4 DDR4/DDR5 RAM families via anti-cheat safe **PawnIO**, 60 FPS Oklab shaders, zero subscriptions |

---

## Contributing & License

Contributions, bug reports, and pull requests are welcome! If RustyStreams saves you RAM and boot time, drop a **⭐ Star on GitHub** to help others find it!

Licensed under the **GNU General Public License v3.0 only (`GPL-3.0-only`)** — see [`LICENSE`](LICENSE).  
Full upstream attribution and modification notices (`stremio-native`, `stremio-core`, `stream-server`, `libmpv`, `ThumbFast`, and security hardening references) are documented in [`NOTICE`](NOTICE).
