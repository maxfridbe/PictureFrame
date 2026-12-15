// Rust guideline compliant 2026-02-21

//! Persistent slideshow configuration for the picture frame application.

use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;

use serde::{Deserialize, Serialize};

/// Default directory scanned for photos on Android external storage.
pub const DEFAULT_PHOTO_DIR: &str = "/sdcard/Pictures";

/// localStorage key holding the persisted `FrameConfig` JSON on wasm32.
#[cfg(target_arch = "wasm32")]
pub const CONFIG_STORAGE_KEY: &str = "frame_viewer_config";

/// Photo-directory label shown in the "No Photos Found" modal on wasm32
/// (the browser has no filesystem path; photos live in IndexedDB, step 4d).
#[cfg(target_arch = "wasm32")]
pub const WEB_PHOTO_DIR_LABEL: &str = "browser storage";

/// Default slide display duration in seconds before starting the next transition.
const DEFAULT_SLIDE_SECS: f32 = 12.0;

/// Default cross-fade transition duration in seconds.
const DEFAULT_TRANSITION_SECS: f32 = 2.0;

/// Minimum allowed slide duration in seconds.
pub const MIN_SLIDE_SECS: f32 = 3.0;

/// Maximum allowed slide duration in seconds.
pub const MAX_SLIDE_SECS: f32 = 120.0;

/// Minimum allowed transition duration in seconds.
pub const MIN_TRANSITION_SECS: f32 = 0.5;

/// Maximum allowed transition duration in seconds.
pub const MAX_TRANSITION_SECS: f32 = 5.0;

/// Minimum allowed UI scale multiplier.
pub const MIN_UI_SCALE: f32 = 0.5;

/// Maximum allowed UI scale multiplier.
pub const MAX_UI_SCALE: f32 = 3.0;

fn default_ui_scale() -> f32 {
    1.0
}

/// How an image is fitted to the display aspect ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitMode {
    /// Scale to fill the entire screen, cropping excess edges.
    Cover,
    /// Scale to fit completely inside the screen with black bars if needed.
    Contain,
}

/// Strength of the Ken Burns pan-and-zoom motion during each slide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MotionLevel {
    /// Static image with cross-fade only.
    Off,
    /// Gentle zoom and drift.
    Subtle,
    /// Balanced Ken Burns motion.
    Normal,
    /// Stronger zoom and wider pan.
    Dramatic,
}

impl MotionLevel {
    /// Returns the extra zoom factor added above the base scale.
    pub fn zoom_delta(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.06,
            Self::Normal => 0.12,
            Self::Dramatic => 0.20,
        }
    }

    /// Returns the maximum normalized pan offset during a slide.
    pub fn pan_amount(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.025,
            Self::Normal => 0.05,
            Self::Dramatic => 0.085,
        }
    }
}

/// Queue playback order for scanned photos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderMode {
    /// Deterministic daily shuffle seeded by the current calendar date (default).
    #[serde(alias = "Shuffle")]
    DailyRandom,
    /// Deterministic hourly shuffle seeded by the current calendar date and hour.
    HourlyRandom,
    /// Picks a fresh random photo each advance with a 10-photo back-swipe history chain.
    ConstantlyRandom,
    /// Chronological order by capture date (EXIF DateTimeOriginal / filename / mtime).
    DateTaken,
    /// Randomly picks a photo from year Y, then steps up year-by-year (Y+1, Y+2, ...).
    YearByYearRandom,
    /// Alphabetical path order.
    Sequential,
}

/// Top-level overlay display mode for the picture frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    /// Full ambient dashboard widgets over the slideshow.
    Widgets,
    /// Edge-to-edge photos with only the Hero Clock & Date overlay.
    PhotoAndTime,
    /// Pure fullscreen photos with no overlay.
    PhotoOnly,
}

fn default_display_mode() -> DisplayMode {
    DisplayMode::Widgets
}

/// Selectable boot screen and launcher branding theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BootTheme {
    /// Ornate gold filigree Goldberg branding.
    Goldberg,
    /// Royal-blue and gold botanical Fridberg branding.
    Fridberg,
}

impl BootTheme {
    /// Returns the lowercase directory name under `/sdcard/BootThemes/`.
    /// Only the Android boot-theme applier uses this.
    #[cfg(target_os = "android")]
    pub fn slug(self) -> &'static str {
        match self {
            Self::Goldberg => "goldberg",
            Self::Fridberg => "fridberg",
        }
    }

    /// Returns the display title for UI badges.
    pub fn label(self) -> &'static str {
        match self {
            Self::Goldberg => "Goldberg",
            Self::Fridberg => "Fridberg",
        }
    }
}

