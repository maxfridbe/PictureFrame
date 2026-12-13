// Rust guideline compliant 2026-02-21

//! Background SNTP time synchronization and National Weather Service (`api.weather.gov`) client.

use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::thread;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use crate::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use std::net::UdpSocket;
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use anyhow::Context;
use serde::Deserialize;

/// NTP servers queried in order during SNTP sync.
#[cfg(not(target_arch = "wasm32"))]
const NTP_SERVERS: &[&str] = &[
    "time.nist.gov:123",
    "pool.ntp.org:123",
    "time.cloudflare.com:123",
];

/// Seconds between NTP epoch (1900-01-01) and Unix epoch (1970-01-01).
#[cfg(not(target_arch = "wasm32"))]
const NTP_TO_UNIX_EPOCH: u64 = 2_208_988_800;

/// UDP timeout for each SNTP query attempt.
#[cfg(not(target_arch = "wasm32"))]
const NTP_TIMEOUT: Duration = Duration::from_secs(4);

/// Interval between automatic SNTP re-syncs.
#[cfg(not(target_arch = "wasm32"))]
const NTP_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// Interval between automatic NWS weather refreshes.
const WEATHER_REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// User-Agent header required by `api.weather.gov` API policy.
#[cfg(not(target_arch = "wasm32"))]
const NWS_USER_AGENT: &str = "FrameViewer159K/0.1 (local-picture-frame)";

/// Live SNTP synchronization status.
#[derive(Debug, Clone, Default)]
pub struct NtpStatus {
    /// Whether an NTP server has answered at least once.
    pub synced: bool,
    /// Hostname of the server that responded.
    pub server: String,
    /// Estimated offset `(real_unix_secs - system_unix_secs)` in seconds.
    pub offset_secs: f64,
}

impl NtpStatus {
    /// Returns the current NTP-corrected Unix timestamp in seconds.
    pub fn now_unix_secs(&self) -> i64 {
        let sys = crate::time::now_unix_secs() as f64;
        (sys + self.offset_secs).round() as i64
    }
}

/// One period from the NWS 7-day forecast.
#[derive(Debug, Clone)]
pub struct DayForecast {
    /// Period title (e.g. `Tonight`, `Friday`, `Friday Night`).
    pub name: String,
    /// Forecast temperature.
    pub temp: i32,
    /// Temperature unit (`F` or `C`).
    pub unit: String,
    /// Short weather summary.
    pub short_forecast: String,
    /// Wind speed & direction.
    pub wind: String,
}

/// Live National Weather Service weather snapshot from `api.weather.gov`.
#[derive(Debug, Clone)]
pub struct WeatherData {
    /// City and state resolved by `api.weather.gov/points`.
    pub location_name: String,
    /// Current temperature value (e.g., `74`).
    pub temp: i32,
    /// Temperature unit (`F` or `C`).
    pub unit: String,
    /// Short forecast description (e.g., `Partly Cloudy`).
    pub short_forecast: String,
    /// Wind summary (e.g., `8 mph NW`).
    pub wind: String,
    /// Relative humidity percentage, if reported.
    pub humidity: Option<i32>,
    /// Next forecast period label and summary (e.g., `Tonight: Clear, low 61°F`).
    pub next_period: String,
    /// Full 7-day forecast periods (up to 14 day/night periods) from NWS.
    pub forecast_7day: Vec<DayForecast>,
}

/// Shared state updated by the background network services thread.
#[derive(Debug, Clone, Default)]
pub struct NetSnapshot {
    /// Latest SNTP time sync status.
    pub ntp: NtpStatus,
    /// Latest NWS weather data, if fetched.
    pub weather: Option<WeatherData>,
    /// Last weather fetch error, if any.
    pub weather_error: Option<String>,
}

/// Handle to the background SNTP + NWS weather polling worker.
pub struct NetServices {
    state: Arc<Mutex<NetSnapshot>>,
    coords: Arc<Mutex<(f64, f64)>>,
}

