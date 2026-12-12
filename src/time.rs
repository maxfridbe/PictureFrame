//! `Instant` abstraction: `std::time::Instant` panics on wasm32, so web
//! builds use `web_time::Instant` (backed by `performance.now()`).
//! `Duration` is fine from `std` on every target.

#[cfg(target_arch = "wasm32")]
pub use web_time::Instant;

#[cfg(not(target_arch = "wasm32"))]
pub use std::time::Instant;