//! "Dzisiaj" — unified daily learning & revision stream.
//!
//! Pulls one exercise at a time from all enabled learning sources (Russian
//! words & sentences, Grammar, Poker preflop ranges, Scrabble, German,
//! Italian), reusing each module's real NVS schedules and UI. Keeps going
//! endlessly while tracking a configurable daily goal, daily high score, and
//! consecutive-day goal streak.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle, RoundedRectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::deck::{Language, GERMAN, ITALIAN, RUSSIAN, RUSSIAN_SENTENCES, SCRABBLE_2, SCRABBLE_3, SCRABBLE_COURSES};
use crate::display::{DisplayBuffer, WIDTH};
use crate::flashcards::FlashcardApp;
use crate::grammar::{self, GrammarApp};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::poker::PokerApp;
use crate::postflop::{self, PfPack, PostflopApp};
use crate::proto::FromPhone;
use crate::text::{self, Face};
use crate::widgets::{self, Bar, INK};

const STORAGE_KEY: &str = "dz1";
const VERSION: u8 = 3;
const DEFAULT_GOAL: u16 = 25;
const GOAL_STEPS: [u16; 8] = [10, 15, 20, 25, 30, 50, 75, 100];

/// Packed `(today << 16) | goal` for the Launcher's Dzisiaj tile badge.
static BADGE: AtomicU32 = AtomicU32::new(DEFAULT_GOAL as u32);

/// Returns `(done_today, daily_goal)` for the Launcher tile.
pub fn badge() -> (u16, u16) {
    let v = BADGE.load(Ordering::Relaxed);
    ((v >> 16) as u16, (v & 0xFFFF).max(1) as u16)
}

fn publish_badge(today: u16, goal: u16) {
    BADGE.store(((today as u32) << 16) | (goal as u32), Ordering::Relaxed);
}

/// Restores the Launcher badge at boot without opening the app.
pub fn restore_badge(ctx: &mut dyn Platform) {
    let st = DailyState::load(ctx);
    publish_badge(st.today, st.goal);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
    Russian = 0,
    Sentences = 1,
    GrammarRu = 2,
    Poker = 3,
    Postflop = 7,
    HeadsUp = 8,
    Scrabble = 4,
    German = 5,
    Italian = 6,
}

impl Source {
    pub const ALL: [Source; 9] = [
        Source::Russian,
        Source::Sentences,
        Source::GrammarRu,
        Source::Poker,
        Source::Postflop,
        Source::HeadsUp,
        Source::Scrabble,
        Source::German,
        Source::Italian,
    ];