impl NetServices {
    /// Starts the background worker that syncs SNTP first and then polls `api.weather.gov`.
    pub fn start(lat: f64, lon: f64) -> Self {
        let state = Arc::new(Mutex::new(NetSnapshot::default()));
        let coords = Arc::new(Mutex::new((lat, lon)));
        let st = Arc::clone(&state);
        let co = Arc::clone(&coords);

        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("net-services".to_owned())
            .spawn(move || worker_loop(st, co));
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(async move { weather_worker_web(st, co).await });

        Self { state, coords }
    }

    /// Updates the weather latitude/longitude used on the next refresh.
    pub fn set_coords(&self, lat: f64, lon: f64) {
        if let Ok(mut c) = self.coords.lock() {
            *c = (lat, lon);
        }
    }

    /// Resolves a 5-digit US ZIP code via `api.zippopotam.us` on a background thread
    /// and updates weather coordinates automatically.
    pub fn lookup_zip_async(&self, zip: String, on_done: Arc<Mutex<Option<ZipLookupResult>>>) {
        let coords = Arc::clone(&self.coords);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = thread::Builder::new()
            .name("zip-lookup".to_owned())
            .spawn(move || {
                let res = lookup_us_zip(&zip);
                if let Ok(ref ok) = res
                    && let Ok(mut c) = coords.lock() {
                        *c = (ok.lat, ok.lon);
                    }
                if let Ok(mut slot) = on_done.lock() {
                    *slot = Some(match res {
                        Ok(r) => r,
                        Err(e) => ZipLookupResult {
                            ok: false,
                            lat: 0.0,
                            lon: 0.0,
                            tz_offset: -6,
                            label: format!("ZIP error: {e}"),
                        },
                    });
                }
            });
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(async move {
                let res = lookup_us_zip_web(&zip).await;
                if let Ok(ref ok) = res
                    && let Ok(mut c) = coords.lock()
                {
                    *c = (ok.lat, ok.lon);
                }
                if let Ok(mut slot) = on_done.lock() {
                    *slot = Some(match res {
                        Ok(r) => r,
                        Err(e) => ZipLookupResult {
                            ok: false,
                            lat: 0.0,
                            lon: 0.0,
                            tz_offset: -6,
                            label: format!("ZIP error: {e}"),
                        },
                    });
                }
            });
        }
    }

    /// Returns a cloned snapshot of the latest NTP and weather data.
    pub fn snapshot(&self) -> NetSnapshot {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

/// Background loop syncing SNTP time and polling NWS weather periodically.
#[cfg(not(target_arch = "wasm32"))]
fn worker_loop(state: Arc<Mutex<NetSnapshot>>, coords: Arc<Mutex<(f64, f64)>>) {
    let mut last_ntp = Instant::now().checked_sub(NTP_REFRESH_INTERVAL).unwrap_or_else(Instant::now);
    let mut last_weather = Instant::now().checked_sub(WEATHER_REFRESH_INTERVAL).unwrap_or_else(Instant::now);
    let mut last_coords = (0.0_f64, 0.0_f64);

    loop {
        // 1. Sync SNTP first so the device clock is valid for HTTPS TLS certs.
        if last_ntp.elapsed() >= NTP_REFRESH_INTERVAL
            && let Ok(ntp) = query_sntp() {
                log::info!(
                    "SNTP synced via {} (offset {:.1}s)",
                    ntp.server,
                    ntp.offset_secs
                );
                if let Ok(mut guard) = state.lock() {
                    guard.ntp = ntp;
                }
                last_ntp = Instant::now();
            }

        // 2. Fetch NWS weather.gov if due or if coordinates changed.
        let cur_coords = coords.lock().map(|c| *c).unwrap_or((27.3364, -82.5307));
        if last_weather.elapsed() >= WEATHER_REFRESH_INTERVAL || cur_coords != last_coords {
            last_coords = cur_coords;
            match fetch_nws_weather(cur_coords.0, cur_coords.1) {
                Ok(w) => {
                    log::info!(
                        "NWS weather updated: {} {}{} ({})",
                        w.location_name,
                        w.temp,
                        w.unit,
                        w.short_forecast
                    );
                    if let Ok(mut guard) = state.lock() {
                        guard.weather = Some(w);
                        guard.weather_error = None;
                    }
                    last_weather = Instant::now();
                }
                Err(err) => {
                    log::warn!("NWS weather fetch failed: {err:#}");
                    if let Ok(mut guard) = state.lock() {
                        guard.weather_error = Some(format!("{err}"));
                    }
                    // Retry sooner after transient failure.
                    last_weather = Instant::now().checked_sub(WEATHER_REFRESH_INTERVAL).unwrap_or_else(Instant::now) + Duration::from_secs(60);
                }
            }
        }

        thread::sleep(Duration::from_secs(10));
    }
}

/// Queries public NTP servers over UDP 123 and attempts to sync the Android system clock via `su`.
#[cfg(not(target_arch = "wasm32"))]
fn query_sntp() -> Result<NtpStatus> {
    let sock = UdpSocket::bind("0.0.0.0:0").context("failed to bind UDP socket")?;
    sock.set_read_timeout(Some(NTP_TIMEOUT))?;
    sock.set_write_timeout(Some(NTP_TIMEOUT))?;

    let mut req = [0u8; 48];
    // LI=0, VN=4, Mode=3 (client) -> 0x23
    req[0] = 0x23;

    for &server in NTP_SERVERS {
        if sock.send_to(&req, server).is_err() {
            continue;
        }
        let mut resp = [0u8; 48];
        let Ok((n, _)) = sock.recv_from(&mut resp) else {
            continue;
        };
        if n < 48 {
            continue;
        }
        let tx_secs = u32::from_be_bytes([resp[40], resp[41], resp[42], resp[43]]) as u64;
        if tx_secs < NTP_TO_UNIX_EPOCH {
            continue;
        }
        let real_unix = (tx_secs - NTP_TO_UNIX_EPOCH) as f64;
        let sys_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let mut offset = real_unix - sys_unix;

        // If the kernel clock is off by more than 5 seconds, sync it via shipped `su`.
        if offset.abs() > 5.0 {
            let secs_arg = format!("@{}", real_unix as u64);
            let ok = Command::new("/system/xbin/su")
                .args(["0", "date", "-u", &secs_arg])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                offset = 0.0;
            }
        }

        return Ok(NtpStatus {
            synced: true,
            server: server.split(':').next().unwrap_or(server).to_owned(),
            offset_secs: offset,
        });
    }

    bail!("all NTP servers timed out")
}

