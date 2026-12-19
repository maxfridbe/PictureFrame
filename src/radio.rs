// Rust guideline compliant 2026-02-21

//! Streaming internet radio player using pure-Rust MP3 decoding (`symphonia`) and Android `AAudio`.

#[cfg(not(target_arch = "wasm32"))]
use std::ffi::{CString, c_char, c_void};
use std::ffi::c_int;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use anyhow::{Result, bail};
#[cfg(not(target_arch = "wasm32"))]
use anyhow::Context;
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::audio::SampleBuffer;
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::codecs::DecoderOptions;
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::formats::FormatOptions;
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadOnlySource};
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::meta::MetadataOptions;
#[cfg(not(target_arch = "wasm32"))]
use symphonia::core::probe::Hint;

/// `RTLD_NOW` flag passed to `dlopen` when loading `libaaudio.so`.
const RTLD_NOW: c_int = 2;

/// AAudio output direction constant (`AAUDIO_DIRECTION_OUTPUT`).
const AAUDIO_DIRECTION_OUTPUT: i32 = 0;

/// AAudio 16-bit signed PCM format (`AAUDIO_FORMAT_PCM_I16`).
const AAUDIO_FORMAT_PCM_I16: i32 = 1;

/// AAudio write timeout in nanoseconds (250 ms).
const AAUDIO_WRITE_TIMEOUT_NS: i64 = 250_000_000;

/// Browser User-Agent required by SomaFM/Icecast servers (custom agents get HTTP 403).
const RADIO_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

/// Built-in curated internet radio stations (direct HTTPS MP3 streams).
pub const DEFAULT_STATIONS: &[(&str, &str, &str)] = &[
    (
        "Groove Salad",
        "SomaFM • Ambient / Downtempo",
        "https://ice1.somafm.com/groovesalad-128-mp3",
    ),
    (
        "Drone Zone",
        "SomaFM • Atmospheric Space",
        "https://ice1.somafm.com/dronezone-128-mp3",
    ),
    (
        "Lush",
        "SomaFM • Mellow Vocals",
        "https://ice1.somafm.com/lush-128-mp3",
    ),
    (
        "Space Station",
        "SomaFM • Mid-Tempo Electronica",
        "https://ice1.somafm.com/spacestation-128-mp3",
    ),
    (
        "DEF CON Radio",
        "SomaFM • Hacker Beats",
        "https://ice1.somafm.com/defcon-128-mp3",
    ),
    (
        "Secret Agent",
        "SomaFM • Downtempo Lounge",
        "https://ice1.somafm.com/secretagent-128-mp3",
    ),
    (
        "Seven Inch Soul",
        "SomaFM • Vintage Soul 45s",
        "https://ice1.somafm.com/7soul-128-mp3",
    ),
    (
        "Folk Forward",
        "SomaFM • Indie Folk & Acoustic",
        "https://ice1.somafm.com/folkfwd-128-mp3",
    ),
    (
        "Groove Salad Classic",
        "SomaFM • Classic Ambient Chill",
        "https://ice1.somafm.com/gsclassic-128-mp3",
    ),
    (
        "Illinois St. Lounge",
        "SomaFM • Classic Exotica & Lounge",
        "https://ice1.somafm.com/illstreet-128-mp3",
    ),
    (
        "Suburbs of Goa",
        "SomaFM • Desi-Influenced World Beats",
        "https://ice1.somafm.com/suburbsofgoa-128-mp3",
    ),
    (
        "Deep Space One",
        "SomaFM • Deep Ambient Space",
        "https://ice1.somafm.com/deepspaceone-128-mp3",
    ),
];

#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Playback status exposed to the Radio widget UI.
#[derive(Debug, Clone)]
pub struct RadioStatus {
    /// Currently selected station index in `DEFAULT_STATIONS`.
    pub station_idx: usize,
    /// Currently selected station title.
    pub station_name: String,
    /// Station genre/description.
    pub station_desc: String,
    /// Whether playback is currently active.
    pub playing: bool,
    /// Short human-readable state (`Stopped`, `Buffering...`, `Playing`, or error).
    pub state_text: String,
    /// Current radio volume percentage (`0..=100`).
    pub volume_pct: u32,
}

/// Controls background internet radio streaming.
pub struct RadioPlayer {
    station_idx: usize,
    stop_flag: Arc<AtomicBool>,
    volume_pct: Arc<AtomicU32>,
    status: Arc<Mutex<RadioStatus>>,
}

impl RadioPlayer {
    /// Creates a stopped radio player initialized to the first station.
    pub fn new() -> Self {
        let (name, desc, _) = DEFAULT_STATIONS[0];
        Self {
            station_idx: 0,
            stop_flag: Arc::new(AtomicBool::new(true)),
            volume_pct: Arc::new(AtomicU32::new(80)),
            status: Arc::new(Mutex::new(RadioStatus {
                station_idx: 0,
                station_name: name.to_owned(),
                station_desc: desc.to_owned(),
                playing: false,
                state_text: "Stopped".to_owned(),
                volume_pct: 80,
            })),
        }
    }

    /// Increases radio playback volume (software gain + Android media volume).
    pub fn volume_up(&mut self) {
        let cur = self.volume_pct.load(Ordering::Relaxed);
        let next = (cur + 10).min(100);
        self.volume_pct.store(next, Ordering::Relaxed);
        if let Ok(mut st) = self.status.lock() {
            st.volume_pct = next;
        }
        send_android_volume_key(24); // KEYCODE_VOLUME_UP
        #[cfg(target_arch = "wasm32")]
        web_audio_set_volume(next);
    }

