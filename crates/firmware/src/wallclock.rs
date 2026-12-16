//! The device's notion of "now" (UTC unix seconds).
//!
//! The PCF85063 RTC (battery-backed, crystal) is the source of truth: it is
//! read at boot and after every light sleep (the CPU's own timer drifts badly
//! while asleep). The phone corrects both whenever it sends a `T` line.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use esp_idf_svc::hal::i2c::I2cDriver;

static BASE: Mutex<Option<(i64, Instant)>> = Mutex::new(None);
static TRUSTED: AtomicBool = AtomicBool::new(false);

/// Sets the current time.
pub fn set(unix: i64, trusted: bool) {
    *BASE.lock().unwrap() = Some((unix, Instant::now()));
    TRUSTED.store(trusted, Ordering::Relaxed);
}

/// Reloads the time from the RTC. Returns false if the RTC has no valid time.
pub fn sync_from_rtc(i2c: &mut I2cDriver<'_>) -> bool {
    match crate::rtc::read_unix(i2c) {
        Ok(Some(t)) => {
            let prev = now();
            set(t, true);
            if prev != 0 {
                log::info!("clock: from RTC {t} (was off by {} s)", prev - t);
            } else {
                log::info!("clock: from RTC {t}");
            }
            true
        }
        Ok(None) => {
            log::warn!("clock: RTC lost power, time invalid");
            false
        }
        Err(e) => {
            log::error!("clock: RTC read failed: {e}");
            false
        }
    }
}

/// Current UTC unix time (0 before the clock is established).
pub fn now() -> i64 {
    match *BASE.lock().unwrap() {
        Some((unix, at)) => unix + at.elapsed().as_secs() as i64,
        None => 0,
    }
}

pub fn trusted() -> bool {
    TRUSTED.load(Ordering::Relaxed)
}
