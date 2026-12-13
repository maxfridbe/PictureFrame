# PictureFrame

A pure-Rust fullscreen digital picture frame for **Android (`NativeActivity`)**, **Linux Desktop**, and **Web (WebGL2 / WASM)** built with `OpenGL ES 2.0 / WebGL2`, `egui`, and `rqs_lib`.

<p align="center">
  <a href="https://maxfridbe.github.io/PictureFrame/">
    <img src="https://img.shields.io/badge/TRY%20IT%20NOW-Live%20Web%20Demo-2ea44f?style=for-the-badge&logo=webassembly&logoColor=white" alt="Try It Now — Live Web Demo" />
  </a>
  <a href="https://apps.obtainium.imranr.dev/redirect?r=obtainium://add/https://github.com/maxfridbe/PictureFrame">
    <img src="https://img.shields.io/badge/Install%20with-Obtainium-563d7c?style=for-the-badge&logo=android&logoColor=white" alt="Install with Obtainium" />
  </a>
  <a href="https://github.com/maxfridbe/PictureFrame/releases/latest">
    <img src="https://img.shields.io/github/v/release/maxfridbe/PictureFrame?style=for-the-badge&label=Latest%20Release" alt="Latest Release" />
  </a>
</p>

## Screenshots

### Ambient Slideshow & Widgets
![Ambient Home](docs/screenshots/home.png)

### Fullscreen Editable Calendar (Day / Week / Month / Year)
| Week View | Month View |
| --- | --- |
| ![Calendar Week View](docs/screenshots/calendar_week.png) | ![Calendar Month View](docs/screenshots/calendar_month.png) |

### Settings
![Settings](docs/screenshots/settings.png)

## Features
- **Fullscreen Photo Slideshow**: Smooth Ken Burns pan-and-zoom, cross-fades, interactive 3-slot GPU card-swipe carousel, and disk thumbnail caching.
- **Universal Phone & Camera Formats**: JPEG/JFIF, PNG, WebP, GIF, BMP, TIFF, HEIC/HEIF (`heic-rs`), AVIF (`oxideav-avif`), and DNG/Camera RAW previews.
- **Android Quick Share (`rqs_lib`)**: Receive photos directly from Android/Samsung phones over Wi-Fi (auto-converted to 2x-display JPEGs with live progress bar) and `.ics` calendar invites.
- **Editable Calendar (Day / Week / Month / Year)**: Proximity-solidified upcoming event cards on the home screen open a fullscreen swipeable calendar with inline Add / Edit / Delete and a built-in touch keyboard.
- **Ambient Widgets**: Movable 12h/24h clock with 5 contrast styles + drop-shadow toggle, NOAA `weather.gov` + 7-day Day/Night vertical bars, live GOES-19 East & Himawari-8 satellite feeds (with fullscreen pinch-to-zoom 5424x5424 inspector), Internet Radio (`AAudio`), Countdown Timer with flashing alarm, Moon Phase, System telemetry, and Calculator.
- **LAN Web Portal & Multi-Frame mDNS**: 7-digit PIN pairing with signed tokens, browser photo cropper & calendar sync, and custom per-frame naming (`<slug>.local`).

## Targets & Platform Support
- **Android** (`armv7-linux-androideabi` & `aarch64-linux-android`): Automated GitHub Releases (`YY.MMDD.##`) with signed `-armv7.apk` and `-armv8.apk` builds.
- **Linux Desktop**: Native `winit` + `glutin` binary (`cargo build --release --features linux --bin picture-frame`).
- **Web (WASM)**: WebGL2 browser build with IndexedDB photo storage (`scripts/build-web.sh`).

See [docs/widget-table.md](docs/widget-table.md) for per-target feature support.

## Install & Auto-Update with Obtainium
1. Tap the **Install with Obtainium** button above (or add `https://github.com/maxfridbe/PictureFrame` in [Obtainium](https://github.com/ImranR98/Obtainium)).
2. Choose `-armv7.apk` for 32-bit ARM frames (e.g. RK3326) or `-armv8.apk` for 64-bit ARM devices.
3. Enable background update checks in Obtainium to receive automatic `YY.MMDD.##` updates on every release.
