//! The 3x3 tile-based App Launcher (PRD FR-3.1).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle, RoundedRectangle, Triangle};

use crate::app::{App, AppAction, AppId, Platform, SystemEvent};
use crate::config::{DeviceConfig, DeviceMode};
use crate::display::DisplayBuffer;
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::ToPhone;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    App(AppId),
    Empty,
}

enum View {
    Grid,
    /// Sub-grid opened by the `Nauka` (`AppId::Learning`) folder tile.
    Folder { selected: usize },
    Settings(ListMenu),
    Rearrange { cursor: usize, picked: Option<usize> },
}

pub struct Launcher {
    config: DeviceConfig,
    selected: usize,
    view: View,
    ota_note: String,
}

impl Default for Launcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Launcher {
    pub fn new() -> Self {
        let config = DeviceConfig::default();
        let selected = config.default_selected();
        Self { config, selected, view: View::Grid, ota_note: String::from("sprawdź przez Bluetooth") }
    }

    pub fn config(&self) -> DeviceConfig {
        self.config
    }

    pub fn set_config(&mut self, config: DeviceConfig) {
        self.config = config;
        if self.config.slots.get(self.selected).copied().flatten().is_none() {
            self.selected = self.config.default_selected();
        }
        self.view = View::Grid;
    }

    pub fn tile(&self, slot: usize) -> Tile {
        match self.config.slots.get(slot).copied().flatten() {
            Some(app) => Tile::App(app),
            None => Tile::Empty,
        }
    }

    pub fn selected(&self) -> Tile {
        self.tile(self.selected)
    }

    /// Top-left corner `(x, y)` of 3x3 grid `slot` (`0..9`) in display pixels.
    pub const fn tile_origin(slot: usize) -> (i32, i32) {
        let col = (slot % COLS) as i32;
        let row = (slot / COLS) as i32;
        (GRID_X + col * (TILE_W + GAP), GRID_Y + row * (TILE_H + GAP))
    }

    /// Center `(x, y)` of 3x3 grid `slot` (`0..9`), handy for touch hit-tests.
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

    fn next_populated(&self, from: usize) -> usize {
        for step in 1..=SLOTS {
            let s = (from + step) % SLOTS;
            if self.config.slots[s].is_some() {
                return s;
            }
        }
        from
    }

    fn activate(&mut self, slot: usize) -> AppAction {
        match self.tile(slot) {
            Tile::App(AppId::Learning) => {
                self.view = View::Folder { selected: 0 };
                AppAction::REDRAW
            }
            Tile::App(app) => AppAction::SwitchApp(app),
            Tile::Empty => AppAction::None,
        }
    }

    fn open_settings(&mut self, ctx: &dyn Platform) -> AppAction {
        self.ota_note = ctx.firmware_label().unwrap_or_else(|| String::from("sprawdź przez Bluetooth"));
        self.view = View::Settings(ListMenu::new(3 + AppId::LAUNCHABLE.len(), 34, true));
        AppAction::REDRAW
    }

    fn settings_items(&self) -> Vec<MenuItem> {
        let mut items = Vec::with_capacity(3 + AppId::LAUNCHABLE.len());
        items.push(MenuItem {
            title: format!("Tryb: {}", self.config.mode.label()),
            detail: String::from(if self.config.mode == DeviceMode::TodayOnly {
                "start prosto w Dzisiaj"
            } else {
                "pełna siatka aplikacji"
            }),
        });
        items.push(MenuItem {
            title: String::from("Układ siatki (3x3)"),
            detail: String::from("przesuń ikony na ekranie"),
        });
        for &app in &AppId::LAUNCHABLE {
            let on = self.config.slot_of(app).is_some();
            items.push(MenuItem {
                title: format!("{}{}", if on { "✓ " } else { "  " }, app.name()),
                detail: String::from(if on { "zainstalowana" } else { "ukryta" }),
            });
        }
        items.push(MenuItem {
            title: String::from("Aktualizuj FW"),
            detail: self.ota_note.clone(),
        });
        items
    }
}