#[derive(Deserialize)]
struct PointsResp {
    properties: PointsProps,
}

#[derive(Deserialize)]
struct PointsProps {
    #[serde(rename = "forecastHourly")]
    forecast_hourly: String,
    forecast: String,
    #[serde(rename = "relativeLocation")]
    relative_location: Option<RelLocation>,
}

#[derive(Deserialize)]
struct RelLocation {
    properties: RelLocationProps,
}

#[derive(Deserialize)]
struct RelLocationProps {
    city: String,
    state: String,
}

#[derive(Deserialize)]
struct ForecastResp {
    properties: ForecastProps,
}

#[derive(Deserialize)]
struct ForecastProps {
    periods: Vec<ForecastPeriod>,
}

#[derive(Deserialize)]
struct ForecastPeriod {
    name: String,
    temperature: i32,
    #[serde(rename = "temperatureUnit")]
    temperature_unit: String,
    #[serde(rename = "shortForecast")]
    short_forecast: String,
    #[serde(rename = "windSpeed")]
    wind_speed: String,
    #[serde(rename = "windDirection")]
    wind_direction: String,
    #[serde(rename = "relativeHumidity")]
    relative_humidity: Option<HumidityVal>,
}

#[derive(Deserialize)]
struct HumidityVal {
    value: Option<f32>,
}

/// Result of resolving a 5-digit US ZIP code.
#[derive(Debug, Clone)]
pub struct ZipLookupResult {
    /// Whether the lookup succeeded.
    pub ok: bool,
    /// Resolved latitude.
    pub lat: f64,
    /// Resolved longitude.
    pub lon: f64,
    /// Estimated US standard timezone offset.
    pub tz_offset: i32,
    /// City, State or error message.
    pub label: String,
}