    /// Decreases radio playback volume (software gain + Android media volume).
    pub fn volume_down(&mut self) {
        let cur = self.volume_pct.load(Ordering::Relaxed);
        let next = cur.saturating_sub(10);
        self.volume_pct.store(next, Ordering::Relaxed);
        if let Ok(mut st) = self.status.lock() {
            st.volume_pct = next;
        }
        send_android_volume_key(25); // KEYCODE_VOLUME_DOWN
        #[cfg(target_arch = "wasm32")]
        web_audio_set_volume(next);
    }

    /// Returns a snapshot of the current radio state.
    pub fn status(&self) -> RadioStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| RadioStatus {
                station_idx: 0,
                station_name: "Radio".to_owned(),
                station_desc: String::new(),
                playing: false,
                state_text: "Stopped".to_owned(),
                volume_pct: 80,
            })
    }

    /// Toggles between playing and stopped.
    pub fn toggle(&mut self) {
        if !self.stop_flag.load(Ordering::Relaxed) {
            self.stop();
        } else {
            self.play();
        }
    }

    /// Stops any active stream.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let (name, desc, _) = DEFAULT_STATIONS[self.station_idx];
        if let Ok(mut st) = self.status.lock() {
            st.station_idx = self.station_idx;
            st.station_name = name.to_owned();
            st.station_desc = desc.to_owned();
            st.playing = false;
            st.state_text = "Stopped".to_owned();
        }
        #[cfg(target_arch = "wasm32")]
        web_audio_stop();
    }

    /// Advances to the next station and plays it if currently active.
    pub fn next_station(&mut self) {
        let was_playing = !self.stop_flag.load(Ordering::Relaxed);
        self.stop();
        self.station_idx = (self.station_idx + 1) % DEFAULT_STATIONS.len();
        self.update_station_meta();
        if was_playing {
            self.play();
        }
    }

    /// Moves to the previous station and plays it if currently active.
    pub fn prev_station(&mut self) {
        let was_playing = !self.stop_flag.load(Ordering::Relaxed);
        self.stop();
        self.station_idx =
            (self.station_idx + DEFAULT_STATIONS.len() - 1) % DEFAULT_STATIONS.len();
        self.update_station_meta();
        if was_playing {
            self.play();
        }
    }

    /// Selects a specific station by index and starts playing it immediately.
    pub fn select_station(&mut self, idx: usize) {
        self.stop();
        self.station_idx = idx % DEFAULT_STATIONS.len();
        self.update_station_meta();
        self.play();
    }

    /// Updates displayed station metadata when stopped.
    fn update_station_meta(&self) {
        let (name, desc, _) = DEFAULT_STATIONS[self.station_idx];
        if let Ok(mut st) = self.status.lock() {
            st.station_idx = self.station_idx;
            st.station_name = name.to_owned();
            st.station_desc = desc.to_owned();
        }
    }

    /// Starts streaming the currently selected station on a background thread.
    pub fn play(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = Arc::clone(&stop);

        let (name, desc, url) = DEFAULT_STATIONS[self.station_idx];
        if let Ok(mut st) = self.status.lock() {
            st.station_idx = self.station_idx;
            st.station_name = name.to_owned();
            st.station_desc = desc.to_owned();
            st.playing = true;
            st.state_text = "Buffering...".to_owned();
        }

        let status = Arc::clone(&self.status);
        #[cfg(not(target_arch = "wasm32"))]
        let vol = Arc::clone(&self.volume_pct);
        let url_owned = url.to_owned();
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("radio-stream".to_owned())
            .spawn(move || {
                if let Err(err) = stream_mp3_to_aaudio(&url_owned, &stop, &vol, &status)
                    && !stop.load(Ordering::Relaxed) {
                        log::warn!("Radio stream error: {err:#}");
                        if let Ok(mut st) = status.lock() {
                            st.playing = false;
                            st.state_text = format!("Err: {err}");
                        }
                    }
            });
        #[cfg(target_arch = "wasm32")]
        {
            // No threads / AAudio on web: stream through a shared
            // HTMLAudioElement (browser plays the MP3 stream directly).
            let url = take_pending_radio_url().unwrap_or_else(|| url.to_owned());
            let vol = self.volume_pct.load(Ordering::Relaxed);
            web_audio_set(Some(&url), vol, Some(status));
            let _ = (url_owned, stop);
        }
    }
}

/// Nudges Android's system media volume asynchronously (`24` = up, `25` = down).
#[cfg(not(target_arch = "wasm32"))]
fn send_android_volume_key(keycode: i32) {
    let _ = thread::Builder::new()
        .name("vol-key".to_owned())
        .spawn(move || {
            let _ = std::process::Command::new("/system/xbin/su")
                .args(["0", "input", "keyevent", &keycode.to_string()])
                .status();
        });
}

#[cfg(target_arch = "wasm32")]
fn send_android_volume_key(_keycode: i32) {}

// Web playback: a single reused HTMLAudioElement (created on first use).
#[cfg(target_arch = "wasm32")]
thread_local! {
    static AUDIO: std::cell::RefCell<Option<web_sys::HtmlAudioElement>> =
        const { std::cell::RefCell::new(None) };
    static WEB_STATUS: std::cell::RefCell<Option<Arc<Mutex<RadioStatus>>>> =
        const { std::cell::RefCell::new(None) };
}

