// Rust guideline compliant 2026-02-21

//! Embedded zero-dependency LAN HTTP server with one-time 7-digit PIN pairing,
//! signed per-user token authentication, interactive 2112x1188 (+10% pan) photo cropper,
//! instant calendar event management, and `.ics` import/share target.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use crate::time::Instant;

use image::imageops::FilterType;
use rand::Rng;
use serde::Deserialize;

use crate::config::AuthorizedUser;
use crate::widgets::{UpcomingItem, WidgetFeed};

/// Target upload width: 1920 + 10% for smooth Ken Burns panning.
const UPLOAD_TARGET_W: u32 = 2112;

/// Target upload height: 1080 + 10% for smooth Ken Burns panning.
const UPLOAD_TARGET_H: u32 = 1188;

/// Maximum accepted HTTP request body size (24 MiB).
const MAX_BODY_BYTES: usize = 24 * 1024 * 1024;

/// How long a requested 7-digit pairing PIN remains valid on screen.
const PAIR_PIN_TTL: Duration = Duration::from_secs(120);

/// Active on-screen 7-digit pairing request awaiting user entry on the phone.
#[derive(Debug, Clone)]
pub struct PendingPair {
    /// Alias name submitted by the requesting browser.
    pub alias: String,
    /// One-time 7-digit numeric PIN shown on the picture frame.
    pub pin: String,
    /// Expiration timestamp.
    pub expires_at: Instant,
}

/// Events pushed from the web server thread to the main UI/slideshow loop.
#[derive(Debug, Clone)]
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

/// Shared runtime configuration and auth state for the web server.
struct WebShared {
    photo_dir: String,
    password: String,
    users: Vec<AuthorizedUser>,
    pending_pair: Option<PendingPair>,
    gdrive_urls: Vec<String>,
    gdrive_status: crate::gdrive::GDriveStatus,
}

/// Handle to the background LAN web server.
pub struct WebServer {
    enabled: Arc<AtomicBool>,
    shared: Arc<Mutex<WebShared>>,
    rx: Receiver<WebEvent>,
}

impl WebServer {
    /// Starts the background HTTP listener on `0.0.0.0:<port>`.
    pub fn start(
        enabled: bool,
        port: u16,
        photo_dir: String,
        password: String,
        users: Vec<AuthorizedUser>,
    ) -> Self {
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let shared = Arc::new(Mutex::new(WebShared {
            photo_dir,
            password,
            users,
            pending_pair: None,
            gdrive_urls: Vec::new(),
            gdrive_status: crate::gdrive::GDriveStatus::default(),
        }));
        let (tx, rx) = mpsc::channel();

        let en = Arc::clone(&enabled_flag);
        let sh = Arc::clone(&shared);
        let _ = thread::Builder::new()
            .name("frame-webserver".to_owned())
            .spawn(move || server_loop(en, port, sh, tx));

        Self {
            enabled: enabled_flag,
            shared,
            rx,
        }
    }

    /// Updates enabled state, photo directory, password, and authorized users dynamically.
    pub fn update(
        &self,
        enabled: bool,
        photo_dir: &str,
        password: &str,
        users: &[AuthorizedUser],
    ) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if let Ok(mut sh) = self.shared.lock() {
            sh.photo_dir = photo_dir.to_owned();
            sh.password = password.to_owned();
            sh.users = users.to_vec();
        }
    }

    /// Updates the cached Google Drive URLs & live sync status exposed to `/api/gdrive`.
    pub fn update_gdrive(&self, urls: &[String], status: crate::gdrive::GDriveStatus) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.gdrive_urls = urls.to_vec();
            sh.gdrive_status = status;
        }
    }

    /// Returns the currently active 7-digit pairing request (if unexpired) for on-screen display.
    pub fn pending_pair(&self) -> Option<PendingPair> {
        let mut sh = self.shared.lock().ok()?;
        if let Some(ref p) = sh.pending_pair
            && Instant::now() >= p.expires_at {
                sh.pending_pair = None;
            }
        sh.pending_pair.clone()
    }

    /// Dismisses/denies any active 7-digit pairing request.
    pub fn clear_pending_pair(&self) {
        if let Ok(mut sh) = self.shared.lock() {
            sh.pending_pair = None;
        }
    }

    /// Polls for any pending web event without blocking.
    pub fn try_recv(&self) -> Option<WebEvent> {
        self.rx.try_recv().ok()
    }
}

