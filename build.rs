// Rust guideline compliant 2026-02-21

//! Injects the build version into the crate.
//!
//! `PF_VERSION` (set by scripts/version.sh in CI) wins; otherwise local/dev
//! builds get `yy.mmdd.00-dev` computed from the host UTC date at build time.

use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let version = std::env::var("PF_VERSION").unwrap_or_else(|_| dev_version());
    println!("cargo:rustc-env=PF_VERSION={version}");
    println!("cargo:rerun-if-env-changed=PF_VERSION");
}

/// `yy.mmdd.00-dev` from the current UTC date (build.rs runs on the host,
/// so std time is available even for wasm targets).
fn dev_version() -> String {
    const SECS_PER_DAY: u64 = 86_400;
    let Ok(d) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return "00.0000.00-dev".to_owned();
    };
    let days = d.as_secs() / SECS_PER_DAY;
    // Civil-date conversion (days since 1970-01-01 -> y/m/d), Howard Hinnant algorithm.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{}.{:02}{:02}.00-dev", y % 100, m, d)
}