impl App for Launcher {
    fn id(&self) -> AppId {
        AppId::Launcher
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            View::Grid => match *event {
                // Header tap (normalised to Back) or BOOT long-press opens Launcher/App settings.
                SystemEvent::Back | SystemEvent::ButtonPress { button: Button::Boot, long_press: true } => {
                    self.open_settings(ctx)
                }
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                SystemEvent::ButtonPress { button: Button::Boot, .. } => {
                    self.selected = self.next_populated(self.selected);
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, .. } => {
                    let s = self.selected;
                    self.activate(s)
                }
                SystemEvent::TouchTap { x, y } => match Self::hit_slot(x, y) {
                    Some(slot) if self.config.slots[slot].is_some() => {
                        self.selected = slot;
                        self.activate(slot)
                    }
                    _ => AppAction::None,
                },
            },
            View::Folder { selected } => match *event {
                SystemEvent::Back => {
                    self.view = View::Grid;
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                SystemEvent::ButtonPress { button: Button::Boot, .. } => {
                    *selected = (*selected + 1) % AppId::LEARNING_APPS.len();
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, .. } => {
                    AppAction::SwitchApp(AppId::LEARNING_APPS[*selected])
                }
                SystemEvent::TouchTap { x, y } => match Self::hit_slot(x, y) {
                    Some(slot) if slot < AppId::LEARNING_APPS.len() => {
                        *selected = slot;
                        AppAction::SwitchApp(AppId::LEARNING_APPS[slot])
                    }
                    _ => AppAction::None,
                },
            },
            View::Settings(menu) => match menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => {
                    self.view = View::Grid;
                    AppAction::REDRAW
                }
                MenuAction::Select(0) => {
                    self.config.mode = match self.config.mode {
                        DeviceMode::Launcher => DeviceMode::TodayOnly,
                        DeviceMode::TodayOnly => DeviceMode::Launcher,
                    };
                    self.config.save(ctx);
                    if self.config.mode == DeviceMode::TodayOnly {
                        self.view = View::Grid;
                        AppAction::SwitchApp(AppId::Today)
                    } else {
                        AppAction::REDRAW
                    }
                }
                MenuAction::Select(1) => {
                    self.view = View::Rearrange { cursor: self.selected, picked: None };
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    if let Some(&app) = AppId::LAUNCHABLE.get(i - 2) {
                        if self.config.toggle_app(app) {
                            if self.config.slots[self.selected].is_none() {
                                self.selected = self.config.default_selected();
                            }
                            self.config.save(ctx);
                        }
                    } else if i == 2 + AppId::LAUNCHABLE.len() {
                        self.ota_note = String::from(if ctx.send(ToPhone::OtaCheck) {
                            "sprawdzam z telefonem…"
                        } else {
                            "brak połączenia z tel."
                        });
                    }
                    AppAction::REDRAW
                }
            },
            View::Rearrange { cursor, picked } => match *event {
                SystemEvent::Back => self.open_settings(ctx),
                SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                    *cursor = (*cursor + 1) % SLOTS;
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                    if let Some(src) = picked.take() {
                        if src != *cursor {
                            self.config.slots.swap(src, *cursor);
                            self.selected = *cursor;
                            self.config.save(ctx);
                        }
                    } else {
                        *picked = Some(*cursor);
                    }
                    AppAction::REDRAW
                }
                SystemEvent::TouchTap { x, y } => match Self::hit_slot(x, y) {
                    Some(slot) => {
                        *cursor = slot;
                        if let Some(src) = picked.take() {
                            if src != slot {
                                self.config.slots.swap(src, slot);
                                self.selected = slot;
                                self.config.save(ctx);
                            }
                        } else {
                            *picked = Some(slot);
                        }
                        AppAction::REDRAW
                    }
                    None => AppAction::None,
                },
                _ => AppAction::None,
            },
        }
    }

    fn coalesce_navigation(&self) -> bool {
        !matches!(self.view, View::Rearrange { .. })
    }

    fn back_zone(&self) -> bool {
        matches!(self.view, View::Settings(_))
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Grid => {
                widgets::header(fb, "Launcher");
                for slot in 0..SLOTS {
                    if let Tile::App(app) = self.tile(slot) {
                        draw_tile(fb, slot, app, slot == self.selected, false);
                    }
                }
            }
            View::Folder { selected } => {
                widgets::header(fb, "< Nauka");
                for (slot, &app) in AppId::LEARNING_APPS.iter().enumerate() {
                    draw_tile(fb, slot, app, slot == *selected, false);
                }
            }
            View::Settings(menu) => {
                let items = self.settings_items();
                menu.render(fb, "< Aplikacje", "", &items);
            }
            View::Rearrange { cursor, picked } => {
                let title = if picked.is_some() { "< Dotknij cel" } else { "< Przesuń ikony" };
                widgets::header(fb, title);
                for slot in 0..SLOTS {
                    let is_picked = *picked == Some(slot);
                    let is_cursor = *cursor == slot;
                    match self.tile(slot) {
                        Tile::App(app) => draw_tile(fb, slot, app, is_picked, is_cursor && !is_picked),
                        Tile::Empty => draw_empty_slot(fb, slot, is_picked || is_cursor),
                    }
                }
            }
        }
    }
}

