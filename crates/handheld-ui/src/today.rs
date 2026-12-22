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
const VERSION: u8 = 5;
pub const NUM_SOURCES: usize = 13;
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

/// Converts legacy v4 (9-weight) payload to v5 (`lang_enabled` mask + 13 weights).
pub fn from_v4_weights(v4: [u8; 9]) -> (u8, [u8; NUM_SOURCES]) {
    let mut mask = 0u8;
    let mut w = [0u8; NUM_SOURCES];
    // v4 order: [0:Ru, 1:SentRu, 2:GramRu, 3:Poker, 4:Postflop, 5:HeadsUp, 6:Scrabble, 7:De, 8:It]
    let ru_any = v4[0] > 0 || v4[1] > 0 || v4[2] > 0;
    if ru_any {
        mask |= LangGroup::Russian.bit();
        w[0] = v4[0].min(5);
        w[1] = v4[1].min(5);
        w[2] = v4[2].min(5);
    } else {
        w[0] = DEFAULT_WEIGHT;
        w[1] = DEFAULT_WEIGHT;
        w[2] = DEFAULT_WEIGHT;
    }
    if v4[7] > 0 {
        mask |= LangGroup::German.bit();
        let d = v4[7].min(5);
        w[3] = d;
        w[4] = d;
        w[5] = d;
    } else {
        w[3] = DEFAULT_WEIGHT;
        w[4] = DEFAULT_WEIGHT;
        w[5] = DEFAULT_WEIGHT;
    }
    if v4[8] > 0 {
        mask |= LangGroup::Italian.bit();
        let it = v4[8].min(5);
        w[6] = it;
        w[7] = it;
        w[8] = it;
    } else {
        w[6] = DEFAULT_WEIGHT;
        w[7] = DEFAULT_WEIGHT;
        w[8] = DEFAULT_WEIGHT;
    }
    w[9] = v4[3].min(5);
    w[10] = v4[4].min(5);
    w[11] = v4[5].min(5);
    w[12] = v4[6].min(5);
    (mask, w)
}

