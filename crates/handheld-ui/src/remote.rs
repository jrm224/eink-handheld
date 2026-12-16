//! Phone link state shared between the firmware (BLE stack) and the UI
//! (header indicator, Media Remote screen), plus the media keys it can send.

use core::sync::atomic::{AtomicU8, Ordering};

/// Consumer-control keys sent to the phone over BLE HID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKey {
    PlayPause,
    Next,
    Previous,
    VolumeUp,
    VolumeDown,
    Mute,
    /// Opens the phone's default music app (HID "AL Consumer Control
    /// Configuration", KEYCODE_MUSIC on Android).
    Music,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStatus {
    /// Bluetooth not running.
    Off,
    /// Advertising, waiting for the phone to (re)connect.
    Waiting,
    /// A phone is connected.
    Connected,
}

static STATUS: AtomicU8 = AtomicU8::new(0);

pub fn set_status(s: LinkStatus) {
    STATUS.store(s as u8, Ordering::Relaxed);
}

pub fn status() -> LinkStatus {
    match STATUS.load(Ordering::Relaxed) {
        1 => LinkStatus::Waiting,
        2 => LinkStatus::Connected,
        _ => LinkStatus::Off,
    }
}