fn draw_empty_slot(fb: &mut DisplayBuffer, slot: usize, highlight: bool) {
    let (tx, ty) = Launcher::tile_origin(slot);
    let rect = Rectangle::new(Point::new(tx, ty), Size::new(TILE_W as u32, TILE_H as u32));
    let rounded = RoundedRectangle::with_equal_corners(rect, Size::new(6, 6));
    let stroke = if highlight { 2 } else { 1 };
    let _ = rounded.into_styled(PrimitiveStyle::with_stroke(INK, stroke)).draw(fb);
    let lw = text::width(Face::Small, "+");
    text::draw_line(fb, Face::Small, "+", Point::new(tx + (TILE_W - lw) / 2, ty + 21));
}

fn draw_tile(fb: &mut DisplayBuffer, slot: usize, app: AppId, inverted: bool, bold_border: bool) {
    let (tx, ty) = Launcher::tile_origin(slot);
    let rect = Rectangle::new(Point::new(tx, ty), Size::new(TILE_W as u32, TILE_H as u32));
    let rounded = RoundedRectangle::with_equal_corners(rect, Size::new(6, 6));
    let (fg, bg) = if inverted {
        let _ = rounded.into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
        (PAPER, INK)
    } else {
        let stroke = if bold_border { 3 } else { 1 };
        let _ = rounded.into_styled(PrimitiveStyle::with_stroke(INK, stroke)).draw(fb);
        (INK, PAPER)
    };

    let cx = tx + TILE_W / 2;
    let cy = ty + 19;
    draw_icon(fb, app, tx, ty, cx, cy, fg, bg);
    let label = app.name();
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
        AppId::Qr => {
            // Miniature QR code glyph: 3 finder squares + data modules.
            let x0 = cx - 10;
            let y0 = cy - 10;
            let finder = |fb: &mut DisplayBuffer, fx: i32, fy: i32| {
                let _ = Rectangle::new(Point::new(fx, fy), Size::new(7, 7)).into_styled(stroke1).draw(fb);
                let _ = Rectangle::new(Point::new(fx + 2, fy + 2), Size::new(3, 3)).into_styled(fill).draw(fb);
            };
            finder(fb, x0, y0);
            finder(fb, x0 + 13, y0);
            finder(fb, x0, y0 + 13);
            for (dx, dy) in [(9, 2), (9, 6), (9, 10), (13, 10), (17, 10), (11, 14), (15, 14), (18, 17), (13, 18)] {
                let _ = Rectangle::new(Point::new(x0 + dx, y0 + dy), Size::new(2, 2)).into_styled(fill).draw(fb);
            }
        }
        AppId::Learning => {
            // Open book icon representing Languages, Poker & Scrabble.
            let _ = Line::new(Point::new(cx, cy - 7), Point::new(cx, cy + 9)).into_styled(stroke2).draw(fb);
            // Left page
            let _ = Line::new(Point::new(cx, cy - 7), Point::new(cx - 12, cy - 9)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx - 12, cy - 9), Point::new(cx - 12, cy + 7)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx - 12, cy + 7), Point::new(cx, cy + 9)).into_styled(stroke2).draw(fb);
            // Right page
            let _ = Line::new(Point::new(cx, cy - 7), Point::new(cx + 12, cy - 9)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx + 12, cy - 9), Point::new(cx + 12, cy + 7)).into_styled(stroke2).draw(fb);
            let _ = Line::new(Point::new(cx + 12, cy + 7), Point::new(cx, cy + 9)).into_styled(stroke2).draw(fb);
            // Text lines on pages
            for dy in [-3, 1] {
                let _ = Line::new(Point::new(cx - 9, cy + dy), Point::new(cx - 3, cy + dy + 1)).into_styled(stroke1).draw(fb);
                let _ = Line::new(Point::new(cx + 3, cy + dy + 1), Point::new(cx + 9, cy + dy)).into_styled(stroke1).draw(fb);
            }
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
        // Long-press BOOT opens Launcher/App settings; Back returns to grid.
        assert_eq!(ev(&mut l, press(Button::Boot, true)), AppAction::REDRAW);
        assert_eq!(ev(&mut l, SystemEvent::Back), AppAction::REDRAW);
        for _ in 0..8 {
            ev(&mut l, press(Button::Boot, false));
        }
        assert_eq!(l.selected(), Tile::App(AppId::Today), "wraps around all 8 populated tiles");
        ev(&mut l, press(Button::Boot, false));
        assert_eq!(l.selected(), Tile::App(AppId::FlightRadar));
        assert_eq!(ev(&mut l, press(Button::Power, false)), AppAction::SwitchApp(AppId::FlightRadar));
        ev(&mut l, press(Button::Boot, false));
        assert_eq!(l.selected(), Tile::App(AppId::Learning));
    }

    #[test]
    fn power_and_tile_touch_open() {
        let mut l = Launcher::new();
        assert_eq!(ev(&mut l, press(Button::Power, false)), AppAction::SwitchApp(AppId::Today));
        // Header tap (Back) opens App settings; Back returns cleanly to grid.
        assert_eq!(ev(&mut l, SystemEvent::Back), AppAction::REDRAW);
        assert_eq!(ev(&mut l, SystemEvent::Back), AppAction::REDRAW);
        assert_eq!(l.selected(), Tile::App(AppId::Today));
        // Tap Radar (slot 0) and QR (slot 2).
        let (x0, y0) = Launcher::tile_center(0);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x0, y: y0 }), AppAction::SwitchApp(AppId::FlightRadar));
        let (x2, y2) = Launcher::tile_center(2);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x2, y: y2 }), AppAction::SwitchApp(AppId::Qr));
        // Tap Nauka folder (slot 1) -> opens Learning sub-grid, then tap Poker (slot 1 inside folder).
        let (x1, y1) = Launcher::tile_center(1);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x1, y: y1 }), AppAction::REDRAW);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x1, y: y1 }), AppAction::SwitchApp(AppId::Poker));
        // Back exits folder to main grid.
        assert_eq!(ev(&mut l, SystemEvent::Back), AppAction::REDRAW);
        let (x8, y8) = Launcher::tile_center(8);
        assert_eq!(ev(&mut l, SystemEvent::TouchTap { x: x8, y: y8 }), AppAction::SwitchApp(AppId::Today));
    }

    #[test]
    fn custom_layout_skips_empty_slots_and_rearranges() {
        let mut p = MemoryPlatform::default();
        let cfg = DeviceConfig::from_wire(0, "radar,-,-,-,poker,-,-,-,today").unwrap();
        let mut l = Launcher::new();
        l.set_config(cfg);
        assert_eq!(l.selected(), Tile::App(AppId::Today));
        // Empty slot tap does nothing.
        let (x1, y1) = Launcher::tile_center(1);
        assert_eq!(l.handle_event(&SystemEvent::TouchTap { x: x1, y: y1 }, &mut p), AppAction::None);
        // BOOT cycles only populated slots: 8 (Today) -> 0 (Radar) -> 4 (Poker) -> 8 (Today).
        l.handle_event(&press(Button::Boot, false), &mut p);
        assert_eq!(l.selected(), Tile::App(AppId::FlightRadar));
        l.handle_event(&press(Button::Boot, false), &mut p);
        assert_eq!(l.selected(), Tile::App(AppId::Poker));
        l.handle_event(&press(Button::Boot, false), &mut p);
        assert_eq!(l.selected(), Tile::App(AppId::Today));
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
