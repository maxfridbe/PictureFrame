// Rust guideline compliant 2026-02-21
//! Pure-Rust Android Quick Share (Nearby Share) LAN receiver backed by `rqs_lib`.
//!
//! Advertises `_FC9F5ED42C8A._tcp.local` over Wi-Fi mDNS, handles UKEY2-encrypted
//! incoming transfers, converts received photos (including `.heic`) to 2x-display
//! optimized JPEGs while discarding oversized originals, and imports `.ics` calendar files.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use image::imageops::FilterType;
use rqs_lib::channel::{ChannelAction, ChannelDirection, ChannelMessage, TransferType};
use rqs_lib::{State, Visibility, RQS};
use tokio::sync::broadcast;

use crate::webserver;
use crate::widgets::UpcomingItem;

/// Max edge length for Quick Share photos (2x display height / crisp Ken Burns panning).
const QS_MAX_DIM: u32 = 2560;

/// Current state of an active incoming Quick Share transfer for UI rendering.
#[derive(Debug, Clone)]
pub struct PendingQuickShare {
    pub id: String,
    pub sender_name: String,
    pub pin_code: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub ack_bytes: u64,
    pub receiving: bool,
}

/// Live progress state while converting/optimizing a received Quick Share photo.
#[derive(Debug, Clone)]
pub struct ConversionStatus {
    pub sender_name: String,
    pub filename: String,
    pub step_label: String,
    pub progress: f32,
    pub index: usize,
    pub total: usize,
}

/// Events emitted by the Quick Share background service to the main render loop.
#[derive(Debug, Clone)]
pub enum QuickShareEvent {
    /// An optimized JPEG photo was saved into the photo directory and is ready to display.
    PhotoReceived {
        path: PathBuf,
        sender_name: String,
    },
    /// One or more `.ics` calendar events were imported into `widgets.json`.
    CalendarUpdated {
        added: usize,
        events: Vec<UpcomingItem>,
        sender_name: String,
    },
    /// A Text or PDF document was received and should pop up + pin a collapsed icon widget.
    DocumentReceived {
        doc: crate::docs::SharedDoc,
        sender_name: String,
    },
    /// A YouTube URL was shared via Quick Share and should open in NewPipe.
    OpenYouTube {
        url: String,
        sender_name: String,
    },
}

/// One queued file waiting to be converted/imported by the serial worker.
#[derive(Debug, Clone)]
struct ConversionJob {
    sender_name: String,
    filename: String,
    base_dir: PathBuf,
}

/// Shared FIFO conversion queue supporting concurrent additions from multiple phones.
#[derive(Default)]
struct ConversionQueueInner {
    items: VecDeque<ConversionJob>,
    completed_in_batch: usize,
    total_in_batch: usize,
    active: bool,
}

struct ConversionQueue {
    inner: Mutex<ConversionQueueInner>,
    cv: Condvar,
}

impl ConversionQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ConversionQueueInner::default()),
            cv: Condvar::new(),
        })
    }

    /// Appends a batch of received files from `sender_name` into the shared conversion queue.
    fn enqueue_batch(&self, sender_name: String, files: Vec<String>, base_dir: PathBuf) {
        if files.is_empty() {
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            if !g.active && g.items.is_empty() {
                g.completed_in_batch = 0;
                g.total_in_batch = 0;
            }
            for filename in files {
                g.items.push_back(ConversionJob {
                    sender_name: sender_name.clone(),
                    filename,
                    base_dir: base_dir.clone(),
                });
                g.total_in_batch += 1;
            }
            self.cv.notify_one();
        }
    }

    /// Pops the next queued job along with `(1-based index, current total)`, blocking until available.
    fn pop_blocking(&self) -> (ConversionJob, usize, usize) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = g.items.pop_front() {
                g.active = true;
                let idx = g.completed_in_batch + 1;
                let total = g.total_in_batch.max(idx);
                return (job, idx, total);
            }
            g.active = false;
            g.completed_in_batch = 0;
            g.total_in_batch = 0;
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Marks the active job finished and returns `(still_has_work, current_total)`.
    fn finish_one(&self) -> (bool, usize) {
        if let Ok(mut g) = self.inner.lock() {
            g.completed_in_batch += 1;
            let has_more = !g.items.is_empty();
            if !has_more {
                g.active = false;
                g.completed_in_batch = 0;
                g.total_in_batch = 0;
            }
            (has_more, g.total_in_batch)
        } else {
            (false, 0)
        }
    }

    /// Reads the live total count in the current batch (increases dynamically if another phone finishes).
    fn live_total(&self, fallback: usize) -> usize {
        self.inner
            .lock()
            .map(|g| g.total_in_batch.max(fallback))
            .unwrap_or(fallback)
    }
}

