//! Offline QR code wallet (`Kody QR`), synced from the phone companion app.
//!
//! Codes are stored as compact packed bit-matrices in NVS (`qr1`) so any QR
//! version up to 65×65 (v12) renders offline with razor-sharp integer module
//! scaling and a clean white quiet zone on the 200×200 e-ink panel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::display::{DisplayBuffer, HEIGHT, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{FromPhone, QrLine};
use crate::text::{self, Face};
use crate::widgets::{self, HEADER_H, INK};

pub const STORAGE_KEY: &str = "qr1";
const VERSION: u8 = 1;
pub const MAX_CODES: usize = 16;
pub const MIN_SIZE: u8 = 21;
pub const MAX_SIZE: u8 = 65;
const MAX_BLOB: usize = 4096;

/// One saved QR code bit-matrix (MSB-first row-major bits; 1 = dark module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrCode {
    pub label: String,
    pub size: u8,
    pub bits: Vec<u8>,
}

impl QrCode {
    pub fn expected_bytes(size: u8) -> usize {
        ((size as usize) * (size as usize)).div_ceil(8)
    }

    pub fn is_valid(&self) -> bool {
        (MIN_SIZE..=MAX_SIZE).contains(&self.size) && self.bits.len() == Self::expected_bytes(self.size)
    }

    pub fn is_dark(&self, row: u8, col: u8) -> bool {
        let idx = (row as usize) * (self.size as usize) + (col as usize);
        let byte = self.bits.get(idx / 8).copied().unwrap_or(0);
        (byte & (0x80 >> (idx % 8))) != 0
    }
}

/// Persisted list of QR codes in NVS (`qr1`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QrStore {
    pub codes: Vec<QrCode>,
}

impl QrStore {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        ctx.load_vec(STORAGE_KEY, MAX_BLOB).and_then(|b| Self::decode(&b)).unwrap_or_default()
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        if self.codes.is_empty() {
            ctx.remove(STORAGE_KEY);
        } else {
            ctx.save(STORAGE_KEY, &self.encode());
        }
    }

    pub fn apply(&mut self, line: &QrLine) -> bool {
        match line {
            QrLine::Clear => {
                self.codes.clear();
                true
            }
            QrLine::Add { label, size, bits } => {
                let code = QrCode {
                    label: if label.trim().is_empty() { String::from("Kod QR") } else { String::from(label.trim()) },
                    size: *size,
                    bits: bits.clone(),
                };
                if !code.is_valid() {
                    return false;
                }
                if let Some(existing) = self.codes.iter_mut().find(|c| c.label == code.label) {
                    *existing = code;
                } else if self.codes.len() < MAX_CODES {
                    self.codes.push(code);
                } else {
                    return false;
                }
                true
            }
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(VERSION).u8(self.codes.len().min(MAX_CODES) as u8);
        for c in self.codes.iter().take(MAX_CODES) {
            w.str8(&c.label);
            w.u8(c.size);
            w.u16(c.bits.len() as u16);
            w.bytes(&c.bits);
        }
        w.finish()
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8()? != VERSION {
            return None;
        }
        let count = (r.u8()? as usize).min(MAX_CODES);
        let mut codes = Vec::with_capacity(count);
        for _ in 0..count {
            let label = r.str8()?;
            let size = r.u8()?;
            let blen = r.u16()? as usize;
            let bits = r.take(blen)?.to_vec();
            let code = QrCode { label, size, bits };
            if code.is_valid() {
                codes.push(code);
            }
        }
        Some(Self { codes })
    }
}

/// Decodes a lowercase/uppercase hex string into packed QR bits.
pub fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let b = hex.trim().as_bytes();
    if b.is_empty() || b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

enum View {
    Empty,
    List(ListMenu),
    Show { idx: usize, fullscreen: bool },
}

pub struct QrApp {
    store: QrStore,
    view: View,
}

impl Default for QrApp {
    fn default() -> Self {
        Self::new()
    }
}

