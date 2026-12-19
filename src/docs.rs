// Rust guideline compliant 2026-02-21
//! Shared Text and PDF document storage, classification, and background `hayro` PDF rasterization.

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

/// Kind of shared document displayed in the interactive overlay and collapsed icon widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// Plain text / Markdown / note file.
    Text,
    /// Portable Document Format (`.pdf`).
    Pdf,
}

/// A shared document stored in `<photo_dir>/shared_docs/` and represented by a collapsed icon widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedDoc {
    /// Unique draggable widget key (e.g. `"doc_recipe_pdf"`).
    pub id: String,
    /// Human-readable display title (filename).
    pub title: String,
    /// Absolute path on disk.
    pub path: PathBuf,
    /// Text or PDF.
    pub kind: DocKind,
}

/// Decoded RGBA8 raster of a single PDF page ready for `egui` texture upload.
#[derive(Debug)]
pub struct RenderedPdfPage {
    pub page_index: usize,
    pub page_count: usize,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Returns the `<photo_dir>/shared_docs` directory path.
pub fn docs_dir(photo_dir: &str) -> PathBuf {
    Path::new(photo_dir).join("shared_docs")
}

/// Returns `true` if the lowercase extension is a supported plain-text / note format.
pub fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md" | "markdown" | "log" | "json" | "csv" | "yaml" | "yml" | "toml" | "ini" | "note"
    )
}

/// Returns `true` if raw bytes start with the `%PDF-` signature.
pub fn is_pdf_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 5 && &bytes[..5] == b"%PDF-"
}

/// Classifies a file on disk as `DocKind::Pdf`, `DocKind::Text`, or `None` (not a document).
pub fn classify_file(path: &Path) -> Option<DocKind> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "pdf" {
        return Some(DocKind::Pdf);
    }
    if is_text_ext(&ext) {
        return Some(DocKind::Text);
    }
    if let Ok(head) = fs::read(path)
        && is_pdf_bytes(&head)
    {
        return Some(DocKind::Pdf);
    }
    None
}

/// Builds a deterministic draggable widget key for a document filename.
pub fn widget_key_for_filename(filename: &str) -> String {
    let clean: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    format!("doc_{clean}")
}

/// Scans `<photo_dir>/shared_docs/` for persisted shared Text and PDF documents.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_shared_docs(photo_dir: &str) -> Vec<SharedDoc> {
    let dir = docs_dir(photo_dir);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(kind) = classify_file(&p) else {
            continue;
        };
        let title = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Document")
            .to_owned();
        let id = widget_key_for_filename(&title);
        out.push(SharedDoc {
            id,
            title,
            path: p,
            kind,
        });
    }
    out.sort_by(|a, b| a.title.cmp(&b.title));
    out
}

#[cfg(target_arch = "wasm32")]
pub fn load_shared_docs(_photo_dir: &str) -> Vec<SharedDoc> {
    Vec::new()
}

/// Moves an incoming file into `<photo_dir>/shared_docs/` and returns its `SharedDoc` descriptor.
#[cfg(not(target_arch = "wasm32"))]
pub fn import_doc_file(
    src_path: &Path,
    photo_dir: &str,
    kind: DocKind,
) -> Result<SharedDoc, String> {
    let dir = docs_dir(photo_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("create shared_docs: {e}"))?;
    let raw_name = src_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(if kind == DocKind::Pdf {
            "Document.pdf"
        } else {
            "Note.txt"
        });
    let safe_name = sanitize_filename(raw_name);
    let dst = dir.join(&safe_name);
    if src_path != dst {
        if fs::rename(src_path, &dst).is_err() {
            fs::copy(src_path, &dst).map_err(|e| format!("copy doc: {e}"))?;
            let _ = fs::remove_file(src_path);
        }
    }
    Ok(SharedDoc {
        id: widget_key_for_filename(&safe_name),
        title: safe_name,
        path: dst,
        kind,
    })
}

/// Saves raw document bytes directly into `<photo_dir>/shared_docs/<filename>`.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_doc_bytes(
    photo_dir: &str,
    filename: &str,
    bytes: &[u8],
    kind: DocKind,
) -> Result<SharedDoc, String> {
    let dir = docs_dir(photo_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("create shared_docs: {e}"))?;
    let safe_name = sanitize_filename(filename);
    let dst = dir.join(&safe_name);
    fs::write(&dst, bytes).map_err(|e| format!("write doc: {e}"))?;
    Ok(SharedDoc {
        id: widget_key_for_filename(&safe_name),
        title: safe_name,
        path: dst,
        kind,
    })
}

/// Deletes a shared document file from disk when its icon widget is dragged to the trash.
#[cfg(not(target_arch = "wasm32"))]
pub fn delete_doc_file(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(target_arch = "wasm32")]
pub fn delete_doc_file(_path: &Path) {}

fn sanitize_filename(name: &str) -> String {
    let trimmed = name.trim();
    let s: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if s.is_empty() {
        "Document.txt".to_owned()
    } else {
        s
    }
}

/// Reads UTF-8 text content from a shared text document (capped at 256 KB for smooth UI rendering).
pub fn read_text_preview(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            let capped = &bytes[..bytes.len().min(256 * 1024)];
            String::from_utf8_lossy(capped).into_owned()
        }
        Err(e) => format!("Could not read document: {e}"),
    }
}

/// Renders a single PDF page asynchronously on a background thread using pure-Rust `hayro`.
#[cfg(not(target_arch = "wasm32"))]
pub fn render_pdf_page_async(
    path: PathBuf,
    page_index: usize,
    target_max_dim: f32,
    slot: Arc<Mutex<Option<Result<RenderedPdfPage, String>>>>,
) {
    let _ = std::thread::Builder::new()
        .name("pdf-render".to_owned())
        .spawn(move || {
            let res = render_pdf_page_sync(&path, page_index, target_max_dim);
            if let Ok(mut g) = slot.lock() {
                *g = Some(res);
            }
        });
}