fn default_boot_theme() -> BootTheme {
    BootTheme::Goldberg
}

/// Warm color gamut shift (blue-light filter) policy for comfortable nighttime viewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NightMode {
    /// Disabled (full daytime color gamut).
    Off,
    /// Automatically shift to a warm ~2700K gamut during the configured night window (default).
    #[default]
    Auto,
    /// Always keep the warm night gamut active.
    AlwaysOn,
}

impl NightMode {
    /// Short label for Settings pills.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Auto => "Auto",
            Self::AlwaysOn => "On",
        }
    }
}

/// Returns `true` when `hour` (`0..=23`) falls inside the `[start, end)` night window,
/// properly handling overnight wrap-around (e.g. `22..7`).
pub fn is_night_window(hour: u8, start: u8, end: u8) -> bool {
    let h = hour % 24;
    let s = start % 24;
    let e = end % 24;
    if s == e {
        false
    } else if s < e {
        h >= s && h < e
    } else {
        h >= s || h < e
    }
}

/// Hardware screen rotation policy applied via Android system settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ScreenRotation {
    /// Follow the hardware accelerometer automatically (default).
    #[default]
    Auto,
    /// Lock to 0° (standard landscape).
    Deg0,
    /// Lock to 90° (portrait).
    Deg90,
    /// Lock to 180° (inverted landscape).
    Deg180,
    /// Lock to 270° (inverted portrait).
    Deg270,
}

impl ScreenRotation {
    /// Short label for Settings pills.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Deg0 => "0°",
            Self::Deg90 => "90°",
            Self::Deg180 => "180°",
            Self::Deg270 => "270°",
        }
    }
}

/// Visual contrast / color style for the hero ambient clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClockStyle {
    /// Crisp white text with a soft dark drop-shadow (best readability on any photo).
    #[default]
    ShadowWhite,
    /// White text inside a translucent dark frosted glass pill (guaranteed contrast).
    FrostedPill,
    /// Pixel-level color inversion (`GL_ONE_MINUS_DST_COLOR`) against the photo behind it.
    Invert,
    /// Warm gold text with a soft dark drop-shadow.
    WarmGold,
    /// Deep charcoal ink with a soft white halo (best on bright/light photos).
    DarkInk,
}

impl ClockStyle {
    /// Short label for Settings pills.
    pub fn label(self) -> &'static str {
        match self {
            Self::ShadowWhite => "White + Shadow",
            Self::FrostedPill => "Frosted Glass",
            Self::Invert => "Invert",
            Self::WarmGold => "Warm Gold",
            Self::DarkInk => "Dark + Glow",
        }
    }
}

fn default_clock_style() -> ClockStyle {
    ClockStyle::ShadowWhite
}

/// Per-widget visibility toggles for the ambient overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetToggles {
    /// Master toggle: when `false`, runs in pure "Photo only" fullscreen mode.
    pub enabled: bool,
    /// Top bar (home title, status pill, location, Edit Widgets button).
    pub top_bar: bool,
    /// Left hero date, large clock, and time-of-day greeting.
    pub clock: bool,
    /// Translucent photo/lens summary card under the clock.
    pub photo_card: bool,
    /// Bottom 3-column upcoming events row.
    pub upcoming: bool,
    /// Right-hand activity stack.
    pub right_rail: bool,
    /// Live National Weather Service (`api.weather.gov`) widget.
    #[serde(default = "default_true")]
    pub weather_widget: bool,
    /// Live Internet Radio streaming widget.
    #[serde(default = "default_true")]
    pub radio_widget: bool,
    /// Interactive countdown timer widget.
    #[serde(default = "default_true")]
    pub timer_widget: bool,
    /// Interactive daily/one-shot alarm clock widget.
    #[serde(default = "default_true")]
    pub alarm_widget: bool,
    /// Live System/Thermal widget in the right rail.
    pub system_widget: bool,
    /// Live astronomical Moon Phase widget in the right rail.
    pub moon_widget: bool,
    /// TechHurts NOAA GOES-19 East live satellite widget.
    #[serde(default = "default_true")]
    pub goes_east: bool,
    /// TechHurts JMA Himawari-8/9 live satellite widget.
    #[serde(default)]
    pub himawari8: bool,
    /// TechHurts interactive Calculator widget.
    #[serde(default)]
    pub calculator: bool,
    /// TechHurts Wi-Fi TV Remote widget (Roku/Hisense ECP).
    #[serde(default)]
    pub tv_remote: bool,
    /// Bottom caption, playback pills, and activity dock.
    pub bottom_bar: bool,
}