impl QrApp {
    pub fn new() -> Self {
        Self { store: QrStore::default(), view: View::Empty }
    }

    fn reload(&mut self, ctx: &mut dyn Platform) {
        self.store = QrStore::load(ctx);
        self.view = match self.store.codes.len() {
            0 => View::Empty,
            1 => View::Show { idx: 0, fullscreen: false },
            n => View::List(ListMenu::new(n, 36, true)),
        };
    }

    fn list_items(&self) -> Vec<MenuItem> {
        self.store
            .codes
            .iter()
            .map(|c| MenuItem { title: c.label.clone(), detail: format!("{}×{} QR", c.size, c.size) })
            .collect()
    }
}

impl App for QrApp {
    fn id(&self) -> AppId {
        AppId::Qr
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.reload(ctx);
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        if matches!(msg, FromPhone::Qr(_)) {
            self.reload(ctx);
            return Some(if matches!(self.view, View::Show { .. }) {
                RedrawScope::Full
            } else {
                RedrawScope::Partial
            });
        }
        None
    }

    fn handle_event(&mut self, event: &SystemEvent, _ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            View::Empty => match *event {
                SystemEvent::Back | SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                    AppAction::SwitchApp(AppId::Launcher)
                }
                _ => AppAction::None,
            },
            View::List(menu) => match menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Select(idx) => {
                    if idx < self.store.codes.len() {
                        self.view = View::Show { idx, fullscreen: false };
                        AppAction::Redraw(RedrawScope::Full)
                    } else {
                        AppAction::None
                    }
                }
            },
            View::Show { idx, fullscreen } => {
                if *fullscreen {
                    return match *event {
                        SystemEvent::Back
                        | SystemEvent::TouchTap { .. }
                        | SystemEvent::ButtonPress { long_press: false, .. } => {
                            *fullscreen = false;
                            AppAction::Redraw(RedrawScope::Full)
                        }
                        _ => AppAction::None,
                    };
                }
                match *event {
                    SystemEvent::Back => {
                        if self.store.codes.len() > 1 {
                            self.view = View::List(ListMenu::new(self.store.codes.len(), 36, true));
                            AppAction::REDRAW
                        } else {
                            AppAction::SwitchApp(AppId::Launcher)
                        }
                    }
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                        if self.store.codes.len() > 1 {
                            *idx = (*idx + 1) % self.store.codes.len();
                            AppAction::Redraw(RedrawScope::Full)
                        } else {
                            *fullscreen = true;
                            AppAction::Redraw(RedrawScope::Full)
                        }
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false }
                    | SystemEvent::TouchTap { .. } => {
                        *fullscreen = true;
                        AppAction::Redraw(RedrawScope::Full)
                    }
                    _ => AppAction::None,
                }
            }
        }
    }

    fn coalesce_navigation(&self) -> bool {
        matches!(self.view, View::List(_))
    }

    fn back_zone(&self) -> bool {
        !matches!(self.view, View::Show { .. })
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Empty => {
                widgets::header(fb, "< Kody QR");
                text::draw_centered(fb, Face::Medium, "Brak kodów QR", 64, WIDTH as i32);
                text::draw_wrapped(
                    fb,
                    Face::Small,
                    "Zeskanuj lub dodaj kod QR w aplikacji na telefonie.",
                    Point::new(14, 100),
                    WIDTH as i32 - 28,
                    4,
                );
            }
            View::List(menu) => {
                let items = self.list_items();
                menu.render(fb, "< Kody QR", "", &items);
            }
            View::Show { idx, fullscreen } => {
                let Some(code) = self.store.codes.get(*idx) else {
                    widgets::header(fb, "< Kody QR");
                    return;
                };
                let top_y = if *fullscreen {
                    0
                } else {
                    let title = if self.store.codes.len() > 1 {
                        format!("< {} {}/{}", code.label, *idx + 1, self.store.codes.len())
                    } else {
                        format!("< {}", code.label)
                    };
                    widgets::header(fb, &title);
                    HEADER_H as i32
                };
                render_qr(fb, code, top_y);
            }
        }
    }
}

