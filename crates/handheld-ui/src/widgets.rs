//! Small drawing helpers shared by the launcher and apps.

use embedded_graphics::mono_font::{ascii::FONT_6X10, ascii::FONT_9X15_BOLD, MonoTextStyle};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle, RoundedRectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use alloc::string::String;
use alloc::vec::Vec;

use crate::app::SystemEvent;
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::proto::NL;
use crate::text::{self, Face};

pub const HEADER_H: u32 = 24;
/// Right-aligned header labels end here; the battery indicator sits to the right.
pub const HEADER_RIGHT_X: i32 = 122;

pub const INK: BinaryColor = BinaryColor::On;
pub const PAPER: BinaryColor = BinaryColor::Off;

/// Outlined rounded button.
pub fn button(fb: &mut DisplayBuffer, r: Rectangle) {
    let _ = RoundedRectangle::with_equal_corners(r, Size::new(6, 6)).into_styled(PrimitiveStyle::with_stroke(INK, 2)).draw(fb);
}

/// A row of equal-width buttons along the bottom of the screen.
#[derive(Debug, Clone, Copy)]
pub struct Bar {
    pub top: i32,
    pub h: u32,
    face: Face,
    /// Gap left and right of each button inside its slot.
    inset: i32,
}

impl Bar {
    /// Bottom button row (drills, note actions, recording screens).
    pub const NORMAL: Bar = Bar { top: 168, h: 30, face: Face::Body, inset: 2 };
    /// Bigger buttons: flashcards and confirmations.
    pub const BIG: Bar = Bar { top: 164, h: 32, face: Face::Medium, inset: 3 };

    /// Taps from this y down belong to the row (also inside the back zone).
    pub const fn hit_top(self) -> i32 {
        self.top - 4
    }

    /// Slot `[x0, x1)` for button `i` of `n` across `0..WIDTH` (no rightward drift).
    pub const fn slot_bounds(i: usize, n: usize) -> (i32, i32) {
        ((i * WIDTH as usize / n) as i32, ((i + 1) * WIDTH as usize / n) as i32)
    }

    /// Draws the labelled buttons (empty label = gap).
    pub fn draw(self, fb: &mut DisplayBuffer, labels: &[&str]) {
        let n = labels.len();
        for (i, label) in labels.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
            let (x0, x1) = Self::slot_bounds(i, n);
            let w = x1 - x0;
            button(fb, Rectangle::new(Point::new(x0 + self.inset, self.top), Size::new((w - 2 * self.inset) as u32, self.h)));
            let lw = text::width(self.face, label);
            text::draw_line(fb, self.face, label, Point::new(x0 + (w - lw) / 2, self.top + 8));
        }
    }

    /// Which of `n` buttons a tap at (x, y) hits. On 3+ button rows, ignores a
    /// 2 px dead zone on each side of internal seams so borderline taps never
    /// grade the neighboring button.
    pub fn hit(self, x: u16, y: u16, n: usize) -> Option<usize> {
        if (y as i32) < self.hit_top() || n == 0 {
            return None;
        }
        let idx = (x as usize * n / WIDTH as usize).min(n - 1);
        if n >= 3 {
            let (x0, x1) = Self::slot_bounds(idx, n);
            let xi = x as i32;
            if (idx > 0 && xi < x0 + 2) || (idx + 1 < n && xi >= x1 - 2) {
                return None;
            }
        }
        Some(idx)
    }

    /// [`Self::hit`] for a tap event.
    pub fn hit_event(self, event: &SystemEvent, n: usize) -> Option<usize> {
        match *event {
            SystemEvent::TouchTap { x, y } => self.hit(x, y, n),
            _ => None,
        }
    }
}

/// Top of [`Bar::NORMAL`], for layouts that end above it.
pub const BTN_TOP: i32 = Bar::NORMAL.top;

/// A two-button confirmation on [`Bar::BIG`] ("Anuluj" / "<do it>"): BOOT,
/// the left button, the header or Back say no; PWR or the right button yes.
/// `None` for long presses and other taps.
pub fn confirm_choice(event: &SystemEvent) -> Option<bool> {
    match *event {
        SystemEvent::Back => Some(false),
        SystemEvent::ButtonPress { long_press: true, .. } => None,
        SystemEvent::ButtonPress { button, .. } => Some(button == Button::Power),
        SystemEvent::TouchTap { x, y } => match Bar::BIG.hit(x, y, 2) {
            Some(i) => Some(i == 1),
            None => ((y as u32) < HEADER_H).then_some(false),
        },
    }
}