    pub fn bit(self) -> u16 {
        1 << (self as u8)
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::Russian => "Русский",
            Source::Sentences => "Zdania RU",
            Source::GrammarRu => "Gramatyka RU",
            Source::Poker => "Poker preflop",
            Source::Postflop => "Poker postflop",
            Source::HeadsUp => "Poker Heads-Up",
            Source::Scrabble => "Scrabble",
            Source::German => "Deutsch",
            Source::Italian => "Italiano",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyState {
    pub day: u16,
    pub today: u16,
    pub goal: u16,
    pub high_score: u16,
    pub high_score_day: u16,
    pub goal_streak: u16,
    pub last_goal_day: u16,
    pub sources: u16,
}

impl DailyState {
    fn default_for(ctx: &mut dyn Platform) -> Self {
        let mut sources = Source::Russian.bit()
            | Source::Sentences.bit()
            | Source::GrammarRu.bit()
            | Source::Poker.bit()
            | Source::Postflop.bit()
            | Source::HeadsUp.bit();
        if SCRABBLE_COURSES.iter().any(|l| crate::flashcards::stats(l, ctx).learned > 0) {
            sources |= Source::Scrabble.bit();
        }
        if crate::flashcards::stats(&GERMAN, ctx).learned > 0 {
            sources |= Source::German.bit();
        }
        if crate::flashcards::stats(&ITALIAN, ctx).learned > 0 {
            sources |= Source::Italian.bit();
        }
        Self {
            day: ctx.today(),
            today: 0,
            goal: DEFAULT_GOAL,
            high_score: 0,
            high_score_day: 0,
            goal_streak: 0,
            last_goal_day: 0,
            sources,
        }
    }

    pub fn load(ctx: &mut dyn Platform) -> Self {
        let now = ctx.today();
        let mut st = ctx
            .load_vec(STORAGE_KEY, 32)
            .and_then(|b| Self::decode(&b))
            .unwrap_or_else(|| Self::default_for(ctx));
        st.roll_day(now);
        st
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        ctx.save(STORAGE_KEY, &self.encode());
        publish_badge(self.today, self.goal);
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(VERSION)
            .u16(self.day)
            .u16(self.today)
            .u16(self.goal)
            .u16(self.high_score)
            .u16(self.high_score_day)
            .u16(self.goal_streak)
            .u16(self.last_goal_day)
            .u16(self.sources);
        w.finish()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let ver = r.u8()?;
        if ver != 1 && ver != 2 && ver != VERSION {
            return None;
        }
        let day = r.u16()?;
        let today = r.u16()?;
        let goal = r.u16()?.max(1);
        let high_score = r.u16()?;
        let high_score_day = r.u16()?;
        let goal_streak = r.u16()?;
        let last_goal_day = r.u16()?;
        let mut sources = r.u16()?;
        // Upgrading from v1/v2: enable Postflop & HeadsUp automatically if Poker was enabled.
        if ver == 1 && (sources & Source::Poker.bit()) != 0 {
            sources |= Source::Postflop.bit();
        }
        if ver < 3 && (sources & Source::Poker.bit()) != 0 {
            sources |= Source::HeadsUp.bit();
        }
        Some(Self { day, today, goal, high_score, high_score_day, goal_streak, last_goal_day, sources })
    }

    fn roll_day(&mut self, now: u16) {
        if now != self.day {
            self.day = now;
            self.today = 0;
        }
        // If more than one study day passed since the last goal hit, streak resets.
        if self.goal_streak > 0 && now > self.last_goal_day.saturating_add(1) {
            self.goal_streak = 0;
        }
    }

    /// Records one completed exercise; returns `true` on the exact hit of `goal`.
    fn complete_one(&mut self, now: u16) -> bool {
        self.roll_day(now);
        self.today = self.today.saturating_add(1);
        if self.today > self.high_score {
            self.high_score = self.today;
            self.high_score_day = now;
        }
        let hit_goal = self.today == self.goal;
        if self.today >= self.goal && self.last_goal_day != now {
            self.goal_streak = if self.last_goal_day.saturating_add(1) == now {
                self.goal_streak.saturating_add(1)
            } else {
                1
            };
            self.last_goal_day = now;
        }
        hit_goal
    }

    fn enabled(&self, s: Source) -> bool {
        self.sources & s.bit() != 0
    }

    fn toggle(&mut self, s: Source) {
        let next = self.sources ^ s.bit();
        if next != 0 {
            self.sources = next;
        }
    }

    fn next_goal(&mut self) {
        let pos = GOAL_STEPS.iter().position(|&g| g == self.goal).map_or(0, |i| (i + 1) % GOAL_STEPS.len());
        self.goal = GOAL_STEPS[pos];
    }
}

enum Active {
    Flashcard { app: Box<FlashcardApp>, start_answered: u16 },
    Grammar(Box<GrammarApp>),
    Poker(Box<PokerApp>),
    Postflop(Box<PostflopApp>),
}

impl Active {
    fn as_app(&self) -> &dyn App {
        match self {
            Active::Flashcard { app, .. } => app.as_ref(),
            Active::Grammar(app) => app.as_ref(),
            Active::Poker(app) => app.as_ref(),
            Active::Postflop(app) => app.as_ref(),
        }
    }

    fn as_app_mut(&mut self) -> &mut dyn App {
        match self {
            Active::Flashcard { app, .. } => app.as_mut(),
            Active::Grammar(app) => app.as_mut(),
            Active::Poker(app) => app.as_mut(),
            Active::Postflop(app) => app.as_mut(),
        }
    }
}

enum View {
    Home,
    Exercise(Active),
    GoalReached,
    Settings,
}

pub struct TodayApp {
    view: View,
    state: DailyState,
    settings_menu: ListMenu,
    due_total: usize,
    last_source: Option<Source>,
    rng: u64,
}

impl Default for TodayApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TodayApp {
    pub fn new() -> Self {
        Self {
            view: View::Home,
            state: DailyState {
                day: 0,
                today: 0,
                goal: DEFAULT_GOAL,
                high_score: 0,
                high_score_day: 0,
                goal_streak: 0,
                last_goal_day: 0,
                sources: Source::Russian.bit() | Source::Poker.bit(),
            },
            settings_menu: ListMenu::new(1 + Source::ALL.len(), 34, true),
            due_total: 0,
            last_source: None,
            rng: 0xD215_1A11_7733_1234,
        }
    }

    fn rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn due_for(src: Source, ctx: &mut dyn Platform) -> usize {
        match src {
            Source::Russian => crate::flashcards::stats(&RUSSIAN, ctx).due,
            Source::Sentences => crate::flashcards::stats(&RUSSIAN_SENTENCES, ctx).due,
            Source::GrammarRu => grammar::due_count(RUSSIAN.grammar, RUSSIAN.key_prefix, ctx),
            Source::Poker => PokerApp::mistake_count(ctx),
            Source::Postflop => PostflopApp::mistake_count(ctx),
            Source::HeadsUp => PostflopApp::mistake_count_for(PfPack::HeadsUp, ctx),
            Source::Scrabble => SCRABBLE_COURSES.iter().map(|l| crate::flashcards::stats(l, ctx).due).sum(),
            Source::German => {
                crate::flashcards::stats(&GERMAN, ctx).due + grammar::due_count(GERMAN.grammar, GERMAN.key_prefix, ctx)
            }
            Source::Italian => {
                crate::flashcards::stats(&ITALIAN, ctx).due + grammar::due_count(ITALIAN.grammar, ITALIAN.key_prefix, ctx)
            }
        }
    }

    fn refresh_due(&mut self, ctx: &mut dyn Platform) {
        self.due_total = Source::ALL
            .iter()
            .filter(|&&s| self.state.enabled(s))
            .map(|&s| Self::due_for(s, ctx))
            .sum();
    }

    fn unmount_active(&mut self, ctx: &mut dyn Platform) {
        if let View::Exercise(mut a) = core::mem::replace(&mut self.view, View::Home) {
            a.as_app_mut().on_unmount(ctx);
        }
    }

    fn pick_scrabble(&mut self, ctx: &mut dyn Platform) -> &'static Language {
        // Prefer any Scrabble deck with due cards, else any already started, else 2/3-letter decks.
        let due: Vec<&'static Language> = SCRABBLE_COURSES
            .iter()
            .copied()
            .filter(|l| crate::flashcards::stats(l, ctx).due > 0)
            .collect();
        if !due.is_empty() {
            return due[(self.rand() as usize) % due.len()];
        }
        let started: Vec<&'static Language> = SCRABBLE_COURSES
            .iter()
            .copied()
            .filter(|l| crate::flashcards::stats(l, ctx).learned > 0)
            .collect();
        if !started.is_empty() {
            return started[(self.rand() as usize) % started.len()];
        }
        if (self.rand() & 1) == 0 { &SCRABBLE_2 } else { &SCRABBLE_3 }
    }

    fn build_exercise(&mut self, src: Source, ctx: &mut dyn Platform) -> Option<Active> {
        let seed = self.rand();
        match src {
            Source::Russian => self.mount_flashcard(&RUSSIAN, ctx),
            Source::Sentences => self.mount_flashcard(&RUSSIAN_SENTENCES, ctx),
            Source::GrammarRu => GrammarApp::single_item(RUSSIAN.grammar, RUSSIAN.tts, RUSSIAN.key_prefix, RUSSIAN.title, ctx, seed as u32)
                .map(|g| Active::Grammar(Box::new(g))),
            Source::Poker => Some(Active::Poker(Box::new(PokerApp::single_drill(ctx, seed)))),
            Source::Postflop => Some(Active::Postflop(Box::new(PostflopApp::single_hand(ctx, seed)))),
            Source::HeadsUp => {
                if !postflop::PF_HU_STEPS.is_empty() && (seed & 1) == 0 {
                    Some(Active::Postflop(Box::new(PostflopApp::single_hand_for(PfPack::HeadsUp, ctx, seed))))
                } else {
                    Some(Active::Poker(Box::new(PokerApp::single_hu_drill(ctx, seed))))
                }
            }
            Source::Scrabble => {
                let deck = self.pick_scrabble(ctx);
                self.mount_flashcard(deck, ctx)
            }
            Source::German => {
                let gdue = grammar::due_count(GERMAN.grammar, GERMAN.key_prefix, ctx);
                if gdue > 0 && (seed % 3 == 0) {
                    GrammarApp::single_item(GERMAN.grammar, GERMAN.tts, GERMAN.key_prefix, GERMAN.title, ctx, seed as u32)
                        .map(|g| Active::Grammar(Box::new(g)))
                } else {
                    self.mount_flashcard(&GERMAN, ctx)
                }
            }
            Source::Italian => {
                let gdue = grammar::due_count(ITALIAN.grammar, ITALIAN.key_prefix, ctx);
                if gdue > 0 && (seed % 3 == 0) {
                    GrammarApp::single_item(ITALIAN.grammar, ITALIAN.tts, ITALIAN.key_prefix, ITALIAN.title, ctx, seed as u32)
                        .map(|g| Active::Grammar(Box::new(g)))
                } else {
                    self.mount_flashcard(&ITALIAN, ctx)
                }
            }
        }
    }

    fn mount_flashcard(&self, lang: &'static Language, ctx: &mut dyn Platform) -> Option<Active> {
        let mut fc = Box::new(FlashcardApp::new(lang));
        fc.on_mount(ctx);
        if fc.is_done() {
            fc.on_unmount(ctx);
            return None;
        }
        let start_answered = fc.answered();
        Some(Active::Flashcard { app: fc, start_answered })
    }

    /// Picks and mounts the next exercise from the enabled sources.
    fn next_exercise(&mut self, ctx: &mut dyn Platform) {
        self.unmount_active(ctx);
        let enabled: Vec<Source> = Source::ALL.iter().copied().filter(|&s| self.state.enabled(s)).collect();
        if enabled.is_empty() {
            self.view = View::Home;
            return;
        }
        // Build weighted candidate list: sources with due reviews get higher weight,
        // while still interleaving Poker and fresh practice so sessions stay varied.
        let mut cands: Vec<(Source, u32)> = enabled
            .iter()
            .map(|&s| {
                let due = Self::due_for(s, ctx);
                let mut w: u32 = if due > 0 { 6 } else { 2 };
                if self.last_source == Some(s) && enabled.len() > 1 {
                    w = (w / 3).max(1);
                }
                (s, w)
            })
            .collect();

        while !cands.is_empty() {
            let sum: u32 = cands.iter().map(|&(_, w)| w).sum();
            let mut pick = (self.rand() as u32) % sum.max(1);
            let mut idx = 0;
            for (i, &(_, w)) in cands.iter().enumerate() {
                if pick < w {
                    idx = i;
                    break;
                }
                pick -= w;
            }
            let (src, _) = cands.remove(idx);
            if let Some(active) = self.build_exercise(src, ctx) {
                self.last_source = Some(src);
                self.view = View::Exercise(active);
                return;
            }
        }
        self.refresh_due(ctx);
        self.view = View::Home;
    }

    fn finish_exercise(&mut self, ctx: &mut dyn Platform) {
        self.unmount_active(ctx);
        let hit_goal = self.state.complete_one(ctx.today());
        self.state.save(ctx);
        if hit_goal {
            self.refresh_due(ctx);
            self.view = View::GoalReached;
        } else {
            self.next_exercise(ctx);
        }
    }

    // --- Rendering ---------------------------------------------------------

    fn render_home(&self, fb: &mut DisplayBuffer) {
        widgets::header(fb, "< Dzisiaj");
        let progress = format!("{} / {}", self.state.today, self.state.goal);
        text::draw_centered(fb, Face::Huge, &progress, 32, WIDTH as i32);

        // Progress bar (180x14 px).
        let bar_x = 10;
        let bar_y = 74;
        let bar_w = 180;
        let bar_h = 14;
        let _ = RoundedRectangle::with_equal_corners(Rectangle::new(Point::new(bar_x, bar_y), Size::new(bar_w, bar_h)), Size::new(4, 4))
            .into_styled(PrimitiveStyle::with_stroke(INK, 2))
            .draw(fb);
        let filled = ((self.state.today.min(self.state.goal) as u32) * (bar_w - 4) / self.state.goal.max(1) as u32) as u32;
        if filled > 0 {
            let _ = Rectangle::new(Point::new(bar_x + 2, bar_y + 2), Size::new(filled, bar_h - 4))
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
        }

        let status = if self.state.today >= self.state.goal {
            String::from("Cel dnia osiągnięty!")
        } else {
            format!("Do celu: {}", self.state.goal - self.state.today)
        };
        text::draw_centered(fb, Face::Body, &status, 96, WIDTH as i32);

        let record = if self.state.today > 0 && self.state.today == self.state.high_score {
            format!("NOWY REKORD: {}!", self.state.high_score)
        } else {
            format!("Rekord dnia: {}", self.state.high_score)
        };
        text::draw_centered(fb, Face::Body, &record, 118, WIDTH as i32);

        let meta = format!("Seria: {} d  |  Zaległe: {}", self.state.goal_streak, self.due_total);
        text::draw_centered(fb, Face::Small, &meta, 140, WIDTH as i32);

        let start = if self.state.today > 0 { "Dalej" } else { "Start" };
        Bar::NORMAL.draw(fb, &["Ustaw.", start]);
    }

    fn render_goal_reached(&self, fb: &mut DisplayBuffer) {
        widgets::header(fb, "Cel dnia!");
        let score = format!("{} / {}", self.state.today, self.state.goal);
        text::draw_centered(fb, Face::Huge, &score, 36, WIDTH as i32);
        text::draw_centered(fb, Face::Medium, "Cel osiągnięty!", 78, WIDTH as i32);
        let rec = if self.state.today == self.state.high_score {
            format!("Nowy rekord dnia: {}!", self.state.high_score)
        } else {
            format!("Rekord dnia: {}", self.state.high_score)
        };
        text::draw_centered(fb, Face::Body, &rec, 108, WIDTH as i32);
        text::draw_centered(fb, Face::Body, &format!("Seria dni: {}", self.state.goal_streak), 130, WIDTH as i32);
        Bar::BIG.draw(fb, &["Koniec", "Dalej"]);
    }

    fn render_settings(&self, fb: &mut DisplayBuffer) {
        let mut items = Vec::with_capacity(1 + Source::ALL.len());
        items.push(MenuItem {
            title: format!("Cel dzienny: {}", self.state.goal),
            detail: String::from("dotknij, aby zmienić"),
        });
        for src in Source::ALL {
            let on = self.state.enabled(src);
            items.push(MenuItem {
                title: format!("{}{}", if on { "✓ " } else { "  " }, src.label()),
                detail: String::from(if on { "włączone" } else { "wyłączone" }),
            });
        }
        self.settings_menu.render(fb, "< Ustawienia", "", &items);
    }
}

impl App for TodayApp {
    fn id(&self) -> AppId {
        AppId::Today
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.state = DailyState::load(ctx);
        publish_badge(self.state.today, self.state.goal);
        self.rng = (ctx.now_unix() as u64) ^ ((self.state.today as u64) << 16) ^ 0xD215_1A11;
        if self.rng == 0 {
            self.rng = 0xD215_1A11;
        }
        self.refresh_due(ctx);
        self.view = View::Home;
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.unmount_active(ctx);
    }

