//! The 3x3 tile-based App Launcher (PRD FR-3.1).

use alloc::format;

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle, RoundedRectangle, Triangle};

use crate::app::{App, AppAction, AppId, Platform, SystemEvent};
use crate::display::DisplayBuffer;
use crate::input::Button;
use crate::text::{self, Face};
use crate::today;
use crate::widgets::{self, INK, PAPER};

pub const COLS: usize = 3;
pub const ROWS: usize = 3;
pub const SLOTS: usize = COLS * ROWS;
pub const GRID_X: i32 = 4;
pub const GRID_Y: i32 = 27;
pub const TILE_W: i32 = 62;
pub const TILE_H: i32 = 54;
pub const GAP: i32 = 3;

/// All 9 tiles hold launchable apps (`Today` stays at bottom-right slot 8 for
/// thumb access).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    App(AppId),
}

pub struct Launcher {
    selected: usize,
}

impl Default for Launcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Launcher {
    pub const fn new() -> Self {
        // Default selection: Dzisiaj (slot 8, bottom-right).
        Self { selected: SLOTS - 1 }
    }

    pub const fn tile(slot: usize) -> Tile {
        Tile::App(AppId::LAUNCHABLE[slot])
    }

    pub fn selected(&self) -> Tile {
        Self::tile(self.selected)
    }

    /// Top-left corner `(x, y)` of 3x3 grid `slot` (0..9) in display pixels.
    pub const fn tile_origin(slot: usize) -> (i32, i32) {
        let col = (slot % COLS) as i32;
        let row = (slot / COLS) as i32;
        (GRID_X + col * (TILE_W + GAP), GRID_Y + row * (TILE_H + GAP))
    }

    /// Center `(x, y)` of 3x3 grid `slot` (0..9), handy for touch hit-tests.
    pub const fn tile_center(slot: usize) -> (u16, u16) {
        let (x, y) = Self::tile_origin(slot);
        ((x + TILE_W / 2) as u16, (y + TILE_H / 2) as u16)
    }

    fn hit_slot(x: u16, y: u16) -> Option<usize> {
        let (x, y) = (x as i32, y as i32);
        if x < GRID_X || y < GRID_Y {
            return None;
        }
        let col = ((x - GRID_X) / (TILE_W + GAP)) as usize;
        let row = ((y - GRID_Y) / (TILE_H + GAP)) as usize;
        if col >= COLS || row >= ROWS {
            return None;
        }
        Some(row * COLS + col)
    }

    fn activate(slot: usize) -> AppAction {
        match Self::tile(slot) {
            Tile::App(app) => AppAction::SwitchApp(app),
        }
    }
}

impl App for Launcher {
    fn id(&self) -> AppId {
        AppId::Launcher
    }

    fn handle_event(&mut self, event: &SystemEvent, _ctx: &mut dyn Platform) -> AppAction {
        match *event {
            SystemEvent::ButtonPress { long_press: true, .. } | SystemEvent::Back => AppAction::None,
            SystemEvent::ButtonPress { button: Button::Boot, .. } => {
                self.selected = (self.selected + 1) % SLOTS;
                AppAction::REDRAW
            }
            SystemEvent::ButtonPress { button: Button::Power, .. } => Self::activate(self.selected),
            SystemEvent::TouchTap { x, y } => match Self::hit_slot(x, y) {
                Some(slot) => {
                    self.selected = slot;
                    Self::activate(slot)
                }
                None => AppAction::None,
            },
        }
    }

    fn coalesce_navigation(&self) -> bool {
        true
    }

    fn back_zone(&self) -> bool {
        false
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        widgets::header(fb, "Launcher");
        for slot in 0..SLOTS {
            draw_tile(fb, slot, Self::tile(slot), slot == self.selected);
        }
    }
}

