//! `Instant` abstraction: `std::time::Instant` panics on wasm32, so web
//! builds use `web_time::Instant` (backed by `performance.now()`).
//! `Duration` is fine from `std` on every target.

#[cfg(target_arch = "wasm32")]
pub use web_time::Instant;

#[cfg(not(target_arch = "wasm32"))]
pub use std::time::Instant;
/// Returns the current Unix timestamp in whole seconds.
///
/// `std::time::SystemTime::now()` is unsupported on wasm32, so web builds
/// use `js_sys::Date::now()` (milliseconds since the Unix epoch).
#[cfg(target_arch = "wasm32")]
pub fn now_unix_secs() -> i64 {
    (js_sys::Date::now() / 1000.0) as i64
}

/// Returns the current Unix timestamp in whole seconds.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
