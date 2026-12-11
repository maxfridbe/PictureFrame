# PictureFrame Porting Plan: WebAssembly + Linux Desktop

This plan describes how the existing Android picture-frame app (`src/*.rs`, ~12.7K lines)
gains two more targets — **wasm32 (browser, GitHub Pages)** and **Linux desktop (x86_64)** —
by splitting it into a shared egui UI/logic layer and a thin platform layer, selected by
`cfg(target_arch = "wasm32")` / `cfg(target_os = "android")` / everything else.
This is a port of the existing code base, not a rewrite: every module below keeps its
egui drawing code and only its OS-facing edges move behind seams.

---

## 1. Module-by-module table

| File | What it does | Android-specific code | Needs for Linux | Needs for web | Verdict |
|---|---|---|---|---|---|
| `src/lib.rs` | `android_main` entry, EGL/GLES2 init, main 60 FPS loop, input routing, slide carousel state machine, wiring of every service | `android_activity` (`AndroidApp`, `InputEvent`, `MotionAction`), `dlopen`/`dlsym` FFI for `libGLESv2.so`, `__android_log_print` `alog()`, `su` calls (`apply_boot_theme_async`, `set_screen_brightness_async`, `set_adb_debug_async`, `set_launcher_overlay_visible` via `am broadcast`) | `fn main()` running the same loop on winit/glow or eframe; keyboard/mouse → `InputEvent` translation; `su`-based helpers become no-ops or Linux equivalents (`brightnessctl`, xrandr) | `#[wasm_bindgen(start)]` entry, canvas via `web-sys`/egui-wasm-glow, no threads → loop driven by `requestAnimationFrame`, `Instant::now()` via `js_sys::Date::now` | **Shared logic + platform seams** (entry, GL context, input, `alog`) |
| `src/ui.rs` | `HoldDetector` gestures, `OverlayMode` menu/settings, `SettingsUiState`, `draw_overlay`, folder browser (`browse_dir` defaults `/sdcard`) | None directly (folder paths are config) | File dialogs: `rfd` or winit; folder browser reads real dirs | File picker via `<input type=file>`; drag-and-drop onto canvas; folder browsing disabled | **Shared + seam** (folder browsing / picker) |
| `src/widgets.rs` | All widgets: clock styles, weather, GOES/Himawari satellite + inspector, radio UI, timer, moon, calculator, system metrics, week calendar card; `WidgetState` touch/drag logic | Touch-proximity model (`on_touch_down/move/up`, `is_holding_or_dragging`) works with mouse too | None (pure egui); `read_system_metrics()` reads `/proc/meminfo`, `/sys/class/thermal/...` — fine on Linux | Satellite/weather fetching via fetch API; pinch-zoom → wheel; `SystemMetrics` unavailable → hidden | **Shared + tiny seam** (system metrics on web = none) |
| `src/calendar_ui.rs` | Skylight-style 4x2 week calendar editor with inline keyboard | None (pure egui) | None | None | **Shared** |
| `src/config.rs` | `FrameConfig` serde struct, `load`/`save` via `std::fs` at `FrameConfig::file_path(base_dir)`, `DEFAULT_PHOTO_DIR = "/sdcard/Pictures"` | Only the default path | Native `std::fs` works; pick config dir (`~/.config/frame_viewer`) | `std::fs` doesn't exist on wasm → seam: `localStorage` for config JSON, IndexedDB for photos | **Shared struct + storage seam** |
| `src/photos.rs` | `PhotoQueue`: background decode thread, `fs::read_dir` scan, 1920px thumbnail cache on disk, `delete_by_name` | None beyond `std::fs`/`std::thread` | Works natively | No threads, no `fs`: IndexedDB store, decode on main thread, cache in IDB | **Shared decode logic + platform seam** (source of images, thread) |
| `src/renderer.rs` | `SlideRenderer` (glow GL2): `Slide::from_decoded` texture upload, `draw`, `draw_carousel`, `begin_clock_fbo`, `composite_clock_inverted` | None (plain glow, ES100 shaders — already ES-capable) | glow works on desktop GL | glow works on WebGL2 via wasm bindings | **Shared** |
| `src/icons.rs` | Nerd Font glyph constants | None | None | None (font embedded via `include_bytes!`) | **Shared** |
| `src/techhurts.rs` | Satellite feed URLs + Himawari JSON parsing (via `ureq` in `net_services`) | None | Works (ureq) | ureq TLS won't work → fetch from JS or a small CORS proxy; URL constants shared | **Shared URLs/parsers + fetch seam** |
| `src/net_services.rs` | `NetServices` worker thread: NTP (`query_sntp`, UDP), zippopotam + weather.gov via `ureq`, **`su date` clock sync**, forecast loop | `Command::new("/system/xbin/su")` clock sync block | Works natively minus `su`; UDP SNTP fine | No threads/UDP: fetch weather/zip via JS fetch; skip NTP+su | **Shared data types + fetch seam** |
| `src/radio.rs` | `RadioPlayer` (symphonia MP3 decode) + `AAudioOut` (dlopen `libaaudio.so`), `AlarmRinger` (`su media volume`) | `dlopen`/`dlsym`, AAudio FFI, `su` volume | `cpal` output (ALSA/Pulse) behind seam | Web Audio API via `js_sys`/`wasm-bindgen` or `<audio>` for decoded PCM; no `su` | **Shared decode + audio-out seam**; AAudio path Android-only |
| `src/mdns.rs` | `MdnsBroadcaster` (`_frameviewer._tcp`), `local_ipv4()` | None (plain socket/broadcast code) | Works | Infeasible (no raw sockets) → stub returning "web mode" | **Android/Linux; web = stub** |
| `src/webserver.rs` | LAN web portal: tokio TCP server, PIN pairing, upload endpoints, HTML/JS | None (tokio works on Linux) | Works | Infeasible (no inbound server) → this *is* the server, so web target replaces it with the page itself | **Android/Linux; web = N/A** |
| `src/quickshare.rs` | Android Quick Share receiver via `rqs_lib` | Entirely Android (`rqs_lib`, tokio, BLE/NFC protocol) | Infeasible → disabled | Infeasible → disabled | **Android-only** (feature-gated) |
| `crates/egui_glow` | Vendored fork: `Painter`, `EguiGlow` (winit, `cfg(not(wasm32))` winit, `cfg(wasm32)` wasm-bindgen/web-sys console) | None | winit path already present | Already has wasm32 target deps | **Shared** |
| `crates/rqs_lib` | Quick Share protocol library | Android-only by nature | Not compiled off Android | Not compiled off Android | **Android-only crate** |

