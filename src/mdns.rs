// Rust guideline compliant 2026-02-21

//! Zero-dependency mDNS / DNS-SD responder broadcasting `pictureframe.local`
//! and `_adb._tcp.local.` (port 5555) whenever ADB debugging is enabled.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use crate::time::Instant;

/// Standard mDNS multicast group (`224.0.0.251`).
const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

/// Standard mDNS UDP port (`5353`).
const MDNS_PORT: u16 = 5353;

/// ADB TCP debug port advertised in SRV records.
const ADB_PORT: u16 = 5555;

/// DNS record TTL in seconds for mDNS announcements.
const MDNS_TTL_SECS: u32 = 120;

/// Interval between unsolicited periodic mDNS announcements.
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(20);

/// Returns the device's current primary non-loopback IPv4 address (no network traffic sent).
pub fn local_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

/// Background mDNS/DNS-SD broadcaster for `<slug>.local` and `_adb._tcp.local.`.
pub struct MdnsBroadcaster {
    enabled: Arc<AtomicBool>,
    slug: Arc<Mutex<String>>,
}

impl MdnsBroadcaster {
    /// Spawns the background mDNS responder thread with the given mDNS hostname slug.
    pub fn start(initial_enabled: bool, initial_slug: String) -> Self {
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let slug = Arc::new(Mutex::new(initial_slug));
        let flag = Arc::clone(&enabled);
        let slug_bg = Arc::clone(&slug);
        let _ = thread::Builder::new()
            .name("mdns-responder".to_owned())
            .spawn(move || mdns_loop(flag, slug_bg));
        Self { enabled, slug }
    }

    /// Enables or disables mDNS broadcasting dynamically.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// Updates the advertised mDNS hostname slug (e.g., `"kitchen-frame"`).
    pub fn set_slug(&self, new_slug: String) {
        if let Ok(mut g) = self.slug.lock() {
            *g = new_slug;
        }
    }
}

/// Main mDNS loop: responds to queries and sends periodic multicast announcements while enabled.
fn mdns_loop(enabled: Arc<AtomicBool>, slug: Arc<Mutex<String>>) {
    let dest = SocketAddrV4::new(MDNS_ADDR, MDNS_PORT);
    // Bind an ephemeral UDP port so we never steal UDP 5353 from Quick Share's
    // `mdns_sd` responder (which caused `EADDRINUSE` races on Android), while
    // still multicasting periodic mDNS announcements to 224.0.0.251:5353.
    let sock = UdpSocket::bind("0.0.0.0:0");
    let Ok(sock) = sock else {
        log::warn!("mDNS: failed to bind UDP socket");
        return;
    };
    let _ = sock.join_multicast_v4(&MDNS_ADDR, &Ipv4Addr::UNSPECIFIED);
    let _ = sock.set_multicast_loop_v4(false);
    let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));

    let mut last_announce = Instant::now().checked_sub(ANNOUNCE_INTERVAL).unwrap_or_else(Instant::now);
    let mut was_enabled = false;
    let mut buf = [0u8; 1500];

    loop {
        let is_on = enabled.load(Ordering::Relaxed);
        if !is_on {
            was_enabled = false;
            thread::sleep(Duration::from_secs(1));
            continue;
        }

        let just_enabled = !was_enabled;
        was_enabled = true;

        let cur_slug = slug
            .lock()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_else(|| "pictureframe".to_owned());

        if (just_enabled || last_announce.elapsed() >= ANNOUNCE_INTERVAL)
            && let Some(ip) = local_ipv4() {
                let pkt = build_mdns_response(ip, &cur_slug);
                let _ = sock.send_to(&pkt, dest);
                last_announce = Instant::now();
            }

        // Answer incoming mDNS queries mentioning `<slug>` or `_adb`.
        if let Ok((n, _src)) = sock.recv_from(&mut buf)
            && n >= 12 {
                let flags = u16::from_be_bytes([buf[2], buf[3]]);
                let is_query = (flags & 0x8000) == 0;
                if is_query && query_matches_us(&buf[12..n], &cur_slug)
                    && let Some(ip) = local_ipv4() {
                        let pkt = build_mdns_response(ip, &cur_slug);
                        let _ = sock.send_to(&pkt, dest);
                    }
            }
    }
}

/// Checks whether a raw DNS question section contains `<slug>` or `_adb` (case-insensitive).
fn query_matches_us(qsection: &[u8], slug: &str) -> bool {
    let lower: Vec<u8> = qsection.iter().map(u8::to_ascii_lowercase).collect();
    contains_subslice(&lower, slug.as_bytes())
        || contains_subslice(&lower, b"pictureframe")
        || contains_subslice(&lower, b"_adb")
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Encodes a DNS name like `["pictureframe", "local"]` into wire-format labels.
fn write_name(out: &mut Vec<u8>, labels: &[&str]) {
    for lbl in labels {
        let b = lbl.as_bytes();
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out.push(0);
}

/// Appends a single DNS resource record to `out`.
fn write_rr(out: &mut Vec<u8>, name: &[&str], rtype: u16, class: u16, ttl: u32, rdata: &[u8]) {
    write_name(out, name);
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

/// Builds a standards-compliant mDNS response advertising:
/// - `pictureframe.local.` -> A (`ip`)
/// - `_adb._tcp.local.` -> PTR `pictureframe._adb._tcp.local.`
/// - `pictureframe._adb._tcp.local.` -> SRV `pictureframe.local.:5555`
/// - `_pictureframe._tcp.local.` -> PTR `pictureframe._pictureframe._tcp.local.`
fn build_mdns_response(ip: Ipv4Addr, slug: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(256);
    // DNS Header: ID=0, Flags=0x8400 (Response + Authoritative), QD=0, AN=4, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    // 1. A record: <slug>.local -> IPv4 (cache-flush bit 0x8001)
    write_rr(
        &mut pkt,
        &[slug, "local"],
        1, // TYPE A
        0x8001,
        MDNS_TTL_SECS,
        &ip.octets(),
    );

    // 2. PTR record: _adb._tcp.local -> <slug>._adb._tcp.local
    let mut ptr_adb = Vec::new();
    write_name(&mut ptr_adb, &[slug, "_adb", "_tcp", "local"]);
    write_rr(
        &mut pkt,
        &["_adb", "_tcp", "local"],
        12, // TYPE PTR
        0x0001,
        MDNS_TTL_SECS,
        &ptr_adb,
    );

    // 3. SRV record: <slug>._adb._tcp.local -> <slug>.local:5555
    let mut srv = Vec::new();
    srv.extend_from_slice(&0u16.to_be_bytes()); // priority
    srv.extend_from_slice(&0u16.to_be_bytes()); // weight
    srv.extend_from_slice(&ADB_PORT.to_be_bytes());
    write_name(&mut srv, &[slug, "local"]);
    write_rr(
        &mut pkt,
        &[slug, "_adb", "_tcp", "local"],
        33, // TYPE SRV
        0x8001,
        MDNS_TTL_SECS,
        &srv,
    );

    // 4. PTR record: _pictureframe._tcp.local -> <slug>._pictureframe._tcp.local
    let mut ptr_pf = Vec::new();
    write_name(&mut ptr_pf, &[slug, "_pictureframe", "_tcp", "local"]);
    write_rr(
        &mut pkt,
        &["_pictureframe", "_tcp", "local"],
        12, // TYPE PTR
        0x0001,
        MDNS_TTL_SECS,
        &ptr_pf,
    );

    pkt
}