/// TEST HOOK (wasm32 only): `?pf_test=...&radio_url=URL` replaces the station
/// stream URL for this page load (used to verify playback with a local file
/// when the public stream is unreachable). Consumed by `RadioPlayer::play`.
#[cfg(target_arch = "wasm32")]
pub static PENDING_RADIO_URL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Web playback: sets `radio_url` override (test hook).
#[cfg(target_arch = "wasm32")]
pub fn set_pending_radio_url(url: String) {
    if let Ok(mut slot) = PENDING_RADIO_URL.lock() {
        *slot = Some(url);
    }
}

/// Web playback: takes the `radio_url` override, if any (test hook).
#[cfg(target_arch = "wasm32")]
fn take_pending_radio_url() -> Option<String> {
    PENDING_RADIO_URL.lock().ok().and_then(|mut slot| slot.take())
}

/// Web playback helper: returns the shared HTMLAudioElement, creating it once
/// with reusable `error` and `playing` diagnostic listeners.
#[cfg(target_arch = "wasm32")]
fn audio_element() -> Option<web_sys::HtmlAudioElement> {
    AUDIO.with(|cell| {
        if let Some(audio) = cell.borrow().as_ref() {
            return Some(audio.clone());
        }
        let document = web_sys::window()?.document()?;
        let el = document.create_element("audio").ok()?;
        let audio = el.dyn_into::<web_sys::HtmlAudioElement>().ok()?;
        audio.set_preload("none");
        // Suppress Referer (SomaFM returns 403 text/html when a cross-origin Referer is sent,
        // which Firefox OpaqueResponseBlocking blocks) and opt into CORS (SomaFM sends ACAO: *).
        let _ = audio.set_attribute("referrerpolicy", "no-referrer");
        audio.set_cross_origin(Some("anonymous"));

        // Attach reusable (non-once) listeners once for the lifetime of the shared element.
        let err_cb = wasm_bindgen::prelude::Closure::<dyn FnMut(wasm_bindgen::JsValue)>::new(
            move |_: wasm_bindgen::JsValue| {
                if let Some(a) = AUDIO.with(|c| c.borrow().clone())
                    && let Some(err) = a.error()
                {
                    log::warn!(
                        "Web radio audio error code={} msg={}",
                        err.code() as i32,
                        err.message()
                    );
                    WEB_STATUS.with(|s| {
                        if let Some(arc) = s.borrow().as_ref()
                            && let Ok(mut st) = arc.lock()
                        {
                            st.playing = false;
                            st.state_text = format!("Err ({})", err.code() as i32);
                        }
                    });
                }
            },
        );
        let _ = audio.add_event_listener_with_callback(
            "error",
            err_cb.as_ref().unchecked_ref::<js_sys::Function>(),
        );
        err_cb.forget();

        let playing_cb = wasm_bindgen::prelude::Closure::<dyn FnMut(wasm_bindgen::JsValue)>::new(
            move |_: wasm_bindgen::JsValue| {
                log::info!("Web radio audio playing");
                WEB_STATUS.with(|s| {
                    if let Some(arc) = s.borrow().as_ref()
                        && let Ok(mut st) = arc.lock()
                    {
                        st.playing = true;
                        st.state_text = "Live • 128k".to_owned();
                    }
                });
            },
        );
        let _ = audio.add_event_listener_with_callback(
            "playing",
            playing_cb.as_ref().unchecked_ref::<js_sys::Function>(),
        );
        playing_cb.forget();

        *cell.borrow_mut() = Some(audio.clone());
        Some(audio)
    })
}

/// Web playback: starts/pauses the HTMLAudioElement and mirrors the volume.
#[cfg(target_arch = "wasm32")]
fn web_audio_set(
    url: Option<&str>,
    volume_pct: u32,
    status: Option<Arc<Mutex<RadioStatus>>>,
) {
    if let Some(st) = status {
        WEB_STATUS.with(|cell| {
            *cell.borrow_mut() = Some(st);
        });
    }
    let Some(audio) = audio_element() else { return };
    audio.set_volume((volume_pct as f64 / 100.0).clamp(0.0, 1.0));
    match url {
        Some(url) => {
            audio.set_src(url);
            audio.load();
            match audio.play() {
                Ok(promise) => {
                    // Consume the returned Promise so autoplay/codec/abort rejections never
                    // surface as unhandledrejection errors in the browser console.
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Err(err) = wasm_bindgen_futures::JsFuture::from(promise).await {
                            log::warn!("HTMLAudioElement play rejected: {err:?}");
                        }
                    });
                }
                Err(e) => {
                    log::warn!("HTMLAudioElement play failed: {e:?}");
                }
            }
        }
        None => {
            let _ = audio.pause();
            let _ = audio.remove_attribute("src");
            audio.load();
        }
    }
}

/// Web playback: stops the shared element (used by `RadioPlayer::stop`).
#[cfg(target_arch = "wasm32")]
fn web_audio_stop() {
    if let Some(audio) = audio_element() {
        let _ = audio.pause();
        let _ = audio.remove_attribute("src");
        audio.load();
    }
}

/// Web playback: applies the volume to the shared element without changing src.
#[cfg(target_arch = "wasm32")]
fn web_audio_set_volume(volume_pct: u32) {
    if let Some(audio) = audio_element() {
        audio.set_volume((volume_pct as f64 / 100.0).clamp(0.0, 1.0));
    }
}