#[derive(Deserialize)]
#[cfg(not(target_arch = "wasm32"))]
struct ZipResp {
    places: Vec<ZipPlace>,
}

#[derive(Deserialize)]
#[cfg(not(target_arch = "wasm32"))]
struct ZipPlace {
    #[serde(rename = "place name")]
    place_name: String,
    #[serde(rename = "state abbreviation")]
    state_abbr: String,
    latitude: String,
    longitude: String,
}

/// Resolves a 5-digit US ZIP code via `https://api.zippopotam.us/us/<zip>`.
#[cfg(not(target_arch = "wasm32"))]
fn lookup_us_zip(zip: &str) -> Result<ZipLookupResult> {
    let trimmed = zip.trim();
    if trimmed.len() != 5 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        bail!("enter 5 digits");
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .user_agent(NWS_USER_AGENT)
        .build();
    let url = format!("https://api.zippopotam.us/us/{trimmed}");
    let resp: ZipResp = agent
        .get(&url)
        .call()
        .context("ZIP lookup failed")?
        .into_json()
        .context("invalid ZIP response")?;
    let place = resp.places.first().context("ZIP not found")?;
    let lat: f64 = place.latitude.parse().context("invalid lat")?;
    let lon: f64 = place.longitude.parse().context("invalid lon")?;
    let tz_offset = if lon > -85.0 {
        -5
    } else if lon > -102.0 {
        -6
    } else if lon > -115.0 {
        -7
    } else {
        -8
    };
    Ok(ZipLookupResult {
        ok: true,
        lat,
        lon,
        tz_offset,
        label: format!("{}, {}", place.place_name, place.state_abbr),
    })
}

/// Fetches current hourly and next-period forecast from `https://api.weather.gov`.
#[cfg(not(target_arch = "wasm32"))]
fn fetch_nws_weather(lat: f64, lon: f64) -> Result<WeatherData> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(12))
        .user_agent(NWS_USER_AGENT)
        .build();

    let points_url = format!("https://api.weather.gov/points/{lat:.4},{lon:.4}");
    let points: PointsResp = agent
        .get(&points_url)
        .set("Accept", "application/geo+json")
        .call()
        .context("weather.gov points request failed")?
        .into_json()
        .context("failed to parse weather.gov points JSON")?;

    let location_name = points
        .properties
        .relative_location
        .map(|r| format!("{}, {}", r.properties.city, r.properties.state))
        .unwrap_or_else(|| format!("{lat:.2}, {lon:.2}"));

    let hourly: ForecastResp = agent
        .get(&points.properties.forecast_hourly)
        .set("Accept", "application/geo+json")
        .call()
        .context("weather.gov hourly request failed")?
        .into_json()
        .context("failed to parse weather.gov hourly JSON")?;

    let cur = hourly
        .properties
        .periods
        .first()
        .context("weather.gov hourly returned no periods")?;

    let forecast_periods: Vec<DayForecast> = agent
        .get(&points.properties.forecast)
        .set("Accept", "application/geo+json")
        .call()
        .ok()
        .and_then(|r| r.into_json::<ForecastResp>().ok())
        .map(|f| {
            f.properties
                .periods
                .into_iter()
                .take(14)
                .map(|p| DayForecast {
                    name: p.name,
                    temp: p.temperature,
                    unit: p.temperature_unit,
                    short_forecast: p.short_forecast,
                    wind: format!("{} {}", p.wind_speed, p.wind_direction),
                })
                .collect()
        })
        .unwrap_or_default();

    let next_period = forecast_periods
        .get(1)
        .map(|p| format!("{}: {}°{} • {}", p.name, p.temp, p.unit, p.short_forecast))
        .unwrap_or_default();

    Ok(WeatherData {
        location_name,
        temp: cur.temperature,
        unit: cur.temperature_unit.clone(),
        short_forecast: cur.short_forecast.clone(),
        wind: format!("{} {}", cur.wind_speed, cur.wind_direction),
        humidity: cur
            .relative_humidity
            .as_ref()
            .and_then(|h| h.value)
            .map(|v| v.round() as i32),
        next_period,
        forecast_7day: forecast_periods,
    })
}

