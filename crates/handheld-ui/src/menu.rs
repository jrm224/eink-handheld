//! Reusable full-screen list menu (launcher, language picker).
//!
//! BOOT click = next, PWR click = select, touch = select row. Sub-menus go
//! back by tapping the header. BOOT long-press is reserved (push-to-talk).
//! Lists longer than a screen are paged: ^ / v at the right of the first /
//! last row flip to the previous / next page (BOOT moves across pages too).

use alloc::string::String;

use embedded_graphics::mono_font::{ascii::FONT_9X15, MonoTextStyle};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle, RoundedRectangle, Triangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::app::{AppAction, SystemEvent};
use crate::display::{DisplayBuffer, HEIGHT, WIDTH};
use crate::input::Button;
use crate::text::{self, Face};
use crate::widgets::{self, HEADER_H, HEADER_RIGHT_X, INK, PAPER};

pub const LIST_TOP: u32 = HEADER_H + 1;
/// Page arrows (and their touch targets) start here; row titles should end before it.
pub const ARROW_X: i32 = WIDTH as i32 - 26;

#[derive(Debug, Clone, Default)]
pub struct MenuItem {
    /// A leading "✓ " is drawn as a tick (e.g. episodes already listened to).
    pub title: String,
    /// Optional second line in a smaller font.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Select(usize),
    Back,
    /// Nothing for the caller to do but pass this on (a moved selection redraws).
    Nav(AppAction),
}

impl MenuAction {
    pub const NONE: Self = MenuAction::Nav(AppAction::None);
    pub const REDRAW: Self = MenuAction::Nav(AppAction::REDRAW);
}

pub struct ListMenu {
    /// Always `< len` (or 0 for an empty list).
    selected: usize,
    len: usize,
    row_h: u32,
    has_back: bool,
}

impl ListMenu {
    /// `has_back`: tapping the header returns [`MenuAction::Back`].
    pub const fn new(len: usize, row_h: u32, has_back: bool) -> Self {
        Self { selected: 0, len, row_h, has_back }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Selects row `i` (clamped to the list).
    pub fn select(&mut self, i: usize) {
        self.selected = i.min(self.len.saturating_sub(1));
    }

    /// Changes the number of rows, keeping the selection in range.
    pub fn set_len(&mut self, len: usize) {
        self.len = len;
        self.selected = self.selected.min(len.saturating_sub(1));
    }

    /// Rows that fit on screen (at least one).
    fn rows(&self) -> usize {
        (((HEIGHT - LIST_TOP) / self.row_h) as usize).max(1)
    }

    /// First row shown: the page holding the selection.
    fn first(&self) -> usize {
        self.selected / self.rows() * self.rows()
    }

    /// (previous page, next page) exist.
    fn arrows(&self) -> (bool, bool) {
        let first = self.first();
        (first > 0, first + self.rows() < self.len)
    }

    /// Maps a touch y coordinate to a row; the bottom edge counts as the last row.
    fn row_at(&self, y: u16) -> Option<usize> {
        let y = y as u32;
        if !(LIST_TOP..HEIGHT).contains(&y) {
            return None;
        }
        let first = self.first();
        let shown = (self.len - first).min(self.rows());
        let row = ((y - LIST_TOP) / self.row_h) as usize;
        let last_bottom = LIST_TOP + shown as u32 * self.row_h;
        (row < shown || y < last_bottom + 8).then(|| first + row.min(shown - 1))
    }

    pub fn handle(&mut self, event: &SystemEvent) -> MenuAction {
        if self.len == 0 {
            return MenuAction::NONE;
        }
        match *event {
            SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                self.selected = (self.selected + 1) % self.len;
                MenuAction::REDRAW
            }
            SystemEvent::ButtonPress { button: Button::Power, long_press: false } => MenuAction::Select(self.selected),
            // BOOT long: reserved for audio (push-to-talk). PWR long: power off.
            SystemEvent::ButtonPress { long_press: true, .. } => MenuAction::NONE,
            SystemEvent::Back => {
                if self.has_back {
                    MenuAction::Back
                } else {
                    MenuAction::NONE
                }
            }
            SystemEvent::TouchTap { x, y } => {
                if (y as u32) < HEADER_H {
                    return if self.has_back { MenuAction::Back } else { MenuAction::NONE };
                }
                // Page arrows (right edge of the first / last row).
                let (prev, next) = self.arrows();
                if (x as i32) >= ARROW_X && (prev || next) {
                    let row = (y as u32).saturating_sub(LIST_TOP) / self.row_h;
                    if prev && row == 0 {
                        self.selected = self.first() - self.rows();
                        return MenuAction::REDRAW;
                    }
                    if next && row as usize == self.rows() - 1 {
                        self.selected = self.first() + self.rows();
                        return MenuAction::REDRAW;
                    }
                }
                match self.row_at(y) {
                    Some(row) => {
                        self.selected = row;
                        MenuAction::Select(row)
                    }
                    // Empty space below the rows: back (sub-menus only).
                    None if self.has_back => MenuAction::Back,
                    None => MenuAction::NONE,
                }
            }
        }
    }

    pub fn render(&self, fb: &mut DisplayBuffer, title: &str, right: &str, items: &[MenuItem]) {
        self.render_with(fb, title, right, |i| items[i].clone());
    }