/// Connects to an HTTP MP3 stream, decodes with `symphonia`, and writes PCM to Android `AAudio`.
#[cfg(not(target_arch = "wasm32"))]
fn stream_mp3_to_aaudio(
    url: &str,
    stop: &AtomicBool,
    volume_pct: &AtomicU32,
    status: &Mutex<RadioStatus>,
) -> Result<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .user_agent(RADIO_USER_AGENT)
        .build();
    log::info!("Radio connecting to {url}");
    let resp = agent
        .get(url)
        .set("Accept", "*/*")
        .call()
        .with_context(|| format!("failed to connect to {url}"))?;
    let reader: Box<dyn Read + Send + Sync> = Box::new(resp.into_reader());
    let media_source: Box<dyn MediaSource> = Box::new(ReadOnlySource::new(reader));
    let mss = MediaSourceStream::new(media_source, Default::default());

    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("failed to probe MP3 stream")?;

    let mut format = probed.format;
    let track = format
        .default_track()
        .context("no audio track in stream")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("failed to create MP3 decoder")?;

    let mut output: Option<AAudioOut> = None;
    let mut sample_buf: Option<SampleBuffer<i16>> = None;

    while !stop.load(Ordering::Relaxed) {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };

        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1) as i32;
        let sample_rate = spec.rate as i32;

        if output.is_none() {
            log::info!("Radio probed MP3 {sample_rate}Hz {channels}ch, opening AAudio");
            let out = AAudioOut::open(sample_rate, channels)?;
            output = Some(out);
            log::info!("Radio AAudio stream started");
            if let Ok(mut st) = status.lock() {
                st.playing = true;
                st.state_text = "Playing".to_owned();
            }
        }

        let buf = sample_buf
            .get_or_insert_with(|| SampleBuffer::<i16>::new(decoded.capacity() as u64, spec));
        buf.copy_interleaved_ref(decoded);
        let gain = (volume_pct.load(Ordering::Relaxed) as f32 / 100.0).clamp(0.0, 1.5);
        let raw_samples = buf.samples();
        let scaled: Vec<i16> = if (gain - 1.0).abs() > 0.01 {
            raw_samples
                .iter()
                .map(|&s| ((s as f32) * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16)
                .collect()
        } else {
            raw_samples.to_vec()
        };
        let num_frames = (scaled.len() as i32) / channels;
        if let Some(out) = output.as_mut() {
            out.write_i16(&scaled, num_frames, channels, stop);
        }
    }

    Ok(())
}

/// Dynamic Android audio output stream (`libaaudio.so` on API 26+, `libOpenSLES.so` fallback on API 19–25).
#[cfg(not(target_arch = "wasm32"))]
enum AAudioOut {
    AAudio {
        stream: *mut c_void,
        fn_write: unsafe extern "C" fn(*mut c_void, *const c_void, i32, i64) -> i32,
        fn_stop: unsafe extern "C" fn(*mut c_void) -> i32,
        fn_close: unsafe extern "C" fn(*mut c_void) -> i32,
    },
    OpenSlEs(OpenSlEsOut),
}

/// Number of rotating PCM buffers queued to OpenSL ES (enough to prevent underruns on KitKat).
#[cfg(not(target_arch = "wasm32"))]
const OPENSL_RING_SLOTS: usize = 8;