---

## 2. Proposed platform seams

New module `src/platform/mod.rs` with `#[cfg]`-selected submodules
(`platform/android.rs`, `platform/linux.rs`, `platform/web.rs`). All traits live in
`platform/mod.rs`; the app code calls them through the active selection, and existing
Android behavior is moved verbatim into `platform/android.rs`.

1. **Storage & config persistence** — `trait ConfigStore { fn load(&self) -> FrameConfig; fn save(&self, &FrameConfig); }`
   - Linux/Android: existing `std::fs` code from `FrameConfig::load`/`save` (`src/config.rs`), Android keeps `app.internal_data_path()`, Linux uses `directories`/`~/.config/frame_viewer`.
   - Web: `ConfigStore` implemented with `web_sys::Storage::local_storage()` (JSON string under key `frameviewer.config`).

2. **Photo source** — `trait PhotoSource { fn list(&self) -> Vec<PhotoEntry>; fn get_bytes(&self, id) -> Vec<u8>; fn delete(&self, id); fn add_from_picker(&self); }`
   - Android/Linux: current `fs::read_dir` scan + file bytes from `src/photos.rs` (decoder thread stays; it works on both).
   - Web: IndexedDB store (`web_sys` + `idb`-style wrappers or hand-rolled), file picker via `<input type="file">` and drag-drop events on the canvas; `PhotoQueue`'s decode worker becomes a "decode now, no thread" mode (`queue.try_recv` polled from the same frame loop).

