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
use crate::config::{DeviceConfig, DeviceMode};
use crate::deck::{
    Language, GERMAN, GERMAN_SENTENCES, ITALIAN, ITALIAN_SENTENCES, RUSSIAN, RUSSIAN_SENTENCES,
    SCRABBLE_2, SCRABBLE_3, SCRABBLE_COURSES,
};
use crate::display::{DisplayBuffer, WIDTH};
use crate::flashcards::FlashcardApp;
use crate::grammar::{self, GrammarApp};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::poker::PokerApp;
use crate::postflop::{self, PfPack, PostflopApp};
use crate::proto::{FromPhone, ToPhone};
use crate::text::{self, Face};
use crate::widgets::{self, Bar, INK};

const STORAGE_KEY: &str = "dz1";
const VERSION: u8 = 4;
const DEFAULT_GOAL: u16 = 25;
const GOAL_STEPS: [u16; 8] = [10, 15, 20, 25, 30, 50, 75, 100];
/// Relative frequency weights cycled on the handheld (`0` = off, `1..=5` = relative share).
const WEIGHT_STEPS: [u8; 5] = [0, 1, 2, 3, 5];
const DEFAULT_WEIGHT: u8 = 2;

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

/// Applies daily goal + per-source weights pushed from the phone (`DW`).
pub fn apply_weights(ctx: &mut dyn Platform, goal: u16, weights: [u8; 9]) {
    let mut st = DailyState::load(ctx);
    st.goal = goal.clamp(5, 200);
    if weights.iter().any(|&w| w > 0) {
        st.weights = weights.map(|w| w.min(5));
    }
    st.save(ctx);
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

    pub fn index(self) -> usize {
        Source::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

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
    /// Relative frequency weights (`0..=5`) indexed by [`Source::ALL`] order.
    pub weights: [u8; 9],
}

impl DailyState {
    fn weights_from_mask(sources: u16) -> [u8; 9] {
        let mut weights = [0u8; 9];
        for (i, &src) in Source::ALL.iter().enumerate() {
            if (sources & src.bit()) != 0 {
                weights[i] = DEFAULT_WEIGHT;
            }
        }
        if weights.iter().all(|&w| w == 0) {
            weights[0] = DEFAULT_WEIGHT;
        }
        weights
    }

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
            weights: Self::weights_from_mask(sources),
        }
    }

    pub fn load(ctx: &mut dyn Platform) -> Self {
        let now = ctx.today();
        let mut st = ctx
            .load_vec(STORAGE_KEY, 40)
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
            .bytes(&self.weights);
        w.finish()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let ver = r.u8()?;
        if !(1..=VERSION).contains(&ver) {
            return None;
        }
        let day = r.u16()?;
        let today = r.u16()?;
        let goal = r.u16()?.max(1);
        let high_score = r.u16()?;
        let high_score_day = r.u16()?;
        let goal_streak = r.u16()?;
        let last_goal_day = r.u16()?;
        let weights = if ver >= 4 {
            let slice = r.take(9)?;
            let mut w = [0u8; 9];
            for (dst, &src) in w.iter_mut().zip(slice) {
                *dst = src.min(5);
            }
            if w.iter().all(|&v| v == 0) {
                w[0] = DEFAULT_WEIGHT;
            }
            w
        } else {
            let mut sources = r.u16()?;
            if ver == 1 && (sources & Source::Poker.bit()) != 0 {
                sources |= Source::Postflop.bit();
            }
            if ver < 3 && (sources & Source::Poker.bit()) != 0 {
                sources |= Source::HeadsUp.bit();
            }
            Self::weights_from_mask(sources)
        };
        Some(Self { day, today, goal, high_score, high_score_day, goal_streak, last_goal_day, weights })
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

    pub fn weight(&self, s: Source) -> u8 {
        self.weights[s.index()]
    }

    fn enabled(&self, s: Source) -> bool {
        self.weight(s) > 0
    }

    fn total_weight(&self) -> u32 {
        self.weights.iter().map(|&w| w as u32).sum()
    }

    /// Cycles a topic's relative frequency `0 (Wył.) -> 1x -> 2x -> 3x -> 5x -> 0`.
    /// Never turns off the last active source.
    fn cycle_weight(&mut self, s: Source) {
        let idx = s.index();
        let cur = self.weights[idx];
        let pos = WEIGHT_STEPS.iter().position(|&v| v == cur).unwrap_or(1);
        let mut next = WEIGHT_STEPS[(pos + 1) % WEIGHT_STEPS.len()];
        if next == 0 && self.weights.iter().filter(|&&w| w > 0).count() <= 1 {
            next = WEIGHT_STEPS[1];
        }
        self.weights[idx] = next;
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
    device_mode: DeviceMode,
    settings_menu: ListMenu,
    ota_note: &'static str,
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
        let mut weights = [0u8; 9];
        weights[Source::Russian.index()] = DEFAULT_WEIGHT;
        weights[Source::Poker.index()] = DEFAULT_WEIGHT;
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
                weights,
            },
            device_mode: DeviceMode::Launcher,
            settings_menu: ListMenu::new(3 + Source::ALL.len(), 34, true),
            ota_note: "sprawdź przez Bluetooth",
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
                crate::flashcards::stats(&GERMAN, ctx).due
                    + crate::flashcards::stats(&GERMAN_SENTENCES, ctx).due
                    + grammar::due_count(GERMAN.grammar, GERMAN.key_prefix, ctx)
            }
            Source::Italian => {
                crate::flashcards::stats(&ITALIAN, ctx).due
                    + crate::flashcards::stats(&ITALIAN_SENTENCES, ctx).due
                    + grammar::due_count(ITALIAN.grammar, ITALIAN.key_prefix, ctx)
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
            Source::German => match seed % 3 {
                0 if !GERMAN.grammar.is_empty() => {
                    GrammarApp::single_item(GERMAN.grammar, GERMAN.tts, GERMAN.key_prefix, GERMAN.title, ctx, seed as u32)
                        .map(|g| Active::Grammar(Box::new(g)))
                        .or_else(|| self.mount_flashcard(&GERMAN, ctx))
                }
                1 => self
                    .mount_flashcard(&GERMAN_SENTENCES, ctx)
                    .or_else(|| self.mount_flashcard(&GERMAN, ctx)),
                _ => self.mount_flashcard(&GERMAN, ctx),
            },
            Source::Italian => match seed % 3 {
                0 if !ITALIAN.grammar.is_empty() => {
                    GrammarApp::single_item(ITALIAN.grammar, ITALIAN.tts, ITALIAN.key_prefix, ITALIAN.title, ctx, seed as u32)
                        .map(|g| Active::Grammar(Box::new(g)))
                        .or_else(|| self.mount_flashcard(&ITALIAN, ctx))
                }
                1 => self
                    .mount_flashcard(&ITALIAN_SENTENCES, ctx)
                    .or_else(|| self.mount_flashcard(&ITALIAN, ctx)),
                _ => self.mount_flashcard(&ITALIAN, ctx),
            },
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
        // Build weighted candidate list: user-configured relative weight (1..=5)
        // boosted when reviews are due, with gentle repeat-avoidance so sessions
        // feel varied while still honoring high-weight topics.
        let mut cands: Vec<(Source, u32)> = enabled
            .iter()
            .map(|&s| {
                let due = Self::due_for(s, ctx);
                let base = (self.state.weight(s) as u32) * 10;
                let mut w: u32 = base * if due > 0 { 2 } else { 1 };
                if self.last_source == Some(s) && enabled.len() > 1 {
                    w = (w * 3 / 4).max(1);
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
        self.ota_note = "sprawdź przez Bluetooth";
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
        let title = if self.device_mode == DeviceMode::TodayOnly { "Dzisiaj" } else { "< Dzisiaj" };
        widgets::header(fb, title);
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
        let mut items = Vec::with_capacity(3 + Source::ALL.len());
        items.push(MenuItem {
            title: format!("Cel dzienny: {}", self.state.goal),
            detail: String::from("dotknij, aby zmienić"),
        });
        items.push(MenuItem {
            title: format!("Tryb: {}", self.device_mode.label()),
            detail: String::from(if self.device_mode == DeviceMode::TodayOnly {
                "start prosto w Dzisiaj"
            } else {
                "pełna siatka aplikacji"
            }),
        });
        let total_w = self.state.total_weight().max(1);
        for src in Source::ALL {
            let w = self.state.weight(src);
            if w > 0 {
                let pct = ((w as u32) * 100 + total_w / 2) / total_w;
                items.push(MenuItem {
                    title: String::from(src.label()),
                    detail: format!("waga {w}x (~{pct}%)"),
                });
            } else {
                items.push(MenuItem {
                    title: String::from(src.label()),
                    detail: String::from("wyłączone"),
                });
            }
        }
        items.push(MenuItem {
            title: String::from("Aktualizuj FW"),
            detail: String::from(self.ota_note),
        });
        self.settings_menu.render(fb, "< Ustawienia", "", &items);
    }
}

impl App for TodayApp {
    fn id(&self) -> AppId {
        AppId::Today
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.state = DailyState::load(ctx);
        self.device_mode = DeviceConfig::load(ctx).mode;
        publish_badge(self.state.today, self.state.goal);
        self.rng = (ctx.now_unix() as u64) ^ ((self.state.today as u64) << 16) ^ 0xD215_1A11;
        if self.rng == 0 {
            self.rng = 0xD215_1A11;
        }
        self.refresh_due(ctx);
        self.ota_note = "sprawdź przez Bluetooth";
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
        match msg {
            FromPhone::DailyWeights { .. } => {
                self.state = DailyState::load(ctx);
                self.refresh_due(ctx);
                return Some(RedrawScope::Partial);
            }
            FromPhone::Config(cfg) => {
                self.device_mode = cfg.mode;
                return Some(RedrawScope::Partial);
            }
            _ => {}
        }
        match &mut self.view {
            View::Exercise(a) => a.as_app_mut().phone(msg, ctx),
            _ => None,
        }
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            View::Home => match *event {
                SystemEvent::Back => {
                    if self.device_mode == DeviceMode::TodayOnly {
                        AppAction::None
                    } else {
                        AppAction::SwitchApp(AppId::Launcher)
                    }
                }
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
                MenuAction::Select(1) => {
                    let mut cfg = DeviceConfig::load(ctx);
                    cfg.mode = match cfg.mode {
                        DeviceMode::Launcher => DeviceMode::TodayOnly,
                        DeviceMode::TodayOnly => DeviceMode::Launcher,
                    };
                    cfg.save(ctx);
                    self.device_mode = cfg.mode;
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    if let Some(&src) = Source::ALL.get(i - 2) {
                        self.state.cycle_weight(src);
                        self.state.save(ctx);
                    } else if i == 2 + Source::ALL.len() {
                        self.ota_note = if ctx.send(ToPhone::OtaCheck) {
                            "sprawdzam z telefonem…"
                        } else {
                            "brak połączenia z tel."
                        };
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
        app.state.weights = [0; 9];
        app.state.weights[Source::Russian.index()] = 2;
        app.state.weights[Source::Poker.index()] = 2;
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
    fn weights_persist_migrate_from_v3_and_bias_sampling() {
        let mut p = MemoryPlatform::on_day(60);
        // Simulate legacy v3 blob with Russian + Poker enabled.
        let mut w = Writer::new();
        w.u8(3).u16(60).u16(5).u16(25).u16(12).u16(59).u16(2).u16(59).u16(Source::Russian.bit() | Source::Poker.bit());
        p.save(STORAGE_KEY, &w.finish());
        let st = DailyState::load(&mut p);
        assert_eq!(st.weight(Source::Russian), DEFAULT_WEIGHT);
        assert_eq!(st.weight(Source::Poker), DEFAULT_WEIGHT);
        assert_eq!(st.weight(Source::Scrabble), 0);

        // Apply custom weights (Poker 5x, Postflop 1x, rest 0) via phone DW helper.
        let mut weights = [0u8; 9];
        weights[Source::Poker.index()] = 5;
        weights[Source::Postflop.index()] = 1;
        apply_weights(&mut p, 30, weights);
        let st2 = DailyState::load(&mut p);
        assert_eq!(st2.goal, 30);
        assert_eq!(st2.weight(Source::Poker), 5);
        assert_eq!(st2.weight(Source::Postflop), 1);

        // Sample 100 exercises: Poker (5x) should appear much more often than Postflop (1x).
        let mut app = TodayApp::new();
        app.on_mount(&mut p);
        let mut poker_hits = 0usize;
        let mut pf_hits = 0usize;
        for _ in 0..100 {
            app.next_exercise(&mut p);
            match app.last_source {
                Some(Source::Poker) => poker_hits += 1,
                Some(Source::Postflop) => pf_hits += 1,
                other => panic!("unexpected source {other:?}"),
            }
        }
        assert!(poker_hits > pf_hits * 2, "expected Poker (5x) >> Postflop (1x), got {poker_hits} vs {pf_hits}");
    }

    #[test]
    fn german_and_italian_sentences_unlock_and_mix_into_dzisiaj() {
        let mut p = MemoryPlatform::on_day(100);
        // Before learning any German word, Zdania DE has 0 unlocked cards.
        assert_eq!(crate::flashcards::stats(&GERMAN_SENTENCES, &mut p).total, 0);
        assert_eq!(crate::flashcards::stats(&ITALIAN_SENTENCES, &mut p).total, 0);

        // Learn 1 German word and 1 Italian word -> unlocks 1 sentence card in each.
        let mut de = FlashcardApp::new(&GERMAN);
        de.on_mount(&mut p);
        de.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(crate::flashcards::stats(&GERMAN_SENTENCES, &mut p).total, 1);

        let mut it = FlashcardApp::new(&ITALIAN);
        it.on_mount(&mut p);
        it.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(crate::flashcards::stats(&ITALIAN_SENTENCES, &mut p).total, 1);

        // Enable only German in Dzisiaj and confirm words, Zdania DE, and grammar all appear.
        apply_weights(&mut p, 25, [0, 0, 0, 0, 0, 0, 0, 3, 0]);
        let mut app = TodayApp::new();
        app.on_mount(&mut p);
        let (mut saw_word, mut saw_sent, mut saw_gram) = (false, false, false);
        for _ in 0..40 {
            app.next_exercise(&mut p);
            match &app.view {
                View::Exercise(Active::Grammar(_)) => saw_gram = true,
                View::Exercise(Active::Flashcard { app: fc, .. }) => {
                    let mut fb = DisplayBuffer::new();
                    fc.render(&mut fb);
                    if fc.is_sentence() { saw_sent = true; } else { saw_word = true; }
                }
                _ => {}
            }
        }
        assert!(saw_word && saw_sent && saw_gram, "expected all 3 German modes: word={saw_word} sent={saw_sent} gram={saw_gram}");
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
        let mut app = TodayApp::new();
        app.on_mount(&mut p);
        app.state.today = 14;
        app.state.goal = 25;
        app.state.high_score = 42;
        app.state.goal_streak = 5;
        app.state.last_goal_day = 49;
        app.state.weights = [2, 3, 5, 1, 1, 2, 0, 0, 0];
        app.state.save(&mut p);
        publish_badge(14, 25);

        // 1. Custom 3x3 Launcher with only 5 installed apps
        let mut launcher = crate::launcher::Launcher::new();
        let custom = DeviceConfig::from_wire(0, "radar,-,poker,-,chat,-,media,-,today").unwrap();
        launcher.set_config(custom);
        push(&launcher);

        // 2. On-device Launcher < Aplikacje settings menu
        launcher.handle_event(&SystemEvent::Back, &mut p);
        push(&launcher);

        // 3. On-device 3x3 Rearrange mode (picking up Radar)
        let boot = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        launcher.handle_event(&boot, &mut p); // Układ siatki (3x3)
        launcher.handle_event(&pwr, &mut p);
        let (x0, y0) = crate::launcher::Launcher::tile_center(0);
        launcher.handle_event(&SystemEvent::TouchTap { x: x0, y: y0 }, &mut p);
        push(&launcher);

        // 4. Focus mode ("Tylko Dzisiaj") Home screen (no `<` arrow)
        app.device_mode = DeviceMode::TodayOnly;
        app.refresh_due(&mut p);
        push(&app);

        // 5. Dzisiaj < Ustawienia showing Tryb + relative topic weights + %
        app.view = View::Settings;
        app.settings_menu.select(2);
        push(&app);

        // 6. Dzisiaj < Ustawienia scrolled down to topic weights
        app.settings_menu.select(5);
        push(&app);

        std::fs::write("/tmp/today_launcher_preview.bin", &out).unwrap();
    }
}