fn default_true() -> bool {
    true
}

fn default_lat() -> f64 {
    42.1675 // Riverwoods, IL (CST)
}

fn default_lon() -> f64 {
    -87.8970
}

fn default_tz_offset() -> i32 {
    -6
}

fn default_zip() -> String {
    "60015".to_owned() // Riverwoods, IL
}

fn default_brightness() -> u8 {
    200
}

fn default_night_start() -> u8 {
    22
}

fn default_night_end() -> u8 {
    7
}

fn default_night_brightness() -> u8 {
    40
}

fn default_tv_ip() -> String {
    "192.168.50.100".to_owned()
}

fn default_web_port() -> u16 {
    8080
}

fn default_quickshare_name() -> String {
    "Picture Frame".to_owned()
}

impl Default for WidgetToggles {
    fn default() -> Self {
        Self {
            enabled: true,
            top_bar: false,
            clock: true,
            photo_card: true,
            upcoming: true,
            right_rail: true,
            weather_widget: true,
            radio_widget: true,
            timer_widget: true,
            alarm_widget: true,
            system_widget: true,
            moon_widget: true,
            goes_east: true,
            himawari8: false,
            calculator: false,
            tv_remote: false,
            bottom_bar: false,
        }
    }
}

/// An authorized web portal user paired via one-time 7-digit PIN.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedUser {
    /// Human-readable device/person alias (e.g., `"Max's Phone"`).
    pub alias: String,
    /// Secret token stored in the browser's `localStorage` and used to sign requests.
    pub token: String,
}