3. **Networking & weather/satellite fetches** — `trait HttpClient { fn get_json(&self, url) -> Future-ish Result<String>; }` plus `trait PhotoFeed { fn latest_satellite_url(...) }`
   - Linux: `ureq` as today (`fetch_nws_weather`, `lookup_us_zip`, `query_sntp` stay).
   - Web: `fetch()` via `wasm-bindgen`/`js_sys::Promise` → poll a `Mutex<Option<Result>>` slot per frame, mirroring the existing `zip_result_slot: Arc<Mutex<Option<ZipLookupResult>>>` pattern in `lib.rs`. NTP/UDP and `su date` sync are skipped.

4. **Threads/async** — `trait Spawn { fn spawn_named(&self, name, f: FnOnce()+Send); }` and a `DecodeWorker` seam.
   - Linux: `std::thread::Builder` as in `PhotoQueue::new` and `apply_boot_theme_async`.
   - Web: no threads — sequential/inline execution; the `webserver` tokio server and `rqs_lib` are excluded by cfg.

5. **Audio/radio** — `trait AudioOut { fn open(rate, ch); fn write(&[i16]); fn stop(); }`
   - Android: existing `AAudioOut` dlopen code.
   - Linux: `cpal` (add as Linux-only dep).
   - Web: `<audio>`/Web Audio via `wasm-bindgen` for decoded MP3 PCM (symphonia itself is pure Rust and works on wasm32).
   - `AlarmRinger`'s `su media volume` call becomes a no-op off Android.

6. **Clock/time** — `fn now_ms() -> u64` and `fn now_duration_since(start) -> Duration`
   - Linux/Android: `Instant::now()` (already used everywhere: `widgets.rs` `last_poll`, `lib.rs` `start_time`).
   - Web: `js_sys::Date::now()` wrapped in the same `Instant`-like type (`performance.now()`). Timezone offset already flows through `cfg.tz_offset_hours` — unchanged.

7. **Logging** — `fn alog(msg)` stays the single log sink:
   - Android: `__android_log_print` (current `alog`).
   - Linux: `log` crate → `env_logger` to stdout.
   - Web: `wasm_bindgen::console::log`.

8. **Entry points** —
   - `android_main(app: AndroidApp)` (`src/lib.rs:231`) stays for Android; the shared
     `run_loop(...)` is extracted from it taking a `Platform` struct (input iterator, GL
     context factory, surface provider).
   - Linux: `fn main()` in a new `src/bin/frame_viewer.rs` (or `[[bin]]` in the same crate)
     creating winit window + glow context, calling the same `run_loop`.
   - Web: `#[wasm_bindgen(start)] pub fn main()` calling `run_loop` from a
     `requestAnimationFrame` callback.

9. **Device control helpers** — `fn set_brightness(u8)`, `fn set_adb_debug(bool)`,
   `fn show_launcher_overlay(bool)`, `fn apply_boot_theme(...)` become trait methods with
   Linux no-op (or `brightnessctl`/`xrandr`) and web no-op implementations; the settings UI
   items are hidden per-platform via a `PlatformCaps` struct.

---

## 3. Dependencies: wasm32/Linux compatibility and replacements

