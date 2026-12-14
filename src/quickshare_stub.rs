//! Web (wasm32) stub for Android Quick Share. Quick Share is an Android-only
//! LAN protocol; on web this module keeps the same public API with no-op
//! behaviour ("unavailable in browser").

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::widgets::UpcomingItem;

/// Active incoming Quick Share transfer (never produced on web).
#[derive(Debug, Clone)]
pub struct PendingQuickShare {
    /// Transfer id.
    pub id: String,
    /// Sender device name.
    pub sender_name: String,
    /// 7-digit PIN shown to the sender.
    pub pin_code: String,
    /// Files offered by the sender.
    pub files: Vec<String>,
    /// Total bytes of the transfer.
    pub total_bytes: u64,
    /// Bytes acknowledged so far.
    pub ack_bytes: u64,
    /// Whether the transfer is actively receiving.
    pub receiving: bool,
}

/// Live conversion progress (never produced on web).
#[derive(Debug, Clone)]
pub struct ConversionStatus {
    /// Sender device name (e.g. `"Max's S24"`).
    pub sender_name: String,
    /// File being converted.
    pub filename: String,
    /// Human-readable step label.
    pub step_label: String,
    /// Progress fraction (`0.0..=1.0`).
    pub progress: f32,
    /// Current file index.
    pub index: usize,
    /// Total file count.
    pub total: usize,
}

/// Events Quick Share would emit (never produced on web).
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum QuickShareEvent {
    /// An optimized JPEG photo was saved into the photo directory and is ready to display.
    PhotoReceived {
        /// Saved JPEG path.
        path: PathBuf,
        /// Sender device name.
        sender_name: String,
    },
    /// One or more `.ics` calendar events were imported into `widgets.json`.
    CalendarUpdated {
        /// Number of events added.
        added: usize,
        /// The imported events.
        events: Vec<UpcomingItem>,
        /// Sender device name.
        sender_name: String,
    },
    /// A Text or PDF document was received.
    DocumentReceived {
        /// Imported document descriptor.
        doc: crate::docs::SharedDoc,
        /// Sender device name.
        sender_name: String,
    },
    /// A YouTube URL was shared via Quick Share and should open in NewPipe.
    OpenYouTube {
        /// YouTube URL to play.
        url: String,
        /// Sender device name.
        sender_name: String,
    },
}

/// No-op Quick Share receiver for the browser target.
pub struct QuickShareService {
    enabled: Arc<AtomicBool>,
}

impl QuickShareService {
    /// Starts nothing; kept for API parity with the native target.
    pub fn start(
        enabled: bool,
        _auto_accept: bool,
        _device_name: String,
        _photo_dir: String,
    ) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
        }
    }

    /// Updates state (no-op on web).
    pub fn update(&self, enabled: bool, _auto_accept: bool, _device_name: &str, _photo_dir: &str) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Always `None` on web.
    pub fn pending(&self) -> Option<PendingQuickShare> {
        None
    }

    /// Always `None` on web.
    pub fn converting(&self) -> Option<ConversionStatus> {
        None
    }

    /// No-op on web.
    pub fn respond(&self, _id: String, _accept: bool) {}

    /// Always `None` on web.
    pub fn try_recv(&self) -> Option<QuickShareEvent> {
        None
    }
}