/// User-configurable slideshow settings persisted as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameConfig {
    /// Root folder scanned recursively for images.
    pub photo_dir: String,
    /// Seconds each photo stays on screen before transitioning.
    pub slide_secs: f32,
    /// Seconds spent cross-fading between outgoing and incoming photos.
    pub transition_secs: f32,
    /// Aspect-ratio scaling policy.
    pub fit_mode: FitMode,
    /// Fill side/top margins with a blurred reflection backdrop when a photo's aspect
    /// ratio would otherwise require excessive cropping to fill the screen.
    #[serde(default = "default_true")]
    pub blurred_fill: bool,
    /// Screen rotation policy (Auto accelerometer or fixed 0°/90°/180°/270° lock).
    #[serde(default)]
    pub screen_rotation: ScreenRotation,
    /// Ken Burns pan-and-zoom strength.
    pub motion: MotionLevel,
    /// Play embedded Motion Photo video clips (Samsung / Google Pixel) once per slide.
    #[serde(default = "default_true")]
    pub motion_photos_enabled: bool,
    /// Queue traversal order.
    pub order: OrderMode,
    /// Latitude for `api.weather.gov` lookup.
    #[serde(default = "default_lat")]
    pub weather_lat: f64,
    /// Longitude for `api.weather.gov` lookup.
    #[serde(default = "default_lon")]
    pub weather_lon: f64,
    /// US 5-digit ZIP code used for weather lookup.
    #[serde(default = "default_zip")]
    pub weather_zip: String,
    /// Display backlight brightness (`25..=255`).
    #[serde(default = "default_brightness")]
    pub brightness: u8,
    /// Automatically dim the backlight during the night window (`night_start_hour..night_end_hour`).
    #[serde(default = "default_true")]
    pub night_dim_enabled: bool,
    /// Local hour (`0..=23`) when night dimming and Auto night mode begin (default `22` = 10 PM).
    #[serde(default = "default_night_start")]
    pub night_start_hour: u8,
    /// Local hour (`0..=23`) when night dimming and Auto night mode end (default `7` = 7 AM).
    #[serde(default = "default_night_end")]
    pub night_end_hour: u8,
    /// Backlight brightness (`10..=150`) used while night dimming is active (default `40`).
    #[serde(default = "default_night_brightness")]
    pub night_brightness: u8,
    /// Warm ~2700K color gamut shift (blue-light filter) policy.
    #[serde(default)]
    pub night_mode: NightMode,
    /// User interface scale multiplier (`0.5..=3.0`, default `1.0`).
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    /// Local timezone UTC offset in hours (`-12..=+14`).
    #[serde(default = "default_tz_offset")]
    pub tz_offset_hours: i32,
    /// Photo filenames hidden from rotation via press-and-hold.
    #[serde(default)]
    pub hidden_photos: Vec<String>,
    /// Overlay display mode (Widgets, Photo + Time, or Photo Only).
    #[serde(default = "default_display_mode")]
    pub display_mode: DisplayMode,
    /// Active boot splash and launcher theme.
    #[serde(default = "default_boot_theme")]
    pub boot_theme: BootTheme,
    /// Target TV IP address for the TechHurts TV Remote widget (Roku/Hisense ECP).
    #[serde(default = "default_tv_ip")]
    pub tv_ip: String,
    /// Whether TCP ADB debug port (`:5555`) and mDNS (`pictureframe.local`) are enabled.
    #[serde(default = "default_true")]
    pub adb_debug_enabled: bool,
    /// Whether the built-in LAN web portal (photo upload + calendar events) is running.
    #[serde(default = "default_true")]
    pub web_server_enabled: bool,
    /// TCP port for the built-in LAN web portal (default `8080`).
    #[serde(default = "default_web_port")]
    pub web_port: u16,
    /// Optional PIN/password required to access the LAN web portal (empty = open on LAN).
    #[serde(default)]
    pub web_password: String,
    /// Authorized web portal users paired via the one-time 7-digit on-screen PIN.
    #[serde(default)]
    pub authorized_users: Vec<AuthorizedUser>,
    /// Whether the built-in Android Quick Share LAN receiver is enabled.
    #[serde(default = "default_true")]
    pub quickshare_enabled: bool,
    /// When `true`, incoming Quick Share photos are auto-accepted without tapping Accept.
    #[serde(default)]
    pub quickshare_auto_accept: bool,
    /// Device display name advertised to Android Quick Share and mDNS (`<slug>.local`).
    #[serde(default = "default_quickshare_name")]
    pub quickshare_name: String,
    /// Whether the ambient clock uses 24-hour (`19:45`) instead of 12-hour (`7:45 pm`) format.
    #[serde(default)]
    pub clock_24h: bool,
    /// Visual contrast/color style for the hero ambient clock.
    #[serde(default = "default_clock_style")]
    pub clock_style: ClockStyle,
    /// Whether the ambient clock renders a soft drop-shadow/halo for contrast.
    #[serde(default = "default_true")]
    pub clock_shadow: bool,
    /// Custom user-dragged widget positions (`widget_id -> [x, y]`).
    #[serde(default)]
    pub widget_positions: HashMap<String, [f32; 2]>,
    /// Legacy single Google Drive URL (automatically migrated into `gdrive_urls`).
    #[serde(default)]
    pub gdrive_url: String,
    /// Public Google Drive shared folder URLs (or folder IDs) for automatic photo sync.
    #[serde(default)]
    pub gdrive_urls: Vec<String>,
    /// Overlay widget visibility settings.
    #[serde(default)]
    pub widgets: WidgetToggles,
}

impl Default for FrameConfig {
    fn default() -> Self {
        Self {
            photo_dir: DEFAULT_PHOTO_DIR.to_owned(),
            slide_secs: DEFAULT_SLIDE_SECS,
            transition_secs: DEFAULT_TRANSITION_SECS,
            fit_mode: FitMode::Cover,
            blurred_fill: true,
            screen_rotation: ScreenRotation::Auto,
            motion: MotionLevel::Normal,
            motion_photos_enabled: true,
            order: OrderMode::DailyRandom,
            weather_lat: default_lat(),
            weather_lon: default_lon(),
            weather_zip: default_zip(),
            brightness: default_brightness(),
            night_dim_enabled: true,
            night_start_hour: default_night_start(),
            night_end_hour: default_night_end(),
            night_brightness: default_night_brightness(),
            night_mode: NightMode::Auto,
            ui_scale: default_ui_scale(),
            tz_offset_hours: default_tz_offset(),
            hidden_photos: Vec::new(),
            display_mode: DisplayMode::Widgets,
            boot_theme: BootTheme::Goldberg,
            tv_ip: default_tv_ip(),
            adb_debug_enabled: true,
            web_server_enabled: true,
            web_port: default_web_port(),
            web_password: String::new(),
            authorized_users: Vec::new(),
            quickshare_enabled: true,
            quickshare_auto_accept: false,
            quickshare_name: default_quickshare_name(),
            clock_24h: false,
            clock_style: default_clock_style(),
            clock_shadow: true,
            widget_positions: HashMap::new(),
            gdrive_url: String::new(),
            gdrive_urls: Vec::new(),
            widgets: WidgetToggles::default(),
        }
    }
}