/// Dynamic FFI handle to Android's `libOpenSLES.so` output stream (Android 4.4–7.1 fallback).
#[cfg(not(target_arch = "wasm32"))]
struct OpenSlEsOut {
    engine_obj: *mut *const *const c_void,
    mix_obj: *mut *const *const c_void,
    player_obj: *mut *const *const c_void,
    play_itf: *mut *const *const c_void,
    bq_itf: *mut *const *const c_void,
    ring: [Vec<i16>; OPENSL_RING_SLOTS],
    next_slot: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl OpenSlEsOut {
    /// Opens and starts an OpenSL ES `PCM_I16` output player via `dlopen("libOpenSLES.so")`.
    fn open(sample_rate: i32, channels: i32) -> Result<Self> {
        #[repr(C)]
        struct SlDataLocatorAndroidSimpleBufferQueue {
            locator_type: u32,
            num_buffers: u32,
        }
        #[repr(C)]
        struct SlDataFormatPcm {
            format_type: u32,
            num_channels: u32,
            samples_per_sec: u32,
            bits_per_sample: u32,
            container_size: u32,
            channel_mask: u32,
            endianness: u32,
        }
        #[repr(C)]
        struct SlDataLocatorOutputMix {
            locator_type: u32,
            output_mix: *mut c_void,
        }
        #[repr(C)]
        struct SlDataSource {
            locator: *mut c_void,
            format: *mut c_void,
        }
        #[repr(C)]
        struct SlDataSink {
            locator: *mut c_void,
            format: *mut c_void,
        }

        // OpenSL ES numeric constants verified against Android NDK `SLES/OpenSLES*.h`.
        const SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE: u32 = 0x8000_07BD;
        const SL_DATALOCATOR_OUTPUTMIX: u32 = 0x0000_0004;
        const SL_DATAFORMAT_PCM: u32 = 0x0000_0002;
        const SL_PCMSAMPLEFORMAT_FIXED_16: u32 = 0x0010;
        const SL_SPEAKER_FRONT_LEFT: u32 = 0x0000_0001;
        const SL_SPEAKER_FRONT_RIGHT: u32 = 0x0000_0002;
        const SL_SPEAKER_FRONT_CENTER: u32 = 0x0000_0004;
        const SL_BYTEORDER_LITTLEENDIAN: u32 = 0x0000_0002;
        const SL_PLAYSTATE_PLAYING: u32 = 0x0000_0003;
        const SL_BOOLEAN_FALSE: u32 = 0;
        const SL_BOOLEAN_TRUE: u32 = 1;

        // SAFETY: `libOpenSLES.so` is a standard Android system library since API 9.
        let lib = unsafe { dlopen(c"libOpenSLES.so".as_ptr(), RTLD_NOW) };
        if lib.is_null() {
            bail!("neither libaaudio.so nor libOpenSLES.so available");
        }

        type SlObj = *mut *const *const c_void;
        type SlCreateEngineFn = unsafe extern "C" fn(
            *mut SlObj,
            u32,
            *const c_void,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32;
        type SlRealizeFn = unsafe extern "C" fn(SlObj, u32) -> u32;
        type SlGetInterfaceFn = unsafe extern "C" fn(SlObj, *const c_void, *mut SlObj) -> u32;
        type SlDestroyFn = unsafe extern "C" fn(SlObj);
        type SlCreateOutputMixFn =
            unsafe extern "C" fn(SlObj, *mut SlObj, u32, *const *const c_void, *const u32) -> u32;
        type SlCreateAudioPlayerFn = unsafe extern "C" fn(
            SlObj,
            *mut SlObj,
            *mut SlDataSource,
            *mut SlDataSink,
            u32,
            *const *const c_void,
            *const u32,
        ) -> u32;
        type SlSetPlayStateFn = unsafe extern "C" fn(SlObj, u32) -> u32;

        // SAFETY: Resolving standard OpenSL ES entry point and interface ID globals.
        let (sl_create_engine, iid_engine, iid_play, iid_bq) = unsafe {
            let p_create = dlsym(lib, c"slCreateEngine".as_ptr());
            let p_eng = dlsym(lib, c"SL_IID_ENGINE".as_ptr());
            let p_play = dlsym(lib, c"SL_IID_PLAY".as_ptr());
            let p_bq = dlsym(lib, c"SL_IID_ANDROIDSIMPLEBUFFERQUEUE".as_ptr());
            if p_create.is_null() || p_eng.is_null() || p_play.is_null() || p_bq.is_null() {
                bail!("missing required OpenSL ES symbols");
            }
            (
                std::mem::transmute::<*mut c_void, SlCreateEngineFn>(p_create),
                *(p_eng as *const *const c_void),
                *(p_play as *const *const c_void),
                *(p_bq as *const *const c_void),
            )
        };

        // Helper to invoke `SLObjectItf_->Realize` (slot 0), `GetInterface` (slot 3), `Destroy` (slot 6).
        let obj_realize = |obj: SlObj| -> u32 {
            // SAFETY: `obj` is a valid realized/created `SLObjectItf` double pointer.
            unsafe {
                let f: SlRealizeFn = std::mem::transmute(*(*obj).add(0));
                f(obj, SL_BOOLEAN_FALSE)
            }
        };
        let obj_get_iface = |obj: SlObj, iid: *const c_void, out: &mut SlObj| -> u32 {
            // SAFETY: `obj` is a realized `SLObjectItf`; slot 3 is `GetInterface`.
            unsafe {
                let f: SlGetInterfaceFn = std::mem::transmute(*(*obj).add(3));
                f(obj, iid, out)
            }
        };
        let obj_destroy = |obj: SlObj| {
            if !obj.is_null() {
                // SAFETY: `obj` is a valid `SLObjectItf`; slot 6 is `Destroy`.
                unsafe {
                    let f: SlDestroyFn = std::mem::transmute(*(*obj).add(6));
                    f(obj);
                }
            }
        };

        let mut engine_obj: SlObj = std::ptr::null_mut();
        // SAFETY: Creating OpenSL ES engine with default options.
        let rc = unsafe {
            sl_create_engine(
                &mut engine_obj,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if rc != 0 || engine_obj.is_null() {
            bail!("slCreateEngine failed: {rc}");
        }
        if obj_realize(engine_obj) != 0 {
            obj_destroy(engine_obj);
            bail!("OpenSL engine Realize failed");
        }
        let mut engine_itf: SlObj = std::ptr::null_mut();
        if obj_get_iface(engine_obj, iid_engine, &mut engine_itf) != 0 || engine_itf.is_null() {
            obj_destroy(engine_obj);
            bail!("OpenSL GetInterface(ENGINE) failed");
        }

        let mut mix_obj: SlObj = std::ptr::null_mut();
        // SAFETY: `engine_itf` is a valid `SLEngineItf`; slot 7 is `CreateOutputMix`.
        let rc = unsafe {
            let f: SlCreateOutputMixFn = std::mem::transmute(*(*engine_itf).add(7));
            f(engine_itf, &mut mix_obj, 0, std::ptr::null(), std::ptr::null())
        };
        if rc != 0 || mix_obj.is_null() || obj_realize(mix_obj) != 0 {
            obj_destroy(mix_obj);
            obj_destroy(engine_obj);
            bail!("OpenSL CreateOutputMix failed: {rc}");
        }

        let ch = channels.clamp(1, 2) as u32;
        let channel_mask = if ch == 1 {
            SL_SPEAKER_FRONT_CENTER
        } else {
            SL_SPEAKER_FRONT_LEFT | SL_SPEAKER_FRONT_RIGHT
        };
        let mut loc_bq = SlDataLocatorAndroidSimpleBufferQueue {
            locator_type: SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE,
            num_buffers: OPENSL_RING_SLOTS as u32,
        };
        let mut fmt_pcm = SlDataFormatPcm {
            format_type: SL_DATAFORMAT_PCM,
            num_channels: ch,
            samples_per_sec: (sample_rate.max(8_000) as u32).saturating_mul(1000),
            bits_per_sample: SL_PCMSAMPLEFORMAT_FIXED_16,
            container_size: SL_PCMSAMPLEFORMAT_FIXED_16,
            channel_mask,
            endianness: SL_BYTEORDER_LITTLEENDIAN,
        };
        let mut src = SlDataSource {
            locator: (&mut loc_bq as *mut SlDataLocatorAndroidSimpleBufferQueue).cast::<c_void>(),
            format: (&mut fmt_pcm as *mut SlDataFormatPcm).cast::<c_void>(),
        };
        let mut loc_mix = SlDataLocatorOutputMix {
            locator_type: SL_DATALOCATOR_OUTPUTMIX,
            output_mix: mix_obj.cast::<c_void>(),
        };
        let mut sink = SlDataSink {
            locator: (&mut loc_mix as *mut SlDataLocatorOutputMix).cast::<c_void>(),
            format: std::ptr::null_mut(),
        };
        let req_ids = [iid_bq];
        let req_flags = [SL_BOOLEAN_TRUE];
        let mut player_obj: SlObj = std::ptr::null_mut();
        // SAFETY: `engine_itf` is valid; slot 2 is `CreateAudioPlayer`.
        let rc = unsafe {
            let f: SlCreateAudioPlayerFn = std::mem::transmute(*(*engine_itf).add(2));
            f(
                engine_itf,
                &mut player_obj,
                &mut src,
                &mut sink,
                1,
                req_ids.as_ptr(),
                req_flags.as_ptr(),
            )
        };
        if rc != 0 || player_obj.is_null() || obj_realize(player_obj) != 0 {
            obj_destroy(player_obj);
            obj_destroy(mix_obj);
            obj_destroy(engine_obj);
            bail!("OpenSL CreateAudioPlayer failed: {rc}");
        }

        let mut play_itf: SlObj = std::ptr::null_mut();
        let mut bq_itf: SlObj = std::ptr::null_mut();
        if obj_get_iface(player_obj, iid_play, &mut play_itf) != 0
            || obj_get_iface(player_obj, iid_bq, &mut bq_itf) != 0
            || play_itf.is_null()
            || bq_itf.is_null()
        {
            obj_destroy(player_obj);
            obj_destroy(mix_obj);
            obj_destroy(engine_obj);
            bail!("OpenSL GetInterface(PLAY/BQ) failed");
        }

        // SAFETY: `play_itf` is a valid `SLPlayItf`; slot 0 is `SetPlayState`.
        let rc = unsafe {
            let f: SlSetPlayStateFn = std::mem::transmute(*(*play_itf).add(0));
            f(play_itf, SL_PLAYSTATE_PLAYING)
        };
        if rc != 0 {
            obj_destroy(player_obj);
            obj_destroy(mix_obj);
            obj_destroy(engine_obj);
            bail!("OpenSL SetPlayState(PLAYING) failed: {rc}");
        }

        log::info!("Radio/Alarm opened OpenSL ES fallback ({sample_rate}Hz {ch}ch)");
        Ok(Self {
            engine_obj,
            mix_obj,
            player_obj,
            play_itf,
            bq_itf,
            ring: std::array::from_fn(|_| Vec::new()),
            next_slot: 0,
        })
    }

    /// Enqueues interleaved `i16` PCM samples into the OpenSL ES buffer queue, waiting when full.
    fn write_i16(&mut self, samples: &[i16], stop: &AtomicBool) {
        #[repr(C)]
        #[derive(Default)]
        struct SlBqState {
            count: u32,
            index: u32,
        }
        type SlObj = *mut *const *const c_void;
        type SlEnqueueFn = unsafe extern "C" fn(SlObj, *const c_void, u32) -> u32;
        type SlGetStateFn = unsafe extern "C" fn(SlObj, *mut SlBqState) -> u32;

        if samples.is_empty() {
            return;
        }
        // Wait until at least one buffer slot has been consumed by OpenSL ES.
        while !stop.load(Ordering::Relaxed) {
            let mut st = SlBqState::default();
            // SAFETY: `self.bq_itf` is a valid `SLAndroidSimpleBufferQueueItf`; slot 2 is `GetState`.
            let rc = unsafe {
                let f: SlGetStateFn = std::mem::transmute(*(*self.bq_itf).add(2));
                f(self.bq_itf, &mut st)
            };
            if rc != 0 {
                log::warn!("OpenSL GetState returned {rc}");
                return;
            }
            if (st.count as usize) < OPENSL_RING_SLOTS {
                break;
            }
            thread::sleep(Duration::from_millis(4));
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let slot = &mut self.ring[self.next_slot];
        slot.clear();
        slot.extend_from_slice(samples);
        let byte_len = std::mem::size_of_val(slot.as_slice()) as u32;
        // SAFETY: `slot` remains alive and untouched until `count < OPENSL_RING_SLOTS` wraps around.
        let rc = unsafe {
            let f: SlEnqueueFn = std::mem::transmute(*(*self.bq_itf).add(0));
            f(self.bq_itf, slot.as_ptr().cast::<c_void>(), byte_len)
        };
        if rc != 0 {
            log::warn!("OpenSL Enqueue returned {rc}");
        }
        self.next_slot = (self.next_slot + 1) % OPENSL_RING_SLOTS;
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for OpenSlEsOut {
    fn drop(&mut self) {
        type SlObj = *mut *const *const c_void;
        type SlSetPlayStateFn = unsafe extern "C" fn(SlObj, u32) -> u32;
        type SlClearFn = unsafe extern "C" fn(SlObj) -> u32;
        type SlDestroyFn = unsafe extern "C" fn(SlObj);
        const SL_PLAYSTATE_STOPPED: u32 = 0x0000_0001;

        // SAFETY: Stop playback, clear queued buffers, and destroy OpenSL objects in reverse order
        // before `self.ring` is dropped.
        unsafe {
            if !self.play_itf.is_null() {
                let f: SlSetPlayStateFn = std::mem::transmute(*(*self.play_itf).add(0));
                let _ = f(self.play_itf, SL_PLAYSTATE_STOPPED);
            }
            if !self.bq_itf.is_null() {
                let f: SlClearFn = std::mem::transmute(*(*self.bq_itf).add(1));
                let _ = f(self.bq_itf);
            }
            for obj in [self.player_obj, self.mix_obj, self.engine_obj] {
                if !obj.is_null() {
                    let f: SlDestroyFn = std::mem::transmute(*(*obj).add(6));
                    f(obj);
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl AAudioOut {
    /// Opens and starts an `AAudio` stereo/mono `PCM_I16` output stream, falling back to
    /// `libOpenSLES.so` on pre-Oreo Android devices (e.g. Android 4.4 KitKat).
    fn open(sample_rate: i32, channels: i32) -> Result<Self> {
        // SAFETY: `libaaudio.so` is a standard Android 8.1+ system library.
        let lib = unsafe { dlopen(c"libaaudio.so".as_ptr(), RTLD_NOW) };
        if lib.is_null() {
            return OpenSlEsOut::open(sample_rate, channels).map(Self::OpenSlEs);
        }

        macro_rules! load_fn {
            ($name:literal, $ty:ty) => {{
                let cname = CString::new($name).unwrap();
                // SAFETY: `lib` is a valid dlopen handle and `cname` is NUL-terminated.
                let ptr = unsafe { dlsym(lib, cname.as_ptr()) };
                if ptr.is_null() {
                    bail!("missing AAudio symbol {}", $name);
                }
                // SAFETY: Symbol signature matches Android NDK `aaudio/AAudio.h`.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }

        let create_builder = load_fn!(
            "AAudio_createStreamBuilder",
            unsafe extern "C" fn(*mut *mut c_void) -> i32
        );
        let set_dir = load_fn!(
            "AAudioStreamBuilder_setDirection",
            unsafe extern "C" fn(*mut c_void, i32)
        );
        let set_rate = load_fn!(
            "AAudioStreamBuilder_setSampleRate",
            unsafe extern "C" fn(*mut c_void, i32)
        );
        let set_ch = load_fn!(
            "AAudioStreamBuilder_setChannelCount",
            unsafe extern "C" fn(*mut c_void, i32)
        );
        let set_fmt = load_fn!(
            "AAudioStreamBuilder_setFormat",
            unsafe extern "C" fn(*mut c_void, i32)
        );
        let open_stream = load_fn!(
            "AAudioStreamBuilder_openStream",
            unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32
        );
        let delete_builder = load_fn!(
            "AAudioStreamBuilder_delete",
            unsafe extern "C" fn(*mut c_void) -> i32
        );
        let request_start = load_fn!(
            "AAudioStream_requestStart",
            unsafe extern "C" fn(*mut c_void) -> i32
        );
        let fn_write = load_fn!(
            "AAudioStream_write",
            unsafe extern "C" fn(*mut c_void, *const c_void, i32, i64) -> i32
        );
        let fn_stop = load_fn!(
            "AAudioStream_requestStop",
            unsafe extern "C" fn(*mut c_void) -> i32
        );
        let fn_close = load_fn!(
            "AAudioStream_close",
            unsafe extern "C" fn(*mut c_void) -> i32
        );

        let mut builder: *mut c_void = std::ptr::null_mut();
        // SAFETY: Passing valid out-pointer to AAudio builder creation.
        let rc = unsafe { create_builder(&mut builder) };
        if rc != 0 || builder.is_null() {
            bail!("AAudio_createStreamBuilder failed: {rc}");
        }

        // SAFETY: `builder` is valid until `delete_builder`.
        unsafe {
            set_dir(builder, AAUDIO_DIRECTION_OUTPUT);
            set_rate(builder, sample_rate);
            set_ch(builder, channels);
            set_fmt(builder, AAUDIO_FORMAT_PCM_I16);
            // Explicitly request SHARED mode (0) and NONE performance mode (10) for Android 8.1 stability.
            let p_share = dlsym(lib, c"AAudioStreamBuilder_setSharingMode".as_ptr());
            if !p_share.is_null() {
                let set_share: unsafe extern "C" fn(*mut c_void, i32) =
                    std::mem::transmute(p_share);
                set_share(builder, 0);
            }
            let p_perf = dlsym(lib, c"AAudioStreamBuilder_setPerformanceMode".as_ptr());
            if !p_perf.is_null() {
                let set_perf: unsafe extern "C" fn(*mut c_void, i32) =
                    std::mem::transmute(p_perf);
                set_perf(builder, 10);
            }
        }

        let mut stream: *mut c_void = std::ptr::null_mut();
        // SAFETY: `builder` is valid and `stream` is a valid out-pointer.
        let rc = unsafe { open_stream(builder, &mut stream) };
        // SAFETY: Always free builder after `openStream`.
        unsafe {
            let _ = delete_builder(builder);
        }
        if rc != 0 || stream.is_null() {
            bail!("AAudioStreamBuilder_openStream failed: {rc}");
        }

        // SAFETY: `stream` is a newly opened valid AAudioStream.
        let rc = unsafe { request_start(stream) };
        if rc != 0 {
            // SAFETY: Close stream before returning error.
            unsafe {
                let _ = fn_close(stream);
            }
            bail!("AAudioStream_requestStart failed: {rc}");
        }

        Ok(Self::AAudio {
            stream,
            fn_write,
            fn_stop,
            fn_close,
        })
    }

    /// Writes interleaved `i16` PCM frames to the running audio stream, handling partial writes.
    fn write_i16(&mut self, samples: &[i16], num_frames: i32, channels: i32, stop: &AtomicBool) {
        match self {
            Self::AAudio {
                stream, fn_write, ..
            } => {
                let mut written = 0i32;
                while written < num_frames && !stop.load(Ordering::Relaxed) {
                    let offset = (written * channels) as usize;
                    let remaining = num_frames - written;
                    // SAFETY: `stream` is valid and `samples[offset..]` holds `remaining * channels` i16s.
                    let rc = unsafe {
                        fn_write(
                            *stream,
                            samples[offset..].as_ptr().cast::<c_void>(),
                            remaining,
                            AAUDIO_WRITE_TIMEOUT_NS,
                        )
                    };
                    if rc > 0 {
                        written += rc;
                    } else if rc == 0 {
                        thread::sleep(Duration::from_millis(5));
                    } else {
                        log::warn!("AAudioStream_write returned {rc}");
                        break;
                    }
                }
            }
            Self::OpenSlEs(sl) => sl.write_i16(samples, stop),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AAudioOut {
    fn drop(&mut self) {
        if let Self::AAudio {
            stream,
            fn_stop,
            fn_close,
            ..
        } = self
        {
            // SAFETY: `stream` is owned by `self` and closed once on drop.
            unsafe {
                let _ = fn_stop(*stream);
                let _ = fn_close(*stream);
            }
        }
    }
}

/// Full-volume AAudio timer alarm ringer (plays pulsing dual-tone chime until cleared).
pub struct AlarmRinger {
    stop_flag: Arc<AtomicBool>,
    ringing: bool,
}

impl Default for AlarmRinger {
    fn default() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(true)),
            ringing: false,
        }
    }
}

impl AlarmRinger {
    /// Starts the repeating alarm chime on a background thread if not already ringing.
    pub fn start(&mut self) {
        if self.ringing {
            return;
        }
        self.ringing = true;
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = Arc::clone(&stop);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("timer-alarm-ring".to_owned())
            .spawn(move || {
                // Ensure Android media stream volume is audible when alarm fires.
                let _ = std::process::Command::new("/system/xbin/su")
                    .args(["0", "media", "volume", "--stream", "3", "--set", "13"])
                    .status();
                let Ok(mut out) = AAudioOut::open(44_100, 2) else {
                    log::warn!("Timer alarm: failed to open audio output");
                    return;
                };
                log::info!("Timer alarm: full audio ring started");
                let sr = 44_100.0_f32;
                let chunk_frames = 1024usize;
                let mut pcm = vec![0i16; chunk_frames * 2];
                let mut sample_idx: u64 = 0;
                // Auto-stop after 5 minutes if unattended.
                let max_samples: u64 = 44_100 * 300;
                while !stop.load(Ordering::Relaxed) && sample_idx < max_samples {
                    for i in 0..chunk_frames {
                        let t = sample_idx as f32 / sr;
                        // 1.0s repeating pattern: triple-beep chime (0..0.14, 0.20..0.34, 0.40..0.54)
                        let phase = t % 1.0;
                        let on = (phase < 0.14)
                            || (0.20..0.34).contains(&phase)
                            || (0.40..0.54).contains(&phase);
                        let amp = if on { 26_000.0_f32 } else { 0.0 };
                        let s1 = (2.0 * std::f32::consts::PI * 880.0 * t).sin();
                        let s2 = (2.0 * std::f32::consts::PI * 1318.5 * t).sin();
                        let val = ((s1 * 0.6 + s2 * 0.4) * amp) as i16;
                        pcm[i * 2] = val;
                        pcm[i * 2 + 1] = val;
                        sample_idx += 1;
                    }
                    out.write_i16(&pcm, chunk_frames as i32, 2, &stop);
                }
                log::info!("Timer alarm: audio ring stopped");
            });
        #[cfg(target_arch = "wasm32")]
        {
            // No threads / AAudio / su on web: alarm chime is a no-op
            // (Web Audio arrives in 4c).
            drop(stop);
        }
    }

    /// Silences the alarm chime immediately.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.ringing = false;
    }
}

/// Web fallback: MP3 streaming via ureq + AAudio is unavailable in the browser.
#[cfg(target_arch = "wasm32")]
fn stream_mp3_to_aaudio(
    _url: &str,
    _stop: &AtomicBool,
    _volume_pct: &AtomicU32,
    _status: &Mutex<RadioStatus>,
) -> Result<()> {
    bail!("radio streaming unavailable in browser")
}