/// Applies daily goal + per-source weights + language master mask pushed from the phone (`DW`).
pub fn apply_weights(ctx: &mut dyn Platform, goal: u16, weights: [u8; NUM_SOURCES], lang_mask: u8) {
    let mut st = DailyState::load(ctx);
    st.goal = goal.clamp(5, 200);
    let clean_w = weights.map(|w| w.min(5));
    let clean_mask = lang_mask & 0b111;
    let mut candidate = st.clone();
    candidate.weights = clean_w;
    candidate.lang_enabled = clean_mask;
    if candidate.total_weight() > 0 {
        st.weights = clean_w;
        st.lang_enabled = clean_mask;
    }
    st.save(ctx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LangGroup {
    Russian = 0,
    German = 1,
    Italian = 2,
}

impl LangGroup {
    pub const ALL: [LangGroup; 3] = [LangGroup::Russian, LangGroup::German, LangGroup::Italian];

    pub const fn bit(self) -> u8 {
        1 << (self as u8)
    }

    pub const fn label(self) -> &'static str {
        match self {
            LangGroup::Russian => "Русский",
            LangGroup::German => "Deutsch",
            LangGroup::Italian => "Italiano",
        }
    }

    pub const fn sources(self) -> [Source; 3] {
        match self {
            LangGroup::Russian => [Source::Russian, Source::SentencesRu, Source::GrammarRu],
            LangGroup::German => [Source::German, Source::SentencesDe, Source::GrammarDe],
            LangGroup::Italian => [Source::Italian, Source::SentencesIt, Source::GrammarIt],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
    Russian = 0,
    SentencesRu = 1,
    GrammarRu = 2,
    German = 5,
    SentencesDe = 9,
    GrammarDe = 10,
    Italian = 6,
    SentencesIt = 11,
    GrammarIt = 12,
    Poker = 3,
    Postflop = 7,
    HeadsUp = 8,
    Scrabble = 4,
}

impl Source {
    pub const ALL: [Source; NUM_SOURCES] = [
        Source::Russian,
        Source::SentencesRu,
        Source::GrammarRu,
        Source::German,
        Source::SentencesDe,
        Source::GrammarDe,
        Source::Italian,
        Source::SentencesIt,
        Source::GrammarIt,
        Source::Poker,
        Source::Postflop,
        Source::HeadsUp,
        Source::Scrabble,
    ];

    /// Non-language standalone topics shown directly under `< Częstotliwość`.
    pub const STANDALONE: [Source; 4] = [
        Source::Poker,
        Source::Postflop,
        Source::HeadsUp,
        Source::Scrabble,
    ];

    pub fn index(self) -> usize {
        Source::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    pub const fn lang_group(self) -> Option<LangGroup> {
        match self {
            Source::Russian | Source::SentencesRu | Source::GrammarRu => Some(LangGroup::Russian),
            Source::German | Source::SentencesDe | Source::GrammarDe => Some(LangGroup::German),
            Source::Italian | Source::SentencesIt | Source::GrammarIt => Some(LangGroup::Italian),
            _ => None,
        }
    }

    pub const fn bit(self) -> u16 {
        1 << (self as u8)
    }

    /// Label inside its parent menu (`Słówka`/`Zdania`/`Gramatyka` inside a language submenu).
    pub const fn label(self) -> &'static str {
        match self {
            Source::Russian | Source::German | Source::Italian => "Słówka",
            Source::SentencesRu | Source::SentencesDe | Source::SentencesIt => "Zdania",
            Source::GrammarRu | Source::GrammarDe | Source::GrammarIt => "Gramatyka",
            Source::Poker => "Poker preflop",
            Source::Postflop => "Poker postflop",
            Source::HeadsUp => "Poker Heads-Up",
            Source::Scrabble => "Scrabble",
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
    /// Master enable bitmask per [`LangGroup`] (bit 0 = RU, bit 1 = DE, bit 2 = IT).
    /// Toggling a language off preserves its per-mode sub-weights.
    pub lang_enabled: u8,
    /// Relative frequency weights (`0..=5`) indexed by [`Source::ALL`] order.
    pub weights: [u8; NUM_SOURCES],
}

impl DailyState {
    fn from_legacy_mask(sources: u16) -> (u8, [u8; NUM_SOURCES]) {
        let mut v4 = [0u8; 9];
        let legacy: [(usize, Source); 9] = [
            (0, Source::Russian),
            (1, Source::SentencesRu),
            (2, Source::GrammarRu),
            (3, Source::Poker),
            (4, Source::Postflop),
            (5, Source::HeadsUp),
            (6, Source::Scrabble),
            (7, Source::German),
            (8, Source::Italian),
        ];
        for (idx, src) in legacy {
            if (sources & src.bit()) != 0 {
                v4[idx] = DEFAULT_WEIGHT;
            }
        }
        if v4.iter().all(|&w| w == 0) {
            v4[0] = DEFAULT_WEIGHT;
        }
        from_v4_weights(v4)
    }

    fn default_for(ctx: &mut dyn Platform) -> Self {
        let mut lang_enabled = LangGroup::Russian.bit();
        if crate::flashcards::stats(&GERMAN, ctx).learned > 0 {
            lang_enabled |= LangGroup::German.bit();
        }
        if crate::flashcards::stats(&ITALIAN, ctx).learned > 0 {
            lang_enabled |= LangGroup::Italian.bit();
        }
        let mut weights = [0u8; NUM_SOURCES];
        // Pre-populate all 3 languages' sub-weights so enabling DE/IT gives a balanced mix immediately.
        for i in 0..9 {
            weights[i] = DEFAULT_WEIGHT;
        }
        weights[Source::Poker.index()] = DEFAULT_WEIGHT;
        weights[Source::Postflop.index()] = DEFAULT_WEIGHT;
        weights[Source::HeadsUp.index()] = DEFAULT_WEIGHT;
        if SCRABBLE_COURSES.iter().any(|l| crate::flashcards::stats(l, ctx).learned > 0) {
            weights[Source::Scrabble.index()] = DEFAULT_WEIGHT;
        }
        Self {
            day: ctx.today(),
            today: 0,
            goal: DEFAULT_GOAL,
            high_score: 0,
            high_score_day: 0,
            goal_streak: 0,
            last_goal_day: 0,
            lang_enabled,
            weights,
        }
    }

    pub fn load(ctx: &mut dyn Platform) -> Self {
        let now = ctx.today();
        let mut st = ctx
            .load_vec(STORAGE_KEY, 48)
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
            .u8(self.lang_enabled)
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
        let (mut lang_enabled, mut weights) = if ver >= 5 {
            let mask = r.u8()? & 0b111;
            let slice = r.take(NUM_SOURCES)?;
            let mut w = [0u8; NUM_SOURCES];
            for (dst, &src) in w.iter_mut().zip(slice) {
                *dst = src.min(5);
            }
            (mask, w)
        } else if ver == 4 {
            let slice = r.take(9)?;
            let mut v4 = [0u8; 9];
            for (dst, &src) in v4.iter_mut().zip(slice) {
                *dst = src.min(5);
            }
            from_v4_weights(v4)
        } else {
            let mut sources = r.u16()?;
            if ver == 1 && (sources & Source::Poker.bit()) != 0 {
                sources |= Source::Postflop.bit();
            }
            if ver < 3 && (sources & Source::Poker.bit()) != 0 {
                sources |= Source::HeadsUp.bit();
            }
            Self::from_legacy_mask(sources)
        };
        let mut st = Self { day, today, goal, high_score, high_score_day, goal_streak, last_goal_day, lang_enabled, weights };
        if st.total_weight() == 0 {
            lang_enabled |= LangGroup::Russian.bit();
            weights[Source::Russian.index()] = DEFAULT_WEIGHT;
            st.lang_enabled = lang_enabled;
            st.weights = weights;
        }
        Some(st)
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

    /// Stored weight (`0..=5`) even when the parent language toggle is OFF.
    pub fn raw_weight(&self, s: Source) -> u8 {
        self.weights[s.index()]
    }

    pub fn lang_is_enabled(&self, lg: LangGroup) -> bool {
        (self.lang_enabled & lg.bit()) != 0
    }

    /// Effective weight (`0` if the source's parent language is toggled OFF).
    pub fn weight(&self, s: Source) -> u8 {
        if let Some(lg) = s.lang_group() {
            if !self.lang_is_enabled(lg) {
                return 0;
            }
        }
        self.weights[s.index()]
    }

    fn enabled(&self, s: Source) -> bool {
        self.weight(s) > 0
    }

    fn total_weight(&self) -> u32 {
        Source::ALL.iter().map(|&s| self.weight(s) as u32).sum()
    }

    fn lang_weight(&self, lg: LangGroup) -> u32 {
        if !self.lang_is_enabled(lg) {
            return 0;
        }
        lg.sources().iter().map(|&s| self.weights[s.index()] as u32).sum()
    }

    fn active_source_count(&self) -> usize {
        Source::ALL.iter().filter(|&&s| self.enabled(s)).count()
    }

    /// Master toggle for an entire language (preserves its sub-weights).
    /// Refuses to disable the last active exercises in `Dzisiaj`.
    fn toggle_lang(&mut self, lg: LangGroup) -> bool {
        if self.lang_is_enabled(lg) {
            let lang_w = self.lang_weight(lg);
            if self.total_weight() <= lang_w {
                return false;
            }
            self.lang_enabled &= !lg.bit();
            true
        } else {
            self.lang_enabled |= lg.bit();
            if lg.sources().iter().all(|&s| self.weights[s.index()] == 0) {
                for s in lg.sources() {
                    self.weights[s.index()] = DEFAULT_WEIGHT;
                }
            }
            true
        }
    }

    /// Cycles a topic's relative frequency `0 (Wył.) -> 1x -> 2x -> 3x -> 5x -> 0`.
    /// Never turns off the last active source.
    fn cycle_weight(&mut self, s: Source) {
        let idx = s.index();
        let cur = self.weights[idx];
        let pos = WEIGHT_STEPS.iter().position(|&v| v == cur).unwrap_or(1);
        let mut next = WEIGHT_STEPS[(pos + 1) % WEIGHT_STEPS.len()];
        if let Some(lg) = s.lang_group() {
            if !self.lang_is_enabled(lg) {
                // Tapping a sub-topic while the language is off re-enables the language.
                self.lang_enabled |= lg.bit();
                if next == 0 {
                    next = WEIGHT_STEPS[1];
                }
            } else if next == 0 && self.active_source_count() <= 1 {
                next = WEIGHT_STEPS[1];
            }
            self.weights[idx] = next;
            if lg.sources().iter().all(|&sub| self.weights[sub.index()] == 0) {
                self.lang_enabled &= !lg.bit();
            }
            return;
        }
        if next == 0 && self.active_source_count() <= 1 {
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
    /// Top-level Dzisiaj settings: Cel dzienny, Tryb, Częstotliwość ›, Aktualizuj FW.
    Settings,
    /// Frequency menu: Русский ›, Deutsch ›, Italiano ›, Poker preflop/postflop/HU, Scrabble.
    FreqMenu,
    /// Per-language frequency submenu: Język WŁ./WYŁ., Słówka, Zdania, Gramatyka.
    LangMenu(LangGroup),
}

pub struct TodayApp {
    view: View,
    state: DailyState,
    device_mode: DeviceMode,
    settings_menu: ListMenu,
    freq_menu: ListMenu,
    lang_menu: ListMenu,
    ota_note: String,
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
        let mut weights = [0u8; NUM_SOURCES];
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
                lang_enabled: LangGroup::Russian.bit(),
                weights,
            },
            device_mode: DeviceMode::Launcher,
            settings_menu: ListMenu::new(4, 34, true),
            freq_menu: ListMenu::new(LangGroup::ALL.len() + Source::STANDALONE.len(), 34, true),
            lang_menu: ListMenu::new(4, 34, true),
            ota_note: String::from("sprawdź przez Bluetooth"),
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
            Source::SentencesRu => crate::flashcards::stats(&RUSSIAN_SENTENCES, ctx).due,
            Source::GrammarRu => grammar::due_count(RUSSIAN.grammar, RUSSIAN.key_prefix, ctx),
            Source::German => crate::flashcards::stats(&GERMAN, ctx).due,
            Source::SentencesDe => crate::flashcards::stats(&GERMAN_SENTENCES, ctx).due,
            Source::GrammarDe => grammar::due_count(GERMAN.grammar, GERMAN.key_prefix, ctx),
            Source::Italian => crate::flashcards::stats(&ITALIAN, ctx).due,
            Source::SentencesIt => crate::flashcards::stats(&ITALIAN_SENTENCES, ctx).due,
            Source::GrammarIt => grammar::due_count(ITALIAN.grammar, ITALIAN.key_prefix, ctx),
            // Poker mistakes are practice-queue items, not calendar-overdue FSRS reviews,
            // so they don't inflate `Zaległe` or compete with overdue SRS decks' priority boost.
            Source::Poker | Source::Postflop | Source::HeadsUp => 0,
            Source::Scrabble => SCRABBLE_COURSES.iter().map(|l| crate::flashcards::stats(l, ctx).due).sum(),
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
            Source::SentencesRu => self.mount_flashcard(&RUSSIAN_SENTENCES, ctx),
            Source::GrammarRu => GrammarApp::single_item(RUSSIAN.grammar, RUSSIAN.tts, RUSSIAN.key_prefix, RUSSIAN.title, ctx, seed as u32)
                .map(|g| Active::Grammar(Box::new(g))),
            Source::German => self.mount_flashcard(&GERMAN, ctx),
            Source::SentencesDe => self.mount_flashcard(&GERMAN_SENTENCES, ctx),
            Source::GrammarDe => GrammarApp::single_item(GERMAN.grammar, GERMAN.tts, GERMAN.key_prefix, GERMAN.title, ctx, seed as u32)
                .map(|g| Active::Grammar(Box::new(g))),
            Source::Italian => self.mount_flashcard(&ITALIAN, ctx),
            Source::SentencesIt => self.mount_flashcard(&ITALIAN_SENTENCES, ctx),
            Source::GrammarIt => GrammarApp::single_item(ITALIAN.grammar, ITALIAN.tts, ITALIAN.key_prefix, ITALIAN.title, ctx, seed as u32)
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
        // boosted proportionally for overdue SRS decks (1..9 => 2x, 10..29 => 3x, 30+ => 4x),
        // with gentle repeat-avoidance so sessions feel varied while catching up backlogs.
        let mut cands: Vec<(Source, u32)> = enabled
            .iter()
            .map(|&s| {
                let due = Self::due_for(s, ctx);
                let base = (self.state.weight(s) as u32) * 10;
                let due_mult = match due {
                    0 => 1,
                    1..=9 => 2,
                    10..=29 => 3,
                    _ => 4,
                };
                let mut w: u32 = base * due_mult;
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
        let active_n = self.state.active_source_count();
        let items = [
            MenuItem {
                title: format!("Cel dzienny: {}", self.state.goal),
                detail: String::from("dotknij, aby zmienić"),
            },
            MenuItem {
                title: format!("Tryb: {}", self.device_mode.label()),
                detail: String::from(if self.device_mode == DeviceMode::TodayOnly {
                    "start prosto w Dzisiaj"
                } else {
                    "pełna siatka aplikacji"
                }),
            },
            MenuItem {
                title: String::from("Częstotliwość >"),
                detail: format!("tematy i wagi ({active_n} aktyw.)"),
            },
            MenuItem {
                title: String::from("Aktualizuj FW"),
                detail: self.ota_note.clone(),
            },
        ];
        self.settings_menu.render(fb, "< Ustawienia", "", &items);
    }

    fn render_freq_menu(&self, fb: &mut DisplayBuffer) {
        let total_w = self.state.total_weight().max(1);
        let mut items = Vec::with_capacity(LangGroup::ALL.len() + Source::STANDALONE.len());
        for lg in LangGroup::ALL {
            let lw = self.state.lang_weight(lg);
            let detail = if self.state.lang_is_enabled(lg) && lw > 0 {
                let pct = (lw * 100 + total_w / 2) / total_w;
                format!("wł. · ~{pct}%")
            } else {
                String::from("wyłączony")
            };
            items.push(MenuItem {
                title: format!("{} >", lg.label()),
                detail,
            });
        }
        for src in Source::STANDALONE {
            let w = self.state.weight(src);
            let detail = if w > 0 {
                let pct = ((w as u32) * 100 + total_w / 2) / total_w;
                format!("waga {w}x (~{pct}%)")
            } else {
                String::from("wyłączone")
            };
            items.push(MenuItem {
                title: String::from(src.label()),
                detail,
            });
        }
        self.freq_menu.render(fb, "< Tematy", "", &items);
    }

    fn render_lang_menu(&self, fb: &mut DisplayBuffer, lg: LangGroup) {
        let on = self.state.lang_is_enabled(lg);
        let total_w = self.state.total_weight().max(1);
        let mut items = Vec::with_capacity(4);
        items.push(MenuItem {
            title: String::from(if on { "Język: WŁ." } else { "Język: WYŁ." }),
            detail: String::from(if on { "dotknij, aby wyłączyć" } else { "dotknij, aby włączyć" }),
        });
        for src in lg.sources() {
            let raw = self.state.raw_weight(src);
            let detail = if !on {
                if raw > 0 { format!("wył. (waga {raw}x)") } else { String::from("wyłączone") }
            } else if raw > 0 {
                let pct = ((raw as u32) * 100 + total_w / 2) / total_w;
                format!("waga {raw}x (~{pct}%)")
            } else {
                String::from("wyłączone")
            };
            items.push(MenuItem {
                title: String::from(src.label()),
                detail,
            });
        }
        self.lang_menu.render(fb, &format!("< {}", lg.label()), "", &items);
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
        self.ota_note = ctx.firmware_label().unwrap_or_else(|| String::from("sprawdź przez Bluetooth"));
        self.view = View::Home;
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.unmount_active(ctx);
    }

    fn coalesce_navigation(&self) -> bool {
        match &self.view {
            View::Settings | View::FreqMenu | View::LangMenu(_) => true,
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
            View::Settings | View::FreqMenu | View::LangMenu(_) => None,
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
                MenuAction::Select(2) => {
                    self.view = View::FreqMenu;
                    AppAction::REDRAW
                }
                MenuAction::Select(3) => {
                    self.ota_note = String::from(if ctx.send(ToPhone::OtaCheck) {
                        "sprawdzam z telefonem…"
                    } else {
                        "brak połączenia z tel."
                    });
                    AppAction::REDRAW
                }
                MenuAction::Select(_) => AppAction::None,
            },
            View::FreqMenu => match self.freq_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => {
                    self.view = View::Settings;
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    if let Some(&lg) = LangGroup::ALL.get(i) {
                        self.lang_menu = ListMenu::new(4, 34, true);
                        self.view = View::LangMenu(lg);
                    } else if let Some(&src) = Source::STANDALONE.get(i - LangGroup::ALL.len()) {
                        self.state.cycle_weight(src);
                        self.state.save(ctx);
                    }
                    AppAction::REDRAW
                }
            },
            View::LangMenu(lg) => {
                let lg = *lg;
                match self.lang_menu.handle(event) {
                    MenuAction::Nav(a) => a,
                    MenuAction::Back => {
                        self.view = View::FreqMenu;
                        AppAction::REDRAW
                    }
                    MenuAction::Select(0) => {
                        if self.state.toggle_lang(lg) {
                            self.state.save(ctx);
                        }
                        AppAction::REDRAW
                    }
                    MenuAction::Select(i) => {
                        if let Some(&src) = lg.sources().get(i - 1) {
                            self.state.cycle_weight(src);
                            self.state.save(ctx);
                        }
                        AppAction::REDRAW
                    }
                }
            }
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
            View::FreqMenu => self.render_freq_menu(fb),
            View::LangMenu(lg) => self.render_lang_menu(fb, *lg),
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
        app.state.lang_enabled = LangGroup::Russian.bit();
        app.state.weights = [0; NUM_SOURCES];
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
        let mut weights = [0u8; NUM_SOURCES];
        weights[Source::Poker.index()] = 5;
        weights[Source::Postflop.index()] = 1;
        apply_weights(&mut p, 30, weights, 0);
        let st2 = DailyState::load(&mut p);
        assert_eq!(st2.goal, 30);
        assert_eq!(st2.weight(Source::Poker), 5);
        assert_eq!(st2.weight(Source::Postflop), 1);
        assert_eq!(st2.weight(Source::Russian), 0);

        // Master language toggle preserves sub-weights when disabled and re-enabled.
        let mut st_lang = st2.clone();
        st_lang.weights[Source::German.index()] = 3;
        st_lang.weights[Source::SentencesDe.index()] = 5;
        st_lang.weights[Source::GrammarDe.index()] = 1;
        assert!(st_lang.toggle_lang(LangGroup::German));
        assert_eq!(st_lang.weight(Source::SentencesDe), 5);
        assert!(st_lang.toggle_lang(LangGroup::German));
        assert_eq!(st_lang.weight(Source::SentencesDe), 0);
        assert_eq!(st_lang.raw_weight(Source::SentencesDe), 5);
        assert!(st_lang.toggle_lang(LangGroup::German));
        assert_eq!(st_lang.weight(Source::SentencesDe), 5);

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
        let mut w = [0u8; NUM_SOURCES];
        w[Source::German.index()] = 2;
        w[Source::SentencesDe.index()] = 2;
        w[Source::GrammarDe.index()] = 2;
        apply_weights(&mut p, 25, w, LangGroup::German.bit());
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
        app.state.lang_enabled = LangGroup::Russian.bit() | LangGroup::German.bit();
        app.state.weights = [2, 3, 5, 2, 2, 1, 2, 2, 2, 1, 1, 2, 0];
        app.state.save(&mut p);
        publish_badge(14, 25);

        // 1. Focus mode ("Tylko Dzisiaj") Home screen
        app.device_mode = DeviceMode::TodayOnly;
        app.refresh_due(&mut p);
        push(&app);

        // 2. Level 1: < Ustawienia (4 clean rows, nested Częstotliwość >)
        app.view = View::Settings;
        app.ota_note = String::from("8c22a19 (ota_1)");
        app.settings_menu.select(2);
        push(&app);

        // 3. Level 2: < Częstotliwość (top — 3 nested languages + Poker preflop/postflop)
        app.view = View::FreqMenu;
        app.freq_menu.select(1);
        push(&app);

        // 4. Level 2: < Częstotliwość (scrolled down to Poker / Scrabble)
        app.freq_menu.select(5);
        push(&app);

        // 5. Level 3: < Deutsch (master toggle ON + Słówka / Zdania / Gramatyka)
        app.view = View::LangMenu(LangGroup::German);
        app.lang_menu.select(0);
        push(&app);

        // 6. Level 3: < Italiano (master toggle OFF preserving saved sub-weights)
        app.view = View::LangMenu(LangGroup::Italian);
        app.lang_menu.select(1);
        push(&app);

        std::fs::write("/tmp/today_launcher_preview.bin", &out).unwrap();
    }
}