| Crate (Cargo.toml) | wasm32 | Linux | Action |
|---|---|---|---|
| `egui 0.29.1` (default-features=false) | ✅ | ✅ | none |
| `egui_glow` (local fork) | ✅ (has `cfg(wasm32)` winit/web-sys deps) | ✅ (winit path) | none |
| `glow 0.14.2` | ✅ WebGL2 | ✅ GL | none |
| `khronos-egl` (dynamic) | ❌ | ⚠️ (works, but not needed) | make Android/Linux-Android only (`[target.'cfg(...)']`); web uses glow's wasm path; Linux can use EGL too but simpler: `gl` crate or EGL via `khronos-egl` gated to unix |
| `android-activity` | ❌ | ❌ | already `[target.'cfg(target_os="android")']` |
| `rqs_lib` (local, tokio/BLE, `OUT_DIR` proto codegen) | ❌ | ❌ | gate with a Cargo feature `quickshare` enabled only for Android; `quickshare.rs` module becomes `#[cfg(feature = "quickshare")]` |
| `ureq 2.12` (tls, json) | ❌ (no TLS/socket) | ✅ | replace on web with `web-sys` `fetch` behind `HttpClient` seam |
| `tokio 1.43` (rt-multi-thread) | ❌ (multi-thread) | ✅ | webserver excluded on web (feature-gated); rqs_lib likewise |
| `symphonia 0.5` (mp3) | ✅ pure Rust | ✅ | none |
| `image 0.25` (bmp,dds,exr,ff,gif,hdr,ico,jpeg,png,pnm,qoi,tga,tiff,webp) | ⚠️ mostly pure Rust; `ff`, `exr`, `dds` pull in extra deps that may not build — test per target, trim on web if needed | ✅ | keep; trim failing codecs for wasm build only |
| `heic-rs 0.1.5` | ⚠️ pure Rust, likely OK; verify | ✅ | verify in step 3 build; fallback: skip HEIC on web |
| `oxideav-avif 0.0.18` | ⚠️ verify (pure Rust av1 decode) | ✅ | same |
| `kamadak-exif 0.5` | ✅ | ✅ | none |
| `chrono 0.4` | ✅ (no clock features) | ✅ | none |
| `serde`/`serde_json` | ✅ | ✅ | none |
| `qrcode 0.14` | ✅ | ✅ | none |
| `rand 0.8` | ✅ (getrandom wasm feature) | ✅ | add `js` feature to `getrandom` on wasm if needed |
| `log 0.4` | ✅ | ✅ | none |
| `anyhow` | ✅ | ✅ | none |
| New: `wasm-bindgen`, `web-sys`, `js-sys`, `console_error_panic_hook` | — | — | web-only deps |
| New: `winit`, `glutin`/`gl` (Linux GL context) | — | — | Linux-only deps (`egui-winit` already transitively present via vendored egui_glow) |
| New: `cpal` | — | ✅ | Linux audio-out |
| New: `directories` | — | ✅ | Linux config dir |

The root `Cargo.toml` currently builds one `cdylib` for Android. After the port: `[lib]
crate-type = ["cdylib", "rlib"]` (rlib so `src/bin/` and tests can link it), with target
gated dependency blocks, and features `android-quickshare` + `web-portal` defaulting on for
Android only via `[target.'cfg(target_os = "android")'.dependencies]`-style gating or a
default feature set per workflow invocation (`--no-default-features --features web` etc.).

---

## 4. Ordered steps (each a commit that builds)

Host has no Rust toolchain; all builds run in podman:

```
podman run --rm -v "$PWD":/src -w /src localhost/pf-build \
  cargo <args> [--target T] [--features F]
```

Screenshots: `~/.config/lethetic/tools/xshot.sh` (podman `localhost/pf-xvfb`, native or
`python3 -m http.server` + firefox for web builds).

