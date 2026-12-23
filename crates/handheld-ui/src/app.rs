//! Core App Engine types (Architecture §3.2).

use alloc::string::ToString;

use crate::display::DisplayBuffer;
use crate::input::Button;
use crate::proto::{FromPhone, ToPhone, VoicePurpose};

/// Every module selectable from the launcher (PRD §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppId {
    Launcher,
    /// Unified daily learning & revision stream ("Dzisiaj").
    Today,
    /// WhatsApp messages from allow-listed contacts via the phone companion app.
    WhatsApp,
    MediaRemote,
    GeminiAssistant,
    /// Flashcard courses (Russian, German, Italian).
    Languages,
    /// Polish Scrabble word study (2-letter, 3-letter, bingos, words with Ź).
    Scrabble,
    /// Voice notes / journal.
    Notes,
    /// Preflop poker range trainer + 13x13 charts.
    Poker,
    /// Real-time nearby flights on a radar map.
    FlightRadar,
    /// Offline QR code wallet synced from the phone companion app.
    Qr,
    /// Learning folder tile (`Nauka`) containing Languages, Poker, and Scrabble.
    Learning,
}

impl AppId {
    /// All apps/folders that can be placed on the 3x3 launcher grid.
    pub const LAUNCHABLE: [AppId; 11] = [
        AppId::FlightRadar,
        AppId::Learning,
        AppId::Qr,
        AppId::WhatsApp,
        AppId::Notes,
        AppId::GeminiAssistant,
        AppId::MediaRemote,
        AppId::Today,
        AppId::Languages,
        AppId::Poker,
        AppId::Scrabble,
    ];

    /// Apps grouped inside the `Nauka` (`AppId::Learning`) folder screen.
    pub const LEARNING_APPS: [AppId; 3] = [
        AppId::Languages,
        AppId::Poker,
        AppId::Scrabble,
    ];

    /// Short label used on launcher tiles (fits a 62 px tile in `Face::Small`).
    pub fn name(self) -> &'static str {
        match self {
            AppId::Launcher => "Launcher",
            AppId::Today => "Dzisiaj",
            AppId::WhatsApp => "Czat",
            AppId::MediaRemote => "Media",
            AppId::GeminiAssistant => "Gemini",
            AppId::Languages => "Języki",
            AppId::Scrabble => "Scrabble",
            AppId::Notes => "Notatki",
            AppId::Poker => "Poker",
            AppId::FlightRadar => "Radar",
            AppId::Qr => "QR",
            AppId::Learning => "Nauka",
        }
    }
}

/// Input / system events delivered to the active app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemEvent {
    /// A debounced button gesture. `long_press` is true once the button has
    /// been held past the long-press threshold.
    ButtonPress { button: Button, long_press: bool },
    /// A touch-down at display coordinates (0..200, 0..200).
    TouchTap { x: u16, y: u16 },
    /// "Go back one level". The shell produces it from a tap on the header or
    /// on the left third of the screen (Kindle-style, unmarked) — everywhere
    /// except the launcher.
    Back,
}

/// Taps with `x` below this (left third of the 200 px screen) mean Back.
pub const BACK_ZONE_X: u16 = 67;

/// How much of the screen needs to be pushed to the panel. Ordered, so
/// merging requests is `max` (`Full` wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RedrawScope {
    /// Fast partial waveform (~0.3 s).
    Partial,
    /// Full waveform (flashes, clears ghosting).
    Full,
}

/// What an app wants the shell to do after handling an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppAction {
    None,
    Redraw(RedrawScope),
    /// Switch to another app. `AppId::Launcher` returns to the menu.
    SwitchApp(AppId),
}

impl AppAction {
    /// The common case: redraw with the fast partial waveform.
    pub const REDRAW: Self = AppAction::Redraw(RedrawScope::Partial);
}

/// Why a note recording couldn't start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordError {
    /// Not supported here.
    Unavailable,
    /// No recording storage (flash partition missing).
    NoStorage,
    /// Storage full of recordings the phone hasn't taken yet.
    Full,
    NoMicrophone,
}

