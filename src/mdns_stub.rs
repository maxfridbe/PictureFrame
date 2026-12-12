//! Web (wasm32) stub for mDNS. Browsers cannot open raw multicast sockets,
//! so this module keeps the same public API with no-op behaviour; the Pages
//! URL itself replaces service discovery on web.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Always `None` on web (no socket to probe).
pub fn local_ipv4() -> Option<Ipv4Addr> {
    None
}

/// No-op mDNS broadcaster for the browser target.
pub struct MdnsBroadcaster {
    enabled: Arc<AtomicBool>,
    slug: Arc<Mutex<String>>,
}

impl MdnsBroadcaster {
    /// Starts nothing; kept for API parity with the native target.
    pub fn start(initial_enabled: bool, initial_slug: String) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(initial_enabled)),
            slug: Arc::new(Mutex::new(initial_slug)),
        }
    }

    /// No-op on web.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// No-op on web.
    pub fn set_slug(&self, new_slug: String) {
        if let Ok(mut g) = self.slug.lock() {
            *g = new_slug;
        }
    }
}