| # | Step | Files | Build command |
|---|---|---|---|
| 1 | Introduce `src/platform/mod.rs` with `PlatformCaps`, `alog`, `now_ms` seams; move `alog`, `AndroidLogger`, and the `su` helper functions behind `#[cfg(target_os="android")]` + Linux/web no-op impls. No behavior change. | new `platform/`, `lib.rs` | `podman run --rm -v $PWD:/src -w /src localhost/pf-build cargo build --target aarch64-linux-android` |
| 2 | Extract the main loop body of `android_main` into `src/app.rs::run_loop(platform: &mut dyn Platform, cfg, ...)`: GL init, queue wiring, egui passes stay identical for Android. | `lib.rs` → `app.rs` | same Android check as step 1 |
| 3 | Add Linux binary: `src/bin/frame_viewer.rs` with winit window + glow context (or eframe-glow) feeding `run_loop`; keyboard/mouse → `InputEvent`; `ConfigStore` file impl; `AudioOut` cpal impl. Hide Quick Share/mDNS/ADB/boot-theme menu items on Linux via `PlatformCaps`. | new bin, `Cargo.toml`, `config.rs` | `podman run --rm -v $PWD:/src -w /src localhost/pf-build cargo build --target x86_64-unknown-linux-gnu` then `~/.config/lethetic/tools/xshot.sh` for screenshot |
| 4 | Add `wasm32-unknown-unknown` target build: `src/platform/web.rs` entry (`#[wasm_bindgen(start)]`), `web-sys` canvas + glow WebGL2 via vendored `egui_glow` wasm path, `now_ms` from `js_sys::Date`, `alog` → console, loop from `requestAnimationFrame`. Exclude webserver/quickshare (`#[cfg]`). | `platform/web.rs`, `Cargo.toml`, `lib.rs` | `podman run --rm -v $PWD:/src -w /src localhost/pf-build cargo build --target wasm32-unknown-unknown --no-default-features --features web` |
| 5 | Web storage: `ConfigStore` → `localStorage`; `PhotoSource` → IndexedDB (photos + thumb cache), file picker (`<input type=file>`) + drag-drop; single-threaded decode mode in `PhotoQueue` (replace `try_recv` worker with inline decode per frame budget). | `config.rs`, `photos.rs`, `platform/web.rs` | step-4 command + `xshot.sh` web mode screenshot |
| 6 | Web networking: `HttpClient` fetch seam for weather.gov/zippopotam/techhurts (`techhurts.rs` URLs, `fetch_nws_weather`, `lookup_us_zip`); slot-based async result polling reusing `zip_result_slot` pattern. | `net_services.rs`, `techhurts.rs`, `platform/web.rs` | step-4 command |
| 7 | Web audio: `AudioOut` Web Audio impl for `RadioPlayer` (symphonia decode stays shared) and timer alarm. | `radio.rs`, `platform/web.rs` | step-4 command |
| 8 | `scripts/version.sh` + version injection (see §5); UI shows version on all targets; Pages workflow. | `scripts/version.sh`, `.github/workflows/*`, UI | `podman run --rm -v $PWD:/src -w /src localhost/pf-build bash -c 'scripts/version.sh --dev && cargo build --target wasm32-unknown-unknown'` |
| 9 | Linux release job artifact `PictureFrame-YY.MMDD.##-linux-x86_64`; Pages workflow publishing `dist/` with `index.html`, wasm, `version.json`. | workflows | CI dry-run |
| 10 | Final Android regression: cargo-apk build both ABIs in container (or `cargo check` per target if container lacks SDK/NDK). | — | see §6 |

Each step must end with all three targets compiling; the Android target is checked with the
command in §6 after every step (not just step 10) in CI-like fashion locally when feasible.

---

## 5. Versioning

Current scheme (in `.github/workflows/release.yml` "Compute YY.MMDD.## version" step):
`YY.MMDD.SEQ` from `git tag -l "${YY}.${MMDD}.*"`, cargo version
`YY.MM.DD*10+SEQ`. Extract this into **`scripts/version.sh`**:

```sh
#!/bin/sh
# usage: scripts/version.sh [--dev]
# prints: YY.MMDD.##   (release, from tags)  or  YY.MMDD.00-dev  (local, --dev)
# also supports: --cargo   -> YY.MM.DDx form for Cargo.toml injection
```

Consumers:
- **release.yml**: replace the inline `run:` block with `VERSION=$(scripts/version.sh)`;
  keep the `sed` cargo-version injection; tag stays `${VERSION}`.