/// A long text shown a page at a time above a one-button bar: "Dalej" while
/// more follows, then a closing label (Gemini explanations in grammar drills,
/// conversation summaries). Newlines and [`NL`] start new lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagedText {
    lines: Vec<String>,
    page: usize,
}

impl PagedText {
    const MARGIN: i32 = 6;

    pub fn new(text: &str) -> Self {
        Self { lines: text::wrap(Face::Body, &text.replace(NL, "\n"), WIDTH as i32 - 2 * Self::MARGIN), page: 0 }
    }

    /// A one-line message, not wrapped.
    pub fn line(text: &str) -> Self {
        Self { lines: alloc::vec![text.into()], page: 0 }
    }

    /// Body lines per page.
    fn rows() -> usize {
        ((BTN_TOP - 4 - HEADER_H as i32 - 4) / text::line_height(Face::Body)) as usize
    }

    fn more(&self) -> bool {
        (self.page + 1) * Self::rows() < self.lines.len()
    }

    /// Turns to the next page; false on the last one.
    pub fn next(&mut self) -> bool {
        let more = self.more();
        self.page += more as usize;
        more
    }

    /// Next page, or back to the first after the last.
    pub fn next_wrap(&mut self) {
        if !self.next() {
            self.page = 0;
        }
    }

    /// The text with its own buttons (and a page number when it has more pages).
    pub fn render_bar(&self, fb: &mut DisplayBuffer, title: &str, labels: &[&str]) {
        let pages = self.lines.len().div_ceil(Self::rows()).max(1);
        header(fb, &if pages > 1 { alloc::format!("{title} {}/{pages}", self.page + 1) } else { title.into() });
        let mut y = HEADER_H as i32 + 4;
        for l in self.lines.iter().skip(self.page * Self::rows()).take(Self::rows()) {
            text::draw_line(fb, Face::Body, l, Point::new(Self::MARGIN, y));
            y += text::line_height(Face::Body);
        }
        Bar::NORMAL.draw(fb, labels);
    }

    /// The text above one button: "Dalej" while more follows, then `done`.
    pub fn render(&self, fb: &mut DisplayBuffer, title: &str, done: &str) {
        self.render_bar(fb, title, &[if self.more() { "Dalej" } else { done }]);
    }
}

/// `size`-px checkbox at (x, y), ticked or empty.
pub fn checkbox(fb: &mut DisplayBuffer, x: i32, y: i32, size: i32, checked: bool, color: BinaryColor) {
    let _ = Rectangle::new(Point::new(x, y), Size::new(size as u32, size as u32)).into_styled(PrimitiveStyle::with_stroke(color, 2)).draw(fb);
    if checked {
        tick(fb, [Point::new(x + 3, y + size / 2), Point::new(x + size * 2 / 5, y + size - 4), Point::new(x + size - 3, y + 3)], color);
    }
}

/// A check mark through three points (down-stroke, then up-stroke).
pub fn tick(fb: &mut DisplayBuffer, [a, b, c]: [Point; 3], color: BinaryColor) {
    let st = PrimitiveStyle::with_stroke(color, 2);
    let _ = Line::new(a, b).into_styled(st).draw(fb);
    let _ = Line::new(b, c).into_styled(st).draw(fb);
}

/// Microphone glyph centred on `c`, scaled by `s`.
pub fn mic_icon(fb: &mut DisplayBuffer, c: Point, s: i32) {
    let body = Rectangle::new(Point::new(c.x - 3 * s, c.y - 9 * s), Size::new(6 * s as u32, 12 * s as u32));
    let _ = RoundedRectangle::with_equal_corners(body, Size::new(3 * s as u32, 3 * s as u32))
        .into_styled(PrimitiveStyle::with_fill(INK))
        .draw(fb);
    let st = PrimitiveStyle::with_stroke(INK, s as u32 + 1);
    let _ = embedded_graphics::primitives::Arc::with_center(c, 14 * s as u32, 0.0.deg(), 180.0.deg()).into_styled(st).draw(fb);
    let _ = Line::new(Point::new(c.x, c.y + 7 * s), Point::new(c.x, c.y + 10 * s)).into_styled(st).draw(fb);
    let _ = Line::new(Point::new(c.x - 4 * s, c.y + 10 * s), Point::new(c.x + 4 * s, c.y + 10 * s)).into_styled(st).draw(fb);
}