/// Computes optimal integer module scale and draws the QR centered in `y = top_y..HEIGHT`
/// with a pure-white quiet zone around all four edges.
pub fn render_qr(fb: &mut DisplayBuffer, code: &QrCode, top_y: i32) {
    let n = code.size as i32;
    if n <= 0 {
        return;
    }
    let avail_w = WIDTH as i32;
    let avail_h = HEIGHT as i32 - top_y;
    let side = avail_w.min(avail_h);

    // Prefer at least a 2-module quiet zone on each side (total n + 4 modules),
    // with a minimum 8 px white border for reliable optical scanning.
    let mut scale = (side / (n + 4)).max(1);
    while scale > 1 && side - scale * n < 16 {
        scale -= 1;
    }

    let qr_px = scale * n;
    let ox = (avail_w - qr_px) / 2;
    let oy = top_y + (avail_h - qr_px) / 2;
    let fill = PrimitiveStyle::with_fill(INK);
    let mod_size = Size::new(scale as u32, scale as u32);

    for r in 0..code.size {
        for c in 0..code.size {
            if code.is_dark(r, c) {
                let _ = Rectangle::new(Point::new(ox + (c as i32) * scale, oy + (r as i32) * scale), mod_size)
                    .into_styled(fill)
                    .draw(fb);
            }
        }
    }
}