- **Pages workflow (new `.github/workflows/pages.yml`)**: builds the wasm dist, writes
  `dist/version.json` containing `{"version": "YY.MMDD.##"}`, publishes to GitHub Pages.
- **Linux release job**: artifact name `PictureFrame-${VERSION}-linux-x86_64` (e.g.
  `PictureFrame-26.0221.01-linux-x86_64`), same tag namespace as APKs (one release, three
  assets) or a parallel job; tag guard logic in `version.sh` is shared so Android/Linux/web
  release together per day.
- **UI on all targets**: `env!("CARGO_PKG_VERSION")` (injected by the workflows via the same
  `scripts/version.sh --cargo` sed) shown in the settings screen footer in `ui.rs`
  `draw_settings_screen`; on web additionally read `version.json` at startup so a stale
  cached bundle can report the deployed version.
- **Local builds**: `scripts/version.sh --dev` yields `YY.MMDD.00-dev`; the workflows pass
  `--dev` nowhere — only humans do.

---

## 6. Keeping Android working

- Primary check after every step (local, if a container with SDK/NDK exists):
  `cargo apk build --release --target armv7-linux-androideabi` and
  `--target aarch64-linux-android` inside a container mirroring `release.yml` (Rust stable +
  those targets + cargo-apk). If that container isn't available, fall back to
  `cargo check --target aarch64-linux-android` and `cargo check --target armv7-linux-androideabi`
  (both link-free, catch cfg mistakes).
- `release.yml` stays the source of truth in CI; the port adds no changes to its build flow
  except sourcing `scripts/version.sh`.
- Regression evidence per milestone: an APK built and installed, plus a screenshot of the
  home screen (photo + clock) via adb.

---

## 7. Feature feasibility on web / Linux

| Feature | Web | Linux | Notes / substitute |
|---|---|---|---|
| Slideshow w/ Ken Burns (`SlideRenderer::draw`) | ✅ | ✅ | pure glow GL2, shared |
| Card carousel + swipe + crossfade (`draw_carousel`) | ✅ | ✅ | touch → wheel/drag on desktop |
| HEIC/AVIF formats | ⚠️ verify pure-Rust decoders on wasm; else omit formats | ✅ | `heic-rs`, `oxideav-avif` are pure Rust |
| JPEG/PNG/WebP/GIF/BMP/TIFF/… | ✅ | ✅ | `image` crate; trim codecs if a dep fails on wasm |
| Clock widgets (all styles incl. Invert FBO) | ✅ | ✅ | `begin_clock_fbo`/`composite_clock_inverted` are plain glow |
| Weather (weather.gov) | ✅ via fetch | ✅ via ureq | CORS: weather.gov allows it; else tiny proxy |
| Satellite GOES-19/Himawari | ✅ via fetch | ✅ | NOAA CDN is CORS-friendly; inspector pinch → wheel zoom |
| Timer + alarm | ✅ (Web Audio) | ✅ (cpal) | `su media volume` step dropped off Android |
| Moon phase / Calculator | ✅ | ✅ | pure math/egui |
| System metrics widget | ❌ | ✅ | `/proc` unreadable on web → hide widget on web |
| Week calendar + editor | ✅ | ✅ | pure egui (`calendar_ui.rs`) |
| Internet radio (MP3) | ✅ (Web Audio out) | ✅ (cpal) | symphonia shared; AAudio stays Android-only |
| Quick Share receive | ❌ | ❌ | Android-only (`rqs_lib`); substitute: file picker / drag-drop / LAN portal on web |
| mDNS broadcaster | ❌ | ✅ | no raw sockets in browser; web replaces discovery with the Pages URL itself |
| LAN web portal (PIN pairing, uploads) | ❌ (it *is* the page) | ✅ | tokio server works on Linux |
| Brightness/ADB/boot-theme controls | ❌ | ⚠️ partial (`brightnessctl`) | hidden per-platform via `PlatformCaps` |
| NTP clock sync (`su date`) | ❌ | ❌ | browser uses system clock; Linux trusts system clock |