/// "Recording" screen: big title, microphone, hint, bottom buttons.
/// "Usunąć?" with what would go; answered by [`confirm_choice`].
pub fn confirm_delete(fb: &mut DisplayBuffer, header_text: &str, what: &str) {
    header(fb, header_text);
    text::draw_centered(fb, Face::Large, "Usunąć?", 50, WIDTH as i32);
    text::draw_wrapped(fb, Face::Body, what, Point::new(10, 85), WIDTH as i32 - 20, 3);
    Bar::BIG.draw(fb, &["Nie", "Usuń"]);
}

/// The Recording screen of spoken answers.
pub fn speak_screen(fb: &mut DisplayBuffer) {
    recording_screen(fb, "Mów…", "dotknij, gdy skończysz", &["Gotowe"]);
}

/// A screen's centred "working on it" line.
pub fn waiting(fb: &mut DisplayBuffer, label: &str) {
    text::draw_centered(fb, Face::Medium, label, 90, WIDTH as i32);
}

pub fn recording_screen(fb: &mut DisplayBuffer, title: &str, hint: &str, buttons: &[&str]) {
    text::draw_centered(fb, Face::Large, title, 34, WIDTH as i32);
    mic_icon(fb, Point::new(WIDTH as i32 / 2, 100), 3);
    text::draw_centered(fb, Face::Small, hint, 140, WIDTH as i32);
    Bar::NORMAL.draw(fb, buttons);
}

/// Error screen: "Nie wyszło", the reason, "tap to go back".
pub fn error_screen(fb: &mut DisplayBuffer, message: &str) {
    text::draw_centered(fb, Face::Large, "Nie wyszło", 44, WIDTH as i32);
    text::draw_wrapped(fb, Face::Body, message, Point::new(10, 80), WIDTH as i32 - 20, 4);
    text::draw_centered(fb, Face::Small, "dotknij, aby wrócić", 176, WIDTH as i32);
}

/// Black title bar with white text across the top of the screen, with the
/// battery indicator on the right.
pub fn header(fb: &mut DisplayBuffer, title: &str) {
    let _ = Rectangle::new(Point::zero(), Size::new(WIDTH, HEADER_H))
        .into_styled(PrimitiveStyle::with_fill(INK))
        .draw(fb);
    // Proportional text renderer (Polish/Cyrillic glyphs), faux bold.
    let title = text::fit(Face::Medium, title, HEADER_RIGHT_X - 4);
    let y = (HEADER_H as i32 - text::line_height(Face::Medium)) / 2;
    text::draw_line_color(fb, Face::Medium, &title, Point::new(6, y), PAPER);
    text::draw_line_color(fb, Face::Medium, &title, Point::new(7, y), PAPER);
    // Right to left: battery, unread "B" badge, Bluetooth.
    let mut x = battery_indicator(fb);
    if crate::chat::has_unread() {
        x -= 12;
        let _ = Rectangle::new(Point::new(x, 5), Size::new(10, 14)).into_styled(PrimitiveStyle::with_fill(PAPER)).draw(fb);
        let _ = Text::with_baseline("B", Point::new(x + 1, 12), MonoTextStyle::new(&FONT_9X15_BOLD, INK), Baseline::Middle)
            .draw(fb);
    }
    if crate::remote::status() == crate::remote::LinkStatus::Connected {
        x -= 14;
        bluetooth_icon(fb, x + 7);
    }
}

/// Small padlock in the header, left of the status icons (screen locked;
/// drawn by the shell over any app's header).
pub fn padlock(fb: &mut DisplayBuffer) {
    let cx = 140;
    let _ = Rectangle::new(Point::new(cx - 9, 0), Size::new(18, HEADER_H)).into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
    let _ = Rectangle::new(Point::new(cx - 5, 11), Size::new(11, 9)).into_styled(PrimitiveStyle::with_fill(PAPER)).draw(fb);
    let _ = RoundedRectangle::with_equal_corners(Rectangle::new(Point::new(cx - 3, 4), Size::new(7, 11)), Size::new(3, 3))
        .into_styled(PrimitiveStyle::with_stroke(PAPER, 2))
        .draw(fb);
}