/// Builds a synthetic valid-sized test QR code (with 3 finder squares) for tests/previews.
#[cfg(test)]
pub fn sample_qr(label: &str, size: u8) -> QrCode {
    let mut bits = alloc::vec![0u8; QrCode::expected_bytes(size)];
    let mut set = |r: u8, c: u8| {
        let idx = (r as usize) * (size as usize) + (c as usize);
        bits[idx / 8] |= 0x80 >> (idx % 8);
    };
    let finder = |set: &mut dyn FnMut(u8, u8), r0: u8, c0: u8| {
        for r in 0..7 {
            for c in 0..7 {
                if r == 0 || r == 6 || c == 0 || c == 6 || (2..=4).contains(&r) && (2..=4).contains(&c) {
                    set(r0 + r, c0 + c);
                }
            }
        }
    };
    finder(&mut set, 0, 0);
    finder(&mut set, 0, size - 7);
    finder(&mut set, size - 7, 0);
    QrCode { label: String::from(label), size, bits }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn store_roundtrips_and_applies_protocol() {
        let mut p = MemoryPlatform::default();
        let mut st = QrStore::default();
        let q1 = sample_qr("Ticket", 29);
        let q2 = sample_qr("WiFi", 25);
        assert!(st.apply(&QrLine::Add { label: q1.label.clone(), size: q1.size, bits: q1.bits.clone() }));
        assert!(st.apply(&QrLine::Add { label: q2.label.clone(), size: q2.size, bits: q2.bits.clone() }));
        st.save(&mut p);

        let loaded = QrStore::load(&mut p);
        assert_eq!(loaded.codes.len(), 2);
        assert_eq!(loaded.codes[0], q1);
        assert_eq!(loaded.codes[1], q2);

        // Replacing same label updates in place without duplicating.
        let mut st2 = loaded;
        assert!(st2.apply(&QrLine::Add { label: "Ticket".into(), size: 25, bits: q2.bits.clone() }));
        assert_eq!(st2.codes.len(), 2);
        assert_eq!(st2.codes[0].size, 25);

        // Clear removes all codes.
        assert!(st2.apply(&QrLine::Clear));
        st2.save(&mut p);
        assert!(QrStore::load(&mut p).codes.is_empty());
    }

    #[test]
    fn single_code_opens_directly_and_toggles_fullscreen() {
        let mut p = MemoryPlatform::default();
        let q = sample_qr("Pass", 29);
        let st = QrStore { codes: alloc::vec![q] };
        st.save(&mut p);

        let mut app = QrApp::new();
        app.on_mount(&mut p);
        assert!(!app.back_zone(), "showing QR disables left-third back zone");

        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
        assert!(fb.is_black(0, 0), "header visible initially");
        assert!(!fb.is_black(10, 40), "quiet zone is pure white");

        // Tap QR -> fullscreen (header hidden, full white quiet zone at top-left).
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p), AppAction::Redraw(RedrawScope::Full));
        let mut fb_full = DisplayBuffer::new();
        app.render(&mut fb_full);
        assert!(!fb_full.is_black(0, 0), "fullscreen hides header so top margin is white quiet zone");

        // Tap again exits fullscreen; Back returns directly to Launcher when only 1 code.
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p), AppAction::Redraw(RedrawScope::Full));
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn multi_code_opens_list_and_boot_cycles() {
        let mut p = MemoryPlatform::default();
        let st = QrStore { codes: alloc::vec![sample_qr("One", 25), sample_qr("Two", 29)] };
        st.save(&mut p);

        let mut app = QrApp::new();
        app.on_mount(&mut p);
        assert!(app.back_zone(), "list enables back zone");

        // Select first item -> View::Show(0) with full refresh.
        assert_eq!(
            app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p),
            AppAction::Redraw(RedrawScope::Full)
        );
        // BOOT cycles to second item.
        assert_eq!(
            app.handle_event(&SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, &mut p),
            AppAction::Redraw(RedrawScope::Full)
        );
        // Back returns to list, Back again returns to Launcher.
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn hex_decoder_rejects_bad_input() {
        assert_eq!(decode_hex("deadbeef"), Some(alloc::vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(decode_hex("0A1b"), Some(alloc::vec![0x0a, 0x1b]));
        assert_eq!(decode_hex(""), None);
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    #[ignore]
    fn dump_preview_frames() {
        use crate::launcher::Launcher;
        let save_pbm = |path: &str, fb: &DisplayBuffer| {
            let mut out = alloc::vec![];
            out.extend_from_slice(b"P5\n200 200\n255\n");
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    out.push(if fb.is_black(x, y) { 0 } else { 255 });
                }
            }
            std::fs::write(path, out).unwrap();
        };

        let mut p = MemoryPlatform::default();
        let mut l = Launcher::new();
        let mut fb = DisplayBuffer::new();
        l.render(&mut fb);
        save_pbm("/tmp/qr_prev_1_launcher.pgm", &fb);

        // Open Nauka folder (slot 1) -> shows Languages, Poker, Scrabble sub-grid.
        let (x1, y1) = Launcher::tile_center(1);
        l.handle_event(&SystemEvent::TouchTap { x: x1, y: y1 }, &mut p);
        fb.clear_white();
        l.render(&mut fb);
        save_pbm("/tmp/qr_prev_2_nauka.pgm", &fb);

        // Synthetic 25x25 QR preview (no personal payload)
        let mut q = sample_qr("Paczkomat", 25);
        // Add realistic timing & checkerboard data modules for visual inspection
        for r in 0..25u8 {
            for c in 0..25u8 {
                let in_finder = (r < 8 && c < 8) || (r < 8 && c >= 17) || (r >= 17 && c < 8);
                if !in_finder && ((r as usize * 7 + c as usize * 13 + (r ^ c) as usize) % 3 == 0) {
                    let idx = (r as usize) * 25 + (c as usize);
                    q.bits[idx / 8] |= 0x80 >> (idx % 8);
                }
            }
        }
        QrStore { codes: alloc::vec![q] }.save(&mut p);
        let mut app = QrApp::new();
        app.on_mount(&mut p);
        fb.clear_white();
        app.render(&mut fb);
        save_pbm("/tmp/qr_prev_3_qr_header.pgm", &fb);

        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p);
        fb.clear_white();
        app.render(&mut fb);
        save_pbm("/tmp/qr_prev_4_qr_full.pgm", &fb);
    }
}