    /// Like [`Self::render`], building only the rows on screen.
    pub fn render_with(&self, fb: &mut DisplayBuffer, title: &str, right: &str, item: impl Fn(usize) -> MenuItem) {
        widgets::header(fb, title);
        if !right.is_empty() {
            let style = TextStyleBuilder::new().alignment(Alignment::Right).baseline(Baseline::Middle).build();
            let _ = Text::with_text_style(
                right,
                Point::new(HEADER_RIGHT_X, (HEADER_H / 2) as i32),
                MonoTextStyle::new(&FONT_9X15, PAPER),
                style,
            )
            .draw(fb);
        }

        let first = self.first();
        let n = (self.len - first).min(self.rows());
        let (prev, next) = self.arrows();
        for i in 0..n {
            // Titles are shortened to fit (leaving room for a page arrow).
            let arrow = (prev && i == 0) || (next && i == self.rows() - 1);
            let max_w = if arrow { ARROW_X - 28 } else { WIDTH as i32 - 32 };
            let raw = item(first + i);
            let item = &MenuItem { title: text::fit(Face::Medium, &raw.title, max_w), detail: text::fit(Face::Small, &raw.detail, max_w) };
            let top = (LIST_TOP + i as u32 * self.row_h) as i32;
            let selected = first + i == self.selected;
            let color = if selected {
                let _ = RoundedRectangle::with_equal_corners(
                    Rectangle::new(Point::new(3, top + 2), Size::new(WIDTH - 6, self.row_h - 4)),
                    Size::new(5, 5),
                )
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
                PAPER
            } else {
                if i + 1 < n && first + i + 1 != self.selected {
                    let y = top + self.row_h as i32 - 1;
                    let _ = Line::new(Point::new(10, y), Point::new(WIDTH as i32 - 10, y))
                        .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                        .draw(fb);
                }
                INK
            };

            let title_h = text::line_height(Face::Medium);
            let block_h = if item.detail.is_empty() { title_h } else { title_h + text::line_height(Face::Small) };
            let y0 = top + (self.row_h as i32 - block_h) / 2;
            if selected {
                text::draw_line_color(fb, Face::Medium, ">", Point::new(10, y0), color);
            }
            let (title, x) = match item.title.strip_prefix("✓ ") {
                Some(rest) => {
                    widgets::tick(fb, [Point::new(26, y0 + 8), Point::new(30, y0 + 12), Point::new(37, y0 + 3)], color);
                    (rest, 42)
                }
                None => (item.title.as_str(), 26),
            };
            text::draw_line_color(fb, Face::Medium, title, Point::new(x, y0), color);
            if selected {
                // Faux bold for the highlighted row.
                text::draw_line_color(fb, Face::Medium, title, Point::new(x + 1, y0), color);
            }
            if !item.detail.is_empty() {
                text::draw_line_color(fb, Face::Small, &item.detail, Point::new(26, y0 + title_h), color);
            }
        }
        // Page arrows: small triangles at the right of the first / last row.
        for (show, row, up) in [(prev, 0, true), (next, self.rows() - 1, false)] {
            if !show {
                continue;
            }
            let color = if first + row == self.selected { PAPER } else { INK };
            let (cx, cy) = (WIDTH as i32 - 14, (LIST_TOP + row as u32 * self.row_h + self.row_h / 2) as i32);
            let d = if up { -1 } else { 1 };
            let _ = Triangle::new(Point::new(cx - 7, cy - 4 * d), Point::new(cx + 7, cy - 4 * d), Point::new(cx, cy + 5 * d))
                .into_styled(PrimitiveStyle::with_fill(color))
                .draw(fb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(button: Button, long_press: bool) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press }
    }

    #[test]
    fn long_lists_page() {
        let mut m = ListMenu::new(8, 29, false); // 6 rows per page
        let tap = |x: u16, row: u32| SystemEvent::TouchTap { x, y: (LIST_TOP + row * 29 + 10) as u16 };
        assert_eq!(m.handle(&tap(190, 5)), MenuAction::REDRAW, "v on the last row");
        assert_eq!((m.selected, m.first()), (6, 6));
        assert_eq!(m.handle(&tap(100, 1)), MenuAction::Select(7));
        assert_eq!(m.handle(&tap(190, 0)), MenuAction::REDRAW, "^ on the first row");
        assert_eq!(m.first(), 0);
        assert_eq!(m.handle(&tap(190, 2)), MenuAction::Select(2), "right edge of other rows selects");
        let mut fb = DisplayBuffer::new();
        m.render(&mut fb, "T", "", &(0..8).map(|i| MenuItem { title: alloc::format!("{i}"), detail: String::new() }).collect::<alloc::vec::Vec<_>>());
    }

    #[test]
    fn navigation_and_back_modes() {
        let mut top = ListMenu::new(6, 29, false);
        assert_eq!(top.handle(&press(Button::Boot, true)), MenuAction::NONE);
        assert_eq!(top.selected, 0);
        let mut sub = ListMenu::new(3, 50, true);
        assert_eq!(sub.handle(&press(Button::Boot, false)), MenuAction::REDRAW);
        assert_eq!(sub.handle(&press(Button::Power, false)), MenuAction::Select(1));
        assert_eq!(sub.handle(&press(Button::Boot, true)), MenuAction::NONE, "long BOOT is reserved");
        assert_eq!(sub.selected, 1);
        assert_eq!(sub.handle(&SystemEvent::TouchTap { x: 5, y: 5 }), MenuAction::Back);
        assert_eq!(top.handle(&SystemEvent::TouchTap { x: 5, y: 5 }), MenuAction::NONE);
        assert_eq!(sub.handle(&SystemEvent::TouchTap { x: 5, y: (LIST_TOP + 2 * 50 + 3) as u16 }), MenuAction::Select(2));
        assert_eq!(sub.selected, 2);
        assert_eq!(sub.handle(&SystemEvent::TouchTap { x: 5, y: 199 }), MenuAction::Back, "empty area = back");
        assert_eq!(top.handle(&SystemEvent::TouchTap { x: 5, y: 199 }), MenuAction::Select(5));
    }
}
