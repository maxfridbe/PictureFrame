# PictureFrame — Functional Requirements Document (FRD)

> **Status:** Derived from current implementation (`main`)  
> **Platforms:** Android (`armeabi-v7a`, `arm64-v8a` — API 27+), Linux (`x86_64`), WebAssembly (`wasm32-unknown-unknown` / GitHub Pages demo)  
> **Architecture:** Single-codebase Rust application using OpenGL ES 2.0 / WebGL (`glow`) for hardware-accelerated photo rendering and `egui` (`egui_glow`) for touch/desktop HUD, widgets, overlays, and settings.

---

## 1. System Overview & Target Platforms

| Target | Entry Point | Graphics Backend | Storage | Network Services |
|---|---|---|---|---|
| **Android** (`armv7` / `arm64`) | `src/lib.rs` (`android_main`, `NativeActivity`) | EGL + OpenGL ES 2.0 | `/sdcard/Pictures`, app config dir | Full (Quick Share, Web Portal, mDNS, Google Drive, Radio, Weather, GOES/Himawari) |
| **Linux Desktop** (`x86_64`) | `src/linux_main.rs` (`winit` + `glutin`) | OpenGL ES / Desktop GL | Local photo dir + `~/.config` | Full native services |
| **Web / WASM** (`wasm32`) | `src/web_main.rs` (`eframe`/WebGL) | WebGL2 | Browser `localStorage` + bundled demo photos (`src/web_photos.rs`) | Browser fetch / stubbed LAN services |

---

## 2. Photo Slideshow & Rendering Engine

### 2.1 GPU Rendering & Transitions (`src/renderer.rs`, `src/frame_loop.rs`, `src/frame_pre.rs`)
- **3-Slot GPU Carousel:** Maintains `prev_slide`, `current`, and `next_slide` textures in GPU memory with asynchronous background decoding (`src/photos.rs`) so swiping is immediate without blocking the render thread.
- **Thumbnail / Display Optimization:**
  - Non-blocking background decode pipeline; the first photo displays immediately while remaining photos are scanned and indexed on a background worker thread.
  - Imported photos (Quick Share, Web Portal, Google Drive) are automatically downscaled to ~2× display resolution (max 2560px) and saved as optimized JPEGs so storage stays compact and decoding stays fast on low-power ARM SoCs.
- **Ken Burns Motion & Transitions:**
  - Configurable Ken Burns motion intensity (`Off`, `Subtle`, `Medium`, `Strong`), slide duration (`slide_secs`), and cross-fade transition duration (`transition_secs`).
  - Smooth cubic-eased card-carousel horizontal swiping with spring-back when a swipe does not pass the commit threshold.
- **Fit Modes (`FitMode`) & Blurred Ambient Fill (`blurred_fill`, default `true`):**
  - `Cover` (default): Scales image to fill the entire viewport without black bars.
  - `Contain`: Scales image so the entire frame is visible with letterboxing.
  - **Blurred Reflection Fill (configurable in Settings):** When enabled and a photo's aspect ratio would require excessive cropping (`> 1.35×` mismatch in `Cover` mode, e.g., portrait phone photos on a landscape 16:9 frame or ultra-wide panoramas, or any letterboxed photo in `Contain`/pinch-fit), a GPU 13-tap Gaussian-blurred and dimmed copy of the photo fills the background while the crisp `Contain`-fitted foreground runs the Ken Burns zoom/pan animation on top.
- **Embedded Motion Photos (`src/motion_photo.rs`):**
  - Optional playback of embedded MP4 video clips extracted from Samsung (`MotionPhoto_Data`) and Google Pixel (`ftyp` trailer) JPEG/HEIC files.
  - Hardware-accelerated H.264/HEVC decoding on Android via NDK `libmediandk.so` (`AMediaExtractor` + `AMediaCodec`), with software OpenH264 fallback.

### 2.2 Supported Image Formats (`src/photos.rs`)
- JPEG, PNG, WebP, GIF, BMP, TIFF, AVIF, and HEIC/HEIF (via native Android/decoder pipeline), plus automatic EXIF orientation correction and date-taken metadata extraction.

