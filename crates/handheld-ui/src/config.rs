//! Persisted device configuration (`cfg1` in NVS):
//! - Usage mode: [`DeviceMode::Launcher`] (full 3x3 grid) vs
//!   [`DeviceMode::TodayOnly`] (boots straight into `Dzisiaj`).
//! - Launcher 3x3 grid slots: which apps are installed/visible and in which
//!   exact slot (0..9), editable both on the handheld and from the phone.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::app::{AppId, Platform};
use crate::blob::{Reader, Writer};

pub const STORAGE_KEY: &str = "cfg1";
const VERSION: u8 = 2;
pub const SLOTS: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DeviceMode {
    /// Full 3x3 Launcher grid (default).
    Launcher = 0,
    /// Focus mode: boots straight into `Dzisiaj`, PWR double-click returns to `Dzisiaj`.
    TodayOnly = 1,
}

impl DeviceMode {
    pub fn from_u8(v: u8) -> Self {
        if v == 1 { Self::TodayOnly } else { Self::Launcher }
    }

    pub fn label(self) -> &'static str {
        match self {
            DeviceMode::Launcher => "Launcher",
            DeviceMode::TodayOnly => "Dzisiaj",
        }
    }
}

/// Stable 1-byte storage ID for each launchable app (0 = empty slot).
pub fn app_code(app: AppId) -> u8 {
    match app {
        AppId::FlightRadar => 1,
        AppId::Languages => 2,
        AppId::Poker => 3,
        AppId::Scrabble => 4,
        AppId::WhatsApp => 5,
        AppId::Notes => 6,
        AppId::GeminiAssistant => 7,
        AppId::MediaRemote => 8,
        AppId::Today => 9,
        AppId::Qr => 10,
        AppId::Learning => 11,
        AppId::Launcher => 0,
    }
}

pub fn app_from_code(code: u8) -> Option<AppId> {
    match code {
        1 => Some(AppId::FlightRadar),
        2 => Some(AppId::Languages),
        3 => Some(AppId::Poker),
        4 => Some(AppId::Scrabble),
        5 => Some(AppId::WhatsApp),
        6 => Some(AppId::Notes),
        7 => Some(AppId::GeminiAssistant),
        8 => Some(AppId::MediaRemote),
        9 => Some(AppId::Today),
        10 => Some(AppId::Qr),
        11 => Some(AppId::Learning),
        _ => None,
    }
}

/// Stable ASCII protocol token for `CF` lines from the phone companion app.
pub fn app_token(app: AppId) -> &'static str {
    match app {
        AppId::FlightRadar => "radar",
        AppId::Languages => "lang",
        AppId::Poker => "poker",
        AppId::Scrabble => "scrabble",
        AppId::WhatsApp => "chat",
        AppId::Notes => "notes",
        AppId::GeminiAssistant => "gemini",
        AppId::MediaRemote => "media",
        AppId::Today => "today",
        AppId::Qr => "qr",
        AppId::Learning => "learn",
        AppId::Launcher => "-",
    }
}

pub fn app_from_token(tok: &str) -> Option<AppId> {
    match tok.trim() {
        "radar" => Some(AppId::FlightRadar),
        "lang" => Some(AppId::Languages),
        "poker" => Some(AppId::Poker),
        "scrabble" => Some(AppId::Scrabble),
        "chat" => Some(AppId::WhatsApp),
        "notes" => Some(AppId::Notes),
        "gemini" => Some(AppId::GeminiAssistant),
        "media" => Some(AppId::MediaRemote),
        "today" => Some(AppId::Today),
        "qr" => Some(AppId::Qr),
        "learn" => Some(AppId::Learning),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceConfig {
    pub mode: DeviceMode,
    pub slots: [Option<AppId>; SLOTS],
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            mode: DeviceMode::Launcher,
            slots: [
                Some(AppId::FlightRadar),
                Some(AppId::Learning),
                Some(AppId::Qr),
                Some(AppId::WhatsApp),
                Some(AppId::Notes),
                Some(AppId::GeminiAssistant),
                Some(AppId::MediaRemote),
                None,
                Some(AppId::Today),
            ],
        }
    }
}