/// Web fallback: NTP over UDP is unavailable in the browser.
#[cfg(target_arch = "wasm32")]
fn query_sntp() -> Result<NtpStatus> {
    bail!("NTP unavailable in browser")
}

/// Web fallback: ZIP lookup via ureq is unavailable in the browser.
#[cfg(target_arch = "wasm32")]
fn lookup_us_zip(_zip: &str) -> Result<ZipLookupResult> {
    bail!("ZIP lookup unavailable in browser")
}

/// Web fallback: weather.gov fetch via ureq is unavailable in the browser.
#[cfg(target_arch = "wasm32")]
fn fetch_nws_weather(_lat: f64, _lon: f64) -> Result<WeatherData> {
    bail!("weather unavailable in browser")
}

/// Interval before retrying a failed web weather request.
#[cfg(target_arch = "wasm32")]
const WEATHER_RETRY_INTERVAL: Duration = Duration::from_secs(20);

/// Web weather worker: polls `api.weather.gov` via browser `fetch` every 15 minutes
/// (with fast 20-second retries on failure and automatic Open-Meteo CORS fallback).
#[cfg(target_arch = "wasm32")]
async fn weather_worker_web(state: Arc<Mutex<NetSnapshot>>, coords: Arc<Mutex<(f64, f64)>>) {
    let mut last_attempt: Option<crate::time::Instant> = None;
    let mut last_ok = false;
    let mut last_coords = (0.0_f64, 0.0_f64);
    loop {
        let cur_coords = coords.lock().map(|c| *c).unwrap_or((42.1675, -87.8970));
        let wait_dur = if last_ok {
            WEATHER_REFRESH_INTERVAL
        } else {
            WEATHER_RETRY_INTERVAL
        };
        let due = last_attempt.is_none_or(|t| t.elapsed() >= wait_dur) || cur_coords != last_coords;
        if due {
            last_coords = cur_coords;
            let fetched = match fetch_nws_weather_web(cur_coords.0, cur_coords.1).await {
                Ok(w) => Ok(w),
                Err(nws_err) => {
                    log::warn!("NWS web fetch failed ({nws_err:#}); trying Open-Meteo fallback");
                    fetch_open_meteo_weather_web(cur_coords.0, cur_coords.1)
                        .await
                        .map_err(|om_err| anyhow::anyhow!("NWS: {nws_err}; Open-Meteo: {om_err}"))
                }
            };
            match fetched {
                Ok(w) => {
                    last_ok = true;
                    log::info!(
                        "Web weather updated: {} {}{} ({})",
                        w.location_name,
                        w.temp,
                        w.unit,
                        w.short_forecast
                    );
                    if let Ok(mut guard) = state.lock() {
                        guard.weather = Some(w);
                        guard.weather_error = None;
                    }
                }
                Err(err) => {
                    last_ok = false;
                    log::warn!("Web weather fetch failed: {err:#}");
                    if let Ok(mut guard) = state.lock() {
                        guard.weather_error = Some(format!("{err}"));
                    }
                }
            }
            last_attempt = Some(crate::time::Instant::now());
        }
        crate::techhurts::web_sleep(5_000).await;
    }
}

/// Resolves a 5-digit US ZIP code via `api.zippopotam.us` using browser `fetch`.
#[cfg(target_arch = "wasm32")]
async fn lookup_us_zip_web(zip: &str) -> Result<ZipLookupResult> {
    let trimmed = zip.trim();
    if trimmed.len() != 5 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        bail!("Enter a 5-digit US ZIP");
    }
    let url = format!("https://api.zippopotam.us/us/{trimmed}");
    let bytes = crate::techhurts::web_fetch_bytes(&url).await?;
    #[derive(Deserialize)]
    struct ZipResp {
        places: Vec<ZipPlace>,
    }
    #[derive(Deserialize)]
    struct ZipPlace {
        #[serde(rename = "place name")]
        place_name: String,
        #[serde(rename = "state abbreviation")]
        state_abbr: String,
        latitude: String,
        longitude: String,
    }
    let resp: ZipResp = serde_json::from_slice(&bytes).context("invalid ZIP response")?;
    let p = resp.places.into_iter().next().context("ZIP not found")?;
    let lat: f64 = p.latitude.parse().context("invalid latitude")?;
    let lon: f64 = p.longitude.parse().context("invalid longitude")?;
    let tz_offset = (lon / 15.0).round().clamp(-10.0, -4.0) as i32;
    Ok(ZipLookupResult {
        ok: true,
        lat,
        lon,
        tz_offset,
        label: format!("{}, {}", p.place_name, p.state_abbr),
    })
}