### 2.3 Playback Ordering Modes (`src/config.rs`, `src/photos.rs`)
- **Daily Random (default):** Deterministic daily shuffle seeded by local calendar date; automatically reshuffles at local midnight while preserving deterministic forward/backward swiping throughout the day.
- **Hourly Random:** Deterministic shuffle re-seeded every local hour.
- **Constantly Random:** Picks a random unvisited photo on each advance while maintaining a 10-photo back-swipe history chain and pre-decoded next photo.
- **Date Taken:** Chronological ordering using EXIF `DateTimeOriginal` (falling back to file modification time).
- **Year-by-Year Random:** Cycles through distinct photo years in ascending order (`Y → Y+1 → ...`), picking a random photo from each year.
- **Sequential:** Deterministic filename/path order.

### 2.4 Hidden Photos & Trash Management (`src/config.rs`, `src/ui.rs`)
- Users can **Hide** the current photo from rotation (persisted in `hidden_photos` list) or **Delete** it with explicit confirmation.
- Settings displays the hidden photo count and provides a **Restore Hidden** action.

---

## 3. Touch, Gesture & Input Controls (`src/pointer.rs`, `src/lib.rs`, `src/frame_loop.rs`)

| Gesture / Input | Context | Behavior |
|---|---|---|
| **Horizontal Swipe (Left / Right)** | Photo view | Smooth 1:1 card-carousel drag to next/previous photo with spring-back on short drag. |
| **Single Tap** | Photo view (outside widgets) | Toggles slideshow **Pause / Play** with centered HUD toast. If currently in Pinch-Fit mode, unpauses and restores normal framing. |
| **Two-Finger Pinch In** | Photo view | Switches current photo into exact **Fit-to-Frame** (`Contain`, 1.0× zoom, zero Ken Burns crop) and **pauses** the slideshow with a bottom pill indicator (`Fit to frame · Tap to resume`) until tapped (or pinched out / swiped). |
| **Long Press (1.5s hold)** | Photo view (empty area) | Opens the quick action HUD / Settings menu. |
| **Long Press (3s hold)** | Any individual widget | Enters widget drag-reposition mode with highlight outline and reveals the **Trash drop zone** (with vector trashcan icon) to disable/delete the widget. Auto-spaces overlapping widgets. |
| **Two-Finger Pinch** | Fullscreen GOES East / PDF Viewer | Continuous smooth zoom in/out. |
| **Single-Finger Drag / Swipe** | Fullscreen PDF Viewer | Horizontal swipe flips pages (at 1× zoom) or pans zoomed page. |

---

## 4. On-Screen Widgets & Overlays (`src/widgets.rs`, `src/techhurts.rs`, `src/calendar_ui.rs`)

### 4.1 Display Modes (`DisplayMode`)
- **Photo Only:** Clean borderless slideshow.
- **Photo + Time:** Slideshow with draggable clock.
- **Widgets Dashboard:** Slideshow with user-configured, individually draggable widgets.

### 4.2 Widget Styling & Layout
- Configurable global **UI Scale** (for 4K desktop vs 1080p frames).
- Configurable widget backdrop style (frosted glass transparency, drop-shadow toggle).
- Clock customization: **12h / 24h** toggle, **Color / Invert** (1.5× background-inverting offscreen FBO shader pass for high contrast over any photo), and draggable positioning.
- **Collision Auto-Spacing:** Overlapping widgets automatically shift apart so both remain readable.
- **Drag-to-Trash Removal:** Dragging any widget (including collapsed document widgets) over the bottom Trash drop zone (rendered with a vector trashcan icon) disables the widget or permanently deletes a shared document.

### 4.3 Available Widgets
1. **Top Status Bar:** Current date, Wi-Fi/IP info, quick status indicators.
2. **Clock:** Large configurable digital clock (12h/24h, normal/inverted contrast).
3. **Weather & 7-Day Forecast (`src/net_services.rs`):**
   - Current temperature, icon, and conditions fetched by ZIP code / coordinates.
   - Tapping opens a **7-Day Forecast** overlay displaying 7 vertical day/night split bars (auto-dismisses after 20s or on tap).
