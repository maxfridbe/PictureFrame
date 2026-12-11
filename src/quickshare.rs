// Rust guideline compliant 2026-02-21
//! Pure-Rust Android Quick Share (Nearby Share) LAN receiver backed by `rqs_lib`.
//!
//! Advertises `_FC9F5ED42C8A._tcp.local` over Wi-Fi mDNS, handles UKEY2-encrypted
//! incoming transfers, converts received photos (including `.heic`) to 2x-display
//! optimized JPEGs while discarding oversized originals, and imports `.ics` calendar files.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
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
    PhotoReceived(PathBuf),
    /// One or more `.ics` calendar events were imported into `widgets.json`.
    CalendarUpdated {
        added: usize,
        events: Vec<UpcomingItem>,
    },
}

enum ControlMsg {
    SetVisibility(bool),
    Respond { id: String, accept: bool },
}

/// Handle to the background Quick Share receiver thread.
pub struct QuickShareService {
    auto_accept: Arc<AtomicBool>,
    pending: Arc<Mutex<Option<PendingQuickShare>>>,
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
        let pending = Arc::new(Mutex::new(None));
        let converting = Arc::new(Mutex::new(None));
        let photo_dir_path = PathBuf::from(&photo_dir);
        let photo_dir_arc = Arc::new(Mutex::new(photo_dir_path.clone()));
        let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel();

        rqs_lib::set_device_name(device_name);
        rqs_lib::set_download_path(Some(photo_dir_path.clone()));