#[cfg(not(target_arch = "wasm32"))]
fn render_pdf_page_sync(
    path: &Path,
    page_index: usize,
    target_max_dim: f32,
) -> Result<RenderedPdfPage, String> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};

    let bytes = fs::read(path).map_err(|e| format!("read pdf: {e}"))?;
    let pdf = Pdf::new(Arc::new(bytes)).map_err(|e| format!("parse pdf: {e:?}"))?;
    let page_count = pdf.pages().len();
    if page_count == 0 {
        return Err("PDF has 0 pages".to_owned());
    }
    let idx = page_index.min(page_count - 1);
    let page = &pdf.pages()[idx];
    let (pw, ph) = page.render_dimensions();
    let max_side = pw.max(ph).max(1.0);
    let scale = (target_max_dim / max_side).clamp(0.5, 3.0);

    let cache = RenderCache::new();
    let pixmap = hayro::render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let rgba = pixmap.data_as_u8_slice().to_vec();

    Ok(RenderedPdfPage {
        page_index: idx,
        page_count,
        width,
        height,
        rgba,
    })
}

/// Extracts the first YouTube URL (`youtube.com`, `youtu.be`, `m.youtube.com`, `music.youtube.com`)
/// found in a shared text or URL payload.
pub fn extract_youtube_url(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| {
            matches!(c, '<' | '>' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';')
        });
        let lower = trimmed.to_ascii_lowercase();
        let rest = if let Some(r) = lower.strip_prefix("https://") {
            r
        } else if let Some(r) = lower.strip_prefix("http://") {
            r
        } else {
            continue;
        };
        let host = rest.split('/').next().unwrap_or("");
        let host = host.split('?').next().unwrap_or(host);
        let host = host.split(':').next().unwrap_or(host);
        if matches!(
            host,
            "youtube.com"
                | "www.youtube.com"
                | "m.youtube.com"
                | "music.youtube.com"
                | "youtu.be"
                | "www.youtu.be"
        ) && !trimmed.chars().any(|c| c.is_control())
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Launches a YouTube URL in NewPipe (`org.schabi.newpipe/.RouterActivity`), falling back to
/// NewPipe Legacy (`org.schabi.newpipelegacy/.RouterActivity` on Android 4.4 KitKat) and then
/// the default browser. Uses `xdg-open` on desktop Linux; no-op on wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_youtube_in_newpipe(url: &str) {
    #[cfg(target_os = "android")]
    {
        let url_owned = url.to_owned();
        let _ = std::thread::Builder::new()
            .name("youtube-launch".to_owned())
            .spawn(move || {
                // Android 8.1 / 4.4 `am start` does not recognize `--activity-new-task`;
                // `-f 0x10000000` is the universal `Intent.FLAG_ACTIVITY_NEW_TASK` flag.
                let targets: &[Option<&str>] = &[
                    Some("org.schabi.newpipe/.RouterActivity"),
                    Some("org.schabi.newpipelegacy/.RouterActivity"),
                    None,
                ];
                for component in targets {
                    let mut args: Vec<&str> = vec![
                        "0",
                        "am",
                        "start",
                        "-a",
                        "android.intent.action.VIEW",
                        "-d",
                        &url_owned,
                        "-f",
                        "0x10000000",
                    ];
                    if let Some(cmp) = component {
                        args.push("-n");
                        args.push(cmp);
                    }
                    let out = std::process::Command::new("/system/xbin/su")
                        .args(&args)
                        .output()
                        .or_else(|_| {
                            std::process::Command::new("/system/bin/am")
                                .args(&args[2..])
                                .output()
                        });
                    if let Ok(o) = out {
                        let stdout = String::from_utf8_lossy(&o.stdout);
                        let stderr = String::from_utf8_lossy(&o.stderr);
                        if o.status.success()
                            && !stdout.contains("Error:")
                            && !stderr.contains("Error:")
                        {
                            return;
                        }
                    }
                }
            });
    }
    #[cfg(all(not(target_os = "android"), not(target_arch = "wasm32")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// No-op on wasm32.
#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
pub fn open_youtube_in_newpipe(_url: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_text_and_pdf_and_builds_safe_keys() {
        assert!(is_text_ext("txt"));
        assert!(is_text_ext("md"));
        assert!(!is_text_ext("jpg"));
        assert!(is_pdf_bytes(b"%PDF-1.7\n..."));
        assert!(!is_pdf_bytes(b"hello world"));
        assert_eq!(widget_key_for_filename("My Recipe.pdf"), "doc_my_recipe_pdf");
        assert_eq!(sanitize_filename("a/b:c?.txt"), "a_b_c_.txt");
    }

    #[test]
    fn extracts_youtube_urls_from_shared_text() {
        assert_eq!(
            extract_youtube_url("https://youtu.be/dQw4w9WgXcQ?si=123").as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?si=123")
        );
        assert_eq!(
            extract_youtube_url("Check out https://www.youtube.com/watch?v=abc123!").as_deref(),
            Some("https://www.youtube.com/watch?v=abc123!")
        );
        assert_eq!(
            extract_youtube_url("https://m.youtube.com/shorts/xyz999").as_deref(),
            Some("https://m.youtube.com/shorts/xyz999")
        );
        assert_eq!(extract_youtube_url("https://example.com/video"), None);
        assert_eq!(extract_youtube_url("just a grocery list"), None);
    }
}
