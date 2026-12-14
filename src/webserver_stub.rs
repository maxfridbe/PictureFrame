//! Web (wasm32) stub for the LAN web portal. The browser page *is* the app,
//! so there is no inbound server; this module keeps the same public API with
//! no-op behaviour ("unavailable in browser").

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::AuthorizedUser;
use crate::time::Instant;
use crate::widgets::UpcomingItem;

/// Pending web-portal pairing request (never produced on web).
#[derive(Debug, Clone)]
pub struct PendingPair {
    /// Alias name submitted by the requesting browser.
    pub alias: String,
    /// One-time 7-digit numeric PIN shown on the picture frame.
    pub pin: String,
    /// Expiration timestamp.
    pub expires_at: Instant,
}

/// Events the portal would emit (never produced on web).
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum WebEvent {
    /// A new photo was uploaded and should be displayed immediately.
    ShowPhoto(PathBuf),
    /// Calendar events were updated; apply directly to `WidgetState` on the next frame.
    UpdateEvents(Vec<UpcomingItem>),
    /// Authorized users list changed; persist to `FrameConfig`.
    UsersChanged(Vec<AuthorizedUser>),
    /// Public Google Drive folder URL was added from the Web Portal.
    AddGDriveUrl(String),
    /// Public Google Drive folder URL was removed from the Web Portal.
    RemoveGDriveUrl(usize),
    /// User clicked Test & Sync Now for Google Drive from the Web Portal.
    TriggerGDriveSync,
    /// A Text or PDF document was shared via the Web Portal.
    ShowDocument(crate::docs::SharedDoc),
    /// A YouTube link was shared via iOS Share Sheet / Web Portal and should open in NewPipe.
    OpenYouTube(String),
}

/// No-op web server for the browser target.
pub struct WebServer {
    enabled: Arc<AtomicBool>,
}

impl WebServer {
    /// Starts nothing; kept for API parity with the native target.
    pub fn start(
        enabled: bool,
        _port: u16,
        _photo_dir: String,
        _password: String,
        _users: Vec<AuthorizedUser>,
    ) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
        }
    }

    /// Updates enabled state (no-op on web).
    pub fn update(
        &self,
        enabled: bool,
        _photo_dir: &str,
        _password: &str,
        _users: &[AuthorizedUser],
    ) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// No-op on web (Google Drive sync status).
    pub fn update_gdrive(&self, _urls: &[String], _status: crate::gdrive::GDriveStatus) {}

    /// Always `None` on web (no pairing in a browser).
    pub fn pending_pair(&self) -> Option<PendingPair> {
        None
    }

    /// No-op on web (no pairing in a browser).
    pub fn clear_pending_pair(&self) {}

    /// Always `None` on web.
    pub fn try_recv(&self) -> Option<WebEvent> {
        None
    }
}