fn draw_tile(fb: &mut DisplayBuffer, slot: usize, tile: Tile, selected: bool) {
    let (tx, ty) = Launcher::tile_origin(slot);
    let rect = Rectangle::new(Point::new(tx, ty), Size::new(TILE_W as u32, TILE_H as u32));
    let rounded = RoundedRectangle::with_equal_corners(rect, Size::new(6, 6));
    let (fg, bg) = if selected {
        let _ = rounded.into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
        (PAPER, INK)
    } else {
        let _ = rounded.into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
        (INK, PAPER)
    };

    let cx = tx + TILE_W / 2;
    let cy = ty + 19;
    let label = match tile {
        Tile::App(app) => {
            draw_icon(fb, app, tx, ty, cx, cy, fg, bg);
            app.name()
        }
    };

    let lw = text::width(Face::Small, label);
    text::draw_line_color(fb, Face::Small, label, Point::new(tx + (TILE_W - lw) / 2, ty + 37), fg);
}

#[allow(clippy::too_many_arguments)]
fn draw_icon(
    fb: &mut DisplayBuffer,
    app: AppId,
    tx: i32,
    ty: i32,
    cx: i32,
    cy: i32,
    fg: BinaryColor,
    bg: BinaryColor,
) {
    let fill = PrimitiveStyle::with_fill(fg);
    let stroke1 = PrimitiveStyle::with_stroke(fg, 1);
    let stroke2 = PrimitiveStyle::with_stroke(fg, 2);

    match app {
        AppId::Today => {
            let (done, goal) = today::badge();
            let count = format!("{done}/{goal}");
            let face = if text::width(Face::Medium, &count) <= TILE_W - 6 { Face::Medium } else { Face::Body };
            let cw = text::width(face, &count);
            text::draw_line_color(fb, face, &count, Point::new(tx + (TILE_W - cw) / 2, ty + 7), fg);
            // Mini progress bar beneath the daily score.
            let bar_w: u32 = 44;
            let bar_h: u32 = 6;
            let bx = tx + (TILE_W - bar_w as i32) / 2;
            let by = ty + 27;
            let _ = Rectangle::new(Point::new(bx, by), Size::new(bar_w, bar_h)).into_styled(stroke1).draw(fb);
            let filled = ((bar_w - 2) * (done.min(goal) as u32) / (goal.max(1) as u32)).min(bar_w - 2);
            if filled > 0 {
                let _ = Rectangle::new(Point::new(bx + 1, by + 1), Size::new(filled, bar_h - 2))
                    .into_styled(fill)
                    .draw(fb);
            }
        }
        AppId::Languages => {
            // Cyrillic "А" + Latin "a" pair.
            let glyph = "Аa";
            let w = text::width(Face::Large, glyph);
            text::draw_line_color(fb, Face::Large, glyph, Point::new(cx - w / 2, ty + 8), fg);
            let _ = Line::new(Point::new(cx - 12, ty + 31), Point::new(cx + 12, ty + 31))
                .into_styled(stroke1)
                .draw(fb);
        }
        AppId::Poker => {
            // Bold spade symbol.
            let _ = Triangle::new(Point::new(cx, cy - 10), Point::new(cx - 9, cy + 1), Point::new(cx + 9, cy + 1))
                .into_styled(fill)
                .draw(fb);
            let _ = Circle::with_center(Point::new(cx - 4, cy + 2), 9).into_styled(fill).draw(fb);
            let _ = Circle::with_center(Point::new(cx + 4, cy + 2), 9).into_styled(fill).draw(fb);
            let _ = Triangle::new(Point::new(cx, cy + 3), Point::new(cx - 5, cy + 11), Point::new(cx + 5, cy + 11))
                .into_styled(fill)
                .draw(fb);
        }
        AppId::Scrabble => {
            // Classic Scrabble letter tile with "Ź".
            let r = Rectangle::new(Point::new(cx - 11, cy - 11), Size::new(22, 22));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(4, 4)).into_styled(stroke2).draw(fb);
            let w = text::width(Face::Medium, "Ź");
            text::draw_line_color(fb, Face::Medium, "Ź", Point::new(cx - w / 2 - 1, cy - 9), fg);
            // Tiny corner point pip.
            let _ = Rectangle::new(Point::new(cx + 5, cy + 4), Size::new(3, 3)).into_styled(fill).draw(fb);
        }
        AppId::WhatsApp => {
            // Speech bubble with tail; filled badge dot in corner when unread.
            let r = Rectangle::new(Point::new(cx - 12, cy - 9), Size::new(24, 16));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(4, 4)).into_styled(stroke2).draw(fb);
            let _ = Triangle::new(Point::new(cx - 7, cy + 7), Point::new(cx - 11, cy + 12), Point::new(cx - 2, cy + 7))
                .into_styled(fill)
                .draw(fb);
            let _ = Line::new(Point::new(cx - 6, cy - 3), Point::new(cx + 6, cy - 3)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx - 6, cy + 2), Point::new(cx + 2, cy + 2)).into_styled(stroke2).draw(fb);
            if crate::chat::has_unread() {
                let _ = Circle::with_center(Point::new(tx + TILE_W - 8, ty + 8), 8)
                    .into_styled(PrimitiveStyle::with_fill(bg))
                    .draw(fb);
                let _ = Circle::with_center(Point::new(tx + TILE_W - 8, ty + 8), 6)
                    .into_styled(fill)
                    .draw(fb);
            }
        }
        AppId::Notes => {
            // Notepad page with three ruled lines.
            let r = Rectangle::new(Point::new(cx - 9, cy - 11), Size::new(18, 22));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(2, 2)).into_styled(stroke2).draw(fb);
            for dy in [-5, 0, 5] {
                let end = if dy == 5 { cx + 2 } else { cx + 5 };
                let _ = Line::new(Point::new(cx - 5, cy + dy), Point::new(end, cy + dy))
                    .into_styled(stroke2)
                    .draw(fb);
            }
        }
        AppId::GeminiAssistant => {
            // Four-point sparkle star.
            let _ = Triangle::new(Point::new(cx, cy - 11), Point::new(cx - 3, cy), Point::new(cx + 3, cy))
                .into_styled(fill)
                .draw(fb);
            let _ = Triangle::new(Point::new(cx, cy + 11), Point::new(cx - 3, cy), Point::new(cx + 3, cy))
                .into_styled(fill)
                .draw(fb);
            let _ = Triangle::new(Point::new(cx - 11, cy), Point::new(cx, cy - 3), Point::new(cx, cy + 3))
                .into_styled(fill)
                .draw(fb);
            let _ = Triangle::new(Point::new(cx + 11, cy), Point::new(cx, cy - 3), Point::new(cx, cy + 3))
                .into_styled(fill)
                .draw(fb);
            // Tiny companion sparkle.
            let _ = Line::new(Point::new(cx + 9, cy - 9), Point::new(cx + 9, cy - 5)).into_styled(stroke1).draw(fb);
            let _ = Line::new(Point::new(cx + 7, cy - 7), Point::new(cx + 11, cy - 7)).into_styled(stroke1).draw(fb);
        }
        AppId::MediaRemote => {
            // Beamed eighth notes.
            let _ = Circle::with_center(Point::new(cx - 6, cy + 6), 6).into_styled(fill).draw(fb);
            let _ = Circle::with_center(Point::new(cx + 6, cy + 4), 6).into_styled(fill).draw(fb);
            let _ = Line::new(Point::new(cx - 3, cy + 6), Point::new(cx - 3, cy - 7)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx + 9, cy + 4), Point::new(cx + 9, cy - 9)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx - 3, cy - 7), Point::new(cx + 9, cy - 9))
                .into_styled(PrimitiveStyle::with_stroke(fg, 3))
                .draw(fb);
        }
        AppId::FlightRadar => {
            // Crisp top-down airplane silhouette pointing up-right.
            // Fuselage
            let _ = Line::new(Point::new(cx - 8, cy + 8), Point::new(cx + 9, cy - 9))
                .into_styled(PrimitiveStyle::with_stroke(fg, 3))
                .draw(fb);
            // Swept wings
            let _ = Triangle::new(
                Point::new(cx + 5, cy - 5),
                Point::new(cx - 9, cy - 4),
                Point::new(cx - 1, cy + 1),
            )
            .into_styled(fill)
            .draw(fb);
            let _ = Triangle::new(
                Point::new(cx + 5, cy - 5),
                Point::new(cx + 4, cy + 9),
                Point::new(cx - 1, cy + 1),
            )
            .into_styled(fill)
            .draw(fb);
            // Tailplane
            let _ = Line::new(Point::new(cx - 10, cy + 4), Point::new(cx - 4, cy + 10))
                .into_styled(stroke2)
                .draw(fb);
        }
        AppId::Launcher => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Button;
    use crate::platform::MemoryPlatform;

    fn press(button: Button, long_press: bool) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press }
    }

    fn ev(l: &mut Launcher, e: SystemEvent) -> AppAction {
        l.handle_event(&e, &mut MemoryPlatform::default())
    }

    #[test]
    fn today_first_and_boot_cycles_all_tiles() {
        let mut l = Launcher::new();
        assert_eq!(l.selected(), Tile::App(AppId::Today));
        assert_eq!(ev(&mut l, press(Button::Boot, true)), AppAction::None);
        for _ in 0..SLOTS {
            ev(&mut l, press(Button::Boot, false));
        }
        assert_eq!(l.selected(), Tile::App(AppId::Today), "wraps around");
        ev(&mut l, press(Button::Boot, false));
        assert_eq!(l.selected(), Tile::App(AppId::FlightRadar));
        assert_eq!(ev(&mut l, press(Button::Power, false)), AppAction::SwitchApp(AppId::FlightRadar));
        ev(&mut l, press(Button::Boot, false));
        assert_eq!(l.selected(), Tile::App(AppId::Languages));
    }

    #[test]
    fn power_and_tile_touch_open() {
        let mut l = Launcher::new();
        assert_eq!(ev(&mut l, press(Button::Power, false)), AppAction::SwitchApp(AppId::Today));
        assert_eq!(ev(&mut l, SystemEvent::Back), AppAction::None);
        assert_eq!(l.selected(), Tile::App(AppId::Today));
        // Tap each app tile by its grid slot (0..9); Radar is slot 0, Dzisiaj is slot 8 (bottom-right).
        for (idx, &expected) in AppId::LAUNCHABLE.iter().enumerate() {
            let (x, y) = Launcher::tile_center(idx);
            assert_eq!(ev(&mut l, SystemEvent::TouchTap { x, y }), AppAction::SwitchApp(expected));
            assert_eq!(l.selected(), Tile::App(expected));
        }
        let (x8, y8) = Launcher::tile_center(8);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x8, y: y8 }), AppAction::SwitchApp(AppId::Today));
    }

    #[test]
    fn render_inverts_selected_tile() {
        let mut fb = DisplayBuffer::new();
        Launcher::new().render(&mut fb);
        assert!(fb.is_black(0, 0), "header is black");
        // Slot 0 (top-left, Odśwież) is unselected -> white interior.
        let (x0, y0) = Launcher::tile_origin(0);
        assert!(!fb.is_black((x0 + 4) as u32, (y0 + 4) as u32));
        // Slot 8 (bottom-right, Dzisiaj) is selected -> solid black interior.
        let (x8, y8) = Launcher::tile_origin(8);
        assert!(fb.is_black((x8 + 4) as u32, (y8 + 4) as u32));
        // Slot 1 (unselected) has white interior.
        let (x1, y1) = Launcher::tile_origin(1);
        assert!(!fb.is_black((x1 + 4) as u32, (y1 + 4) as u32));
    }
}