/// Concurrent transfer tracker keyed by Quick Share connection `id`.
#[derive(Default)]
struct TransferTracker {
    active: Vec<PendingQuickShare>,
}

impl TransferTracker {
    fn upsert(&mut self, item: PendingQuickShare) {
        if let Some(existing) = self.active.iter_mut().find(|p| p.id == item.id) {
            *existing = item;
        } else {
            self.active.push(item);
        }
    }

    fn update_progress(&mut self, id: &str, ack_bytes: u64, total_bytes: u64) {
        if let Some(p) = self.active.iter_mut().find(|p| p.id == id) {
            p.receiving = true;
            p.ack_bytes = ack_bytes;
            if total_bytes > 0 {
                p.total_bytes = total_bytes;
            }
        }
    }

    fn remove(&mut self, id: &str) -> Option<PendingQuickShare> {
        let pos = self.active.iter().position(|p| p.id == id)?;
        Some(self.active.remove(pos))
    }

    /// Returns the most urgent transfer for UI display: any transfer awaiting
    /// manual user consent first, otherwise the first active receiving transfer.
    fn front_for_ui(&self) -> Option<PendingQuickShare> {
        let chosen = self
            .active
            .iter()
            .find(|p| !p.receiving)
            .or_else(|| self.active.first())?
            .clone();
        if self.active.len() > 1 {
            let mut labeled = chosen;
            labeled.sender_name = format!(
                "{} (+{} more)",
                labeled.sender_name,
                self.active.len() - 1
            );
            Some(labeled)
        } else {
            Some(chosen)
        }
    }
}

enum ControlMsg {
    SetVisibility(bool),
    Respond { id: String, accept: bool },
}

/// Handle to the background Quick Share receiver thread.
pub struct QuickShareService {
    auto_accept: Arc<AtomicBool>,
    transfers: Arc<Mutex<TransferTracker>>,
    converting: Arc<Mutex<Option<ConversionStatus>>>,
    photo_dir: Arc<Mutex<PathBuf>>,
    ctrl_tx: tokio::sync::mpsc::UnboundedSender<ControlMsg>,
    event_rx: Receiver<QuickShareEvent>,
}