/// Services the hardware provides to apps (implemented by the firmware, and
/// by an in-memory fake in tests).
pub trait Platform {
    /// Current study day: days since 2026-01-01, rolling over at 04:00 local.
    fn today(&self) -> u16;
    /// Reads a persisted blob into `buf`; returns its length if present.
    fn load(&mut self, key: &str, buf: &mut [u8]) -> Option<usize>;
    /// Reads a persisted blob of at most `max` bytes (a larger one doesn't load).
    fn load_vec(&mut self, key: &str, max: usize) -> Option<alloc::vec::Vec<u8>> {
        let mut buf = alloc::vec![0u8; max];
        let n = self.load(key, &mut buf)?;
        buf.truncate(n);
        Some(buf)
    }
    /// Persists a blob (best effort; errors are logged by the platform).
    fn save(&mut self, key: &str, data: &[u8]);
    /// Deletes a persisted blob (no-op if absent).
    fn remove(&mut self, key: &str);
    /// Short running firmware label (e.g. `"8c22a19 (ota_1)"`), if known.
    fn firmware_label(&self) -> Option<alloc::string::String> {
        None
    }
    /// False if the wall clock may be wrong (RTC lost power and no time sync).
    fn clock_trusted(&self) -> bool {
        true
    }
    /// Speak `text` in language `lang` (BCP-47, e.g. "ru-RU"). Best effort,
    /// asynchronous; a no-op where audio isn't available.
    fn speak(&mut self, _lang: &str, _text: &str) {}
    /// Current unix time (0 if unknown).
    fn now_unix(&self) -> i64 {
        0
    }
    /// Sends one protocol line to the phone; false if not connected.
    fn send_chat(&mut self, _line: &str) -> bool {
        false
    }
    /// [`Self::send_chat`] for a typed line.
    fn send(&mut self, msg: ToPhone<'_>) -> bool {
        self.send_chat(&msg.to_string())
    }
    /// Starts streaming the microphone to the phone as voice recording `id`;
    /// false if no phone is connected.
    /// A fresh id for a request to the phone (voice recordings, Powiedz to
    /// situations). Never reused while running, so a late reply to a request
    /// from an earlier visit to an app can't match a new one.
    fn next_request_id(&mut self) -> u32;

    fn voice_start(&mut self, _id: u32, _purpose: VoicePurpose) -> bool {
        false
    }
    /// Stops the recording (`cancel`: the phone should drop it).
    fn voice_stop(&mut self, _cancel: bool) {}
    /// Send a media key to the connected phone (no-op if none).
    fn media_key(&mut self, _key: crate::remote::MediaKey) {}
    /// Starts recording note audio `id` to local storage (streamed live to
    /// the phone too when connected). `append_to`: note to extend, or 0.
    fn note_record_start(&mut self, _id: u32, _append_to: u32) -> Result<(), RecordError> {
        Err(RecordError::Unavailable)
    }
    /// Stops the recording; returns its length in seconds (0 = too short,
    /// discarded). `cancel` discards it.
    fn note_record_stop(&mut self, _cancel: bool) -> u32 {
        0
    }
    /// Stops the speaker and tells the phone to stop streaming speech.
    fn stop_speech(&mut self) {}
    /// A live conversation runs while `on`. (The device firmware keeps fixed
    /// link parameters, see its `ble::poll`, so it ignores this; the test
    /// platform records it.)
    fn hold_link(&mut self, _on: bool) {}
}

/// A launcher-hosted application module.
///
/// Resource isolation (FR-3.1): anything acquired in `on_mount` must be
/// released in `on_unmount`, which the shell calls before returning to the
/// launcher.
pub trait App {
    fn id(&self) -> AppId;
    fn on_mount(&mut self, _ctx: &mut dyn Platform) {}
    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction;
    fn render(&self, display: &mut DisplayBuffer);
    fn on_unmount(&mut self, _ctx: &mut dyn Platform) {}
    /// True if the current screen is a plain list where rapid BOOT "next"
    /// presses may be counted and applied before a single refresh. Screens
    /// where a buffered press could act on something the user hasn't seen
    /// (cards, confirmations) must return false.
    fn coalesce_navigation(&self) -> bool {
        false
    }
    /// True if a tap on the left third of this screen means Back. Only the
    /// launcher returns false (nothing to go back to; rows stay tappable).
    fn back_zone(&self) -> bool {
        true
    }
    /// Where the screen's bottom buttons start, if it has any: taps from this
    /// y down belong to them, also inside the left-third back zone.
    fn button_row_top(&self) -> Option<i32> {
        None
    }
    /// A line from the phone for this app (see [`FromPhone::owner`]) while
    /// it is open.
    fn phone(&mut self, _msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        None
    }
    /// True if presses and taps reach the app while the speaker plays (it
    /// stops the speech itself where needed). Otherwise the firmware turns
    /// any input during playback into "stop".
    fn handles_input_while_speaking(&self) -> bool {
        false
    }
}