impl DeviceConfig {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        ctx.load_vec(STORAGE_KEY, 32)
            .and_then(|b| Self::decode(&b))
            .unwrap_or_default()
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        ctx.save(STORAGE_KEY, &self.encode());
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(VERSION).u8(self.mode as u8);
        for slot in self.slots {
            w.u8(slot.map_or(0, app_code));
        }
        w.finish()
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let ver = r.u8()?;
        if ver != 1 && ver != VERSION {
            return None;
        }
        let mode = DeviceMode::from_u8(r.u8()?);
        let mut slots = [None; SLOTS];
        let mut seen = 0u32;
        for slot in &mut slots {
            let code = r.u8()?;
            if let Some(app) = app_from_code(code) {
                let bit = 1u32 << code;
                if seen & bit == 0 {
                    seen |= bit;
                    *slot = Some(app);
                }
            }
        }
        // Migrate v1 configs: group Languages/Poker/Scrabble into Learning and add QR cleanly.
        if ver == 1 {
            let mut placed_learn = false;
            for slot in &mut slots {
                if matches!(*slot, Some(AppId::Languages | AppId::Poker | AppId::Scrabble)) {
                    if !placed_learn {
                        *slot = Some(AppId::Learning);
                        placed_learn = true;
                    } else {
                        *slot = None;
                    }
                }
            }
            if !slots.contains(&Some(AppId::Qr)) {
                if let Some(empty) = slots.iter_mut().find(|s| s.is_none()) {
                    *empty = Some(AppId::Qr);
                }
            }
        }
        // Guarantee at least one app is always launchable.
        if slots.iter().all(Option::is_none) {
            return Some(Self { mode, ..Self::default() });
        }
        Some(Self { mode, slots })
    }

    /// Parses a phone `CF` payload: `mode` (`0`|`1`) and comma-separated 9 slot tokens.
    pub fn from_wire(mode_v: u8, csv: &str) -> Option<Self> {
        let mode = match mode_v {
            0 => DeviceMode::Launcher,
            1 => DeviceMode::TodayOnly,
            _ => return None,
        };
        let mut slots = [None; SLOTS];
        let mut seen = 0u32;
        let mut count = 0usize;
        for (i, tok) in csv.split(',').enumerate() {
            if i >= SLOTS {
                return None;
            }
            count += 1;
            if let Some(app) = app_from_token(tok) {
                let bit = 1u32 << app_code(app);
                if seen & bit == 0 {
                    seen |= bit;
                    slots[i] = Some(app);
                }
            }
        }
        if count != SLOTS || slots.iter().all(Option::is_none) {
            return None;
        }
        Some(Self { mode, slots })
    }

    pub fn to_wire(&self) -> String {
        let mut parts = Vec::with_capacity(SLOTS);
        for s in self.slots {
            parts.push(s.map_or("-", app_token));
        }
        format!("{}\t{}", self.mode as u8, parts.join(","))
    }

    pub fn installed_count(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    pub fn slot_of(&self, app: AppId) -> Option<usize> {
        self.slots.iter().position(|&s| s == Some(app))
    }

    /// Installs `app` into the first empty slot, or uninstalls it (never removing
    /// the last remaining app so the device is never stranded).
    pub fn toggle_app(&mut self, app: AppId) -> bool {
        if let Some(idx) = self.slot_of(app) {
            if self.installed_count() <= 1 {
                return false;
            }
            self.slots[idx] = None;
            true
        } else if let Some(empty) = self.slots.iter().position(Option::is_none) {
            self.slots[empty] = Some(app);
            true
        } else {
            false
        }
    }

    /// Moves the app currently at `slot` to the next/previous grid slot (swapping).
    pub fn shift_slot(&mut self, slot: usize, delta: i8) -> usize {
        let target = ((slot as isize + delta as isize).rem_euclid(SLOTS as isize)) as usize;
        self.slots.swap(slot, target);
        target
    }

    /// Preferred initial selection in the Launcher: `Today` if present, else first populated slot.
    pub fn default_selected(&self) -> usize {
        self.slot_of(AppId::Today)
            .or_else(|| self.slots.iter().position(Option::is_some))
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn config_roundtrips_and_parses_wire() {
        let mut p = MemoryPlatform::default();
        let mut cfg = DeviceConfig::default();
        assert_eq!(cfg.installed_count(), 8);
        assert_eq!(cfg.slot_of(AppId::Learning), Some(1));
        assert_eq!(cfg.slot_of(AppId::Qr), Some(2));
        assert!(cfg.toggle_app(AppId::Notes));
        assert_eq!(cfg.installed_count(), 7);
        assert!(cfg.slot_of(AppId::Notes).is_none());
        cfg.mode = DeviceMode::TodayOnly;
        cfg.shift_slot(8, -1); // swap Today from slot 8 to slot 7
        assert_eq!(cfg.slot_of(AppId::Today), Some(7));

        cfg.save(&mut p);
        assert_eq!(DeviceConfig::load(&mut p), cfg);

        let parsed = DeviceConfig::from_wire(1, "radar,-,poker,-,-,-,-,today,-").unwrap();
        assert_eq!(parsed.mode, DeviceMode::TodayOnly);
        assert_eq!(parsed.installed_count(), 3);
        assert_eq!(parsed.slot_of(AppId::Today), Some(7));
    }

    #[test]
    fn cannot_uninstall_last_app() {
        let mut cfg = DeviceConfig::from_wire(0, "-,-,-,-,-,-,-,-,today").unwrap();
        assert!(!cfg.toggle_app(AppId::Today));
        assert_eq!(cfg.installed_count(), 1);
    }
}
