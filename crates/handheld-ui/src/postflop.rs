//! Postflop 100bb cash-game puzzle trainer (multi-street mini-hands + single
//! spots, compiled from `data/poker_postflop.tsv`).
//!
//! Offline-first: all hands live in flash with Best / OK / Leak grading and a
//! short 1-2 line takeaway. Missed hands (`Leak`) enter a persisted NVS
//! mistake queue (`pk2`) so they return a few hands later. Optional `Wyjaśnij`
//! asks the phone LLM (`PX` -> `GY`) for a deeper breakdown.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle, RoundedRectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::poker::{draw_suit, RANKS};
use crate::proto::{FromPhone, ToPhone};
use crate::text::{self, Face};
use crate::widgets::{self, Bar, PagedText, HEADER_H, INK};

pub const STORAGE_KEY: &str = "pk2";
pub const HU_STORAGE_KEY: &str = "pk3";
const VERSION: u8 = 1;
const MAX_MISTAKES: usize = 24;
const MISTAKE_DELAY: u8 = 3;
const SUIT_CHARS: [char; 4] = ['s', 'h', 'd', 'c'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PfPack {
    FullRing,
    HeadsUp,
}

impl PfPack {
    pub fn steps(self) -> &'static [PfStep] {
        match self {
            PfPack::FullRing => PF_STEPS,
            PfPack::HeadsUp => PF_HU_STEPS,
        }
    }

    pub fn storage_key(self) -> &'static str {
        match self {
            PfPack::FullRing => STORAGE_KEY,
            PfPack::HeadsUp => HU_STORAGE_KEY,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PfGrade {
    Best,
    Ok,
    Leak,
}

pub struct PfStep {
    pub hand_id: u16,
    pub title: &'static str,
    pub pot_eff: &'static str,
    /// Board cards encoded as `(rank 0..13) * 4 + (suit 0..4)`.
    pub board: &'static [u8],
    pub hero: [u8; 2],
    pub pre: &'static str,
    pub line: &'static str,
    pub opts: [&'static str; 3],
    pub grades: [PfGrade; 3],
    pub why: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/postflop.rs"));

impl PfStep {
    pub fn best_index(&self) -> usize {
        self.grades.iter().position(|&g| g == PfGrade::Best).unwrap_or(0)
    }

    pub fn street_name(&self) -> &'static str {
        match self.board.len() {
            3 => "Flop",
            4 => "Turn",
            _ => "River",
        }
    }
}

/// First step index in `pack.steps()` for every distinct hand.
pub fn hand_starts_for(pack: PfPack) -> Vec<usize> {
    let mut out = Vec::new();
    let mut last = u16::MAX;
    for (i, s) in pack.steps().iter().enumerate() {
        if s.hand_id != last {
            out.push(i);
            last = s.hand_id;
        }
    }
    out
}

/// First step index in `PF_STEPS` for every distinct hand.
pub fn hand_starts() -> Vec<usize> {
    hand_starts_for(PfPack::FullRing)
}

fn next_street(pack: PfPack, step_idx: usize) -> Option<usize> {
    let steps = pack.steps();
    let cur = steps.get(step_idx)?;
    let next = steps.get(step_idx + 1)?;
    (next.hand_id == cur.hand_id).then_some(step_idx + 1)
}

fn format_card(c: u8) -> String {
    let r = RANKS[(c / 4) as usize];
    let s = SUIT_CHARS[(c % 4) as usize];
    let mut out = String::with_capacity(2);
    out.push(r);
    out.push(s);
    out
}

fn format_cards(cards: &[u8]) -> String {
    let mut out = String::new();
    for (i, &c) in cards.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format_card(c));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PfMistake {
    hand_start: u16,
    due_in: u8,
}

#[derive(Debug, Clone, Default)]
pub struct PfProgress {
    pub best: u16,
    pub ok: u16,
    pub leak: u16,
    pub streak: u16,
    pub best_streak: u16,
    mistakes: Vec<PfMistake>,
}

impl PfProgress {
    pub fn load_for(pack: PfPack, ctx: &mut dyn Platform) -> Self {
        let Some(buf) = ctx.load_vec(pack.storage_key(), 256) else {
            return Self::default();
        };
        let mut r = Reader::new(&buf);
        if r.u8() != Some(VERSION) {
            return Self::default();
        }
        let best = r.u16().unwrap_or(0);
        let ok = r.u16().unwrap_or(0);
        let leak = r.u16().unwrap_or(0);
        let streak = r.u16().unwrap_or(0);
        let best_streak = r.u16().unwrap_or(0);
        let m_len = r.u8().unwrap_or(0) as usize;
        let max_len = pack.steps().len();
        let mut mistakes = Vec::with_capacity(m_len.min(MAX_MISTAKES));
        for _ in 0..m_len.min(MAX_MISTAKES) {
            let Some(hand_start) = r.u16() else { break };
            let Some(due_in) = r.u8() else { break };
            if (hand_start as usize) < max_len {
                mistakes.push(PfMistake { hand_start, due_in });
            }
        }
        Self { best, ok, leak, streak, best_streak, mistakes }
    }

    pub fn load(ctx: &mut dyn Platform) -> Self {
        Self::load_for(PfPack::FullRing, ctx)
    }

    pub fn save_for(&self, pack: PfPack, ctx: &mut dyn Platform) {
        let mut w = Writer::new();
        w.u8(VERSION)
            .u16(self.best)
            .u16(self.ok)
            .u16(self.leak)
            .u16(self.streak)
            .u16(self.best_streak);
        let n = self.mistakes.len().min(MAX_MISTAKES);
        w.u8(n as u8);
        for m in self.mistakes.iter().take(n) {
            w.u16(m.hand_start).u8(m.due_in);
        }
        ctx.save(pack.storage_key(), &w.finish());
    }

    pub fn total(&self) -> u32 {
        self.best as u32 + self.ok as u32 + self.leak as u32
    }

    fn record(&mut self, hand_start: usize, grade: PfGrade) {
        match grade {
            PfGrade::Best => {
                self.best = self.best.saturating_add(1);
                self.streak = self.streak.saturating_add(1);
                self.best_streak = self.best_streak.max(self.streak);
                self.mistakes.retain(|m| m.hand_start as usize != hand_start);
            }
            PfGrade::Ok => {
                self.ok = self.ok.saturating_add(1);
                self.streak = self.streak.saturating_add(1);
                self.best_streak = self.best_streak.max(self.streak);
                self.mistakes.retain(|m| m.hand_start as usize != hand_start);
            }
            PfGrade::Leak => {
                self.leak = self.leak.saturating_add(1);
                self.streak = 0;
                if let Some(m) = self.mistakes.iter_mut().find(|m| m.hand_start as usize == hand_start) {
                    m.due_in = MISTAKE_DELAY;
                } else {
                    if self.mistakes.len() >= MAX_MISTAKES {
                        self.mistakes.remove(0);
                    }
                    self.mistakes.push(PfMistake { hand_start: hand_start as u16, due_in: MISTAKE_DELAY });
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum View {
    Play { hand_start: usize, step: usize, focus: usize },
    Verdict { hand_start: usize, step: usize, chosen: usize, page: usize },
    Explain { hand_start: usize, step: usize, chosen: usize, req_id: u32, text: Option<PagedText> },
}

const WHY_ROWS: usize = 5;

fn why_lines(why: &str) -> Vec<String> {
    text::wrap(Face::Body, why, WIDTH as i32 - 12)
}

fn why_pages(why: &str) -> usize {
    why_lines(why).len().div_ceil(WHY_ROWS).max(1)
}

pub struct PostflopApp {
    pack: PfPack,
    view: View,
    progress: PfProgress,
    rng: u64,
    last_hand: Option<usize>,
    /// Single-hand mode hosted inside `Dzisiaj`: advancing past the final street ends.
    single: bool,
    single_done: bool,
}

impl Default for PostflopApp {
    fn default() -> Self {
        Self::new()
    }
}

impl PostflopApp {
    pub fn new() -> Self {
        Self::new_pack(PfPack::FullRing)
    }

    pub fn new_pack(pack: PfPack) -> Self {
        Self {
            pack,
            view: View::Play { hand_start: 0, step: 0, focus: 0 },
            progress: PfProgress::default(),
            rng: 0x9E37_79B9_7F4A_7C15,
            last_hand: None,
            single: false,
            single_done: false,
        }
    }

    pub fn pack(&self) -> PfPack {
        self.pack
    }

    pub fn mistake_count_for(pack: PfPack, ctx: &mut dyn Platform) -> usize {
        PfProgress::load_for(pack, ctx).mistakes.len()
    }

    pub fn mistake_count(ctx: &mut dyn Platform) -> usize {
        Self::mistake_count_for(PfPack::FullRing, ctx)
    }

    /// `(best, ok, leak, mistakes)` summary for Poker's Stats screen.
    pub fn stats_for(pack: PfPack, ctx: &mut dyn Platform) -> (u16, u16, u16, usize) {
        let p = PfProgress::load_for(pack, ctx);
        (p.best, p.ok, p.leak, p.mistakes.len())
    }

    pub fn stats(ctx: &mut dyn Platform) -> (u16, u16, u16, usize) {
        Self::stats_for(PfPack::FullRing, ctx)
    }

    /// Opens directly onto one postflop hand for the chosen pack (for `Dzisiaj`).
    pub fn single_hand_for(pack: PfPack, ctx: &mut dyn Platform, seed: u64) -> Self {
        let mut app = Self::new_pack(pack);
        app.single = true;
        app.progress = PfProgress::load_for(pack, ctx);
        app.rng = if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed };
        let start = app.pick_hand();
        app.view = View::Play { hand_start: start, step: start, focus: 0 };
        app
    }

    pub fn single_hand(ctx: &mut dyn Platform, seed: u64) -> Self {
        Self::single_hand_for(PfPack::FullRing, ctx, seed)
    }

    pub fn is_done(&self) -> bool {
        self.single_done
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn pick_hand(&mut self) -> usize {
        let starts = hand_starts_for(self.pack);
        if starts.is_empty() {
            return 0;
        }
        // 1. Re-ask a due mistake first.
        let mut due_idx = None;
        for (i, m) in self.progress.mistakes.iter_mut().enumerate() {
            if m.due_in == 0 && due_idx.is_none() && self.last_hand != Some(m.hand_start as usize) {
                due_idx = Some(i);
            } else {
                m.due_in = m.due_in.saturating_sub(1);
            }
        }
        if let Some(i) = due_idx {
            let h = self.progress.mistakes[i].hand_start as usize;
            self.last_hand = Some(h);
            return h;
        }
        // 2. Otherwise deal a random hand (avoiding immediate repeat).
        let mut idx = (self.next_u64() as usize) % starts.len();
        if self.last_hand == Some(starts[idx]) && starts.len() > 1 {
            idx = (idx + 1) % starts.len();
        }
        let h = starts[idx];
        self.last_hand = Some(h);
        h
    }

    fn start_next_hand(&mut self) {
        let start = self.pick_hand();
        self.view = View::Play { hand_start: start, step: start, focus: 0 };
    }

    fn submit(&mut self, hand_start: usize, step: usize, chosen: usize, ctx: &mut dyn Platform) {
        let grade = self.pack.steps()[step].grades[chosen];
        self.progress.record(hand_start, grade);
        self.progress.save_for(self.pack, ctx);
        self.view = View::Verdict { hand_start, step, chosen, page: 0 };
    }

    fn ask_explain(&mut self, hand_start: usize, step: usize, chosen: usize, ctx: &mut dyn Platform) {
        let s = &self.pack.steps()[step];
        let id = ctx.next_request_id();
        let spot = format!("{} | {} | {} | Board {} | {}", s.title, s.pot_eff, s.pre, format_cards(s.board), s.line);
        let hand = format_cards(&s.hero);
        let correct = s.opts[s.best_index()];
        let given = s.opts[chosen];
        let sent = ctx.send(ToPhone::PokerExplain { id, spot: &spot, hand: &hand, correct, given, why: s.why });
        let text = if sent { None } else { Some(PagedText::line("Brak połączenia z telefonem.")) };
        self.view = View::Explain { hand_start, step, chosen, req_id: id, text };
    }

    fn advance_from_verdict(&mut self, hand_start: usize, step: usize) {
        if let Some(next) = next_street(self.pack, step) {
            self.view = View::Play { hand_start, step: next, focus: 0 };
        } else if self.single {
            self.single_done = true;
        } else {
            self.start_next_hand();
        }
    }

    // --- Rendering ---------------------------------------------------------

    fn render_play(&self, fb: &mut DisplayBuffer, step_idx: usize, focus: usize) {
        let s = &self.pack.steps()[step_idx];
        widgets::header(fb, &format!("< {}", s.title));

        // 1. Board cards row (3..5 mini cards, 34x40 px each).
        let n = s.board.len() as i32;
        let cw = 34;
        let ch = 40;
        let gap = if n >= 5 { 3 } else { 4 };
        let total_w = n * cw + (n - 1) * gap;
        let mut x = (WIDTH as i32 - total_w) / 2;
        for &c in s.board {
            draw_mini_card(fb, x, HEADER_H as i32 + 3, cw, ch, c, false);
            x += cw + gap;
        }

        // 2. Pot/stack + explicit preflop action + postflop street line.
        text::draw_centered(fb, Face::Small, s.pot_eff, 69, WIDTH as i32);
        text::draw_centered(fb, Face::Small, s.pre, 83, WIDTH as i32);
        text::draw_centered(fb, Face::Small, s.line, 97, WIDTH as i32);

        // 3. Hero's 2 hole cards (bold 42x44 px) + Hero position label.
        let hw = 42;
        let hh = 44;
        let hgap = 6;
        let hx = (WIDTH as i32 - (2 * hw + hgap)) / 2;
        let hy = 115;
        let pos = s.title.split_whitespace().next().unwrap_or("Hero");
        text::draw_line(fb, Face::Small, pos, Point::new(14, hy + 16));
        draw_mini_card(fb, hx, hy, hw, hh, s.hero[0], true);
        draw_mini_card(fb, hx + hw + hgap, hy, hw, hh, s.hero[1], true);

        // 4. Three action buttons along the bottom (exact slot_bounds matching Bar::hit).
        for (i, label) in s.opts.iter().enumerate() {
            let (x0, x1) = Bar::slot_bounds(i, 3);
            let w = x1 - x0;
            let r = Rectangle::new(Point::new(x0 + 2, Bar::NORMAL.top), Size::new((w - 4) as u32, Bar::NORMAL.h));
            let stroke = if i == focus { 3 } else { 1 };
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(6, 6))
                .into_styled(PrimitiveStyle::with_stroke(INK, stroke))
                .draw(fb);
            let lw = text::width(Face::Body, label);
            text::draw_line(fb, Face::Body, label, Point::new(x0 + (w - lw) / 2, Bar::NORMAL.top + 8));
        }
    }

    fn render_verdict(&self, fb: &mut DisplayBuffer, step_idx: usize, chosen: usize, page: usize) {
        let s = &self.pack.steps()[step_idx];
        widgets::header(fb, &format!("< {}", s.title));
        let grade = s.grades[chosen];
        let best_label = s.opts[s.best_index()];
        let chosen_label = s.opts[chosen];
        let lines = why_lines(s.why);
        let pages = lines.len().div_ceil(WHY_ROWS).max(1);
        let page = page.min(pages - 1);

        if pages > 1 {
            let pg = format!("{}/{pages}", page + 1);
            let pw = text::width(Face::Small, &pg);
            text::draw_line(fb, Face::Small, &pg, Point::new(WIDTH as i32 - pw - 5, HEADER_H as i32 + 2));
        }

        let heading = match grade {
            PfGrade::Best => format!("Best! ({})", self.progress.streak),
            PfGrade::Ok => String::from("OK"),
            PfGrade::Leak => String::from("Leak"),
        };
        text::draw_centered(fb, Face::Large, &heading, 26, WIDTH as i32);

        let sub = match grade {
            PfGrade::Best => format!("{best_label} - optimal"),
            PfGrade::Ok => format!("{chosen_label} OK / Best: {best_label}"),
            PfGrade::Leak => format!("Best: {best_label} (nie {chosen_label})"),
        };
        text::draw_centered(fb, Face::Body, &sub, 50, WIDTH as i32);

        let summary = format!("{} | {}", format_cards(&s.hero), format_cards(s.board));
        text::draw_centered(fb, Face::Small, &summary, 67, WIDTH as i32);

        let mut y = 84;
        for l in lines.iter().skip(page * WHY_ROWS).take(WHY_ROWS) {
            text::draw_line(fb, Face::Body, l, Point::new(6, y));
            y += text::line_height(Face::Body);
        }

        let next_lbl = if page + 1 < pages {
            "Więcej"
        } else {
            match next_street(self.pack, step_idx) {
                Some(ni) => match self.pack.steps()[ni].street_name() {
                    "Turn" => "Turn ->",
                    "River" => "River ->",
                    _ => "Dalej",
                },
                None => "Dalej",
            }
        };
        if grade == PfGrade::Best {
            Bar::NORMAL.draw(fb, &[next_lbl]);
        } else {
            Bar::NORMAL.draw(fb, &["Wyjaśnij", next_lbl]);
        }
    }
}

impl App for PostflopApp {
    fn id(&self) -> AppId {
        AppId::Poker
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.progress = PfProgress::load_for(self.pack, ctx);
        let seed = (ctx.now_unix() as u64) ^ ((self.progress.total() as u64) << 16) ^ 0xA5A5_5A5A;
        self.rng = if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed };
        self.start_next_hand();
    }

    fn coalesce_navigation(&self) -> bool {
        matches!(self.view, View::Play { .. })
    }

    fn button_row_top(&self) -> Option<i32> {
        Some(Bar::NORMAL.hit_top())
    }

    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let (FromPhone::Explanation { id, text }, View::Explain { req_id, text: shown @ None, .. }) = (msg, &mut self.view) else {
            return None;
        };
        if *id != *req_id {
            return None;
        }
        *shown = Some(PagedText::new(text));
        Some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match self.view.clone() {
            View::Play { hand_start, step, focus } => {
                if *event == SystemEvent::Back {
                    return AppAction::SwitchApp(AppId::Launcher);
                }
                match *event {
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                        self.view = View::Play { hand_start, step, focus: (focus + 1) % 3 };
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                        self.submit(hand_start, step, focus % 3, ctx);
                        AppAction::REDRAW
                    }
                    ev => {
                        if let Some(i) = Bar::NORMAL.hit_event(&ev, 3) {
                            self.submit(hand_start, step, i, ctx);
                            AppAction::REDRAW
                        } else {
                            AppAction::None
                        }
                    }
                }
            }
            View::Verdict { hand_start, step, chosen, page } => {
                if *event == SystemEvent::Back {
                    if page > 0 {
                        self.view = View::Verdict { hand_start, step, chosen, page: page - 1 };
                        return AppAction::REDRAW;
                    }
                    return AppAction::SwitchApp(AppId::Launcher);
                }
                let step_ref = &self.pack.steps()[step];
                let is_best = step_ref.grades[chosen] == PfGrade::Best;
                let pages = why_pages(step_ref.why);
                let advance_or_page = |this: &mut Self| {
                    if page + 1 < pages {
                        this.view = View::Verdict { hand_start, step, chosen, page: page + 1 };
                    } else {
                        this.advance_from_verdict(hand_start, step);
                    }
                };
                match *event {
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } if !is_best => {
                        self.ask_explain(hand_start, step, chosen, ctx);
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                        advance_or_page(self);
                        AppAction::REDRAW
                    }
                    ev => {
                        if is_best {
                            if Bar::NORMAL.hit_event(&ev, 1).is_some() {
                                advance_or_page(self);
                                return AppAction::REDRAW;
                            }
                        } else {
                            match Bar::NORMAL.hit_event(&ev, 2) {
                                Some(0) => {
                                    self.ask_explain(hand_start, step, chosen, ctx);
                                    return AppAction::REDRAW;
                                }
                                Some(1) => {
                                    advance_or_page(self);
                                    return AppAction::REDRAW;
                                }
                                _ => {}
                            }
                        }
                        // Tapping the explanation body flips pages when multi-page.
                        if pages > 1 {
                            if let SystemEvent::TouchTap { y, .. } = ev {
                                if (y as i32) >= 80 && (y as i32) < Bar::NORMAL.hit_top() {
                                    self.view = View::Verdict { hand_start, step, chosen, page: (page + 1) % pages };
                                    return AppAction::REDRAW;
                                }
                            }
                        }
                        AppAction::None
                    }
                }
            }
            View::Explain { hand_start, step, chosen, req_id, mut text } => {
                if *event == SystemEvent::Back {
                    self.view = View::Verdict { hand_start, step, chosen, page: 0 };
                    return AppAction::REDRAW;
                }
                let advance = matches!(
                    *event,
                    SystemEvent::ButtonPress { button: Button::Power | Button::Boot, long_press: false }
                ) || Bar::NORMAL.hit_event(event, 1).is_some();
                if advance {
                    if let Some(ref mut p) = text {
                        if p.next() {
                            self.view = View::Explain { hand_start, step, chosen, req_id, text };
                            return AppAction::REDRAW;
                        }
                    }
                    self.view = View::Verdict { hand_start, step, chosen, page: 0 };
                    return AppAction::REDRAW;
                }
                AppAction::None
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Play { step, focus, .. } => self.render_play(fb, *step, *focus),
            View::Verdict { step, chosen, page, .. } => self.render_verdict(fb, *step, *chosen, *page),
            View::Explain { text, .. } => match text {
                Some(p) => p.render(fb, "Wyjaśnienie", "Wróć"),
                None => PagedText::line("Pytam telefon…").render(fb, "Wyjaśnienie", "Wróć"),
            },
        }
    }
}

/// Compact playing card (`34x40` for board, `42x44` bold for Hero).
fn draw_mini_card(fb: &mut DisplayBuffer, x: i32, y: i32, w: i32, h: i32, card: u8, bold: bool) {
    let rect = Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32));
    let _ = RoundedRectangle::with_equal_corners(rect, Size::new(5, 5))
        .into_styled(PrimitiveStyle::with_stroke(INK, if bold { 2 } else { 1 }))
        .draw(fb);
    let rank = (card / 4) as usize;
    let suit = card % 4;
    let mut rbuf = [0u8; 4];
    let rstr: &str = if RANKS[rank] == 'T' { "10" } else { RANKS[rank].encode_utf8(&mut rbuf) };
    let face = if bold { Face::Large } else { Face::Medium };
    let rw = text::width(face, rstr);
    text::draw_line(fb, face, rstr, Point::new(x + (w - rw) / 2, y + 2));
    let sy = if bold { y + 24 } else { y + 21 };
    draw_suit(fb, x + (w - 15) / 2, sy, suit);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn postflop_pack_compiles_and_plays_multi_street_hands() {
        for (label, pack) in [("9max", PfPack::FullRing), ("hu", PfPack::HeadsUp)] {
            let steps = pack.steps();
            assert!(steps.len() >= 60, "[{label}] expected rich postflop pack, got {}", steps.len());
            for s in steps {
                assert!(s.pre.starts_with("Pre: "), "[{label}] missing preflop in hand {}: {}", s.hand_id, s.pre);
                assert!(text::width(Face::Small, s.pre) <= WIDTH as i32 - 4, "[{label}] pre too wide: {}", s.pre);
                assert!(text::width(Face::Small, s.line) <= WIDTH as i32 - 4, "[{label}] line too wide: {}", s.line);
                assert!(
                    text::width(Face::Body, &format!("< {}", s.title)) <= 122,
                    "[{label}] header title too wide: {}",
                    s.title
                );
                for opt in s.opts {
                    assert!(
                        text::width(Face::Body, opt) <= WIDTH as i32 / 3 - 6,
                        "[{label}] button label too wide: {opt}"
                    );
                }
                assert!(s.why.contains("GTO:"), "[{label}] missing solver GTO summary in hand {}: {}", s.hand_id, s.why);
            }
            let starts = hand_starts_for(pack);
            assert!(starts.len() >= 50, "[{label}] expected >=50 hands, got {}", starts.len());
        }

        // Play hand 1 of 9-max (3 streets: Flop -> Turn -> River) in single_hand mode.
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..MemoryPlatform::on_day(10) };
        let mut app = PostflopApp::new();
        app.single = true;
        app.view = View::Play { hand_start: 0, step: 0, focus: 0 };

        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        let boot = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };

        // Street 1 (Flop): pick Leak -> queues mistake, shows Wyjaśnij, then Turn ->.
        let leak_idx = PF_STEPS[0].grades.iter().position(|&g| g == PfGrade::Leak).unwrap();
        for _ in 0..leak_idx {
            assert_eq!(app.handle_event(&boot, &mut p), AppAction::REDRAW);
        }
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Verdict { step: 0, .. }));
        assert_eq!(app.progress.leak, 1);
        assert_eq!(app.progress.mistakes.len(), 1);

        // Ask Wyjaśnij via BOOT -> sends PX, receives GY.
        assert_eq!(app.handle_event(&boot, &mut p), AppAction::REDRAW);
        let px = p.chat_out.as_ref().unwrap().last().unwrap().clone();
        assert!(px.starts_with("PX\t"), "{px}");
        let req_id: u32 = px.split('\t').nth(1).unwrap().parse().unwrap();
        assert_eq!(
            app.phone(&FromPhone::Explanation { id: req_id, text: "Wyjaśnienie postflop".into() }, &mut p),
            Some(RedrawScope::Partial)
        );
        app.render(&mut DisplayBuffer::new());
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW); // back to Verdict

        // Advance to Turn -> River -> Done!
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Play { step: 1, .. }));
        let best1 = PF_STEPS[1].best_index();
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: (best1 * 67 + 30) as u16, y: 180 }, &mut p), AppAction::REDRAW);
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Play { step: 2, .. }));
        let best2 = PF_STEPS[2].best_index();
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: (best2 * 67 + 30) as u16, y: 180 }, &mut p), AppAction::REDRAW);
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(app.is_done(), "single_hand finishes after River");

        // Reload 9-max progress cleanly, and confirm HU progress (pk3) is isolated!
        let loaded = PfProgress::load(&mut p);
        assert_eq!((loaded.best, loaded.leak), (2, 1));
        assert_eq!(PostflopApp::stats_for(PfPack::HeadsUp, &mut p), (0, 0, 0, 0));

        // Play hand 1 of Heads-Up (3 streets) -> saves to pk3 without touching pk2!
        let mut hu = PostflopApp::new_pack(PfPack::HeadsUp);
        hu.single = true;
        hu.view = View::Play { hand_start: 0, step: 0, focus: 0 };
        for st in 0..3 {
            let best = PF_HU_STEPS[st].best_index();
            assert_eq!(hu.handle_event(&SystemEvent::TouchTap { x: (best * 67 + 30) as u16, y: 180 }, &mut p), AppAction::REDRAW);
            assert_eq!(hu.handle_event(&pwr, &mut p), AppAction::REDRAW);
        }
        assert!(hu.is_done());
        assert_eq!(PostflopApp::stats_for(PfPack::HeadsUp, &mut p), (3, 0, 0, 0));
        assert_eq!(PostflopApp::stats_for(PfPack::FullRing, &mut p), (2, 0, 1, 0));
    }

    #[test]
    #[ignore]
    fn dump_preview_frames() {
        let mut out = Vec::new();
        let mut push = |app: &dyn App| {
            let mut fb = DisplayBuffer::new();
            app.render(&mut fb);
            out.extend_from_slice(fb.as_bytes());
        };
        let mut p = MemoryPlatform::on_day(10);
        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        let boot = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };

        // 1. Poker main menu (with Heads-Up GTO)
        let mut poker = crate::poker::PokerApp::new();
        poker.on_mount(&mut p);
        push(&poker);

        // 2. Heads-Up submenu (row 2 -> PWR)
        poker.handle_event(&boot, &mut p);
        poker.handle_event(&boot, &mut p);
        poker.handle_event(&pwr, &mut p);
        push(&poker);

        // 3. HU Preflop chart (row 2 "HU Wykresy" -> PWR -> first HU chart)
        poker.handle_event(&boot, &mut p);
        poker.handle_event(&boot, &mut p);
        poker.handle_event(&pwr, &mut p);
        poker.handle_event(&pwr, &mut p);
        push(&poker);

        // 4. HU Postflop Flop (3 board cards)
        let mut pf = PostflopApp::new_pack(PfPack::HeadsUp);
        pf.view = View::Play { hand_start: 0, step: 0, focus: 1 };
        push(&pf);

        // 5. HU Postflop River (5 board cards)
        pf.view = View::Play { hand_start: 0, step: 2, focus: 1 };
        push(&pf);

        // 6. HU Postflop GTO Verdict with solver % and EV loss
        pf.progress.streak = 5;
        let chosen_leak = PF_HU_STEPS[2].grades.iter().position(|&g| g == PfGrade::Leak).unwrap_or(0);
        pf.view = View::Verdict { hand_start: 0, step: 2, chosen: chosen_leak, page: 0 };
        push(&pf);

        std::fs::write("/tmp/postflop_preview.bin", &out).unwrap();
    }
}