        let auto_bg = Arc::clone(&auto_accept_flag);
        let pending_bg = Arc::clone(&pending);
        let converting_bg = Arc::clone(&converting);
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
                    pending_bg,
                    converting_bg,
                    dir_bg,
                    ctrl_rx,
                    event_tx,
                ));
            });

        Self {
            auto_accept: auto_accept_flag,
            pending,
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
        self.pending.lock().ok().and_then(|g| g.clone())
    }

    /// Returns live conversion progress while an incoming photo is being decoded/optimized.
    pub fn converting(&self) -> Option<ConversionStatus> {
        self.converting.lock().ok().and_then(|g| g.clone())
    }

    /// Accepts or declines the incoming transfer with the given `id`.
    pub fn respond(&self, id: String, accept: bool) {
        if !accept {
            if let Ok(mut guard) = self.pending.lock() {
                *guard = None;
            }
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
    pending: Arc<Mutex<Option<PendingQuickShare>>>,
    converting: Arc<Mutex<Option<ConversionStatus>>>,
    photo_dir: Arc<Mutex<PathBuf>>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<ControlMsg>,
    event_tx: Sender<QuickShareEvent>,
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

    let user_enabled = Arc::new(AtomicBool::new(enabled));
    loop {
        tokio::select! {
            ctrl = ctrl_rx.recv() => {
                match ctrl {
                    Some(ControlMsg::SetVisibility(vis_on)) => {
                        user_enabled.store(vis_on, Ordering::Relaxed);
                        let is_busy = pending.lock().ok().is_some_and(|g| g.is_some())
                            || converting.lock().ok().is_some_and(|g| g.is_some());
                        let new_vis = if vis_on && !is_busy {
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
                        if !accept && user_enabled.load(Ordering::Relaxed) {
                            if let Ok(guard) = vis_tx.lock() {
                                let _ = guard.send(Visibility::Visible);
                            }
                        }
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
                            &vis_tx,
                            &user_enabled,
                            &auto_accept,
                            &pending,
                            &converting,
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
    vis_tx: &Arc<Mutex<tokio::sync::watch::Sender<Visibility>>>,
    user_enabled: &Arc<AtomicBool>,
    auto_accept: &Arc<AtomicBool>,
    pending: &Arc<Mutex<Option<PendingQuickShare>>>,
    converting: &Arc<Mutex<Option<ConversionStatus>>>,
    photo_dir: &Arc<Mutex<PathBuf>>,
    event_tx: &Sender<QuickShareEvent>,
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
            // Hide mDNS while busy so a second transfer isn't initiated concurrently.
            if let Ok(guard) = vis_tx.lock() {
                let _ = guard.send(Visibility::Invisible);
            }
            let meta = msg.meta.unwrap_or_default();
            let sender_name = meta
                .source
                .as_ref()
                .map(|s| s.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Android Device".to_owned());
            let pin_code = meta.pin_code.clone().unwrap_or_default();
            let files = meta.files.clone().unwrap_or_default();
            let total_bytes = meta.total_bytes;

            let auto = auto_accept.load(Ordering::Relaxed);
            if let Ok(mut guard) = pending.lock() {
                *guard = Some(PendingQuickShare {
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
            if let Some(meta) = msg.meta {
                if let Ok(mut guard) = pending.lock() {
                    if let Some(ref mut p) = *guard {
                        p.receiving = true;
                        p.ack_bytes = meta.ack_bytes;
                        if meta.total_bytes > 0 {
                            p.total_bytes = meta.total_bytes;
                        }
                    }
                }
            }
        }
        State::Finished => {
            let received_files = msg
                .meta
                .and_then(|m| m.files)
                .or_else(|| {
                    pending
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|p| p.files.clone()))
                })
                .unwrap_or_default();
            if let Ok(mut guard) = pending.lock() {
                *guard = None;
            }

            let base_dir = photo_dir
                .lock()
                .ok()
                .map(|g| g.clone())
                .unwrap_or_else(|| PathBuf::from("/sdcard/Pictures"));

            let conv_slot = Arc::clone(converting);
            let vis_clone = Arc::clone(vis_tx);
            let enabled_clone = Arc::clone(user_enabled);
            let tx_clone = event_tx.clone();

            let _ = thread::Builder::new()
                .name("qs-postprocess".to_owned())
                .spawn(move || {
                    process_received_files(
                        received_files,
                        &base_dir,
                        &conv_slot,
                        &tx_clone,
                    );
                    if let Ok(mut g) = conv_slot.lock() {
                        *g = None;
                    }
                    if enabled_clone.load(Ordering::Relaxed) {
                        if let Ok(guard) = vis_clone.lock() {
                            let _ = guard.send(Visibility::Visible);
                        }
                    }
                });
        }
        State::Disconnected | State::Rejected | State::Cancelled => {
            let partial_files = pending
                .lock()
                .ok()
                .and_then(|mut g| {
                    if g.as_ref().is_some_and(|p| p.id == msg.id) {
                        g.take().map(|p| p.files)
                    } else {
                        None
                    }
                })
                .unwrap_or_default();

            let base_dir = photo_dir
                .lock()
                .ok()
                .map(|g| g.clone())
                .unwrap_or_else(|| PathBuf::from("/sdcard/Pictures"));

            // Keep any non-empty files that finished before the peer closed the socket,
            // and only delete 0-byte empty stubs.
            let mut completed_files = Vec::new();
            for fname in partial_files {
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
                    "Quick Share peer closed after sending {} file(s); processing them",
                    completed_files.len()
                );
                let conv_slot = Arc::clone(converting);
                let vis_clone = Arc::clone(vis_tx);
                let enabled_clone = Arc::clone(user_enabled);
                let tx_clone = event_tx.clone();
                let _ = thread::Builder::new()
                    .name("qs-postprocess".to_owned())
                    .spawn(move || {
                        process_received_files(
                            completed_files,
                            &base_dir,
                            &conv_slot,
                            &tx_clone,
                        );
                        if let Ok(mut g) = conv_slot.lock() {
                            *g = None;
                        }
                        if enabled_clone.load(Ordering::Relaxed) {
                            if let Ok(guard) = vis_clone.lock() {
                                let _ = guard.send(Visibility::Visible);
                            }
                        }
                    });
            } else if user_enabled.load(Ordering::Relaxed) {
                if let Ok(guard) = vis_tx.lock() {
                    let _ = guard.send(Visibility::Visible);
                }
            }
        }
        _ => {}
    }
}

/// Processes received Quick Share files: imports `.ics` calendar files and converts
/// images (`.heic`/`.jpg`/`.png`/etc.) to 2x-display optimized JPEGs, deleting originals.
fn process_received_files(
    files: Vec<String>,
    base_dir: &Path,
    conv_slot: &Arc<Mutex<Option<ConversionStatus>>>,
    event_tx: &Sender<QuickShareEvent>,
) {
    let total = files.len().max(1);
    let base_dir_str = base_dir.display().to_string();

    for (idx, fname) in files.into_iter().enumerate() {
        let full_path = base_dir.join(&fname);
        if !full_path.is_file() {
            continue;
        }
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
            set_conv(conv_slot, &fname, "Importing calendar invite...", 0.5, idx + 1, total);
            if let Ok(bytes) = fs::read(&full_path) {
                let (added, events) = webserver::import_ics_into_feed(&base_dir_str, &bytes);
                let _ = fs::remove_file(&full_path);
                log::info!("Quick Share imported {added} calendar event(s) from {fname}");
                let _ = event_tx.send(QuickShareEvent::CalendarUpdated { added, events });
            }
            continue;
        }

        // Convert photo to 2x-display JPEG and delete the oversized original.
        set_conv(
            conv_slot,
            &fname,
            match ext.as_str() {
                "heic" | "heif" | "hif" => "Decoding HEIC photo...",
                "avif" => "Decoding AVIF photo...",
                "dng" | "arw" | "cr2" | "nef" | "orf" | "raf" | "rw2" => "Extracting RAW photo...",
                _ => "Decoding photo...",
            },
            0.20,
            idx + 1,
            total,
        );

        match convert_photo_to_2x_jpeg(&full_path, base_dir, |step, prog| {
            set_conv(conv_slot, &fname, step, prog, idx + 1, total);
        }) {
            Ok(out_path) => {
                log::info!("Quick Share optimized {} -> {}", fname, out_path.display());
                let _ = event_tx.send(QuickShareEvent::PhotoReceived(out_path));
            }
            Err(err) => {
                log::warn!("Quick Share conversion failed for {fname}: {err}");
                let _ = event_tx.send(QuickShareEvent::PhotoReceived(full_path));
            }
        }
    }
}

fn set_conv(
    slot: &Arc<Mutex<Option<ConversionStatus>>>,
    fname: &str,
    step: &str,
    progress: f32,
    index: usize,
    total: usize,
) {
    if let Ok(mut g) = slot.lock() {
        *g = Some(ConversionStatus {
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

    // Remove the oversized original so the frame's storage stays lean.
    if out_path != src_path {
        let _ = fs::remove_file(src_path);
    }
    on_progress("Ready!", 1.0);
    Ok(out_path)
}