impl QuickShareService {
    /// Starts the Quick Share receiver on a dedicated background Tokio runtime.
    pub fn start(
        enabled: bool,
        auto_accept: bool,
        device_name: String,
        photo_dir: String,
    ) -> Self {
        let auto_accept_flag = Arc::new(AtomicBool::new(auto_accept));
        let transfers = Arc::new(Mutex::new(TransferTracker::default()));
        let converting = Arc::new(Mutex::new(None));
        let conv_queue = ConversionQueue::new();
        let photo_dir_path = PathBuf::from(&photo_dir);
        let photo_dir_arc = Arc::new(Mutex::new(photo_dir_path.clone()));
        let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel();

        rqs_lib::set_device_name(device_name);
        rqs_lib::set_download_path(Some(photo_dir_path.clone()));

        // Dedicated serial conversion worker so concurrent transfers queue cleanly
        // without fighting over CPU/RAM or overwriting each other's progress.
        {
            let queue_worker = Arc::clone(&conv_queue);
            let conv_slot = Arc::clone(&converting);
            let tx_worker = event_tx.clone();
            let _ = thread::Builder::new()
                .name("qs-converter".to_owned())
                .spawn(move || conversion_worker_loop(queue_worker, conv_slot, tx_worker));
        }

        let auto_bg = Arc::clone(&auto_accept_flag);
        let transfers_bg = Arc::clone(&transfers);
        let dir_bg = Arc::clone(&photo_dir_arc);

        let _ = thread::Builder::new()
            .name("frame-quickshare".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        log::error!("QuickShare runtime init failed: {err}");
                        return;
                    }
                };
                rt.block_on(run_quickshare(
                    enabled,
                    photo_dir_path,
                    auto_bg,
                    transfers_bg,
                    conv_queue,
                    dir_bg,
                    event_tx,
                    ctrl_rx,
                ));
            });

        Self {
            auto_accept: auto_accept_flag,
            transfers,
            converting,
            photo_dir: photo_dir_arc,
            ctrl_tx,
            event_rx,
        }
    }

    /// Updates Quick Share visibility, auto-accept mode, device name, and download folder.
    pub fn update(&self, enabled: bool, auto_accept: bool, device_name: &str, photo_dir: &str) {
        self.auto_accept.store(auto_accept, Ordering::Relaxed);
        rqs_lib::set_device_name(device_name.to_owned());
        let p = PathBuf::from(photo_dir);
        rqs_lib::set_download_path(Some(p.clone()));
        if let Ok(mut guard) = self.photo_dir.lock() {
            *guard = p;
        }
        let _ = self.ctrl_tx.send(ControlMsg::SetVisibility(enabled));
    }

    /// Returns the active incoming Quick Share transfer (consent prompt or active download).
    pub fn pending(&self) -> Option<PendingQuickShare> {
        self.transfers.lock().ok().and_then(|g| g.front_for_ui())
    }

    /// Returns live conversion progress while an incoming photo is being decoded/optimized.
    pub fn converting(&self) -> Option<ConversionStatus> {
        self.converting.lock().ok().and_then(|g| g.clone())
    }

    /// Accepts or declines the incoming transfer with the given `id`.
    pub fn respond(&self, id: String, accept: bool) {
        if !accept
            && let Ok(mut guard) = self.transfers.lock()
        {
            guard.remove(&id);
        }
        let _ = self.ctrl_tx.send(ControlMsg::Respond { id, accept });
    }

    /// Polls for any newly received Quick Share photo or calendar import without blocking.
    pub fn try_recv(&self) -> Option<QuickShareEvent> {
        self.event_rx.try_recv().ok()
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_quickshare(
    enabled: bool,
    initial_dir: PathBuf,
    auto_accept: Arc<AtomicBool>,
    transfers: Arc<Mutex<TransferTracker>>,
    conv_queue: Arc<ConversionQueue>,
    photo_dir: Arc<Mutex<PathBuf>>,
    event_tx: mpsc::Sender<QuickShareEvent>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<ControlMsg>,
) {
    let vis = if enabled {
        Visibility::Visible
    } else {
        Visibility::Invisible
    };
    let mut rqs = RQS::new(vis, None, Some(initial_dir));
    let mut msg_rx = rqs.message_sender.subscribe();
    let msg_tx = rqs.message_sender.clone();
    let vis_tx = Arc::clone(&rqs.visibility_sender);

    match rqs.run().await {
        Ok((_send_tx, _ble_rx)) => {
            log::info!("Quick Share LAN receiver started (visible={enabled})");
        }
        Err(err) => {
            log::error!("Quick Share failed to start: {err}");
            return;
        }
    }

    loop {
        tokio::select! {
            ctrl = ctrl_rx.recv() => {
                match ctrl {
                    Some(ControlMsg::SetVisibility(vis_on)) => {
                        let new_vis = if vis_on {
                            Visibility::Visible
                        } else {
                            Visibility::Invisible
                        };
                        if let Ok(guard) = vis_tx.lock() {
                            let _ = guard.send(new_vis);
                        }
                    }
                    Some(ControlMsg::Respond { id, accept }) => {
                        send_consent(&msg_tx, id, accept);
                    }
                    None => break,
                }
            }
            res = msg_rx.recv() => {
                match res {
                    Ok(msg) => {
                        handle_channel_message(
                            msg,
                            &msg_tx,
                            &auto_accept,
                            &transfers,
                            &conv_queue,
                            &photo_dir,
                            &event_tx,
                        );
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        log::warn!("Quick Share channel lagged by {n} messages");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

fn send_consent(msg_tx: &broadcast::Sender<ChannelMessage>, id: String, accept: bool) {
    let action = if accept {
        ChannelAction::AcceptTransfer
    } else {
        ChannelAction::RejectTransfer
    };
    let _ = msg_tx.send(ChannelMessage {
        id,
        direction: ChannelDirection::FrontToLib,
        action: Some(action),
        rtype: None,
        state: None,
        meta: None,
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_channel_message(
    msg: ChannelMessage,
    msg_tx: &broadcast::Sender<ChannelMessage>,
    auto_accept: &Arc<AtomicBool>,
    transfers: &Arc<Mutex<TransferTracker>>,
    conv_queue: &Arc<ConversionQueue>,
    photo_dir: &Arc<Mutex<PathBuf>>,
    event_tx: &mpsc::Sender<QuickShareEvent>,
) {
    if msg.direction != ChannelDirection::LibToFront {
        return;
    }
    if matches!(msg.rtype, Some(TransferType::Outbound)) {
        return;
    }
    let Some(state) = msg.state else {
        return;
    };

    match state {
        State::WaitingForUserConsent => {
            // Keep mDNS visible so additional phones can connect and queue concurrently.
            let meta = msg.meta.unwrap_or_default();
            let sender_name = meta
                .source
                .as_ref()
                .map(|s| s.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Android Device".to_owned());
            let pin_code = meta.pin_code.clone().unwrap_or_default();
            let mut files = meta.files.clone().unwrap_or_default();
            if files.is_empty()
                && let Some(desc) = meta.text_description.clone().filter(|s| !s.is_empty())
            {
                files.push(desc);
            }
            let total_bytes = meta.total_bytes;

            let auto = auto_accept.load(Ordering::Relaxed);
            if let Ok(mut guard) = transfers.lock() {
                guard.upsert(PendingQuickShare {
                    id: msg.id.clone(),
                    sender_name: sender_name.clone(),
                    pin_code: pin_code.clone(),
                    files,
                    total_bytes,
                    ack_bytes: 0,
                    receiving: auto,
                });
            }

            if auto {
                log::info!(
                    "Quick Share auto-accepting transfer {} from {}",
                    msg.id,
                    sender_name
                );
                send_consent(msg_tx, msg.id, true);
            } else {
                log::info!(
                    "Quick Share awaiting consent: {} from {} (PIN {})",
                    msg.id,
                    sender_name,
                    pin_code
                );
            }
        }
        State::ReceivingFiles => {
            if let Some(meta) = msg.meta
                && let Ok(mut guard) = transfers.lock()
            {
                guard.update_progress(&msg.id, meta.ack_bytes, meta.total_bytes);
            }
        }
        State::Finished => {
            let removed = transfers.lock().ok().and_then(|mut g| g.remove(&msg.id));
            let sender_name = removed
                .as_ref()
                .map(|p| p.sender_name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Android Device".to_owned());
            let base_dir = photo_dir
                .lock()
                .ok()
                .map(|g| g.clone())
                .unwrap_or_else(|| PathBuf::from("/sdcard/Pictures"));

            // Handle Quick-Shared URL or Text payloads (e.g., YouTube links -> NewPipe, notes -> Text Viewer).
            if let Some(text) = msg
                .meta
                .as_ref()
                .and_then(|m| m.text_payload.clone())
                .filter(|s| !s.trim().is_empty())
            {
                if let Some(yt_url) = crate::docs::extract_youtube_url(&text) {
                    log::info!("Quick Share YouTube link from {sender_name}: {yt_url}");
                    let _ = event_tx.send(QuickShareEvent::OpenYouTube {
                        url: yt_url,
                        sender_name,
                    });
                    return;
                }
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let fname = format!("QuickShare_{ts}.txt");
                if let Ok(doc) = crate::docs::save_doc_bytes(
                    &base_dir.to_string_lossy(),
                    &fname,
                    text.as_bytes(),
                    crate::docs::DocKind::Text,
                ) {
                    let _ = event_tx.send(QuickShareEvent::DocumentReceived { doc, sender_name });
                }
                return;
            }

            let received_files = msg
                .meta
                .and_then(|m| m.files)
                .or_else(|| removed.map(|p| p.files))
                .unwrap_or_default();

            conv_queue.enqueue_batch(sender_name, received_files, base_dir);
        }
        State::Disconnected | State::Rejected | State::Cancelled => {
            let removed = transfers.lock().ok().and_then(|mut g| g.remove(&msg.id));
            let Some(removed) = removed else {
                return;
            };
            let sender_name = if removed.sender_name.is_empty() {
                "Android Device".to_owned()
            } else {
                removed.sender_name
            };
            let base_dir = photo_dir
                .lock()
                .ok()
                .map(|g| g.clone())
                .unwrap_or_else(|| PathBuf::from("/sdcard/Pictures"));

            // Keep any non-empty files that finished before the peer closed the socket,
            // and only delete 0-byte empty stubs.
            let mut completed_files = Vec::new();
            for fname in removed.files {
                let p = base_dir.join(&fname);
                if let Ok(meta) = fs::metadata(&p) {
                    if meta.len() == 0 {
                        let _ = fs::remove_file(&p);
                    } else if matches!(state, State::Disconnected) {
                        completed_files.push(fname);
                    }
                }
            }

            if !completed_files.is_empty() {
                log::info!(
                    "Quick Share peer {} closed after sending {} file(s); queueing them",
                    sender_name,
                    completed_files.len()
                );
                conv_queue.enqueue_batch(sender_name, completed_files, base_dir);
            }
        }
        _ => {}
    }
}

/// Serial conversion worker loop: processes queued files from all concurrent
/// Quick Share senders one at a time, updating live `(index, total)` progress.
fn conversion_worker_loop(
    queue: Arc<ConversionQueue>,
    conv_slot: Arc<Mutex<Option<ConversionStatus>>>,
    event_tx: Sender<QuickShareEvent>,
) {
    loop {
        let (job, idx, initial_total) = queue.pop_blocking();
        process_single_file(&job, idx, initial_total, &queue, &conv_slot, &event_tx);
        let (has_more, _) = queue.finish_one();
        if !has_more
            && let Ok(mut g) = conv_slot.lock()
        {
            *g = None;
        }
    }
}

/// Processes one received Quick Share file: imports `.ics` calendar files or converts
/// images (`.heic`/`.jpg`/`.png`/etc.) to 2x-display optimized JPEGs, deleting originals.
fn process_single_file(
    job: &ConversionJob,
    idx: usize,
    initial_total: usize,
    queue: &ConversionQueue,
    conv_slot: &Arc<Mutex<Option<ConversionStatus>>>,
    event_tx: &Sender<QuickShareEvent>,
) {
    let fname = &job.filename;
    let sender_name = &job.sender_name;
    let base_dir = &job.base_dir;
    let full_path = base_dir.join(fname);
    if !full_path.is_file() {
        return;
    }
    let base_dir_str = base_dir.display().to_string();
    let ext = full_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    // Check for .ics calendar invite
    if ext == "ics"
        || fs::read(&full_path)
            .map(|b| webserver::is_ics_payload(&b))
            .unwrap_or(false)
    {
        let total = queue.live_total(initial_total);
        set_conv(
            conv_slot,
            sender_name,
            fname,
            "Importing calendar invite...",
            0.5,
            idx,
            total,
        );
        if let Ok(bytes) = fs::read(&full_path) {
            let (added, events) = webserver::import_ics_into_feed(&base_dir_str, &bytes);
            let _ = fs::remove_file(&full_path);
            log::info!(
                "Quick Share from {sender_name} imported {added} calendar event(s) from {fname}"
            );
            let _ = event_tx.send(QuickShareEvent::CalendarUpdated {
                added,
                events,
                sender_name: sender_name.clone(),
            });
        }
        return;
    }

    // Check for Text (.txt/.md/...) or PDF (.pdf) shared documents.
    if let Some(doc_kind) = crate::docs::classify_file(&full_path) {
        let total = queue.live_total(initial_total);
        set_conv(
            conv_slot,
            sender_name,
            fname,
            if doc_kind == crate::docs::DocKind::Pdf {
                "Opening PDF document..."
            } else {
                "Opening text document..."
            },
            0.7,
            idx,
            total,
        );
        match crate::docs::import_doc_file(&full_path, &base_dir_str, doc_kind) {
            Ok(doc) => {
                log::info!(
                    "Quick Share from {sender_name} imported document {} ({doc_kind:?})",
                    doc.title
                );
                let _ = event_tx.send(QuickShareEvent::DocumentReceived {
                    doc,
                    sender_name: sender_name.clone(),
                });
            }
            Err(err) => {
                log::warn!("Quick Share document import failed for {fname}: {err}");
            }
        }
        return;
    }

    // Convert photo to 2x-display JPEG and delete the oversized original.
    let total = queue.live_total(initial_total);
    set_conv(
        conv_slot,
        sender_name,
        fname,
        match ext.as_str() {
            "heic" | "heif" | "hif" => "Decoding HEIC photo...",
            "avif" => "Decoding AVIF photo...",
            "dng" | "arw" | "cr2" | "nef" | "orf" | "raf" | "rw2" => "Extracting RAW photo...",
            _ => "Decoding photo...",
        },
        0.20,
        idx,
        total,
    );

    match convert_photo_to_2x_jpeg(&full_path, base_dir, |step, prog| {
        let live_total = queue.live_total(initial_total);
        set_conv(conv_slot, sender_name, fname, step, prog, idx, live_total);
    }) {
        Ok(out_path) => {
            log::info!(
                "Quick Share from {sender_name} optimized {} -> {}",
                fname,
                out_path.display()
            );
            let _ = event_tx.send(QuickShareEvent::PhotoReceived {
                path: out_path,
                sender_name: sender_name.clone(),
            });
        }
        Err(err) => {
            log::warn!("Quick Share conversion failed for {fname}: {err}");
            let _ = event_tx.send(QuickShareEvent::PhotoReceived {
                path: full_path,
                sender_name: sender_name.clone(),
            });
        }
    }
}

fn set_conv(
    slot: &Arc<Mutex<Option<ConversionStatus>>>,
    sender_name: &str,
    fname: &str,
    step: &str,
    progress: f32,
    index: usize,
    total: usize,
) {
    if let Ok(mut g) = slot.lock() {
        *g = Some(ConversionStatus {
            sender_name: sender_name.to_owned(),
            filename: fname.to_owned(),
            step_label: step.to_owned(),
            progress,
            index,
            total,
        });
    }
}

/// Decodes a received photo (HEIC, AVIF, DNG/RAW, or any standard phone format), downscales
/// to at most `QS_MAX_DIM` (2x display resolution), saves a compact JPEG, and removes the original.
fn convert_photo_to_2x_jpeg(
    src_path: &Path,
    base_dir: &Path,
    on_progress: impl Fn(&str, f32),
) -> Result<PathBuf, String> {
    let orientation = crate::photos::read_exif_orientation(src_path);
    let img = crate::photos::decode_any_image(src_path, orientation)
        .map_err(|e| format!("{e:#}"))?;

    on_progress("Resizing to 2x display (2560px)...", 0.65);
    let resized = if img.width() > QS_MAX_DIM || img.height() > QS_MAX_DIM {
        let stage = if img.width() > QS_MAX_DIM * 2 || img.height() > QS_MAX_DIM * 2 {
            img.resize(QS_MAX_DIM * 2, QS_MAX_DIM * 2, FilterType::Nearest)
        } else {
            img
        };
        stage.resize(QS_MAX_DIM, QS_MAX_DIM, FilterType::Triangle)
    } else {
        img
    };

    on_progress("Saving optimized JPEG...", 0.88);
    let stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("photo");
    let out_name = format!("{stem}_qs.jpg");
    let out_path = base_dir.join(out_name);
    resized
        .to_rgb8()
        .save(&out_path)
        .map_err(|e| format!("save JPEG: {e}"))?;

    // Preserve embedded Samsung/Pixel Motion Photo MP4 trailer alongside the optimized JPEG.
    if crate::motion_photo::extract_and_save_companion_mp4(src_path, &out_path).is_some() {
        on_progress("Saved Motion Photo clip...", 0.96);
    }

    // Remove the oversized original so the frame's storage stays lean.
    if out_path != src_path {
        let _ = fs::remove_file(src_path);
    }
    on_progress("Ready!", 1.0);
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_tracker_handles_two_concurrent_phones_without_clobbering() {
        let mut tracker = TransferTracker::default();
        tracker.upsert(PendingQuickShare {
            id: "192.168.1.10:5001".to_owned(),
            sender_name: "Phone A".to_owned(),
            pin_code: "1234".to_owned(),
            files: vec!["a1.jpg".to_owned()],
            total_bytes: 1000,
            ack_bytes: 0,
            receiving: true,
        });
        tracker.upsert(PendingQuickShare {
            id: "192.168.1.11:5002".to_owned(),
            sender_name: "Phone B".to_owned(),
            pin_code: "5678".to_owned(),
            files: vec!["b1.jpg".to_owned()],
            total_bytes: 2000,
            ack_bytes: 0,
            receiving: false,
        });

        // Manual consent prompt (Phone B) takes UI priority and notes "+1 more".
        let ui = tracker.front_for_ui().expect("active transfer");
        assert_eq!(ui.id, "192.168.1.11:5002");
        assert!(ui.sender_name.contains("Phone B"));
        assert!(ui.sender_name.contains("+1 more"));

        // Progress for Phone A only updates Phone A.
        tracker.update_progress("192.168.1.10:5001", 500, 1000);
        // Finishing Phone A does NOT wipe Phone B.
        let done_a = tracker.remove("192.168.1.10:5001").expect("Phone A");
        assert_eq!(done_a.ack_bytes, 500);
        let remaining = tracker.front_for_ui().expect("Phone B must still be tracked");
        assert_eq!(remaining.id, "192.168.1.11:5002");
        assert_eq!(remaining.sender_name, "Phone B");
    }

    #[test]
    fn conversion_queue_merges_concurrent_batches_dynamically() {
        let q = ConversionQueue::new();
        q.enqueue_batch(
            "Phone A".to_owned(),
            vec!["a1.jpg".to_owned(), "a2.jpg".to_owned()],
            PathBuf::from("/tmp"),
        );
        let (job1, idx1, total1) = q.pop_blocking();
        assert_eq!(job1.sender_name, "Phone A");
        assert_eq!(idx1, 1);
        assert_eq!(total1, 2);

        // Phone B finishes while Phone A's first photo is converting.
        q.enqueue_batch(
            "Phone B".to_owned(),
            vec!["b1.jpg".to_owned()],
            PathBuf::from("/tmp"),
        );
        assert_eq!(q.live_total(total1), 3);
        let (has_more, _) = q.finish_one();
        assert!(has_more);

        let (job2, idx2, total2) = q.pop_blocking();
        assert_eq!(job2.filename, "a2.jpg");
        assert_eq!((idx2, total2), (2, 3));
        assert!(q.finish_one().0);

        let (job3, idx3, total3) = q.pop_blocking();
        assert_eq!(job3.sender_name, "Phone B");
        assert_eq!(job3.filename, "b1.jpg");
        assert_eq!((idx3, total3), (3, 3));
        assert!(!q.finish_one().0);
    }
}
