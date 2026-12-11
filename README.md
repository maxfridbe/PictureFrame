# PictureFrame

Pure-Rust Android `NativeActivity` picture frame application (`OpenGL ES 2.0` + `egui` + `rqs_lib`).

## Features
- **Fullscreen Photo Slideshow**: Ken Burns motion, smooth cross-fades, 3-slot GPU card-swipe carousel, and disk thumbnail cache.
- **Universal Phone & Camera Formats**: JPEG/JFIF, PNG, WebP, GIF, BMP, TIFF, HEIC/HEIF (`heic-rs`), AVIF (`oxideav-avif`), and DNG/Camera RAW previews.
- **Android Quick Share (`rqs_lib`)**: Receive photos (auto-converted to 2x-display JPEGs with live progress bar) and `.ics` calendar invites directly over Wi-Fi.
- **Ambient Widgets**: Movable 12h/24h clock with 5 contrast styles + drop shadow toggle, NOAA `weather.gov` + 7-day Day/Night vertical bars, live GOES-19 East & Himawari-8 satellite feeds (with fullscreen pinch-to-zoom 5424x5424 inspector), Internet Radio (`AAudio`), Countdown Timer with full-screen flashing alarm, Moon Phase, System telemetry, and Calculator.
- **Fullscreen Editable Week Calendar**: Proximity-solidified upcoming event cards that open a Skylight-style 4x2 week calendar with an inline touch keyboard editor.
- **LAN Web Portal & Multi-Frame mDNS**: 7-digit PIN pairing with signed tokens, PWA photo cropper & calendar sync, and custom per-frame naming (`<slug>.local`).

## Releases
Automated GitHub Actions builds publish signed `YY.MMDD.##` APKs for both **ARMv7** (`-armv7.apk`) and **ARMv8 / ARM64** (`-armv8.apk`) on every push to `main`. Compatible with [Obtainium](https://github.com/ImranR98/Obtainium).
