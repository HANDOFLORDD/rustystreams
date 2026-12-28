<div align="center">

<img src="app/assets/logo.png" width="152" height="152" alt="RustyStreams logo" />

# RustyStreams

### The 100% Native Rust Desktop Client for Stremio Addons
**Single-HWND DirectComposition Zero-Copy (D3D12 + D3D11) · `99 MB` RAM & `0.26%` CPU on Live 4K 10-bit HDR10 · `38 ms` Cold Start · Zero Electron · Zero Login · Zero Telemetry**

[![Release](https://img.shields.io/github/v/release/HANDOFLORDD/rustystreams?color=f97316&label=Download&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/HANDOFLORDD/rustystreams/total?color=0ea5e9&label=Downloads&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-f97316?style=for-the-badge)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Built%20with-Rust%20%2B%20D3D12%20DirectComposition%20%2B%20libmpv-18181b?style=for-the-badge&logo=rust&logoColor=f97316)](#how-the-zero-copy-compositor-works)
[![Windows x64](https://img.shields.io/badge/Platform-Windows%20x64-0ea5e9?style=for-the-badge)](#quick-install-windows-x64)

[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/rustystreams/)

[Website](https://handoflordd.github.io/#rustystreams) · [Download Latest Release (v1.0.12)](https://github.com/HANDOFLORDD/rustystreams/releases/latest) · [Rustyard Store](https://rustyard.store/apps/rustystreams/) · [Live 4K HDR10 Benchmark](#rustystreams-vs-stremio) · [Architecture](#how-the-zero-copy-compositor-works) · [1-Click Stremio Migration](#switch-from-stremio-in-10-seconds)

<br />

<img src="app/assets/rustystreams-hero.png" width="96%" alt="RustyStreams — Native Rust Windows DirectComposition desktop client for Stremio addons" />

</div>

---

**RustyStreams** is a free, open-source, pure-Rust desktop media client built with **Rust + vendored Slint (`D3D12` + Windows `DirectComposition`) + native `D3D11` zero-copy `libmpv`**, derived from [stremio-native](https://github.com/stremio-native/stremio-native) (GPL-3.0) and powered by [stremio-core](https://github.com/Stremio/stremio-core).

No Chromium. No Electron. No WebView2. No OpenGL/CUDA VRAM bloat. No account login wall. No analytics or tracking.  
Cold UI boots in **`38 ms`** and plays **4K 10-bit HEVC HDR10** fullscreen at **`99.1 MB` RAM** and **`0.26%` CPU** with full support for all your Stremio addons, Real-Debrid / AllDebrid / TorBox / Premiumize resolvers, subtitles, and `stremio://` / `magnet:` links.

> **Disclaimer:** RustyStreams ships completely bare with **zero content sources and zero bundled addons**. Install community addons yourself or import your existing local Stremio setup offline in one click.

---

## RustyStreams vs. Stremio

### Live 4K 10-bit HEVC HDR10 Fullscreen Benchmark

Every metric highlighted in **green** is a live measured win on **4K (`3840×2160`) 10-bit HEVC HDR10** playback at `2560×1440` fullscreen with full `CinemaReference` quality enabled:

| Metric | Official Stremio Desktop (WebView2 / Electron) | Previous OpenGL + NVDEC Build | 🟢 **RustyStreams v1.0.12 (DirectComposition)** |
| --- | --- | --- | --- |
| **Live 4K HDR10 RAM (Task Mgr Private WS)** | `434–639 MB` (7+ processes) | `48–160 MB` | ![99.1 MB](https://img.shields.io/badge/99.1%20MB-16a34a?style=flat-square) `98.6 MB` app + `0.5 MB` crash helper (**4.4×–6.5× less than Stremio**) |
| **Idle Browsing RAM (Task Mgr Private WS)** | `600–814 MB` | `~3–15 MB` | ![2.6 MB](https://img.shields.io/badge/2.6%20MB-16a34a?style=flat-square) `55.9 MB` idle VRAM |
| **Live 4K HDR10 Dedicated VRAM** | `~1,000–1,300 MB` | `1,539–1,747 MB` | ![945 MB](https://img.shields.io/badge/945%20MB-16a34a?style=flat-square) **−594 to −802 MB** vs OpenGL interop (full 10-bit HDR10) |
| **Live 4K HDR10 CPU Usage (16 threads)** | `~2–5%` | `0.44%` | ![0.26% CPU](https://img.shields.io/badge/0.26%25%20CPU-16a34a?style=flat-square) GPU: `3D 2.7%` · `VideoDecode 6.4%` |
| **Cold UI Startup (`shell_ready_ms`)** | `~1,500–3,000 ms` | `~200 ms` | ![38 ms](https://img.shields.io/badge/38%20ms-16a34a?style=flat-square) `155 ms` on-demand `libmpv` cold start |
| **UI Redraw Cost While Watching (HUD Hidden)** | Active WebView2 compositor | Per-frame GL texture blit | ![0.00 FPS](https://img.shields.io/badge/0.00%20FPS-16a34a?style=flat-square) **Idle HUD gate** — DWM presents video alone |
| **GPU Driver Stack (Zero Copy)** | Chromium + D3D11 + Node.js | `nvoglv64.dll` + `nvcuda64.dll` | ![ZERO GL / ZERO CUDA](https://img.shields.io/badge/ZERO%20GL%20%2F%20ZERO%20CUDA-16a34a?style=flat-square) Pure `D3D12` + `D3D11` + `DirectComposition` |
| **Video Pipeline & Shaders** | Basic `libmpv` defaults | GL interop FBO | ![10-bit R10G10B10A2](https://img.shields.io/badge/10--bit%20R10G10B10A2-16a34a?style=flat-square) `CinemaReference` + **AMD FSR 1.0 · CAS 1.2 · ChromaSharpen** |
| **Audio Engine** | Default OS mixer | Basic `libmpv` audio | ![WASAPI 32-bit Float](https://img.shields.io/badge/WASAPI%2032--bit%20Float-16a34a?style=flat-square) **28-bit SoX** · 4 DSP profiles · Exclusive/Bitstream |
| **Torrent Engine (`libtorrent`)** | Always running in background | On demand | ![ON DEMAND ONLY](https://img.shields.io/badge/ON%20DEMAND%20ONLY-16a34a?style=flat-square) Never starts for Debrid/HTTP · `45 s` idle auto-shutdown |
| **Account, Privacy & Security** | Account login + sync + telemetry | Basic hardening | ![ZERO LOGIN / TELEMETRY](https://img.shields.io/badge/ZERO%20LOGIN%20%2F%20TELEMETRY-16a34a?style=flat-square) `net_guard` SSRF · Lua sandbox · SHA-256 + Attested builds |
| **Switch from Stremio** | — | 1-click importer | ![1-CLICK OFFLINE](https://img.shields.io/badge/1--CLICK%20OFFLINE-16a34a?style=flat-square) Reads local LevelDB read-only · never touches auth tokens |

*(Measured live on Windows 11 x64, `2560×1440` fullscreen, NVIDIA RTX 3070, playing a real `3840×2160` 10-bit HEVC HDR10 + AC3 stream with `hwdec=d3d11va`, `CinemaReference` (`36/36` options applied), Task Manager `Working Set - Private`, and Windows `GPU Process Memory\Dedicated Usage`.)*

---

## How the Zero-Copy Compositor Works

Instead of shipping Electron/WebView2, copying 4K frames across OpenGL/CUDA interop, or floating a fragile child window over the UI, RustyStreams vendors `i-slint-renderer-skia` to drive a **3-node Windows DirectComposition visual tree inside a single `HWND`**:

```mermaid
flowchart LR
    MPV["libmpv (D3D11)<br/>d3d11va Zero-Copy Decode<br/>10-bit R10G10B10A2 HDR10<br/>FSR 1.0 / CAS 1.2 / ChromaSharpen"] --> VV["DirectComposition<br/>video_visual (Bottom)"]
    UI["Slint + Skia (D3D12)<br/>Premultiplied BGRA8888<br/>0.00 FPS Idle HUD Gate"] --> UV["DirectComposition<br/>ui_visual (Top Overlay)"]
    VV --> RV["Single HWND<br/>root_visual"]
    UV --> RV
    RV --> DWM["Windows DWM<br/>Hardware Flip Compositor<br/>Zero Pixel Copies · Zero GL · Zero CUDA"]
```

- **True Single-HWND Integration:** Alt-Tab, DPI scaling, Aero Snap, fullscreen toggling, and translucent HUD overlays all behave natively with zero extra OS windows.
- **Strict COM-Safe Lifecycle:** `d3d_surface` borrows `libmpv`'s `IDXGISwapChain1` without taking ownership and detaches synchronously (`SetContent(None) → Commit() → WaitForCommitCompletion()`) before `libmpv` tears down its swapchain.
- **Automatic Fallback:** Automatically falls back to `skia-opengl` (`d3d11va-copy`, zero CUDA) on systems without D3D12 DirectComposition support, or when `RUSTYSTREAMS_FORCE_OPENGL=1` is set.

---

## Quick Install (Windows x64)

Install via **[Rustyard](https://rustyard.store/apps/rustystreams/)** or head to the **[Latest Release](https://github.com/HANDOFLORDD/rustystreams/releases/latest)** and pick whichever you prefer:

1. **Rustyard Store (1-Click Install & Auto-Updates):** Install directly from **[rustyard.store/apps/rustystreams](https://rustyard.store/apps/rustystreams/)**.
2. **Windows Installer:** Download **`RustyStreamsSetup-v1.0.12-x64.exe`** → double-click → Next → Install.
   - Installs per-user into `%LOCALAPPDATA%\Programs\RustyStreams` (**no admin rights required**).
   - Bundles SHA-256-verified `libmpv-2.dll`, the MSVC runtime, Start Menu & optional Desktop shortcuts, and `stremio://` + `magnet:` protocol handlers.
   - Includes **1-click in-app GitHub Releases auto-updates** (**Settings → Application updates → Check now**).
3. **Portable ZIP:** Download **`RustyStreams-v1.0.12-win64-portable.zip`** → extract anywhere → run **`rustystreams.exe`**.
4. **Scoop (CLI):**
   ```powershell
   scoop bucket add handoflordd https://github.com/HANDOFLORDD/scoop-bucket
   scoop install handoflordd/rustystreams
   ```

> **First-run note:** Release binaries are currently unsigned (free indie open-source project), so Windows SmartScreen may show a one-time *"More info → Run anyway"* prompt. Every release ships with `SHA256SUMS.txt` and **GitHub Build Provenance Attestations**, or you can build directly from source below.

---

## Switch from Stremio in 10 Seconds

Already use Stremio Desktop? You don't have to reconfigure a single addon or lose your watch progress:

1. Keep **Stremio Desktop open** so your latest local state is synced.
2. In RustyStreams, open **Addons → Import from Stremio** to pull every installed addon (including Real-Debrid, Torrentio, MediaFusion, Comet, etc.) in one click.
3. Open **Library → Import from Stremio** to pull your bookmarks, watched episodes, and exact resume timestamps in one click.

- **100% local & offline:** Reads Stremio's local LevelDB store in read-only shared mode — never modifies Stremio and **never touches, reads, or copies your Stremio account email or auth tokens**.

---

## Why RustyStreams?

### Engineered for Speed & Minimal Footprint
- **Lazy Everything:** `libmpv-2.dll`, timeline thumbnail workers (auto-reaped after `12 s` idle with scale-before-tonemap keyframe decoding), hover-trailer decoders, Windows SMTC, and the embedded `libtorrent` stream server stay unloaded until needed and release cleanly afterward.
- **Direct HTTP(S) / Debrid First:** Real-Debrid, AllDebrid, TorBox, Premiumize, and direct HTTP(S) streams play straight through `libmpv` with HTTP keep-alive (`multiple_requests=1`) without ever waking the local torrent engine.
- **Tight Memory Budgets + `mimalloc` Reclamation:** Bounded image (`12 MiB`), HTTP (`8 MiB`), and SQLite (`2 MiB`) caches, parallelized startup hydration (`tokio::join!`), and aggressive OS working-set trims keep idle browsing around `~2.6 MB` in Task Manager.

### Cinema-Grade Video & Audiophile Audio
- **3 Video Quality Presets (`CinemaReference`, `UltraCrisp`, `Efficiency`):** Full 10-bit `R10G10B10A2` HDR10 passthrough / perceptual tone mapping, `spline36` / `ewa_lanczossharp` / `mitchell` scaling, and `fruit` dithering — with an ultra-light `Efficiency` mode for older GPUs and laptops.
- **Real Bundled D3D11 GPU Shaders:** Real **AMD FSR 1.0 (12-tap EASU + 5-tap RCAS)**, tuned **AMD CAS 1.2 (`cas12-rgb-v3`)**, **ChromaSharpen**, and six **Anime4K** modes.
- **Audiophile Windows WASAPI Engine:** 32-bit float internal headroom, 28-bit SoX resampling, four DSP profiles (**Studio Reference**, **Cinema Clarity**, **Night Mode**, **Headphone Studio**), optional **WASAPI Exclusive** & **HDMI bitstream passthrough**, plus Omniphony 3D / Binaural HRTF / 7.1 Virtual Surround support.
- **Smart Skip & Power-User Controls:** **TheIntroDB v4 + MKV/MP4 embedded chapter detection** for one-click **Skip Intro / Recap / Credits / Preview**, Smart Spoiler Blur for unwatched episodes, Picture-in-Picture, A-B loop, sleep timer, frame capture, primary + secondary subtitles, and remappable hotkeys.

### Hardened Security & Strict Zero-Telemetry Privacy
- **SSRF & Local-Server Defense (`net_guard`):** Embedded `stream-server` binds strictly to `127.0.0.1` with CSRF/Origin/Host validation and blocks private LAN, loopback, link-local, cloud metadata, and DNS-rebinding targets on proxy/casting/archive/subtitle/NZB routes.
- **Fail-Closed Lua Plugin Sandbox:** Exposes only `TABLE|STRING|MATH|UTF8` with a `16 MiB` memory ceiling and a `1M`-instruction watchdog hook.
- **Verified Supply Chain & Redacted Logs:** Offline `build.rs` with SHA-256-verified `libmpv` fetch, GitHub-host-pinned + SHA-256-verified self-updater, ZIP-bomb/path-traversal caps on archives & backups, YouTube-only `yt-dlp` isolation, `libmpv` zero-cookie / zero-resume-state lockdown, and automatic redaction of OS usernames, URL credentials, auth headers, emails, and Debrid/addon keys across logs and diagnostics.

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

### Fetch Verified `libmpv` & Compile

```powershell
# Download & SHA-256 verify the pinned libmpv-2.dll runtime
./scripts/fetch_mpv.ps1

# Build locked release binary
cargo build --locked --release --package rustystreams

# Optional: build Windows Installer via Inno Setup 6
setup\create_setup.cmd
```

---

## Repository Layout

| Path | Purpose |
| --- | --- |
| `app/` | Slint desktop UI (`app/ui/**`), Rust application logic (`app/src/**`), shaders, diagnostics redactor, updater, icons & assets |
| `playback-mpv/` | Safe dynamic `libmpv` wrapper: D3D11 DirectComposition + OpenGL fallback actor, cinema video presets, WASAPI audiophile audio engine, thumbnails, previews |
| `core-env/` | `stremio-core` `Env` implementation: Turso SQLite storage, bounded HTTP cache, credentials |
| `stream-ranking/` | Deterministic stream quality/codec/Debrid parser & ranker (Smart / Quality / Smallest / Seeders) |
| `server-connector/` | In-process/HTTP client for the on-demand local `stream-server` |
| `credential-store/`, `debrid/`, `media-integrations/` | Local OS credential vault, Debrid helpers, and metadata/rating integrations |
| `vendor/i-slint-core/`, `vendor/i-slint-renderer-skia/` | Vendored Slint scroll physics, **D3D12 + Windows DirectComposition dual-visual compositor**, and unified GPU cache reclamation |
| `vendor/stream-server/` | Vendored `stream-server` workspace (MIT), patched with `net_guard` SSRF defense, loopback CSRF/Origin middleware, and hidden Windows subprocesses |
| `setup/` | Per-user Inno Setup 6 Windows installer (`RustyStreams.iss`) |
| `mpv.lock.json` | SHA-256-pinned `libmpv` runtime manifest |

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

Contributions, bug reports, and pull requests are welcome! If RustyStreams saves you RAM, VRAM, and boot time, drop a **⭐ Star on GitHub** to help others find it!

Licensed under the **GNU General Public License v3.0 only (`GPL-3.0-only`)** — see [`LICENSE`](LICENSE).  
Full upstream attribution and modification notices (`stremio-native`, `stremio-core`, `stream-server`, `libmpv`, `ThumbFast`, and security hardening references) are documented in [`NOTICE`](NOTICE).
