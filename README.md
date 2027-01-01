<div align="center">

<img src="app/assets/logo.png" width="144" height="144" alt="RustyStreams logo" />

# RustyStreams

### The Instant, Native Rust Client for Stremio Addons
**RAM cut from `1.5 GB` down to `~100 MB` on 4K HDR10 · `40×` Faster Startup · `200×` Lighter Idle · Zero Login · Zero Telemetry**

[![Release](https://img.shields.io/github/v/release/HANDOFLORDD/rustystreams?color=f97316&label=Download&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/HANDOFLORDD/rustystreams/total?color=0ea5e9&label=Downloads&style=for-the-badge)](https://github.com/HANDOFLORDD/rustystreams/releases)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-f97316?style=for-the-badge)](LICENSE)
[![Windows x64](https://img.shields.io/badge/Windows-x64-0ea5e9?style=for-the-badge)](#quick-install-windows-x64)

[Website](https://handoflordd.github.io/#rustystreams) · [Download Latest Release (v1.0.12)](https://github.com/HANDOFLORDD/rustystreams/releases/latest) · [Switch from Stremio in 10s](#switch-from-stremio-in-10-seconds) · [Comparison](#rustystreams-vs-stremio)

<br />

<img src="app/assets/rustystreams-hero.png" width="96%" alt="RustyStreams — Native Rust Windows desktop client for Stremio addons" />

</div>

---

**RustyStreams** is a free, open-source Windows desktop client for Stremio addons built in **100% native Rust** (derived from [stremio-native](https://github.com/stremio-native/stremio-native) and powered by [stremio-core](https://github.com/Stremio/stremio-core)).

No Chromium. No Electron. No WebView2. No account login wall. No tracking.  
We rebuilt the video pipeline from the ground up — **slashing live 4K RAM usage from `1.5 GB` down to `~100 MB`**, cutting startup times by **~40×**, and keeping full 4K HDR10 quality with all your Stremio addons, Debrid resolvers (Real-Debrid, AllDebrid, TorBox, Premiumize), subtitles, and `stremio://` / `magnet:` links.

> **Disclaimer:** RustyStreams ships completely empty with **zero content sources and zero bundled addons**. Install community addons yourself or import your existing local Stremio setup offline in one click.

---

## RustyStreams vs. Stremio

<div align="center">
  <img src="app/assets/benchmark-4k-hdr10.svg" width="100%" alt="RustyStreams vs Official Stremio — 1.5 GB cut to ~100 MB RAM on 4K HDR10, 40x faster startup, 200x lighter idle, 10-15x lower CPU" />
</div>

<details>
<summary>Under the hood: Full 4K HDR10 numbers &amp; DirectComposition architecture</summary>

<br />

| Metric | Official Stremio Desktop | RustyStreams v1.0.12 |
| --- | --- | --- |
| **4K HDR10 Playback RAM** | `434–639 MB` (7+ processes) | **`99.1 MB`** (down from `1.5 GB` · ~5–6× less than Stremio) |
| **Idle Browsing RAM** | `600–814 MB` | **`2.6 MB`** (>200× lighter while browsing) |
| **4K HDR10 Dedicated VRAM** | `~1,000–1,300 MB` | **`945 MB`** (Zero OpenGL · Zero CUDA) |
| **4K HDR10 CPU Usage** | `~2–5%` | **`0.26%`** (10–15× lower CPU) |
| **Cold Startup** | `1,500–3,000 ms` | **`38 ms`** (~40× faster) |
| **Idle HUD Redraw Cost** | Active WebView2 | **`0.00 FPS`** (Windows DWM flips D3D11 video directly) |

*(Measured live on Windows 11 x64, `2560×1440` fullscreen, RTX 3070, `3840×2160` 10-bit HEVC HDR10 + AC3 with full `CinemaReference` quality.)*

```mermaid
flowchart LR
    MPV["libmpv (D3D11)<br/>Zero-Copy 4K 10-bit HDR10<br/>AMD FSR · CAS · Anime4K"] --> VV["DirectComposition<br/>Video Layer"]
    UI["Slint UI (D3D12)<br/>0.00 FPS Idle HUD"] --> UV["DirectComposition<br/>Overlay Layer"]
    VV --> RV["Single Native Window"]
    UV --> RV
    RV --> DWM["Windows DWM Hardware Flip<br/>Zero Pixel Copies · Zero OpenGL"]
```

Automatically falls back to OpenGL if D3D12 DirectComposition isn't supported (or via `RUSTYSTREAMS_FORCE_OPENGL=1`).

</details>

---

## Why Switch?

- **Built to Run on Anything:** We cut 4K RAM from **1.5 GB down to ~100 MB** and idle browsing to **~3 MB**. The video player and local torrent engine stay completely unloaded until you press Play — and Debrid / direct HTTP streams skip the torrent engine altogether.
- **Better Video & Audio Out of the Box:** Full 10-bit HDR10 playback, built-in **AMD FSR**, **CAS**, and **Anime4K** GPU upscalers, plus **WASAPI** audiophile audio profiles (Cinema Clarity, Night Mode, Headphone Studio, Exclusive & HDMI passthrough).
- **Thoughtful Quality-of-Life:** One-click **Skip Intro / Recap / Credits**, **Smart Spoiler Blur** for unwatched episodes, Picture-in-Picture, sleep timer, dual subtitles, and remappable hotkeys.
- **Zero Login, Zero Telemetry, Hardened Privacy:** Local-only storage, zero account required, automatic redaction of Debrid keys/usernames from logs, SSRF protection, and a sandboxed plugin engine.
- **1-Click In-App Updates:** Checks GitHub Releases cleanly with SHA-256 verification.

---

## Quick Install (Windows x64)

Head to the **[Latest Release](https://github.com/HANDOFLORDD/rustystreams/releases/latest)** and pick whichever you prefer:

1. **Windows Installer (Recommended):** Download **`RustyStreamsSetup-v1.0.12-x64.exe`** → double-click → Install.
   - Per-user install (**no admin rights required**), bundles verified `libmpv`, Start Menu shortcut, and `stremio://` + `magnet:` links.
2. **Portable ZIP:** Download **`RustyStreams-v1.0.12-win64-portable.zip`** → extract anywhere → run **`rustystreams.exe`**.
3. **Scoop (CLI):**
   ```powershell
   scoop bucket add handoflordd https://github.com/HANDOFLORDD/scoop-bucket
   scoop install handoflordd/rustystreams
   ```

> **First-run note:** Release binaries are currently unsigned (free indie open-source project), so Windows SmartScreen may show a one-time *"More info → Run anyway"* prompt. Every release ships with `SHA256SUMS.txt` and **GitHub Build Provenance Attestations**.

---

## Switch from Stremio in 10 Seconds

Already use Stremio Desktop? Bring everything over offline in two clicks:

1. Keep **Stremio Desktop open** so your local state is synced.
2. Open **Addons → Import from Stremio** to import all installed addons (Real-Debrid, Torrentio, MediaFusion, Comet, etc.).
3. Open **Library → Import from Stremio** to import your bookmarks, watched history, and exact resume positions.

Reads Stremio's local store read-only — **never modifies Stremio and never touches your email or login tokens**.

---

<details>
<summary>Building from source &amp; repository layout (for developers)</summary>

<br />

### Prerequisites (Windows x64)
1. **Rust toolchain** pinned by [`rust-toolchain.toml`](rust-toolchain.toml) via `rustup`.
2. **Visual Studio 2022 Build Tools** (C++ workload + Windows SDK) and **LLVM (`libclang.dll`)** with `LIBCLANG_PATH` set.
3. **vcpkg** at the commit pinned in [`vcpkg.json`](vcpkg.json):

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

# Fetch SHA-256 verified libmpv runtime & compile
./scripts/fetch_mpv.ps1
cargo build --locked --release --package rustystreams
```

### Repository Layout
- `app/` — Slint desktop UI, shaders, updater, diagnostics redactor
- `playback-mpv/` — D3D11 DirectComposition + OpenGL fallback `libmpv` actor, video presets, WASAPI audio
- `core-env/`, `stream-ranking/`, `server-connector/`, `debrid/` — `stremio-core` env, stream ranker, local server connector
- `vendor/` — Vendored Slint D3D12 DirectComposition compositor & hardened `stream-server`
- `setup/` — Per-user Inno Setup 6 installer

Data is stored locally in `%LOCALAPPDATA%\RustyStreams\` (never modifies official Stremio).

</details>

---

## More Pure-Rust Windows Apps (The Rusty Suite)

See all three free, zero-telemetry Rust apps at [**handoflordd.github.io**](https://handoflordd.github.io/):

| App | What It Replaces | Highlights |
| --- | --- | --- |
| **[RustyNotch](https://github.com/HANDOFLORDD/rustynotch)** | Electron Notch Apps · EarTrumpet · Dropover | **1.9 MB** native Windows Dynamic Island (`60–360 Hz`, **~15 MB RAM**) with Media Studio, Per-App Audio Mixer, Quick Controls &amp; File Shelf |
| **[LumenRGB](https://github.com/HANDOFLORDD/lumenrgb)** | SignalRGB · Corsair iCUE · Armoury Crate · Synapse | **~2–5 MB tray RAM**, **708+ RGB devices** &amp; DDR4/DDR5 RAM via anti-cheat safe **PawnIO**, 60 FPS themes, zero subscriptions |

---

## Contributing &amp; License

Bug reports, ideas, and pull requests are always welcome! If RustyStreams saves you RAM and boot time, drop a **⭐ Star on GitHub** to help others discover it.

Licensed under **GPL-3.0-only** ([`LICENSE`](LICENSE)). Full upstream attribution is in [`NOTICE`](NOTICE).