/// Small Bluetooth rune centred on `cx` (phone connected).
fn bluetooth_icon(fb: &mut DisplayBuffer, cx: i32) {
    let s = PrimitiveStyle::with_stroke(PAPER, 1);
    for (a, b) in [((cx, 4), (cx, 19)), ((cx, 4), (cx + 4, 8)), ((cx + 4, 8), (cx - 4, 15)), ((cx, 19), (cx + 4, 15)), ((cx + 4, 15), (cx - 4, 8))] {
        let _ = embedded_graphics::primitives::Line::new(Point::new(a.0, a.1), Point::new(b.0, b.1)).into_styled(s).draw(fb);
    }
}

/// `87%[|||| ]` in the top-right corner. On USB power the charger sets the
/// voltage, so instead of a (meaningless) percentage the icon shows a bolt.
/// Returns the x where the indicator starts (for icons to its left).
fn battery_indicator(fb: &mut DisplayBuffer) -> i32 {
    let Some(b) = crate::battery::get() else { return 170 };
    let (x, y, w, h) = (172, 6, 22, 12);
    let outline = PrimitiveStyle::with_stroke(PAPER, 1);
    let _ = Rectangle::new(Point::new(x, y), Size::new(w, h)).into_styled(outline).draw(fb);
    let _ = Rectangle::new(Point::new(x + w as i32, y + 3), Size::new(2, h - 6))
        .into_styled(PrimitiveStyle::with_fill(PAPER))
        .draw(fb);
    if b.charging {
        let bolt = [(13, 1), (8, 6), (13, 6), (8, 11)];
        for seg in bolt.windows(2) {
            let _ = embedded_graphics::primitives::Line::new(
                Point::new(x + seg[0].0, y + seg[0].1),
                Point::new(x + seg[1].0, y + seg[1].1),
            )
            .into_styled(PrimitiveStyle::with_stroke(PAPER, 2))
            .draw(fb);
        }
        return x - 2;
    }
    let fill = ((w - 4) * b.percent.min(100) as u32 + 50) / 100;
    if fill > 0 {
        let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(fill, h - 4))
            .into_styled(PrimitiveStyle::with_fill(PAPER))
            .draw(fb);
    }
    let label = alloc::format!("{}%", b.percent);
    let label_w = label.len() as i32 * 6;
    let right = TextStyleBuilder::new().alignment(Alignment::Right).baseline(Baseline::Middle).build();
    let _ = Text::with_text_style(
        &label,
        Point::new(x - 3, (HEADER_H / 2) as i32),
        MonoTextStyle::new(&FONT_6X10, PAPER),
        right,
    )
    .draw(fb);
    x - 3 - label_w - 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_button_bar_has_symmetric_seams_and_dead_zone() {
        let y = Bar::NORMAL.top as u16 + 10;
        assert_eq!(Bar::NORMAL.hit(30, y, 3), Some(0));
        assert_eq!(Bar::NORMAL.hit(63, y, 3), Some(0));
        // Seam around x=66 (64..67) is ignored so borderline taps never misgrade.
        assert_eq!(Bar::NORMAL.hit(65, y, 3), None);
        assert_eq!(Bar::NORMAL.hit(66, y, 3), None);
        assert_eq!(Bar::NORMAL.hit(67, y, 3), None);
        assert_eq!(Bar::NORMAL.hit(68, y, 3), Some(1));
        assert_eq!(Bar::NORMAL.hit(100, y, 3), Some(1));
        assert_eq!(Bar::NORMAL.hit(132, y, 3), None);
        assert_eq!(Bar::NORMAL.hit(133, y, 3), None);
        assert_eq!(Bar::NORMAL.hit(135, y, 3), Some(2));
        // 2-button bars stay full width with no dead zone.
        assert_eq!(Bar::BIG.hit(99, y, 2), Some(0));
        assert_eq!(Bar::BIG.hit(100, y, 2), Some(1));
    }
}