4. **Calendar Strip & Fullscreen Calendar (`src/calendar_ui.rs`, `src/calendar_dates.rs`):**
   - Bottom strip of upcoming events (draggable as a single group).
   - **Urgency Shading:** Event backgrounds progressively transition to higher-contrast solid fills as the event date/time approaches.
   - Tapping opens a **Fullscreen Calendar** (Day / Week / Month / Agenda views) with touch editing and `.ics` import jump-to-date.
5. **GOES East & Himawari-8 Live Satellite Imagery (`src/net_services.rs`):**
   - Right-aligned satellite widget with 16px rounded corners.
   - Tapping opens a **Fullscreen Satellite Inspector** that downloads high-resolution imagery on demand with a progress bar and supports 2-finger pinch-to-zoom and drag-to-pan.
6. **Internet Radio (`src/radio.rs`):**
   - Built-in streaming radio player with play/pause, **Volume Up / Down** buttons, and a **scrollable 12-station picker modal** opened by tapping the station name.
7. **Countdown Timer & Alarm (`src/radio.rs`):**
   - Touch-configurable timer that triggers a **full-volume audio alarm ring** and **full-screen flashing alert** dismissible by tap.
8. **QR Code Quick-Connect Widget:**
   - Compact corner QR code (faded to 60% opacity until touched) encoding the frame's local Web Portal URL (including `?authtoken=` when configured). Tapping expands the QR code for easy phone scanning.
9. **TechHurts Ported Widgets (`src/techhurts.rs`):**
   - Ported community widgets (e.g., system/environment telemetry cards) toggleable from Settings.
10. **Shared Document Widgets (`src/docs.rs`, `src/widgets.rs`):**
    - Collapsed **icon-only widgets** (vector PDF or TXT page badge) placed on the widget canvas whenever a text or PDF document is shared to the frame.
    - Tapping re-opens the fullscreen interactive document viewer; holding and dragging to the Trash drop zone permanently removes the document and its widget.

---

## 5. Sharing, Ingestion & Cloud Sync

### 5.1 Android Quick Share Receiver (`src/quickshare.rs`, `crates/rqs_lib`)
- Embedded Rust Quick Share (`rquickshare` / `rqs_lib`) receiver advertising the frame's configured device name over mDNS + Wi-Fi LAN.
- **Concurrent Multi-Sender Support:** Handles simultaneous incoming shares from multiple phones, queuing background image conversion with a live progress/toast notification (`Picture from <device> imported`).
- **Configurable Auto-Accept or Interactive Prompt:** Themed accept/reject dialog when auto-accept is off.
- **Multi-Format Handling:**
  - **Photos & Motion Photos:** Auto-resized to 2× display resolution, EXIF-rotated, Motion MP4 sidecar extracted if present, and displayed immediately.
  - **Calendar (`.ics`):** Parsed, added to calendar events, and opens the calendar to the imported date range.
  - **Text Files (`.txt`, `.md`, `.log`, `.csv`, `.json`, etc.):** Saved to `<photo_dir>/shared_docs/`, immediately opens the fullscreen scrollable Text Viewer (`A−` / `A+` font sizing), and adds a collapsed TXT icon widget.
  - **PDF Documents (`.pdf`):** Saved to `<photo_dir>/shared_docs/`, rasterized off-thread using pure-Rust `hayro`, immediately opens the fullscreen PDF Viewer (page swipe, `◀ Prev`/`Next ▶`, `−`/`100%`/`+` zoom, 2-finger pinch zoom, drag-to-pan), and adds a collapsed PDF icon widget.
  - **YouTube Links (`youtube.com`, `youtu.be`, `m.youtube.com`, `music.youtube.com`):** Automatically detected in Quick Share URL/Text payloads and `/api/ios-share` and launched directly in **NewPipe** (`org.schabi.newpipe/.RouterActivity`).

