# PictureFrame — widget / feature support matrix

Honest per-target status after the web/Linux port (branch `port-web-linux`).
Legend: **works** = verified on that target (evidence = command or screenshot
file under `~/pf-shots/` or a build step), **stub** = intentional substitute
with reason, **NOT verified** = code exists but no on-target evidence yet.

| Feature | Android | Linux | Web |
|---|---|---|---|
| Slideshow w/ Ken Burns | works — existing product, APK `target/release/apk/frame_viewer.apk` (cargo apk build, see 6E) | works — `pf5-linux.png`, `pf6c-linux.png` (xshot native) | works — `pf4d.png`, `pf6c-web.png`; slideshow advance proven by console `pf: slide index=N` cycling (xshot 4e) |
| Carousel swipe / crossfade | works — existing product | works — shared `frame_loop.rs` code path, `pf5-linux.png` shows carousel layout; swipe gesture itself NOT verified on Linux input | works — same shared path; swipe gesture NOT verified in browser test |
| Clock styles (bg-invert etc.) | works — existing product | works — `pf5-linux.png` | works — `pf6c-web.png` (clock card visible) |
| Weather (api.weather.gov) | works — existing product | works — shared net_services thread, `pf6c-linux.png` header `WEATHER.GOV • RIVERWOODS, IL` | works — fetch worker (`d5084af`), `pf4f-weather.png`, `pf6c-web.png` (44°F shown) |
| GOES East satellite (thumb + hi-res inspector) | works — existing product | works — shared techhurts thread; hi-res inspector NOT verified on Linux | works — fetch worker, `pf4f-weather.png` (Earth image, "NOAA GOES-19 • North America") |
| Himawari-8 satellite | works — existing product | works — shared thread | stub — CIRA SLIDER sends no CORS headers; widget shows "Himawari unavailable in browser (no CORS)" (logged reason, `techhurts.rs`) |
| Timer + alarm | works — existing product | works — shared UI (`pf5-linux.png`) | works — UI present (`pf6c-web.png` TIMER card); alarm ringtone path NOT verified on web |
| Moon phase | works — existing product | works — `pf5-linux.png` | works — `pf6c-web.png` ("Waxing crescent") |
| Calculator | works — existing product | works — shared egui widget | works — same shared widget; key input NOT verified on web |
| System widget (CPU/RAM/temp) | works — existing product ("RK3326") | works — real host values from /proc, `pf6c-linux.png` ("Xeon(R) W-11955M CPU @ 2.80GHz") | stub — hidden on wasm32 (no local hardware telemetry in a browser, `481ad1c`) |
| Week calendar (fullscreen modal) | works — existing product | works — shared `calendar_ui.rs`; modal NOT verified on Linux | NOT verified — shared code compiles, no browser test opened the calendar |
| Internet radio | works — existing product (AAudio) | NOT verified — UI + Play button exist; audio output uses the AAudio dlopen path which fails on Linux (no libaaudio); no Linux audio backend implemented | stub — HTMLAudioElement (`f948156`); `playing` event fired in test but Xvfb has no audio sink (MediaError 3); SomaFM stream returns 403 from test network |
| QR / LAN web portal | works — existing product (tokio server) | works — webserver.rs compiles for Linux (tokio); portal NOT verified at runtime on Linux | stub — `webserver_stub.rs` (no inbound server possible in a browser); the page itself is the app |
| Quick Share receiver | works — existing product (rqs_lib) | NOT verified — rqs_lib compiles on Linux but no runtime evidence; BLE/NFC path is Android-specific | stub — `quickshare_stub.rs` (no-op, "unavailable in browser") |
| mDNS announcement | works — existing product | NOT verified — mdns.rs compiles on Linux, no runtime evidence | stub — `mdns_stub.rs` (no-op) |
| Settings / quick menu | works — existing product | works — `pf6b-linux-versioned.png`, `pf6b-linux-dev.png` (PF_OPEN_SETTINGS=1) | works — `pf6b-web-settings.png` (?pf_test=settings); version text "PictureFrame v26.1212.99" |
| Photo import | works — folder scan (/sdcard) | works — PF_PHOTO_DIR scan (`pf6c-linux.png`, 3 photos) | works — file input + drag-drop + IndexedDB persistence, `pf4d.png` (post-reload photo from IDB); interactive "+" button click NOT verified in browser test |

## Not verified (summary)

- Android APK on a real device (only built + signed; cargo-apk artifact step
  quirk documented in 6E).
- Linux runtime for: web portal, Quick Share, mDNS, radio audio output,
  week-calendar modal, carousel/swipe gestures, timer alarm ringtone.
- Web: week-calendar modal, calculator key input, carousel/swipe gestures,
  "+" button / drag-drop clicked interactively, audible radio playback
  (no audio sink in the test container), SomaFM stream (403 from test net).
- GitHub Actions workflows (release.yml, pages.yml, linux-release.yml) not
  executed on GitHub; Pages build steps reproduced locally only.
- Versioning: `version.sh` reuses the exact `YY.MMDD.NN` tag at HEAD when one
  exists, so the three workflows agree even if the Android job tags first.