/// Main accept loop (binds only while `enabled` is true).
fn server_loop(
    enabled: Arc<AtomicBool>,
    port: u16,
    shared: Arc<Mutex<WebShared>>,
    tx: Sender<WebEvent>,
) {
    let mut listener: Option<TcpListener> = None;

    loop {
        if !enabled.load(Ordering::Relaxed) {
            if listener.take().is_some() {
                log::info!("Web portal stopped");
            }
            thread::sleep(Duration::from_millis(400));
            continue;
        }

        if listener.is_none() {
            match TcpListener::bind(("0.0.0.0", port)) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    log::info!("Web portal listening on 0.0.0.0:{port}");
                    listener = Some(l);
                }
                Err(e) => {
                    log::warn!("Web portal bind :{port} failed: {e}");
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }

        if let Some(ref l) = listener {
            match l.accept() {
                Ok((stream, addr)) => {
                    log::info!("Web portal TCP accept from {addr}");
                    let sh = Arc::clone(&shared);
                    let tx_clone = tx.clone();
                    let _ = thread::Builder::new()
                        .name("web-req".to_owned())
                        .spawn(move || handle_client(stream, sh, tx_clone));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(30));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

/// Computes a deterministic 64-bit FNV-1a hex signature over `token:method:path:ts`.
///
/// Works over plain HTTP LAN in all mobile browsers (unlike `crypto.subtle` which requires HTTPS).
fn sign_request(token: &str, method: &str, path: &str, ts: &str) -> String {
    let msg = format!("{token}:{method}:{path}:{ts}");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in msg.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Parses and serves a single HTTP/1.1 request.
fn handle_client(mut stream: TcpStream, shared: Arc<Mutex<WebShared>>, tx: Sender<WebEvent>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let path_clean = path.split('?').next().unwrap_or(path);
    let query_token = query_param(path, "token")
        .or_else(|| query_param(path, "authtoken"))
        .unwrap_or_default();
    log::info!(
        "Web portal req: {} {} from {:?}",
        method,
        path_clean,
        stream.peer_addr().ok()
    );

    let mut content_len: usize = 0;
    let mut pass_hdr = String::new();
    let mut token_hdr = String::new();
    let mut sig_hdr = String::new();
    let mut ts_hdr = String::new();
    let mut content_type = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match kl.as_str() {
                "content-length" => content_len = val.parse().unwrap_or(0),
                "x-frame-pass" => pass_hdr = val.to_owned(),
                "x-frame-token" => token_hdr = val.to_owned(),
                "x-frame-sig" => sig_hdr = val.to_owned(),
                "x-frame-ts" => ts_hdr = val.to_owned(),
                "content-type" => content_type = val.to_owned(),
                _ => {}
            }
        }
    }

    if method == "OPTIONS" {
        send_response(&mut stream, "204 No Content", "text/plain", b"");
        return;
    }

    if content_len > MAX_BODY_BYTES {
        send_response(&mut stream, "413 Payload Too Large", "text/plain", b"File too large");
        return;
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }

    // Public routes: UI HTML, HEAD health check, PWA manifest, and pairing endpoints.
    if (method == "GET" || method == "HEAD") && (path_clean == "/" || path_clean == "/index.html") {
        let payload = if method == "HEAD" {
            &[][..]
        } else {
            INDEX_HTML.as_bytes()
        };
        send_response_len(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            INDEX_HTML.len(),
            payload,
        );
        return;
    }
    if method == "GET" && path_clean == "/manifest.json" {
        send_response(
            &mut stream,
            "200 OK",
            "application/manifest+json",
            MANIFEST_JSON.as_bytes(),
        );
        return;
    }

    // Pairing Step 1: Request a one-time 7-digit PIN to appear on the Picture Frame screen.
    if method == "POST" && path_clean == "/api/pair/request" {
        #[derive(Deserialize)]
        struct PairReq {
            alias: String,
        }
        let alias = serde_json::from_slice::<PairReq>(&body)
            .map(|r| r.alias.trim().chars().take(32).collect::<String>())
            .unwrap_or_default();
        let alias = if alias.is_empty() {
            "Phone".to_owned()
        } else {
            alias
        };
        let pin_num: u32 = rand::thread_rng().gen_range(1_000_000..=9_999_999);
        let pin = format!("{pin_num:07}");
        if let Ok(mut sh) = shared.lock() {
            sh.pending_pair = Some(PendingPair {
                alias: alias.clone(),
                pin: pin.clone(),
                expires_at: Instant::now() + PAIR_PIN_TTL,
            });
        }
        log::info!("Pairing PIN requested by '{alias}' -> showing 7-digit PIN on frame");
        let resp = format!(r#"{{"ok":true,"alias":{}}}"#, serde_json::to_string(&alias).unwrap_or_default());
        send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        return;
    }

    // Pairing Step 2: Verify the 7-digit PIN and issue a persistent signing token.
    if method == "POST" && path_clean == "/api/pair/verify" {
        #[derive(Deserialize)]
        struct PairVerify {
            alias: String,
            pin: String,
        }
        let Ok(req) = serde_json::from_slice::<PairVerify>(&body) else {
            send_response(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false,"error":"Invalid request"}"#);
            return;
        };
        let clean_pin: String = req.pin.chars().filter(char::is_ascii_digit).collect();
        let mut issued: Option<(String, String, Vec<AuthorizedUser>)> = None;
        if let Ok(mut sh) = shared.lock() {
            let valid = sh.pending_pair.as_ref().is_some_and(|p| {
                Instant::now() < p.expires_at && p.pin == clean_pin
            });
            if valid {
                let alias = if !req.alias.trim().is_empty() {
                    req.alias.trim().chars().take(32).collect::<String>()
                } else {
                    sh.pending_pair
                        .as_ref()
                        .map(|p| p.alias.clone())
                        .unwrap_or_else(|| "User".to_owned())
                };
                sh.pending_pair = None;
                let mut rng = rand::thread_rng();
                let hi: u64 = rng.r#gen();
                let lo: u64 = rng.r#gen();
                let token = format!("{hi:016x}{lo:016x}");
                sh.users.retain(|u| !u.alias.eq_ignore_ascii_case(&alias));
                sh.users.push(AuthorizedUser {
                    alias: alias.clone(),
                    token: token.clone(),
                });
                issued = Some((alias, token, sh.users.clone()));
            }
        }
        if let Some((alias, token, users)) = issued {
            let _ = tx.send(WebEvent::UsersChanged(users));
            log::info!("Paired authorized user '{alias}'");
            let resp = format!(
                r#"{{"ok":true,"alias":{},"token":"{token}"}}"#,
                serde_json::to_string(&alias).unwrap_or_default()
            );
            send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        } else {
            send_response(
                &mut stream,
                "401 Unauthorized",
                "application/json",
                br#"{"ok":false,"error":"Invalid or expired 7-digit PIN"}"#,
            );
        }
        return;
    }

    // Check authentication: valid signed user token OR optional static password.
    let (photo_dir, required_pass, authed_alias) = {
        let sh = shared.lock().unwrap();
        let mut matched_alias: Option<String> = None;
        if !token_hdr.is_empty()
            && let Some(user) = sh.users.iter().find(|u| u.token == token_hdr) {
                let expected = sign_request(&user.token, method, path_clean, &ts_hdr);
                if sig_hdr.eq_ignore_ascii_case(&expected) {
                    matched_alias = Some(user.alias.clone());
                }
            }
        if matched_alias.is_none() && !sh.password.is_empty() && pass_hdr == sh.password {
            matched_alias = Some("PIN User".to_owned());
        }
        // Allow simple `?token=` authentication on `/api/ios-share` for Apple Shortcuts.
        if matched_alias.is_none() && path_clean == "/api/ios-share" && !query_token.is_empty() {
            if let Some(user) = sh.users.iter().find(|u| u.token == query_token) {
                matched_alias = Some(user.alias.clone());
            } else if !sh.password.is_empty() && query_token == sh.password {
                matched_alias = Some("iOS Shortcut".to_owned());
            }
        }
        (sh.photo_dir.clone(), sh.password.clone(), matched_alias)
    };

    if method == "GET" && path_clean == "/api/me" {
        if let Some(alias) = authed_alias {
            let resp = format!(
                r#"{{"ok":true,"alias":{}}}"#,
                serde_json::to_string(&alias).unwrap_or_default()
            );
            send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        } else {
            let resp = format!(
                r#"{{"ok":false,"has_password":{}}}"#,
                !required_pass.is_empty()
            );
            send_response(&mut stream, "401 Unauthorized", "application/json", resp.as_bytes());
        }
        return;
    }

    // Enforce signed-token auth on all protected `/api/*` endpoints (except multipart PWA share).
    if path_clean != "/api/share" && authed_alias.is_none() {
        send_response(
            &mut stream,
            "401 Unauthorized",
            "application/json",
            br#"{"error":"Unauthorized - request access on the frame"}"#,
        );
        return;
    }

    match (method, path_clean) {
        ("GET", "/api/ios-share") => {
            send_response(
                &mut stream,
                "200 OK",
                "text/plain; charset=utf-8",
                b"Connected to PictureFrame! Ready to receive Photos, PDFs, Notes & Calendar events.",
            );
        }
        ("POST", "/api/ios-share") => {
            let payload = if content_type.contains("multipart/form-data") {
                extract_multipart_file(&body, &content_type).unwrap_or(&body)
            } else {
                &body
            };
            if payload.is_empty() {
                send_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    b"Empty share payload",
                );
                return;
            }
            // Check if a shared text/URL payload contains a YouTube link -> launch NewPipe!
            if let Ok(txt) = std::str::from_utf8(payload)
                && let Some(yt_url) = crate::docs::extract_youtube_url(txt)
            {
                let _ = tx.send(WebEvent::OpenYouTube(yt_url));
                send_response(
                    &mut stream,
                    "200 OK",
                    "text/plain; charset=utf-8",
                    b"Opening YouTube in NewPipe!",
                );
                return;
            }
            if is_ics_payload(payload) {
                let (added, upcoming) = import_ics_into_feed(&photo_dir, payload);
                if added > 0 {
                    let _ = tx.send(WebEvent::UpdateEvents(upcoming));
                }
                let msg = format!("Added {added} calendar event(s) to PictureFrame!");
                send_response(&mut stream, "200 OK", "text/plain; charset=utf-8", msg.as_bytes());
                return;
            }
            if crate::docs::is_pdf_bytes(payload) {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let fname = format!("iPhone_{ts}.pdf");
                match crate::docs::save_doc_bytes(&photo_dir, &fname, payload, crate::docs::DocKind::Pdf) {
                    Ok(doc) => {
                        let _ = tx.send(WebEvent::ShowDocument(doc));
                        send_response(
                            &mut stream,
                            "200 OK",
                            "text/plain; charset=utf-8",
                            b"PDF opened on PictureFrame!",
                        );
                    }
                    Err(e) => {
                        let msg = format!("Failed to save PDF: {e}");
                        send_response(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", msg.as_bytes());
                    }
                }
                return;
            }
            // Try decoding as a photo (JPEG, PNG, WebP, HEIC, Motion Photo) first.
            if let Ok(saved_path) = save_uploaded_photo(&photo_dir, payload, true) {
                let _ = tx.send(WebEvent::ShowPhoto(saved_path));
                send_response(
                    &mut stream,
                    "200 OK",
                    "text/plain; charset=utf-8",
                    b"Photo shown on PictureFrame!",
                );
                return;
            }
            // Otherwise if it's valid UTF-8 text (e.g. shared Note or text file), open in Text Viewer.
            if content_type.starts_with("text/") || std::str::from_utf8(payload).is_ok() {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let fname = format!("iPhone_{ts}.txt");
                match crate::docs::save_doc_bytes(&photo_dir, &fname, payload, crate::docs::DocKind::Text) {
                    Ok(doc) => {
                        let _ = tx.send(WebEvent::ShowDocument(doc));
                        send_response(
                            &mut stream,
                            "200 OK",
                            "text/plain; charset=utf-8",
                            b"Note opened on PictureFrame!",
                        );
                    }
                    Err(e) => {
                        let msg = format!("Failed to save note: {e}");
                        send_response(&mut stream, "400 Bad Request", "text/plain; charset=utf-8", msg.as_bytes());
                    }
                }
                return;
            }
            send_response(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                b"Unsupported file type",
            );
        }
        ("POST", "/api/upload") => match save_uploaded_photo(&photo_dir, &body, false) {
            Ok(saved_path) => {
                let _ = tx.send(WebEvent::ShowPhoto(saved_path.clone()));
                let name = saved_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("photo.jpg");
                let resp = format!(r#"{{"ok":true,"file":"{name}"}}"#);
                send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
            }
            Err(e) => {
                let resp = format!(r#"{{"ok":false,"error":"{e}"}}"#);
                send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    resp.as_bytes(),
                );
            }
        },
        ("POST", "/api/raw-upload") | ("POST", "/api/share") => {
            let payload = if content_type.contains("multipart/form-data") {
                extract_multipart_file(&body, &content_type).unwrap_or(&body)
            } else {
                &body
            };
            // Check if a shared text/URL payload contains a YouTube link -> launch NewPipe!
            if let Ok(txt) = std::str::from_utf8(payload)
                && let Some(yt_url) = crate::docs::extract_youtube_url(txt)
            {
                let _ = tx.send(WebEvent::OpenYouTube(yt_url));
                send_response(
                    &mut stream,
                    "200 OK",
                    "text/plain; charset=utf-8",
                    b"Opening YouTube in NewPipe!",
                );
                return;
            }
            if is_ics_payload(payload) {
                let (added, upcoming) = import_ics_into_feed(&photo_dir, payload);
                if added > 0 {
                    let _ = tx.send(WebEvent::UpdateEvents(upcoming));
                }
                if path_clean == "/api/share" {
                    send_redirect(&mut stream, "/?shared_ics=1");
                } else {
                    let resp = format!(r#"{{"ok":true,"imported":{added}}}"#);
                    send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
                }
                return;
            }
            if crate::docs::is_pdf_bytes(payload) || content_type.contains("text/plain") {
                let kind = if crate::docs::is_pdf_bytes(payload) {
                    crate::docs::DocKind::Pdf
                } else {
                    crate::docs::DocKind::Text
                };
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let fname = if kind == crate::docs::DocKind::Pdf {
                    format!("Shared_{ts}.pdf")
                } else {
                    format!("Note_{ts}.txt")
                };
                if let Ok(doc) = crate::docs::save_doc_bytes(&photo_dir, &fname, payload, kind) {
                    let _ = tx.send(WebEvent::ShowDocument(doc));
                }
                if path_clean == "/api/share" {
                    send_redirect(&mut stream, "/?shared=1");
                } else {
                    send_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
                }
                return;
            }
            match save_uploaded_photo(&photo_dir, payload, true) {
                Ok(saved_path) => {
                    let _ = tx.send(WebEvent::ShowPhoto(saved_path.clone()));
                    if path_clean == "/api/share" {
                        send_redirect(&mut stream, "/?shared=1");
                    } else {
                        let name = saved_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("photo.jpg");
                        let resp = format!(r#"{{"ok":true,"file":"{name}"}}"#);
                        send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
                    }
                }
                Err(e) => {
                    let resp = format!(r#"{{"ok":false,"error":"{e}"}}"#);
                    send_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        resp.as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/ics") => {
            let (added, upcoming) = import_ics_into_feed(&photo_dir, &body);
            if added > 0 {
                let _ = tx.send(WebEvent::UpdateEvents(upcoming.clone()));
            }
            let list_json = serde_json::to_string(&upcoming).unwrap_or_else(|_| "[]".to_owned());
            let resp = format!(r#"{{"ok":true,"imported":{added},"events":{list_json}}}"#);
            send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        }
        ("GET", "/api/events") => {
            let feed = load_feed(&photo_dir);
            let json = serde_json::to_string(&feed.upcoming).unwrap_or_else(|_| "[]".to_owned());
            send_response(&mut stream, "200 OK", "application/json", json.as_bytes());
        }
        ("POST", "/api/events") => {
            #[derive(Deserialize)]
            struct NewEvent {
                when: String,
                title: String,
                #[serde(default)]
                subtitle: String,
                #[serde(default)]
                badge: String,
            }
            match serde_json::from_slice::<NewEvent>(&body) {
                Ok(ev) if !ev.title.trim().is_empty() => {
                    let mut feed = load_feed(&photo_dir);
                    if is_default_placeholders(&feed.upcoming) {
                        feed.upcoming.clear();
                    }
                    feed.upcoming.insert(
                        0,
                        UpcomingItem {
                            when: ev.when.trim().to_owned(),
                            title: ev.title.trim().to_owned(),
                            subtitle: ev.subtitle.trim().to_owned(),
                            badge: if ev.badge.is_empty() {
                                "calendar".to_owned()
                            } else {
                                ev.badge
                            },
                        },
                    );
                    if feed.upcoming.len() > 30 {
                        feed.upcoming.truncate(30);
                    }
                    save_feed(&photo_dir, &feed);
                    let _ = tx.send(WebEvent::UpdateEvents(feed.upcoming.clone()));
                    let json = serde_json::to_string(&feed.upcoming).unwrap_or_else(|_| "[]".to_owned());
                    send_response(&mut stream, "200 OK", "application/json", json.as_bytes());
                }
                _ => send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"Invalid event JSON"}"#,
                ),
            }
        }
        ("POST", "/api/events/update") => {
            #[derive(Deserialize)]
            struct UpdateEv {
                index: usize,
                when: String,
                title: String,
                #[serde(default)]
                subtitle: String,
                #[serde(default)]
                badge: String,
            }
            match serde_json::from_slice::<UpdateEv>(&body) {
                Ok(ev) if !ev.title.trim().is_empty() => {
                    let mut feed = load_feed(&photo_dir);
                    if ev.index < feed.upcoming.len() {
                        feed.upcoming[ev.index] = UpcomingItem {
                            when: ev.when.trim().to_owned(),
                            title: ev.title.trim().to_owned(),
                            subtitle: ev.subtitle.trim().to_owned(),
                            badge: if ev.badge.trim().is_empty() {
                                "calendar".to_owned()
                            } else {
                                ev.badge.trim().to_owned()
                            },
                        };
                        save_feed(&photo_dir, &feed);
                        let _ = tx.send(WebEvent::UpdateEvents(feed.upcoming.clone()));
                    }
                    let json = serde_json::to_string(&feed.upcoming).unwrap_or_else(|_| "[]".to_owned());
                    send_response(&mut stream, "200 OK", "application/json", json.as_bytes());
                }
                _ => send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"Invalid update JSON"}"#,
                ),
            }
        }
        ("POST", "/api/events/delete") => {
            #[derive(Deserialize)]
            struct DelReq {
                index: usize,
            }
            if let Ok(req) = serde_json::from_slice::<DelReq>(&body) {
                let mut feed = load_feed(&photo_dir);
                if req.index < feed.upcoming.len() {
                    feed.upcoming.remove(req.index);
                    save_feed(&photo_dir, &feed);
                    let _ = tx.send(WebEvent::UpdateEvents(feed.upcoming.clone()));
                }
                let json = serde_json::to_string(&feed.upcoming).unwrap_or_else(|_| "[]".to_owned());
                send_response(&mut stream, "200 OK", "application/json", json.as_bytes());
            } else {
                send_response(&mut stream, "400 Bad Request", "text/plain", b"Bad index");
            }
        }
        ("DELETE", p) if p.starts_with("/api/events/") => {
            let idx_str = p.trim_start_matches("/api/events/");
            if let Ok(idx) = idx_str.parse::<usize>() {
                let mut feed = load_feed(&photo_dir);
                if idx < feed.upcoming.len() {
                    feed.upcoming.remove(idx);
                    save_feed(&photo_dir, &feed);
                    let _ = tx.send(WebEvent::UpdateEvents(feed.upcoming.clone()));
                }
                let json = serde_json::to_string(&feed.upcoming).unwrap_or_else(|_| "[]".to_owned());
                send_response(&mut stream, "200 OK", "application/json", json.as_bytes());
            } else {
                send_response(&mut stream, "400 Bad Request", "text/plain", b"Bad index");
            }
        }
        ("GET", "/api/gdrive") => {
            let (urls, status) = {
                let sh = shared.lock().unwrap();
                (sh.gdrive_urls.clone(), sh.gdrive_status.clone())
            };
            let resp = format!(
                r#"{{"urls":{},"status":{}}}"#,
                serde_json::to_string(&urls).unwrap_or_else(|_| "[]".to_owned()),
                serde_json::to_string(&status).unwrap_or_else(|_| "{}".to_owned())
            );
            send_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        }
        ("POST", "/api/gdrive") | ("POST", "/api/gdrive/add") => {
            #[derive(Deserialize)]
            struct DriveReq {
                url: String,
            }
            if let Ok(req) = serde_json::from_slice::<DriveReq>(&body) {
                let clean = req.url.trim().to_owned();
                if !clean.is_empty() {
                    if let Ok(mut sh) = shared.lock()
                        && !sh.gdrive_urls.iter().any(|u| u.trim() == clean)
                    {
                        sh.gdrive_urls.push(clean.clone());
                    }
                    let _ = tx.send(WebEvent::AddGDriveUrl(clean));
                }
                send_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
            } else {
                send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"ok":false,"error":"Invalid JSON"}"#,
                );
            }
        }
        ("POST", "/api/gdrive/delete") => {
            #[derive(Deserialize)]
            struct DelDriveReq {
                index: usize,
            }
            if let Ok(req) = serde_json::from_slice::<DelDriveReq>(&body) {
                if let Ok(mut sh) = shared.lock()
                    && req.index < sh.gdrive_urls.len()
                {
                    sh.gdrive_urls.remove(req.index);
                }
                let _ = tx.send(WebEvent::RemoveGDriveUrl(req.index));
                send_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
            } else {
                send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"ok":false,"error":"Bad index"}"#,
                );
            }
        }
        ("POST", "/api/gdrive/test") => {
            let _ = tx.send(WebEvent::TriggerGDriveSync);
            send_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
        }
        _ => send_response(&mut stream, "404 Not Found", "text/plain", b"Not Found"),
    }
}

/// Checks whether raw uploaded bytes are an iCalendar (`.ics`) file.
pub(crate) fn is_ics_payload(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    head.contains("BEGIN:VCALENDAR") || head.contains("BEGIN:VEVENT")
}

/// Parses `BEGIN:VEVENT` entries from an `.ics` payload and inserts them into `widgets.json`.
pub(crate) fn import_ics_into_feed(photo_dir: &str, bytes: &[u8]) -> (usize, Vec<UpcomingItem>) {
    let raw = String::from_utf8_lossy(bytes);
    let unfolded = raw.replace("\r\n ", "").replace("\n ", "");
    let mut parsed: Vec<UpcomingItem> = Vec::new();
    let mut in_event = false;
    let mut summary = String::new();
    let mut dtstart = String::new();
    let mut location = String::new();

    for line in unfolded.lines() {
        let l = line.trim();
        if l.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            summary.clear();
            dtstart.clear();
            location.clear();
        } else if l.eq_ignore_ascii_case("END:VEVENT") && in_event {
            in_event = false;
            if !summary.is_empty() {
                parsed.push(UpcomingItem {
                    when: format_ics_dt(&dtstart),
                    title: summary.clone(),
                    subtitle: location.clone(),
                    badge: "calendar".to_owned(),
                });
            }
        } else if in_event
            && let Some((k, v)) = l.split_once(':') {
                let key = k.split(';').next().unwrap_or("").to_ascii_uppercase();
                let val = v
                    .replace("\\n", " ")
                    .replace("\\,", ",")
                    .replace("\\;", ";")
                    .trim()
                    .to_owned();
                match key.as_str() {
                    "SUMMARY" => summary = val,
                    "DTSTART" => dtstart = val,
                    "LOCATION" if location.is_empty() => location = val,
                    "DESCRIPTION" if location.is_empty() => {
                        location = val.chars().take(60).collect();
                    }
                    _ => {}
                }
            }
    }

    let mut feed = load_feed(photo_dir);
    if parsed.is_empty() {
        return (0, feed.upcoming);
    }

    let count = parsed.len();
    if is_default_placeholders(&feed.upcoming) {
        feed.upcoming.clear();
    }
    for item in parsed.into_iter().rev() {
        feed.upcoming.insert(0, item);
    }
    if feed.upcoming.len() > 6 {
        feed.upcoming.truncate(6);
    }
    save_feed(photo_dir, &feed);
    log::info!("Imported {count} calendar event(s) from .ics");
    (count, feed.upcoming)
}

/// Formats an iCalendar `DTSTART` like `20261215T183000Z` into `"Dec 15 • 6:30 pm"`.
fn format_ics_dt(raw: &str) -> String {
    if raw.len() < 8 {
        return "Upcoming".to_owned();
    }
    let m: usize = raw[4..6].parse().unwrap_or(1);
    let d: u32 = raw[6..8].parse().unwrap_or(1);
    let mon = [
        "", "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .get(m)
    .copied()
    .unwrap_or("");
    if raw.len() >= 13 && raw.as_bytes()[8] == b'T' {
        let h24: u32 = raw[9..11].parse().unwrap_or(0);
        let min: u32 = raw[11..13].parse().unwrap_or(0);
        let ampm = if h24 >= 12 { "pm" } else { "am" };
        let h12 = match h24 % 12 {
            0 => 12,
            h => h,
        };
        format!("{mon} {d} • {h12}:{min:02} {ampm}")
    } else {
        format!("{mon} {d}")
    }
}

/// Saves uploaded JPEG/PNG bytes to `<photo_dir>/upload_<ts>.jpg`, optionally auto-resizing to 2112x1188.
fn save_uploaded_photo(photo_dir: &str, bytes: &[u8], auto_fit: bool) -> Result<PathBuf, String> {
    if bytes.len() < 128 {
        return Err("Empty image payload".to_owned());
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let out_path = Path::new(photo_dir).join(format!("upload_{ts}.jpg"));
    if auto_fit {
        let img = image::load_from_memory(bytes).map_err(|e| format!("Decode failed: {e}"))?;
        let fitted = img.resize_to_fill(UPLOAD_TARGET_W, UPLOAD_TARGET_H, FilterType::Triangle);
        fitted
            .to_rgb8()
            .save(&out_path)
            .map_err(|e| format!("Save failed: {e}"))?;
    } else {
        image::guess_format(bytes).map_err(|e| format!("Invalid image: {e}"))?;
        fs::write(&out_path, bytes).map_err(|e| format!("Write failed: {e}"))?;
    }
    if let Some(mp4_bytes) = crate::motion_photo::extract_motion_photo_mp4(bytes) {
        let mp4_path = crate::motion_photo::companion_mp4_path(&out_path);
        if fs::write(&mp4_path, mp4_bytes).is_ok() {
            log::info!(
                "Web upload extracted Motion Photo clip ({} KB) -> {}",
                mp4_bytes.len() / 1024,
                mp4_path.display()
            );
        }
    }
    log::info!("Web upload saved: {}", out_path.display());
    Ok(out_path)
}

/// Extracts the first binary file part from a `multipart/form-data` body.
fn extract_multipart_file<'a>(body: &'a [u8], content_type: &str) -> Option<&'a [u8]> {
    let boundary = content_type
        .split("boundary=")
        .nth(1)?
        .split(';')
        .next()?
        .trim()
        .trim_matches('"');
    let delim = format!("--{boundary}").into_bytes();
    let start_pos = find_subslice(body, &delim)?;
    let after_delim = &body[start_pos + delim.len()..];
    let hdr_end = find_subslice(after_delim, b"\r\n\r\n")?;
    let data = &after_delim[hdr_end + 4..];
    let end_pos = find_subslice(data, &delim).unwrap_or(data.len());
    let trimmed = data[..end_pos]
        .strip_suffix(b"\r\n")
        .unwrap_or(&data[..end_pos]);
    Some(trimmed)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn load_feed(photo_dir: &str) -> WidgetFeed {
    let path = Path::new(photo_dir).join("widgets.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<WidgetFeed>(&s).ok())
        .unwrap_or_default()
}

fn save_feed(photo_dir: &str, feed: &WidgetFeed) {
    let path = Path::new(photo_dir).join("widgets.json");
    if let Ok(json) = serde_json::to_string_pretty(feed) {
        let _ = fs::write(path, json);
    }
}

fn is_default_placeholders(items: &[UpcomingItem]) -> bool {
    items
        .first()
        .is_some_and(|i| i.title == "NOAA / weather.gov")
}

fn send_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    send_response_len(stream, status, content_type, body.len(), body);
}

fn send_response_len(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    len: usize,
    body: &[u8],
) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, X-Frame-Pass, X-Frame-Token, X-Frame-Sig, X-Frame-Ts\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n"
    );
    let _ = stream.write_all(header.as_bytes());
    if !body.is_empty() {
        let _ = stream.write_all(body);
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn send_redirect(stream: &mut TcpStream, location: &str) {
    let header = format!(
        "HTTP/1.1 303 See Other\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

/// PWA Web Manifest supporting native Android/Samsung Share Sheet for BOTH photos and `.ics` invites.
const MANIFEST_JSON: &str = r##"{
  "name": "Picture Frame",
  "short_name": "Frame",
  "start_url": "/",
  "display": "standalone",
  "background_color": "#0d1017",
  "theme_color": "#0d1017",
  "share_target": {
    "action": "/api/share",
    "method": "POST",
    "enctype": "multipart/form-data",
    "params": {
      "files": [
        { "name": "file", "accept": ["image/*", "text/calendar", ".ics"] }
      ]
    }
  }
}"##;

/// Polished mobile-first Web Portal with 7-digit PIN pairing + signed token auth,
/// interactive Fill/Fit/Rotate framing picker (2112x1188 +10% pan), and instant Calendar/.ics UI.
const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<link rel="manifest" href="/manifest.json">
<title>Picture Frame</title>
<style>
  :root {
    --bg:#0b0e14; --surface:#151922; --surface2:#1e2430; --border:#2a3140;
    --accent:#3b82f6; --accent2:#2563eb; --danger:#dc2626; --fg:#f1f5f9; --muted:#94a3b8;
  }
  * { box-sizing:border-box; -webkit-tap-highlight-color:transparent; }
  body { margin:0; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; background:var(--bg); color:var(--fg); min-height:100vh; }
  .wrap { max-width:520px; margin:0 auto; padding:18px 16px 40px; }
  header { display:flex; align-items:center; justify-content:space-between; margin-bottom:16px; }
  header h1 { font-size:20px; font-weight:700; margin:0; letter-spacing:-0.02em; }
  .pill { font-size:11px; color:var(--muted); background:var(--surface2); padding:4px 10px; border-radius:99px; border:1px solid var(--border); }
  .tabs { display:grid; grid-template-columns:1fr 1fr 1fr; gap:6px; background:var(--surface); padding:5px; border-radius:14px; border:1px solid var(--border); margin-bottom:16px; }
  .tab { padding:10px; border:0; border-radius:10px; background:transparent; color:var(--muted); font-size:14px; font-weight:600; cursor:pointer; }
  .tab.active { background:var(--accent); color:#fff; }
  .card { background:var(--surface); border:1px solid var(--border); border-radius:16px; padding:16px; margin-bottom:14px; }
  .drop { display:flex; flex-direction:column; align-items:center; justify-content:center; gap:6px; padding:26px 16px; border:1.5px dashed #3b465c; border-radius:14px; background:var(--surface2); cursor:pointer; text-align:center; }
  .drop strong { font-size:15px; }
  .drop span { font-size:12px; color:var(--muted); }
  .hidden { display:none !important; }
  #cropWrap { position:relative; width:100%; aspect-ratio:16/9; background:#000; border-radius:12px; overflow:hidden; touch-action:none; margin-top:12px; border:1px solid var(--border); }
  #cropCanvas { width:100%; height:100%; display:block; }
  .safeGuide { position:absolute; inset:4.54%; border:1.5px dashed rgba(255,255,255,.55); pointer-events:none; border-radius:4px; }
  .seg { display:grid; grid-template-columns:repeat(4,1fr); gap:6px; margin-top:12px; }
  .seg button { padding:8px 6px; border:1px solid var(--border); border-radius:10px; background:var(--surface2); color:var(--muted); font-size:12px; font-weight:600; cursor:pointer; }
  .seg button.active { background:var(--accent); border-color:var(--accent); color:#fff; }
  .row { display:flex; align-items:center; justify-content:space-between; gap:10px; margin-top:12px; }
  .row label { font-size:13px; color:var(--muted); margin:0; }
  input[type=range] { flex:1; accent-color:var(--accent); }
  .field { margin-bottom:12px; }
  .field label { display:block; font-size:12px; font-weight:600; color:var(--muted); margin-bottom:5px; text-transform:uppercase; letter-spacing:.04em; }
  .field input { width:100%; padding:11px 12px; border-radius:10px; border:1px solid var(--border); background:var(--surface2); color:var(--fg); font-size:15px; outline:none; }
  .field input:focus { border-color:var(--accent); }
  .grid2 { display:grid; grid-template-columns:1fr 1fr; gap:10px; }
  .badges { display:grid; grid-template-columns:repeat(4,1fr); gap:7px; }
  .badgeBtn { padding:8px 4px; border:1px solid var(--border); border-radius:10px; background:var(--surface2); color:var(--fg); font-size:12px; cursor:pointer; display:flex; flex-direction:column; align-items:center; gap:2px; }
  .badgeBtn span { font-size:18px; }
  .badgeBtn.active { border-color:var(--accent); background:rgba(59,130,246,.22); }
  .btn { width:100%; padding:13px; border:0; border-radius:12px; background:var(--accent); color:#fff; font-size:15px; font-weight:600; cursor:pointer; margin-top:8px; }
  .btn:active { background:var(--accent2); }
  .btn.ghost { background:var(--surface2); border:1px solid var(--border); color:var(--fg); }
  .btn.success { background:#059669; }
  .status { font-size:13px; margin-top:10px; min-height:18px; color:#7dd3fc; text-align:center; }
  .calHead { display:flex; align-items:center; justify-content:space-between; margin-bottom:10px; }
  .calHead strong { font-size:16px; }
  .calNav { display:flex; gap:6px; }
  .calNav button { padding:6px 11px; border:1px solid var(--border); border-radius:8px; background:var(--surface2); color:var(--fg); font-size:13px; font-weight:600; cursor:pointer; }
  .calDow { display:grid; grid-template-columns:repeat(7,1fr); text-align:center; font-size:11px; color:var(--muted); margin-bottom:6px; font-weight:600; }
  .calGrid { display:grid; grid-template-columns:repeat(7,1fr); gap:4px; }
  .calDay { position:relative; aspect-ratio:1/1; display:flex; flex-direction:column; align-items:center; justify-content:center; border-radius:10px; border:1px solid transparent; background:var(--surface2); color:var(--fg); font-size:13px; font-weight:600; cursor:pointer; }
  .calDay.out { opacity:.32; }
  .calDay.today { border-color:var(--accent); color:#93c5fd; }
  .calDay.sel { background:var(--accent); color:#fff; border-color:var(--accent); }
  .calDot { width:5px; height:5px; border-radius:50%; background:#34d399; margin-top:2px; }
  .calDay.sel .calDot { background:#fff; }
  .quickRow { display:flex; gap:6px; margin-bottom:12px; flex-wrap:wrap; }
  .quickBtn { padding:6px 10px; border:1px solid var(--border); border-radius:99px; background:var(--surface2); color:#cbd5e1; font-size:12px; font-weight:600; cursor:pointer; }
  .quickBtn.active { border-color:var(--accent); background:rgba(59,130,246,.22); color:#fff; }
  .editBanner { display:flex; align-items:center; justify-content:space-between; padding:8px 12px; border-radius:10px; background:rgba(245,158,11,.16); border:1px solid rgba(245,158,11,.45); color:#fde68a; font-size:13px; font-weight:600; margin-bottom:12px; }
  .ev { display:flex; align-items:center; justify-content:space-between; gap:10px; padding:12px; background:var(--surface2); border:1px solid var(--border); border-radius:14px; margin-bottom:8px; }
  .ev-left { display:flex; align-items:flex-start; gap:10px; min-width:0; }
  .ev-ico { font-size:22px; line-height:1.1; flex-shrink:0; }
  .ev-when { font-size:12px; color:#7dd3fc; font-weight:600; }
  .ev-title { font-size:16px; font-weight:700; margin:2px 0; word-break:break-word; }
  .ev-sub { font-size:12px; color:var(--muted); word-break:break-word; }
  .ev-actions { display:flex; gap:6px; flex-shrink:0; }
  .editBtn { padding:7px 10px; border:0; border-radius:8px; background:rgba(59,130,246,.2); color:#93c5fd; font-size:12px; font-weight:600; cursor:pointer; }
  .delBtn { padding:7px 10px; border:0; border-radius:8px; background:rgba(220,38,38,.18); color:#fca5a5; font-size:12px; font-weight:600; cursor:pointer; }
  .emptyState { text-align:center; padding:22px 12px; color:var(--muted); font-size:13px; }
  .pinInput { font-size:26px !important; letter-spacing:6px; text-align:center; font-weight:700; }
</style>
</head>
<body>
<div class="wrap">
  <header>
    <h1>Picture Frame</h1>
    <span id="userPill" class="pill">Not Paired</span>
  </header>

  <div id="pairBox" class="card hidden">
    <div id="pairStep1">
      <div class="field">
        <label>Your Name / Device Alias</label>
        <input id="aliasInput" placeholder="e.g. Max's Phone" maxlength="32">
      </div>
      <button class="btn" onclick="requestAccess()">Request Access</button>
    </div>
    <div id="pairStep2" class="hidden">
      <div class="field">
        <label>Enter the 7-Digit Code Shown on the Frame</label>
        <input id="pinInput" class="pinInput" type="text" inputmode="numeric" maxlength="8" placeholder="0000000">
      </div>
      <button class="btn" onclick="verifyPin()">Verify &amp; Pair Device</button>
      <button class="btn ghost" onclick="requestAccess()">Get New Code</button>
    </div>
    <div id="pairErr" class="status"></div>
  </div>

  <div id="mainApp" class="hidden">
    <div class="tabs">
      <button id="tPhoto" class="tab active" onclick="showTab('photo')">Photo</button>
      <button id="tEvents" class="tab" onclick="showTab('events')">Calendar</button>
      <button id="tDrive" class="tab" onclick="showTab('drive')">Drive</button>
      <button id="tIos" class="tab" onclick="showTab('ios')">iPhone</button>
    </div>

    <div id="tabPhoto" class="card">
      <input id="fileIn" class="hidden" type="file" accept="image/*">
      <div class="drop" onclick="document.getElementById('fileIn').click()">
        <strong>Tap to Choose Photo</strong>
        <span>Saves to /sdcard/Pictures &amp; shows immediately</span>
      </div>

      <div id="editorBox" class="hidden">
        <div id="cropWrap">
          <canvas id="cropCanvas" width="960" height="540"></canvas>
          <div class="safeGuide"></div>
        </div>
        <div class="seg">
          <button id="mFill" class="active" onclick="setMode('fill')">Fill 16:9</button>
          <button id="mFit" onclick="setMode('fit')">Fit Blur</button>
          <button onclick="centerImg()">Center</button>
          <button onclick="rotateImg()">Rotate 90&deg;</button>
        </div>
        <div class="row">
          <label>Zoom <strong id="zoomVal">100%</strong></label>
          <input id="zoomSlider" type="range" min="100" max="300" value="100">
        </div>
        <button class="btn" onclick="uploadCropped()">Upload &amp; Show on Frame</button>
      </div>
      <div id="uploadStatus" class="status"></div>
    </div>

    <div id="tabEvents" class="hidden">
      <div class="card">
        <div class="calHead">
          <strong id="calMonthLbl">Calendar</strong>
          <div class="calNav">
            <button onclick="shiftCal(-1)">&#8249;</button>
            <button onclick="goToday()">Today</button>
            <button onclick="shiftCal(1)">&#8250;</button>
          </div>
        </div>
        <div class="calDow"><span>Sun</span><span>Mon</span><span>Tue</span><span>Wed</span><span>Thu</span><span>Fri</span><span>Sat</span></div>
        <div id="calGrid" class="calGrid"></div>
      </div>

      <div class="card" id="evFormCard">
        <div id="editBanner" class="editBanner hidden">
          <span>Editing Event</span>
          <button class="quickBtn" onclick="cancelEdit()">Cancel</button>
        </div>
        <div class="quickRow">
          <button class="quickBtn" onclick="quickDate(0)">Today</button>
          <button class="quickBtn" onclick="quickDate(1)">Tomorrow</button>
          <button class="quickBtn" onclick="quickWeekend()">This Weekend</button>
          <button id="allDayBtn" class="quickBtn" onclick="toggleAllDay()">All Day</button>
        </div>
        <div class="field">
          <label>Event Title</label>
          <input id="evTitle" placeholder="e.g. Grandma's Birthday, Family Dinner">
        </div>
        <div class="grid2">
          <div class="field">
            <label>Date</label>
            <input id="evDate" type="date">
          </div>
          <div class="field" id="timeField">
            <label>Time</label>
            <input id="evTime" type="time">
          </div>
        </div>
        <div class="field">
          <label>Location / Note</label>
          <input id="evSub" placeholder="Optional address or details">
        </div>
        <div class="field">
          <label>Category Icon</label>
          <div class="badges">
            <button class="badgeBtn active" data-b="calendar" onclick="pickBadge(this)"><span>&#128197;</span>Event</button>
            <button class="badgeBtn" data-b="cake" onclick="pickBadge(this)"><span>&#127874;</span>Birthday</button>
            <button class="badgeBtn" data-b="heart" onclick="pickBadge(this)"><span>&#10084;&#65039;</span>Family</button>
            <button class="badgeBtn" data-b="dinner" onclick="pickBadge(this)"><span>&#127869;&#65039;</span>Dinner</button>
            <button class="badgeBtn" data-b="plane" onclick="pickBadge(this)"><span>&#9992;&#65039;</span>Travel</button>
            <button class="badgeBtn" data-b="music" onclick="pickBadge(this)"><span>&#127925;</span>Music</button>
            <button class="badgeBtn" data-b="film" onclick="pickBadge(this)"><span>&#127916;</span>Movie</button>
            <button class="badgeBtn" data-b="star" onclick="pickBadge(this)"><span>&#11088;</span>Special</button>
          </div>
        </div>
        <button id="evSubmitBtn" class="btn" onclick="saveEvent()">Add to Frame Calendar</button>
        <input id="icsIn" class="hidden" type="file" accept=".ics,text/calendar">
        <button class="btn ghost" onclick="document.getElementById('icsIn').click()">Import .ics Calendar Invite</button>
        <div id="evStatus" class="status"></div>
      </div>

      <div class="card">
        <div class="calHead" style="margin-bottom:8px;">
          <strong id="evListTitle">Upcoming Events</strong>
          <button id="clearFilterBtn" class="quickBtn hidden" onclick="clearDayFilter()">Show All</button>
        </div>
        <div id="evList"></div>
      </div>
    </div>

    <div id="tabDrive" class="hidden">
      <div class="card">
        <div class="field">
          <label>Add Public Google Drive Folder Link</label>
          <input id="gdUrl" placeholder="https://drive.google.com/drive/folders/...">
        </div>
        <button class="btn" onclick="addDriveUrl()">Add &amp; Sync Folder</button>
        <button class="btn ghost" onclick="testDriveNow()">Sync All Folders Now</button>
        <div id="gdStatus" class="status"></div>
      </div>
      <div class="card" id="gdInfoCard">
        <div style="font-size:15px;font-weight:700;margin-bottom:6px;" id="gdFolderTitle">Synced Google Drive Folders</div>
        <div style="font-size:12px;color:var(--muted);margin-bottom:10px;" id="gdSummary">Loading...</div>
        <div id="gdLinkList"></div>
      </div>
    </div>

    <div id="tabIos" class="hidden">
      <div class="card">
        <div style="font-size:16px;font-weight:700;margin-bottom:6px;">iPhone Share Sheet Setup</div>
        <div style="font-size:12px;color:var(--muted);margin-bottom:12px;">
          Share Photos, YouTube links (opens in NewPipe!), PDFs, Notes, or Calendar (.ics) straight from the iOS Share Sheet over local Wi-Fi (works over HTTP, no extra app needed).
        </div>
        <div class="field">
          <label>Your Personal iPhone Share URL</label>
          <input id="iosShareUrl" readonly onclick="this.select()" style="font-family:monospace;font-size:12px;">
        </div>
        <button class="btn" onclick="copyIosUrl()">1. Copy Share URL</button>
        <a class="btn ghost" href="shortcuts://create-shortcut" style="display:block;text-align:center;text-decoration:none;margin-top:8px;">2. Open Apple Shortcuts App</a>
        <button class="btn ghost" onclick="testIosShare()" style="margin-top:8px;">Test Connection</button>
        <div id="iosStatus" class="status"></div>
      </div>
      <div class="card">
        <div style="font-size:14px;font-weight:700;margin-bottom:8px;">30-Second One-Time Shortcut Steps</div>
        <ol style="margin:0;padding-left:18px;font-size:13px;line-height:1.65;color:#cbd5e1;">
          <li>Tap <strong>Copy Share URL</strong> above, then tap <strong>Open Apple Shortcuts App</strong>.</li>
          <li>Tap the <strong>&#9432;</strong> (info) icon at the bottom and turn on <strong>Show in Share Sheet</strong> (allow Images, PDFs, Text, Files).</li>
          <li>Add action <strong>Repeat with Each</strong> &rarr; set to <strong>Shortcut Input</strong>.</li>
          <li>Inside the loop, add <strong>Get Contents of URL</strong> &rarr; paste your URL &rarr; tap the arrow &rarr; Method: <strong>POST</strong> &rarr; Request Body: <strong>File</strong> &rarr; File: <strong>Repeat Item</strong>.</li>
          <li><em>Optional:</em> after End Repeat, add <strong>Show Notification</strong> &rarr; <strong>Repeat Results</strong>. Name it <strong>Send to PictureFrame</strong>!</li>
        </ol>
      </div>
    </div>
  </div>
</div>

<script>
const TARGET_W = 2112, TARGET_H = 1188;
let token = localStorage.getItem('frame_token') || '';
let alias = localStorage.getItem('frame_alias') || '';
let img = null, mode = 'fill', rot = 0, ox = 0, oy = 0, zoom = 1.0, badge = 'calendar';
let dragging = false, sx = 0, sy = 0;

// 64-bit FNV-1a request signer matching Rust `sign_request` (works over plain HTTP LAN).
function fnv1a64Hex(str) {
  let h = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  const bytes = new TextEncoder().encode(str);
  for (let i = 0; i < bytes.length; i++) {
    h ^= BigInt(bytes[i]);
    h = (h * prime) & mask;
  }
  return h.toString(16).padStart(16, '0');
}

function signedFetch(method, path, body=null, contentType=null) {
  const ts = String(Date.now());
  const headers = {};
  if (contentType) headers['Content-Type'] = contentType;
  if (token) {
    headers['X-Frame-Token'] = token;
    headers['X-Frame-Ts'] = ts;
    headers['X-Frame-Sig'] = fnv1a64Hex(token + ':' + method + ':' + path + ':' + ts);
  }
  return fetch(path, { method, headers, body });
}

async function init() {
  const qs = new URLSearchParams(location.search);
  const urlTok = qs.get('authtoken');
  if (urlTok && urlTok.trim()) {
    token = urlTok.trim();
    localStorage.setItem('frame_token', token);
    history.replaceState({}, '', location.pathname);
  }
  if (alias) document.getElementById('aliasInput').value = alias;
  if (token) {
    const r = await signedFetch('GET', '/api/me');
    if (r.ok) {
      const me = await r.json();
      alias = me.alias || alias;
      unlockUI();
      return;
    }
    localStorage.removeItem('frame_token');
    token = '';
  }
  document.getElementById('pairBox').classList.remove('hidden');
}

async function requestAccess() {
  const a = document.getElementById('aliasInput').value.trim() || 'Phone';
  alias = a;
  localStorage.setItem('frame_alias', alias);
  document.getElementById('pairErr').textContent = 'Showing 7-digit code on Picture Frame...';
  const r = await fetch('/api/pair/request', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ alias })
  });
  if (r.ok) {
    document.getElementById('pairStep1').classList.add('hidden');
    document.getElementById('pairStep2').classList.remove('hidden');
    document.getElementById('pinInput').value = '';
    document.getElementById('pinInput').focus();
    document.getElementById('pairErr').textContent = 'Check the Picture Frame screen for your 7-digit PIN.';
  } else {
    document.getElementById('pairErr').textContent = 'Could not reach Picture Frame.';
  }
}

async function verifyPin() {
  const pin = document.getElementById('pinInput').value.trim();
  const r = await fetch('/api/pair/verify', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ alias, pin })
  });
  const data = await r.json();
  if (r.ok && data.ok) {
    token = data.token;
    alias = data.alias;
    localStorage.setItem('frame_token', token);
    localStorage.setItem('frame_alias', alias);
    document.getElementById('pairBox').classList.add('hidden');
    unlockUI();
  } else {
    document.getElementById('pairErr').textContent = data.error || 'Incorrect 7-digit code.';
  }
}

function unlockUI() {
  document.getElementById('userPill').textContent = alias || 'Paired';
  document.getElementById('mainApp').classList.remove('hidden');
  if (location.search.includes('shared=1')) {
    document.getElementById('uploadStatus').textContent = 'Shared photo resized & now showing!';
  } else if (location.search.includes('shared_ics=1')) {
    showTab('events');
    document.getElementById('evStatus').textContent = 'Calendar invite imported!';
  }
  loadEvents();
  loadDriveStatus();
  updateIosShareUrl();
}

function showTab(t) {
  document.getElementById('tabPhoto').classList.toggle('hidden', t !== 'photo');
  document.getElementById('tabEvents').classList.toggle('hidden', t !== 'events');
  document.getElementById('tabDrive').classList.toggle('hidden', t !== 'drive');
  document.getElementById('tabIos').classList.toggle('hidden', t !== 'ios');
  document.getElementById('tPhoto').classList.toggle('active', t === 'photo');
  document.getElementById('tEvents').classList.toggle('active', t === 'events');
  document.getElementById('tDrive').classList.toggle('active', t === 'drive');
  document.getElementById('tIos').classList.toggle('active', t === 'ios');
  if (t === 'drive') loadDriveStatus();
  if (t === 'ios') updateIosShareUrl();
}

function updateIosShareUrl() {
  const el = document.getElementById('iosShareUrl');
  if (!el) return;
  el.value = window.location.origin + '/api/ios-share?token=' + encodeURIComponent(token || '');
}

function copyIosUrl() {
  const el = document.getElementById('iosShareUrl');
  const st = document.getElementById('iosStatus');
  if (!el || !el.value) return;
  let ok = false;
  try {
    el.focus();
    el.select();
    el.setSelectionRange(0, 99999);
    ok = document.execCommand('copy');
  } catch (e) {}
  if (!ok && navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(el.value).then(() => {
      st.textContent = 'Copied! Now tap Open Apple Shortcuts App.';
      st.className = 'status ok';
    }).catch(() => {
      st.textContent = 'Tap the URL box above and choose Copy.';
      st.className = 'status';
    });
    return;
  }
  st.textContent = ok ? 'Copied! Now tap Open Apple Shortcuts App.' : 'Tap the URL box above and choose Copy.';
  st.className = ok ? 'status ok' : 'status';
}

async function testIosShare() {
  const st = document.getElementById('iosStatus');
  const url = document.getElementById('iosShareUrl').value;
  st.textContent = 'Testing...';
  st.className = 'status';
  try {
    const r = await fetch(url);
    const txt = await r.text();
    st.textContent = r.ok ? txt : ('Error: ' + txt);
    st.className = r.ok ? 'status ok' : 'status err';
  } catch (e) {
    st.textContent = 'Connection failed: ' + e;
    st.className = 'status err';
  }
}

async function loadDriveStatus() {
  const r = await signedFetch('GET', '/api/gdrive');
  if (!r.ok) return;
  const data = await r.json();
  const urls = data.urls || [];
  const st = data.status || {};
  const links = st.links || [];
  const mins = Math.max(1, Math.round((st.next_interval_secs || 900) / 60));
  const sched = mins >= 1440 ? (Math.round(mins / 1440) + 'd') : (mins >= 60 ? (Math.round(mins / 60) + 'h') : (mins + 'm'));
  document.getElementById('gdSummary').innerHTML =
    `${esc(st.status_text || 'Ready')} &bull; Imported total: <strong>${st.total_imported_ever || 0}</strong> &bull; Check interval: <strong>${sched}</strong>`;
  const listEl = document.getElementById('gdLinkList');
  listEl.innerHTML = '';
  if (urls.length === 0) {
    listEl.innerHTML = '<div class="emptyState">No Google Drive folders added yet.</div>';
    return;
  }
  urls.forEach((u, idx) => {
    const ls = links.find(l => l.url === u) || {};
    const row = document.createElement('div');
    row.className = 'ev';
    const title = ls.folder_name || 'Google Drive Folder';
    const subColor = ls.last_error ? '#fca5a5' : '#86efac';
    row.innerHTML = `<div style="min-width:0;flex:1;"><div class="ev-title" style="font-size:15px;">${esc(title)}</div><div class="ev-sub" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(u)}</div><div style="font-size:12px;color:${subColor};margin-top:3px;">${esc(ls.status_text || 'Queued...')}</div></div>`;
    const dBtn = document.createElement('button');
    dBtn.className = 'delBtn'; dBtn.textContent = 'Delete';
    dBtn.onclick = async () => {
      dBtn.disabled = true; dBtn.textContent = '...';
      await signedFetch('POST', '/api/gdrive/delete', JSON.stringify({ index: idx }), 'application/json');
      setTimeout(loadDriveStatus, 400);
    };
    row.appendChild(dBtn);
    listEl.appendChild(row);
  });
}

async function addDriveUrl() {
  const url = document.getElementById('gdUrl').value.trim();
  if (!url) return;
  document.getElementById('gdStatus').textContent = 'Adding & syncing Google Drive folder...';
  const r = await signedFetch('POST', '/api/gdrive/add', JSON.stringify({ url }), 'application/json');
  if (r.ok) {
    document.getElementById('gdUrl').value = '';
    document.getElementById('gdStatus').textContent = 'Folder added! Enumerating & importing photos...';
    setTimeout(loadDriveStatus, 1500);
    setTimeout(loadDriveStatus, 5000);
  }
}

async function testDriveNow() {
  document.getElementById('gdStatus').textContent = 'Syncing all Google Drive folders...';
  await signedFetch('POST', '/api/gdrive/test');
  setTimeout(loadDriveStatus, 2000);
  setTimeout(loadDriveStatus, 6000);
}

function setMode(m) {
  mode = m;
  document.getElementById('mFill').classList.toggle('active', m === 'fill');
  document.getElementById('mFit').classList.toggle('active', m === 'fit');
  centerImg();
}
function centerImg() { ox = 0; oy = 0; zoom = 1.0; document.getElementById('zoomSlider').value = 100; document.getElementById('zoomVal').textContent = '100%'; drawPreview(); }
function rotateImg() { rot = (rot + 90) % 360; drawPreview(); }
function pickBadge(el) {
  badge = el.dataset.b;
  document.querySelectorAll('.badgeBtn').forEach(b => b.classList.toggle('active', b === el));
}

const canvas = document.getElementById('cropCanvas');
const ctx = canvas.getContext('2d');

document.getElementById('fileIn').addEventListener('change', (e) => {
  const f = e.target.files[0]; if (!f) return;
  const im = new Image();
  im.onload = () => {
    img = im; rot = 0; mode = 'fill';
    document.getElementById('mFill').classList.add('active');
    document.getElementById('mFit').classList.remove('active');
    document.getElementById('editorBox').classList.remove('hidden');
    centerImg();
  };
  im.src = URL.createObjectURL(f);
});

document.getElementById('zoomSlider').addEventListener('input', (e) => {
  zoom = parseInt(e.target.value, 10) / 100;
  document.getElementById('zoomVal').textContent = e.target.value + '%';
  drawPreview();
});

function drawTo(c, context) {
  if (!img) return;
  const cw = c.width, ch = c.height;
  const swapped = (rot === 90 || rot === 270);
  const iw = swapped ? img.height : img.width;
  const ih = swapped ? img.width : img.height;
  context.fillStyle = '#000';
  context.fillRect(0, 0, cw, ch);

  if (mode === 'fit') {
    const bgScale = Math.max(cw / iw, ch / ih);
    context.save();
    context.filter = 'blur(22px) brightness(0.45)';
    context.translate(cw / 2, ch / 2);
    context.rotate(rot * Math.PI / 180);
    context.drawImage(img, -img.width * bgScale / 2, -img.height * bgScale / 2, img.width * bgScale, img.height * bgScale);
    context.restore();
  }

  const baseScale = (mode === 'fit') ? Math.min(cw / iw, ch / ih) : Math.max(cw / iw, ch / ih);
  const scale = baseScale * zoom;
  const ratio = cw / canvas.width;
  context.save();
  context.translate(cw / 2 + ox * ratio, ch / 2 + oy * ratio);
  context.rotate(rot * Math.PI / 180);
  context.drawImage(img, -img.width * scale / 2, -img.height * scale / 2, img.width * scale, img.height * scale);
  context.restore();
}
function drawPreview() { drawTo(canvas, ctx); }

canvas.addEventListener('pointerdown', (e) => { dragging = true; sx = e.clientX; sy = e.clientY; canvas.setPointerCapture(e.pointerId); });
canvas.addEventListener('pointermove', (e) => {
  if (!dragging || !img) return;
  const r = canvas.getBoundingClientRect();
  ox += (e.clientX - sx) * (canvas.width / r.width);
  oy += (e.clientY - sy) * (canvas.height / r.height);
  sx = e.clientX; sy = e.clientY;
  drawPreview();
});
canvas.addEventListener('pointerup', () => { dragging = false; });

async function uploadCropped() {
  if (!img) return;
  const st = document.getElementById('uploadStatus');
  st.textContent = 'Rendering 2112x1188 JPEG...';
  const out = document.createElement('canvas');
  out.width = TARGET_W; out.height = TARGET_H;
  drawTo(out, out.getContext('2d'));
  out.toBlob(async (blob) => {
    st.textContent = 'Uploading to picture frame...';
    const r = await signedFetch('POST', '/api/upload', blob, 'image/jpeg');
    const data = await r.json();
    st.textContent = data.ok ? ('Now showing: ' + data.file) : ('Error: ' + data.error);
  }, 'image/jpeg', 0.90);
}

let cachedEvents = [];
let editingIdx = -1;
let allDay = false;
let calCursor = new Date();
let selectedDayKey = '';

const BADGE_EMOJI = {
  calendar: '\u{1F4C5}', cake: '\u{1F382}', heart: '\u2764\uFE0F',
  dinner: '\u{1F37D}\uFE0F', plane: '\u2708\uFE0F', music: '\u{1F3B5}',
  film: '\u{1F3AC}', star: '\u2B50'
};

function isoKey(d) {
  return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0') + '-' + String(d.getDate()).padStart(2, '0');
}

function quickDate(offsetDays) {
  const d = new Date();
  d.setDate(d.getDate() + offsetDays);
  const k = isoKey(d);
  document.getElementById('evDate').value = k;
  selectedDayKey = k;
  calCursor = new Date(d.getFullYear(), d.getMonth(), 1);
  renderCalendar();
}

function quickWeekend() {
  const d = new Date();
  const diff = (6 - d.getDay() + 7) % 7 || 7;
  d.setDate(d.getDate() + diff);
  const k = isoKey(d);
  document.getElementById('evDate').value = k;
  selectedDayKey = k;
  calCursor = new Date(d.getFullYear(), d.getMonth(), 1);
  renderCalendar();
}

function toggleAllDay() {
  allDay = !allDay;
  document.getElementById('allDayBtn').classList.toggle('active', allDay);
  document.getElementById('timeField').style.opacity = allDay ? '0.35' : '1';
  if (allDay) document.getElementById('evTime').value = '';
}

function shiftCal(delta) {
  calCursor = new Date(calCursor.getFullYear(), calCursor.getMonth() + delta, 1);
  renderCalendar();
}

function goToday() {
  const now = new Date();
  calCursor = new Date(now.getFullYear(), now.getMonth(), 1);
  selectedDayKey = isoKey(now);
  document.getElementById('evDate').value = selectedDayKey;
  renderCalendar();
  renderEvents(cachedEvents);
}

function clearDayFilter() {
  selectedDayKey = '';
  renderCalendar();
  renderEvents(cachedEvents);
}

function eventMatchesDay(ev, d) {
  const w = (ev.when || '').toLowerCase();
  const monShort = d.toLocaleDateString('en-US', { month: 'short' }).toLowerCase();
  const dayNum = String(d.getDate());
  if (w.includes(monShort + ' ' + dayNum)) {
    const re = new RegExp('\\b' + monShort + '\\s+' + dayNum + '\\b');
    if (re.test(w)) return true;
  }
  const today = new Date();
  if (isoKey(d) === isoKey(today) && w.startsWith('today')) return true;
  const tmrw = new Date(); tmrw.setDate(tmrw.getDate() + 1);
  if (isoKey(d) === isoKey(tmrw) && w.startsWith('tomorrow')) return true;
  return false;
}

function renderCalendar() {
  const y = calCursor.getFullYear(), m = calCursor.getMonth();
  const label = new Date(y, m, 1).toLocaleDateString(undefined, { month: 'long', year: 'numeric' });
  document.getElementById('calMonthLbl').textContent = label;
  const grid = document.getElementById('calGrid');
  grid.innerHTML = '';
  const firstDow = new Date(y, m, 1).getDay();
  const daysInMonth = new Date(y, m + 1, 0).getDate();
  const prevDays = new Date(y, m, 0).getDate();
  const todayKey = isoKey(new Date());

  for (let i = 0; i < 42; i++) {
    let dayNum, d, out = false;
    if (i < firstDow) {
      dayNum = prevDays - firstDow + 1 + i;
      d = new Date(y, m - 1, dayNum);
      out = true;
    } else if (i < firstDow + daysInMonth) {
      dayNum = i - firstDow + 1;
      d = new Date(y, m, dayNum);
    } else {
      dayNum = i - firstDow - daysInMonth + 1;
      d = new Date(y, m + 1, dayNum);
      out = true;
    }
    const k = isoKey(d);
    const hasEv = cachedEvents.some(ev => eventMatchesDay(ev, d));
    const cell = document.createElement('button');
    cell.className = 'calDay' + (out ? ' out' : '') + (k === todayKey ? ' today' : '') + (k === selectedDayKey ? ' sel' : '');
    cell.innerHTML = `<span>${dayNum}</span>${hasEv ? '<span class="calDot"></span>' : ''}`;
    cell.onclick = () => {
      selectedDayKey = (selectedDayKey === k) ? '' : k;
      if (selectedDayKey) document.getElementById('evDate').value = selectedDayKey;
      renderCalendar();
      renderEvents(cachedEvents);
    };
    grid.appendChild(cell);
  }
}

function formatWhen(dateStr, timeStr) {
  if (!dateStr && !timeStr) return 'Upcoming';
  let out = '';
  if (dateStr) {
    const dt = new Date(dateStr + 'T12:00:00');
    out = dt.toLocaleDateString(undefined, { weekday:'short', month:'short', day:'numeric' });
  }
  if (timeStr && !allDay) {
    const [h, m] = timeStr.split(':').map(Number);
    const ap = h >= 12 ? 'pm' : 'am';
    const h12 = (h % 12) || 12;
    out += (out ? ' \u2022 ' : '') + h12 + ':' + String(m).padStart(2,'0') + ' ' + ap;
  }
  return out;
}

function startEdit(idx) {
  const ev = cachedEvents[idx];
  if (!ev) return;
  editingIdx = idx;
  document.getElementById('evTitle').value = ev.title || '';
  document.getElementById('evSub').value = ev.subtitle || '';
  badge = ev.badge || 'calendar';
  document.querySelectorAll('.badgeBtn').forEach(b => b.classList.toggle('active', b.dataset.b === badge));
  document.getElementById('editBanner').classList.remove('hidden');
  const btn = document.getElementById('evSubmitBtn');
  btn.textContent = 'Save Changes';
  btn.classList.add('success');
  document.getElementById('evStatus').textContent = 'Current date/time: ' + (ev.when || 'Upcoming');
  document.getElementById('evFormCard').scrollIntoView({ behavior: 'smooth', block: 'start' });
}

function cancelEdit() {
  editingIdx = -1;
  document.getElementById('evTitle').value = '';
  document.getElementById('evSub').value = '';
  document.getElementById('editBanner').classList.add('hidden');
  const btn = document.getElementById('evSubmitBtn');
  btn.textContent = 'Add to Frame Calendar';
  btn.classList.remove('success');
  document.getElementById('evStatus').textContent = '';
}

async function saveEvent() {
  const title = document.getElementById('evTitle').value.trim();
  if (!title) {
    document.getElementById('evStatus').textContent = 'Please enter an event title.';
    return;
  }
  const dVal = document.getElementById('evDate').value;
  const tVal = document.getElementById('evTime').value;
  let when = formatWhen(dVal, tVal);
  if (editingIdx >= 0 && !dVal && !tVal && cachedEvents[editingIdx]) {
    when = cachedEvents[editingIdx].when;
  }
  const subtitle = document.getElementById('evSub').value.trim();
  let r;
  if (editingIdx >= 0) {
    r = await signedFetch('POST', '/api/events/update', JSON.stringify({ index: editingIdx, when, title, subtitle, badge }), 'application/json');
  } else {
    r = await signedFetch('POST', '/api/events', JSON.stringify({ when, title, subtitle, badge }), 'application/json');
  }
  if (r.ok) {
    const wasEdit = editingIdx >= 0;
    cancelEdit();
    document.getElementById('evStatus').textContent = wasEdit ? 'Event updated on frame!' : 'Added to frame calendar!';
    renderEvents(await r.json());
  }
}

document.getElementById('icsIn').addEventListener('change', async (e) => {
  const f = e.target.files[0]; if (!f) return;
  const text = await f.text();
  const r = await signedFetch('POST', '/api/ics', text, 'text/calendar');
  const data = await r.json();
  document.getElementById('evStatus').textContent = data.ok ? ('Imported ' + data.imported + ' event(s)!') : 'Import failed';
  if (data.events) renderEvents(data.events);
});

async function loadEvents() {
  const r = await signedFetch('GET', '/api/events');
  if (!r.ok) return;
  if (!document.getElementById('evDate').value) {
    document.getElementById('evDate').value = isoKey(new Date());
  }
  renderEvents(await r.json());
}

function renderEvents(list) {
  cachedEvents = list || [];
  renderCalendar();
  const el = document.getElementById('evList');
  el.innerHTML = '';
  const filterDate = selectedDayKey ? new Date(selectedDayKey + 'T12:00:00') : null;
  document.getElementById('clearFilterBtn').classList.toggle('hidden', !filterDate);
  document.getElementById('evListTitle').textContent = filterDate
    ? filterDate.toLocaleDateString(undefined, { weekday:'short', month:'short', day:'numeric' })
    : 'Upcoming Events (' + cachedEvents.length + ')';

  let shown = 0;
  cachedEvents.forEach((ev, idx) => {
    if (filterDate && !eventMatchesDay(ev, filterDate)) return;
    shown++;
    const ico = BADGE_EMOJI[ev.badge] || '\u{1F4C5}';
    const row = document.createElement('div');
    row.className = 'ev';
    row.innerHTML = `<div class="ev-left"><div class="ev-ico">${ico}</div><div><div class="ev-when">${esc(ev.when)}</div><div class="ev-title">${esc(ev.title)}</div><div class="ev-sub">${esc(ev.subtitle)}</div></div></div>`;
    const acts = document.createElement('div');
    acts.className = 'ev-actions';
    const eBtn = document.createElement('button');
    eBtn.className = 'editBtn'; eBtn.textContent = 'Edit';
    eBtn.onclick = () => startEdit(idx);
    const dBtn = document.createElement('button');
    dBtn.className = 'delBtn'; dBtn.textContent = 'Delete';
    dBtn.onclick = async () => {
      dBtn.disabled = true; dBtn.textContent = '...';
      const r = await signedFetch('POST', '/api/events/delete', JSON.stringify({ index: idx }), 'application/json');
      if (r.ok) renderEvents(await r.json());
    };
    acts.appendChild(eBtn);
    acts.appendChild(dBtn);
    row.appendChild(acts);
    el.appendChild(row);
  });

  if (shown === 0) {
    el.innerHTML = `<div class="emptyState">${filterDate ? 'No events on this day yet — use the form above to add one!' : 'No upcoming events yet. Tap any day on the calendar to add one!'}</div>`;
  }
}

function esc(s) { return (s||'').replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c])); }
init();
</script>
</body>
</html>
"##;

/// Extracts a URL query parameter (with `%XX` decoding) from a request path such as
/// `/api/ios-share?token=abc123&foo=bar`.
fn query_param(path: &str, key: &str) -> Option<String> {
    let qs = path.split_once('?')?.1;
    for pair in qs.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_param_extracts_and_decodes_token() {
        assert_eq!(
            query_param("/api/ios-share?token=abc%2D123&x=1", "token").as_deref(),
            Some("abc-123")
        );
        assert_eq!(
            query_param("/api/ios-share?authtoken=my%20key", "authtoken").as_deref(),
            Some("my key")
        );
        assert_eq!(query_param("/api/ios-share", "token"), None);
    }
}