### 5.2 Built-In Web Portal & PWA (`src/webserver.rs`)
- Optional embedded HTTP server (configurable port, default `8080`) discoverable via mDNS (`<frame-name>.local`).
- **One-Time 7-Digit Pairing PIN Authentication:**
  - Unauthenticated clients click **Request Access**, triggering a 7-digit PIN popup on the frame screen.
  - User enters the PIN + alias name; server issues a signed token stored in browser `localStorage` and persisted in the frame's `authorized_users` list (which can be managed/revoked in Settings).
  - Also supports optional password / `?authtoken=` query authentication from the QR code.
- **Mobile-Friendly Features:**
  - **Photo Uploader with Interactive Framing Editor:** Preview and crop/frame photos to display resolution + 10% Ken Burns pan margin before uploading; newly uploaded photos appear immediately on the frame.
  - **Rich Calendar Editor:** Monthly visual calendar, tap-a-day filtering, icon badges, add/edit/delete events (`POST /api/events/update`), and `.ics` share-target import.
  - **Document Upload:** Upload `.txt`/`.md`/`.pdf` files directly to the frame's document overlay + widget bar.
  - **iPhone Share Sheet (`/api/ios-share`):** Dedicated `?token=`-authenticated universal receiver (`GET` connection test + `POST` auto-detecting Photos/HEIC, PDFs, Notes/Text, and `.ics` calendar files) with a built-in **iPhone** tab on the Web Portal featuring a 1-tap HTTP-safe Copy URL button, `shortcuts://create-shortcut` launcher, and 30-second Apple Shortcut setup guide.
  - **Google Drive Sync Manager:** Add, inspect status, and delete public Google Drive folder links.
  - **PWA Manifest & Web Share Target:** Installable on phones as a Progressive Web App.

### 5.3 Google Drive Public Folder Sync (`src/gdrive.rs`)
- **Zero-API-Key Public Folder Sync:** Supports **multiple** public Google Drive folder URLs (`gdrive_urls: Vec<String>`), configurable from both the on-device Settings UI and the Web Portal.
- Scrapes `embeddedfolderview` HTML to enumerate image files, downloads bandwidth-optimized ~2560px previews via `lh3.googleusercontent.com/d/<ID>=w2560` (even converting camera RAWs such as `.ARW`), and stores them locally.
- **Persistent Deduplication Ledger (`gdrive_imported.json`):** Tracks imported file IDs so files deleted later from Google Drive remain on the frame and are never re-imported.
- **Adaptive Backoff Polling:** Exponential backoff when idle (15 min → up to 3 days) or on network/link errors (10 min → up to 24 hours), with per-folder status and error reporting in Settings.

---

## 6. Device Administration, Networking & Settings (`src/ui.rs`, `src/config.rs`, `src/mdns.rs`)

- **Device Identity & Multi-Frame mDNS:** Configurable frame name (`quickshare_name`), broadcast via mDNS (`_pictureframe._tcp.local`, `<slug>.local`, and Quick Share endpoint name) so multiple frames coexist cleanly on the same LAN.
- **Network Debugging Toggle:** Settings toggle to enable/disable ADB-over-TCP debug port (`5555`) and display the frame's current LAN IP address.
- **Display Brightness & Theme Management:** On-device brightness slider and optional rooted Rockchip boot logo / boot animation / wallpaper theme switching (kept generic via `/sdcard/BootThemes/`).
- **Persistent JSON Configuration:** All settings, widget coordinates, authorized web users, calendar events, hidden photos, and Google Drive URLs are persisted to JSON in the app config directory.

---

## 7. Build, Test & Release Pipeline (`.github/workflows/`)

- **Automated Versioning:** `YY.MMDD.##` computed on every push to `main`.
- **Android APKs (`release.yml`):** Builds signed `PictureFrame-<ver>-armv7.apk` and `PictureFrame-<ver>-arm64.apk` via `cargo-apk` and publishes to GitHub Releases (compatible with Obtainium auto-updates).
- **Linux Binary (`linux-release.yml`):** Builds and attaches `x86_64` Linux release artifact.
- **Live WebAssembly Demo (`pages.yml`):** Builds `wasm32-unknown-unknown` bundle with embedded sample photos and deploys to GitHub Pages.
- **Unit Test Suite:** `cargo test --lib` covers configuration migration, playback ordering modes, swipe animations, calendar parsing, document classification, pointer scaling, and regression guards.