/// Fetches current hourly and 7-day forecast from `api.weather.gov` through
/// the browser `fetch` API, falling back to 7-day periods if `forecastHourly` fails.
#[cfg(target_arch = "wasm32")]
async fn fetch_nws_weather_web(lat: f64, lon: f64) -> Result<WeatherData> {
    let points_url = format!("https://api.weather.gov/points/{lat:.4},{lon:.4}");
    let points_bytes = crate::techhurts::web_fetch_bytes(&points_url).await?;
    let points: PointsResp =
        serde_json::from_slice(&points_bytes).context("failed to parse weather.gov points JSON")?;

    let location_name = points
        .properties
        .relative_location
        .map(|r| format!("{}, {}", r.properties.city, r.properties.state))
        .unwrap_or_else(|| format!("{lat:.2}, {lon:.2}"));

    let forecast_bytes = crate::techhurts::web_fetch_bytes(&points.properties.forecast).await;
    let forecast_periods: Vec<DayForecast> = forecast_bytes
        .ok()
        .and_then(|b| serde_json::from_slice::<ForecastResp>(&b).ok())
        .map(|f| {
            f.properties
                .periods
                .into_iter()
                .take(14)
                .map(|p| DayForecast {
                    name: p.name,
                    temp: p.temperature,
                    unit: p.temperature_unit,
                    short_forecast: p.short_forecast,
                    wind: format!("{} {}", p.wind_speed, p.wind_direction),
                })
                .collect()
        })
        .unwrap_or_default();

    let hourly_cur = crate::techhurts::web_fetch_bytes(&points.properties.forecast_hourly)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<ForecastResp>(&b).ok())
        .and_then(|h| h.properties.periods.into_iter().next());

    let next_period = forecast_periods
        .get(1)
        .map(|p| format!("{}: {}°{} • {}", p.name, p.temp, p.unit, p.short_forecast))
        .unwrap_or_default();

    if let Some(cur) = hourly_cur {
        Ok(WeatherData {
            location_name,
            temp: cur.temperature,
            unit: cur.temperature_unit,
            short_forecast: cur.short_forecast,
            wind: format!("{} {}", cur.wind_speed, cur.wind_direction),
            humidity: cur
                .relative_humidity
                .as_ref()
                .and_then(|h| h.value)
                .map(|v| v.round() as i32),
            next_period,
            forecast_7day: forecast_periods,
        })
    } else if let Some(first) = forecast_periods.first().cloned() {
        Ok(WeatherData {
            location_name,
            temp: first.temp,
            unit: first.unit,
            short_forecast: first.short_forecast,
            wind: first.wind,
            humidity: None,
            next_period,
            forecast_7day: forecast_periods,
        })
    } else {
        bail!("weather.gov returned no hourly or 7-day periods")
    }
}

/// Fetches current + 7-day weather from Open-Meteo (`access-control-allow-origin: *`)
/// as a CORS-friendly fallback when `api.weather.gov` is unavailable.
#[cfg(target_arch = "wasm32")]
async fn fetch_open_meteo_weather_web(lat: f64, lon: f64) -> Result<WeatherData> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}\
         &current=temperature_2m,relative_humidity_2m,weather_code,wind_speed_10m\
         &daily=temperature_2m_max,temperature_2m_min,weather_code\
         &temperature_unit=fahrenheit&wind_speed_unit=mph&timezone=auto"
    );
    let bytes = crate::techhurts::web_fetch_bytes(&url).await?;
    parse_open_meteo_weather(&bytes, lat, lon)
}