impl FrameConfig {
    /// Converts `quickshare_name` into a clean mDNS hostname slug (e.g. `"Kitchen Frame"` -> `"kitchen-frame"`).
    pub fn mdns_slug(&self) -> String {
        mdns_slug_from_name(&self.quickshare_name)
    }

    /// Clamps numeric fields to safe bounds.
    pub fn clamp(&mut self) {
        self.slide_secs = self.slide_secs.clamp(MIN_SLIDE_SECS, MAX_SLIDE_SECS);
        self.transition_secs = self
            .transition_secs
            .clamp(MIN_TRANSITION_SECS, MAX_TRANSITION_SECS)
            .min(self.slide_secs * 0.8);
        self.tz_offset_hours = self.tz_offset_hours.clamp(-12, 14);
        self.brightness = self.brightness.clamp(25, 255);
        self.ui_scale = self.ui_scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE);
        // Migrate legacy single `gdrive_url` into `gdrive_urls` seamlessly.
        let legacy = self.gdrive_url.trim().to_owned();
        if !legacy.is_empty() && !self.gdrive_urls.iter().any(|u| u.trim() == legacy) {
            self.gdrive_urls.push(legacy);
        }
        self.gdrive_url.clear();
        self.gdrive_urls.retain(|u| !u.trim().is_empty());
    }

    /// Returns the JSON config path inside the provided base directory.
    /// Web has no filesystem; config lives in `localStorage`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn file_path(base_dir: &std::path::Path) -> PathBuf {
        base_dir.join("frame_viewer_config.json")
    }

    /// Loads configuration from disk, falling back to defaults on any error.
    ///
    /// On wasm32 the filesystem is unavailable, so the same pretty JSON is
    /// persisted in `localStorage` under key `"frame_viewer_config"`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(base_dir: &std::path::Path) -> Self {
        let path = Self::file_path(base_dir);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut cfg = serde_json::from_str::<Self>(&raw).unwrap_or_default();
        cfg.clamp();
        cfg
    }

    /// Loads configuration from `localStorage` on wasm32.
    #[cfg(target_arch = "wasm32")]
    pub fn load(_base_dir: &std::path::Path) -> Self {
        let Some(raw) = crate::web_storage::get(CONFIG_STORAGE_KEY) else {
            return Self::default();
        };
        let mut cfg = serde_json::from_str::<Self>(&raw).unwrap_or_default();
        cfg.clamp();
        cfg
    }

    /// Saves configuration to disk as pretty-printed JSON.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save(&self, base_dir: &PathBuf) {
        let _ = fs::create_dir_all(base_dir);
        let path = Self::file_path(base_dir);
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }

    /// Saves configuration to `localStorage` as pretty-printed JSON on wasm32.
    #[cfg(target_arch = "wasm32")]
    pub fn save(&self, _base_dir: &PathBuf) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = crate::web_storage::set(CONFIG_STORAGE_KEY, &json);
        }
    }
}

/// Returns the photo-directory label to show in the UI.
///
/// On wasm32 the browser has no filesystem path, so the default
/// `/sdcard/Pictures` is replaced by a web-appropriate label; on other
/// targets the configured path is shown unchanged.
pub fn photo_dir_label(configured: &str) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        if configured == DEFAULT_PHOTO_DIR {
            return WEB_PHOTO_DIR_LABEL.to_owned();
        }
    }
    configured.to_owned()
}

/// Converts a human-readable frame name (e.g. `"Kitchen Frame"`) into a valid mDNS label (`"kitchen-frame"`).
pub fn mdns_slug_from_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "pictureframe".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

#[cfg(test)]
mod night_tests {
    use super::*;

    #[test]
    fn night_window_handles_overnight_and_daytime_ranges() {
        // Overnight 22:00..07:00
        assert!(is_night_window(22, 22, 7));
        assert!(is_night_window(23, 22, 7));
        assert!(is_night_window(0, 22, 7));
        assert!(is_night_window(6, 22, 7));
        assert!(!is_night_window(7, 22, 7));
        assert!(!is_night_window(12, 22, 7));
        assert!(!is_night_window(21, 22, 7));

        // Same-day 01:00..05:00
        assert!(is_night_window(1, 1, 5));
        assert!(is_night_window(4, 1, 5));
        assert!(!is_night_window(5, 1, 5));
        assert!(!is_night_window(0, 1, 5));

        // Equal start/end means disabled
        assert!(!is_night_window(22, 22, 22));
    }
}