    fn coalesce_navigation(&self) -> bool {
        match &self.view {
            View::Settings => true,
            View::Exercise(a) => a.as_app().coalesce_navigation(),
            _ => false,
        }
    }

    fn back_zone(&self) -> bool {
        match &self.view {
            View::Exercise(a) => a.as_app().back_zone(),
            _ => true,
        }
    }

    fn button_row_top(&self) -> Option<i32> {
        match &self.view {
            View::Home => Some(Bar::NORMAL.hit_top()),
            View::GoalReached => Some(Bar::BIG.hit_top()),
            View::Settings => None,
            View::Exercise(a) => a.as_app().button_row_top(),
        }
    }

    fn handles_input_while_speaking(&self) -> bool {
        match &self.view {
            View::Exercise(a) => a.as_app().handles_input_while_speaking(),
            _ => false,
        }
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        match &mut self.view {
            View::Exercise(a) => a.as_app_mut().phone(msg, ctx),
            _ => None,
        }
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            View::Home => match *event {
                SystemEvent::Back => AppAction::SwitchApp(AppId::Launcher),
                SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                    self.view = View::Settings;
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                    self.next_exercise(ctx);
                    AppAction::REDRAW
                }
                ev => match Bar::NORMAL.hit_event(&ev, 2) {
                    Some(0) => { self.view = View::Settings; AppAction::REDRAW }
                    Some(1) => { self.next_exercise(ctx); AppAction::REDRAW }
                    _ => AppAction::None,
                },
            },
            View::GoalReached => match *event {
                SystemEvent::Back | SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                    self.refresh_due(ctx);
                    self.view = View::Home;
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                    self.next_exercise(ctx);
                    AppAction::REDRAW
                }
                ev => match Bar::BIG.hit_event(&ev, 2) {
                    Some(0) => { self.refresh_due(ctx); self.view = View::Home; AppAction::REDRAW }
                    Some(1) => { self.next_exercise(ctx); AppAction::REDRAW }
                    _ => AppAction::None,
                },
            },
            View::Settings => match self.settings_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => {
                    self.refresh_due(ctx);
                    self.view = View::Home;
                    AppAction::REDRAW
                }
                MenuAction::Select(0) => {
                    self.state.next_goal();
                    self.state.save(ctx);
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    if let Some(&src) = Source::ALL.get(i - 1) {
                        self.state.toggle(src);
                        self.state.save(ctx);
                    }
                    AppAction::REDRAW
                }
            },
            View::Exercise(active) => {
                let res = active.as_app_mut().handle_event(event, ctx);
                let (completed, exited) = match active {
                    Active::Flashcard { app, start_answered } => (
                        app.answered() > *start_answered,
                        matches!(res, AppAction::SwitchApp(_)) || app.is_done(),
                    ),
                    Active::Grammar(app) => (app.is_summary(), matches!(res, AppAction::SwitchApp(_)) || app.is_list()),
                    Active::Poker(app) => (app.is_done(), matches!(res, AppAction::SwitchApp(_)) || app.is_spots()),
                    Active::Postflop(app) => (app.is_done(), matches!(res, AppAction::SwitchApp(_))),
                };
                if completed {
                    self.finish_exercise(ctx);
                    return AppAction::REDRAW;
                }
                if exited {
                    self.unmount_active(ctx);
                    self.refresh_due(ctx);
                    self.view = View::Home;
                    return AppAction::REDRAW;
                }
                res
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Home => self.render_home(fb),
            View::GoalReached => self.render_goal_reached(fb),
            View::Settings => self.render_settings(fb),
            View::Exercise(a) => a.as_app().render(fb),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn daily_state_tracks_goal_streak_and_high_score_across_days() {
        let mut p = MemoryPlatform::on_day(10);
        let mut st = DailyState::load(&mut p);
        st.goal = 3;
        assert!(!st.complete_one(10));
        assert!(!st.complete_one(10));
        assert!(st.complete_one(10), "exact hit on 3rd exercise");
        assert_eq!((st.today, st.high_score, st.goal_streak), (3, 3, 1));
        // Keeps going past goal and updates high score.
        assert!(!st.complete_one(10));
        assert_eq!((st.today, st.high_score, st.goal_streak), (4, 4, 1));
        st.save(&mut p);

        // Next day: resets today, keeps high score and increments streak when goal hit.
        p.today = 11;
        let mut st2 = DailyState::load(&mut p);
        assert_eq!((st2.today, st2.high_score, st2.goal_streak), (0, 4, 1));
        for _ in 0..3 {
            st2.complete_one(11);
        }
        assert_eq!((st2.today, st2.high_score, st2.goal_streak), (3, 4, 2));
        st2.save(&mut p);

        // Skipping a day resets goal_streak but preserves high_score.
        p.today = 13;
        let st3 = DailyState::load(&mut p);
        assert_eq!((st3.today, st3.high_score, st3.goal_streak), (0, 4, 0));
    }

    #[test]
    fn unified_stream_advances_across_exercises_and_celebrates_goal() {
        let mut p = MemoryPlatform::on_day(50);
        let mut app = TodayApp::new();
        app.on_mount(&mut p);
        // Set goal = 2 and enable Russian + Poker so we can complete 2 exercises quickly.
        app.state.goal = 2;
        app.state.sources = Source::Russian.bit() | Source::Poker.bit();
        app.state.save(&mut p);

        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        // Start from Home.
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Exercise(_)));

        // Complete 2 exercises regardless of whether each is Flashcard or Poker.
        for _ in 0..10 {
            if matches!(app.view, View::GoalReached) {
                break;
            }
            app.handle_event(&pwr, &mut p);
        }
        assert!(matches!(app.view, View::GoalReached), "should celebrate hitting goal = 2");
        assert_eq!(app.state.today, 2);
        assert_eq!(badge(), (2, 2));

        // Pressing PWR on GoalReached keeps going endlessly.
        assert_eq!(app.handle_event(&pwr, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Exercise(_)));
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
        let mut p = MemoryPlatform::on_day(50);
        // Set up realistic mid-day progress: 14 / 25, high score 42, streak 5.
        let mut app = TodayApp::new();
        app.on_mount(&mut p);
        app.state.today = 14;
        app.state.goal = 25;
        app.state.high_score = 42;
        app.state.goal_streak = 5;
        app.state.last_goal_day = 49;
        app.state.save(&mut p);
        publish_badge(14, 25);

        // 1. 3x3 Launcher (Dzisiaj selected, 14/25)
        let mut launcher = crate::launcher::Launcher::new();
        push(&launcher);

        // 2. 3x3 Launcher (Odśwież selected)
        let boot = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        launcher.handle_event(&boot, &mut p);
        push(&launcher);

        // 3. Dzisiaj Home
        app.refresh_due(&mut p);
        push(&app);

        // 4. Dzisiaj Settings
        app.view = View::Settings;
        push(&app);

        // 5. Dzisiaj GoalReached (hit 25/25)
        app.state.today = 25;
        app.state.high_score = 25;
        app.state.goal_streak = 6;
        app.view = View::GoalReached;
        push(&app);

        // 6. Dzisiaj active exercise
        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        app.handle_event(&pwr, &mut p);
        push(&app);

        std::fs::write("/tmp/today_launcher_preview.bin", &out).unwrap();
    }
}
