//! Tiny localStorage wrapper for the web (wasm32) target.
//!
//! Used for `FrameConfig` persistence (step 4c) and later for IndexedDB
//! photo metadata (step 4d). On native targets this module is not compiled.

/// Reads a string from `localStorage`, or `None` if absent/unavailable.
pub fn get(key: &str) -> Option<String> {
    let storage = web_sys::window()?.local_storage().ok()??;
    storage.get_item(key).ok()?
}

/// Writes a string into `localStorage`; returns `false` on failure.
pub fn set(key: &str, value: &str) -> bool {
    match web_sys::window().and_then(|w| w.local_storage().ok()) {
        Some(Some(storage)) => storage.set_item(key, value).is_ok(),
        _ => false,
    }
}