/// Maps a WMO weather interpretation code to a concise NWS-style forecast label.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn wmo_code_to_forecast(code: i32) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly Sunny",
        2 => "Partly Cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 | 56 | 57 => "Light Drizzle",
        61 | 63 | 65 | 66 | 67 | 80 | 81 | 82 => "Rain",
        71 | 73 | 75 | 77 | 85 | 86 => "Snow",
        95 | 96 | 99 => "Thunderstorm",
        _ => "Partly Cloudy",
    }
}

/// Parses an Open-Meteo JSON response into [`WeatherData`].
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse_open_meteo_weather(bytes: &[u8], lat: f64, lon: f64) -> Result<WeatherData> {
    #[derive(Deserialize)]
    struct OmResp {
        current: OmCurrent,
        daily: Option<OmDaily>,
    }
    #[derive(Deserialize)]
    struct OmCurrent {
        temperature_2m: f32,
        relative_humidity_2m: Option<f32>,
        weather_code: i32,
        wind_speed_10m: f32,
    }
    #[derive(Deserialize)]
    struct OmDaily {
        time: Vec<String>,
        temperature_2m_max: Vec<f32>,
        temperature_2m_min: Vec<f32>,
        weather_code: Vec<i32>,
    }

    let om: OmResp = serde_json::from_slice(bytes).context("failed to parse Open-Meteo JSON")?;
    let mut forecast_7day = Vec::new();
    if let Some(daily) = om.daily {
        for i in 0..daily.time.len().min(7) {
            let label = daily.time.get(i).cloned().unwrap_or_default();
            let hi = daily.temperature_2m_max.get(i).copied().unwrap_or(om.current.temperature_2m);
            let lo = daily.temperature_2m_min.get(i).copied().unwrap_or(hi);
            let desc = wmo_code_to_forecast(daily.weather_code.get(i).copied().unwrap_or(0));
            forecast_7day.push(DayForecast {
                name: label.clone(),
                temp: hi.round() as i32,
                unit: "F".to_owned(),
                short_forecast: desc.to_owned(),
                wind: String::new(),
            });
            forecast_7day.push(DayForecast {
                name: format!("{label} Night"),
                temp: lo.round() as i32,
                unit: "F".to_owned(),
                short_forecast: desc.to_owned(),
                wind: String::new(),
            });
        }
    }
    let next_period = forecast_7day
        .get(1)
        .map(|p| format!("Low {}°{} • {}", p.temp, p.unit, p.short_forecast))
        .unwrap_or_default();

    Ok(WeatherData {
        location_name: format!("{lat:.2}, {lon:.2}"),
        temp: om.current.temperature_2m.round() as i32,
        unit: "F".to_owned(),
        short_forecast: wmo_code_to_forecast(om.current.weather_code).to_owned(),
        wind: format!("{} mph", om.current.wind_speed_10m.round() as i32),
        humidity: om.current.relative_humidity_2m.map(|v| v.round() as i32),
        next_period,
        forecast_7day,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_meteo_parser_extracts_current_and_7day() {
        let json = br#"{
            "current": {
                "temperature_2m": 34.6,
                "relative_humidity_2m": 68.0,
                "weather_code": 2,
                "wind_speed_10m": 9.4
            },
            "daily": {
                "time": ["2026-12-13", "2026-12-14"],
                "temperature_2m_max": [38.2, 41.0],
                "temperature_2m_min": [24.7, 29.1],
                "weather_code": [2, 61]
            }
        }"#;
        let w = parse_open_meteo_weather(json, 42.1675, -87.8970).expect("valid Open-Meteo JSON");
        assert_eq!(w.temp, 35);
        assert_eq!(w.unit, "F");
        assert_eq!(w.short_forecast, "Partly Cloudy");
        assert_eq!(w.wind, "9 mph");
        assert_eq!(w.humidity, Some(68));
        assert_eq!(w.forecast_7day.len(), 4);
        assert_eq!(w.forecast_7day[2].short_forecast, "Rain");
    }
}
