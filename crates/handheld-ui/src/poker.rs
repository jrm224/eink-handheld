//! Preflop poker range trainer + 13x13 chart browser (PokerCoaching 100bb
//! full-ring charts, compiled from `data/poker_ranges.tsv`).
//!
//! Offline-first: all 68 charts live in flash (~6 KB). Drills bias ~75%
//! toward borderline hands (adjacent to an action boundary in the 13x13 grid)
//! and repeat missed hands from a persisted mistake queue. Optional `Wyjaśnij`
//! asks the phone LLM why an action is preferred.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::mono_font::{ascii::FONT_6X10, MonoTextStyle};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle, RoundedRectangle};
use embedded_graphics::text::{Baseline, Text};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::postflop::{self, PostflopApp};
use crate::proto::{FromPhone, ToPhone};
use crate::text::{self, Face};
use crate::widgets::{self, Bar, PagedText, HEADER_H, INK, PAPER};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Rfi,
    VsRfi,
    Vs3Bet,
    HeadsUp,
}

impl Category {
    const ALL: [Category; 3] = [Category::Rfi, Category::VsRfi, Category::Vs3Bet];
    const ALL_BROWSE: [Category; 4] = [Category::Rfi, Category::VsRfi, Category::Vs3Bet, Category::HeadsUp];

    pub fn label(self) -> &'static str {
        match self {
            Category::Rfi => "RFI (Open)",
            Category::VsRfi => "Facing RFI",
            Category::Vs3Bet => "RFI vs 3-Bet",
            Category::HeadsUp => "Heads-Up (HU)",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Category::Rfi => "RFI",
            Category::VsRfi => "vs RFI",
            Category::Vs3Bet => "vs 3-Bet",
            Category::HeadsUp => "HU",
        }
    }
}

/// Raw action stored per cell of a 13x13 range chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Cell {
    /// Fold (or not in Hero's reaching range on Vs3Bet charts).
    Out = 0,
    /// Fold (in Hero's reaching range on Vs3Bet charts).
    FoldInRange = 1,
    /// Call (or Limp on SB RFI).
    Call = 2,
    /// Raise / 3-Bet / 4-Bet as a bluff.
    RaiseBluff = 3,
    /// Raise / 3-Bet / 4-Bet for value.
    RaiseValue = 4,
}

impl Cell {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Cell::FoldInRange,
            2 => Cell::Call,
            3 => Cell::RaiseBluff,
            4 => Cell::RaiseValue,
            _ => Cell::Out,
        }
    }
}

/// Player decision graded in drills (Value and Bluff both grade as Raise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Fold,
    Call,
    Raise,
}

pub struct Chart {
    pub cat: Category,
    pub name: &'static str,
    /// 169 cells in row-major order (r = 0..13, c = 0..13; r == c pairs,
    /// c > r suited, r > c offsuit), packed two 4-bit nibbles per byte.
    pub cells: [u8; 85],
}

include!(concat!(env!("OUT_DIR"), "/poker.rs"));

pub(crate) const RANKS: [char; 13] = ['A', 'K', 'Q', 'J', 'T', '9', '8', '7', '6', '5', '4', '3', '2'];

/// Hand index `0..169` -> `(row, col)`.
#[inline]
pub fn hand_rc(hand: u8) -> (usize, usize) {
    (hand as usize / 13, hand as usize % 13)
}

/// Human-readable shorthand, e.g. `"AA"`, `"A5s"`, `"KJo"`.
pub fn hand_name(hand: u8) -> String {
    let (r, c) = hand_rc(hand);
    let mut s = String::with_capacity(3);
    if r == c {
        s.push(RANKS[r]);
        s.push(RANKS[c]);
    } else if c > r {
        s.push(RANKS[r]);
        s.push(RANKS[c]);
        s.push('s');
    } else {
        s.push(RANKS[c]);
        s.push(RANKS[r]);
        s.push('o');
    }
    s
}

/// Number of starting-hand combinations in cell `(r, c)`.
pub fn hand_combos(hand: u8) -> u16 {
    let (r, c) = hand_rc(hand);
    if r == c { 6 } else if c > r { 4 } else { 12 }
}

impl Chart {
    pub fn cell(&self, hand: u8) -> Cell {
        let i = hand as usize;
        let b = self.cells[i / 2];
        Cell::from_u8(if i % 2 == 0 { b & 0x0F } else { b >> 4 })
    }

    pub fn action(&self, hand: u8) -> Action {
        match self.cell(hand) {
            Cell::Out | Cell::FoldInRange => Action::Fold,
            Cell::Call => Action::Call,
            Cell::RaiseBluff | Cell::RaiseValue => Action::Raise,
        }
    }

    /// Whether `hand` reaches this decision node.
    pub fn eligible(&self, hand: u8) -> bool {
        self.cat != Category::Vs3Bet || self.cell(hand) != Cell::Out
    }

    /// True if `hand` sits next to an eligible orthogonal neighbor with a
    /// different action (Jonathan Little's "bottom of range" boundary).
    pub fn is_border(&self, hand: u8) -> bool {
        if !self.eligible(hand) {
            return false;
        }
        let a = self.action(hand);
        let (r, c) = hand_rc(hand);
        for (dr, dc) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
            let (nr, nc) = (r as isize + dr, c as isize + dc);
            if (0..13).contains(&nr) && (0..13).contains(&nc) {
                let nh = (nr * 13 + nc) as u8;
                if self.eligible(nh) && self.action(nh) != a {
                    return true;
                }
            }
        }
        false
    }

    /// True when the chart only offers two actions (UTG..BTN RFI, HU 100bb SB RFI, HU BB vs Limp).
    pub fn is_two_action(&self) -> bool {
        (self.cat == Category::Rfi && self.name != "SB")
            || self.name == "SB RFI 100bb"
            || self.name == "BB v Limp 50bb"
    }

    /// The two actions presented when [`is_two_action`] is true.
    pub fn two_actions(&self) -> [Action; 2] {
        if self.name == "BB v Limp 50bb" {
            [Action::Call, Action::Raise]
        } else {
            [Action::Fold, Action::Raise]
        }
    }

    /// English poker label for each player action in this spot.
    pub fn action_label(&self, a: Action) -> &'static str {
        match (self.cat, a) {
            (_, Action::Fold) => "Fold",
            (Category::Rfi, Action::Call) => "Limp",
            (Category::HeadsUp, Action::Call) => {
                if self.name.starts_with("BB") && self.name.contains("Limp") {
                    "Check"
                } else if self.name.contains("Limp") {
                    "Limp"
                } else {
                    "Call"
                }
            }
            (_, Action::Call) => "Call",
            (Category::Rfi, Action::Raise) => "Raise",
            (Category::VsRfi, Action::Raise) => "3-Bet",
            (Category::Vs3Bet, Action::Raise) => {
                if self.name.contains("Limp") { "3-Bet" } else { "4-Bet" }
            }
            (Category::HeadsUp, Action::Raise) => {
                if self.name.starts_with("SB") {
                    "Raise"
                } else if self.name.contains("Limp") {
                    "Iso"
                } else {
                    "3-Bet"
                }
            }
        }
    }

    /// Detailed action label including `(value)` / `(bluff)` where the chart distinguishes them.
    pub fn detail_label(&self, hand: u8) -> String {
        let base = self.action_label(self.action(hand));
        let has_bluffs = (0..169u8).any(|h| self.cell(h) == Cell::RaiseBluff);
        if !has_bluffs {
            return String::from(base);
        }
        match self.cell(hand) {
            Cell::RaiseValue => format!("{base} (value)"),
            Cell::RaiseBluff => format!("{base} (bluff)"),
            _ => String::from(base),
        }
    }

    /// Short one-line context shown under the spot title.
    pub fn context(&self) -> &'static str {
        match self.cat {
            Category::Rfi => "100bb - Folded to you",
            Category::VsRfi => "100bb - Facing open",
            Category::Vs3Bet => {
                if self.name.contains("Limp") {
                    "100bb - Limped, BB raised"
                } else {
                    "100bb - Opened, vs 3-Bet"
                }
            }
            Category::HeadsUp => match self.name {
                "SB RFI 100bb" => "HU 100bb - SB/BTN open",
                "BB v SB 100bb" => "HU 100bb - vs SB 2.5bb",
                "SB 50bb Open/Limp" => "HU 50bb - SB/BTN 1st in",
                "BB v SB 50bb" => "HU 50bb - vs SB 2.1bb",
                "BB v Limp 50bb" => "HU 50bb - vs SB limp",
                _ => "Heads-Up GTO",
            },
        }
    }

    /// Header title for the drill screen.
    pub fn drill_title(&self) -> String {
        match self.cat {
            Category::Rfi => format!("{} - RFI", self.name),
            _ => String::from(self.name),
        }
    }

    /// Compact header title for the 13x13 chart viewer (fits left of icons).
    fn chart_header(&self) -> String {
        match self.cat {
            Category::Rfi => format!("{} RFI", self.name),
            Category::Vs3Bet => self.name.strip_suffix(" 3bet").unwrap_or(self.name).replace(" vs ", " v "),
            Category::VsRfi => self.name.replace(" vs ", " v "),
            Category::HeadsUp => match self.name {
                "SB RFI 100bb" => String::from("HU SB 100bb"),
                "BB v SB 100bb" => String::from("HU BB 100bb"),
                "SB 50bb Open/Limp" => String::from("HU SB 50bb"),
                "BB v SB 50bb" => String::from("HU BB 50bb"),
                "BB v Limp 50bb" => String::from("HU BB Limp"),
                other => String::from(other),
            },
        }
    }

    /// Short legend label for the aggressive action on the 13x13 chart.
    fn raise_short(&self) -> &'static str {
        match self.cat {
            Category::Rfi => "Raise",
            Category::VsRfi => "3B",
            Category::Vs3Bet => if self.name.contains("Limp") { "3B" } else { "4B" },
            Category::HeadsUp => {
                if self.name.starts_with("SB") { "Raise" }
                else if self.name.contains("Limp") { "Iso" }
                else { "3B" }
            }
        }
    }
}

/// Indices into [`CHARTS`] belonging to `cat`.
pub fn charts_in(cat: Category) -> Vec<usize> {
    CHARTS.iter().enumerate().filter(|(_, c)| c.cat == cat).map(|(i, _)| i).collect()
}

// --- Persisted progress & mistake queue ------------------------------------

const STORAGE_KEY: &str = "pk1";
const VERSION: u8 = 1;
const MAX_MISTAKES: usize = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mistake {
    chart: u8,
    hand: u8,
    /// Hands to play before re-asking this spot.
    due_in: u8,
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub streak: u16,
    pub best_streak: u16,
    /// `(right, total)` per chart index in [`CHARTS`].
    stats: Vec<(u16, u16)>,
    mistakes: Vec<Mistake>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            streak: 0,
            best_streak: 0,
            stats: alloc::vec![(0, 0); CHARTS.len()],
            mistakes: Vec::new(),
        }
    }
}

impl Progress {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        let Some(raw) = ctx.load_vec(STORAGE_KEY, 1024) else {
            return Self::default();
        };
        Self::decode(&raw).unwrap_or_default()
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        ctx.save(STORAGE_KEY, &self.encode());
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(VERSION).u16(self.streak).u16(self.best_streak).u16(self.stats.len() as u16);
        for &(r, t) in &self.stats {
            w.u16(r).u16(t);
        }
        w.u8(self.mistakes.len().min(MAX_MISTAKES) as u8);
        for m in self.mistakes.iter().take(MAX_MISTAKES) {
            w.u8(m.chart).u8(m.hand).u8(m.due_in);
        }
        w.finish()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8()? != VERSION {
            return None;
        }
        let streak = r.u16()?;
        let best_streak = r.u16()?;
        let n = r.u16()? as usize;
        let mut stats = alloc::vec![(0, 0); CHARTS.len()];
        for i in 0..n {
            let pair = (r.u16()?, r.u16()?);
            if i < stats.len() {
                stats[i] = pair;
            }
        }
        let m_len = r.u8()? as usize;
        let mut mistakes = Vec::with_capacity(m_len.min(MAX_MISTAKES));
        for _ in 0..m_len {
            let (chart, hand, due_in) = (r.u8()?, r.u8()?, r.u8()?);
            if (chart as usize) < CHARTS.len() && hand < 169 && mistakes.len() < MAX_MISTAKES {
                mistakes.push(Mistake { chart, hand, due_in });
            }
        }
        Some(Self { streak, best_streak, stats, mistakes })
    }

    fn record(&mut self, chart: usize, hand: u8, ok: bool) {
        if let Some(s) = self.stats.get_mut(chart) {
            s.1 = s.1.saturating_add(1);
            if ok {
                s.0 = s.0.saturating_add(1);
            }
        }
        if ok {
            self.streak = self.streak.saturating_add(1);
            self.best_streak = self.best_streak.max(self.streak);
            self.mistakes.retain(|m| !(m.chart as usize == chart && m.hand == hand));
        } else {
            self.streak = 0;
            if let Some(m) = self.mistakes.iter_mut().find(|m| m.chart as usize == chart && m.hand == hand) {
                m.due_in = 3;
            } else {
                if self.mistakes.len() >= MAX_MISTAKES {
                    self.mistakes.remove(0);
                }
                self.mistakes.push(Mistake { chart: chart as u8, hand, due_in: 3 });
            }
        }
    }

    fn cat_stats(&self, cat: Category) -> (u32, u32) {
        charts_in(cat).into_iter().fold((0, 0), |(r, t), i| {
            let (cr, ct) = self.stats.get(i).copied().unwrap_or((0, 0));
            (r + cr as u32, t + ct as u32)
        })
    }

    fn total_stats(&self) -> (u32, u32) {
        self.stats.iter().fold((0, 0), |(r, t), &(cr, ct)| (r + cr as u32, t + ct as u32))
    }

    fn spot_stats(&self, chart: usize) -> (u16, u16) {
        self.stats.get(chart).copied().unwrap_or((0, 0))
    }
}

// --- Tiny PRNG & dealing ---------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn seed(s: u64) -> Self {
        Self(if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: usize) -> usize {
        if n <= 1 { 0 } else { (self.next() as usize) % n }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Category(Category),
    Single(usize),
}

impl Scope {
    fn charts(self) -> Vec<usize> {
        match self {
            Scope::All => CHARTS.iter().enumerate().filter(|(_, c)| c.cat != Category::HeadsUp).map(|(i, _)| i).collect(),
            Scope::Category(c) => charts_in(c),
            Scope::Single(i) => alloc::vec![i],
        }
    }

    fn contains(self, chart: usize) -> bool {
        match self {
            Scope::All => CHARTS.get(chart).is_some_and(|ch| ch.cat != Category::HeadsUp),
            Scope::Category(c) => CHARTS.get(chart).is_some_and(|ch| ch.cat == c),
            Scope::Single(i) => i == chart,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Spot {
    chart: usize,
    hand: u8,
    /// Visual suits for the two displayed cards (0=♠, 1=♥, 2=♦, 3=♣).
    suits: [u8; 2],
}

impl Spot {
    fn ranks(self) -> [usize; 2] {
        let (r, c) = hand_rc(self.hand);
        if r <= c { [r, c] } else { [c, r] }
    }

    fn suited_kind(self) -> &'static str {
        let (r, c) = hand_rc(self.hand);
        if r == c { "pair" } else if c > r { "suited" } else { "offsuit" }
    }
}

#[derive(Debug, Clone)]
enum View {
    Main,
    HuMenu,
    Postflop,
    Spots { cat: Category, browse: bool },
    BrowseCat,
    Drill { scope: Scope, spot: Spot, focus: usize },
    Verdict { scope: Scope, spot: Spot, given: Action, correct: bool },
    ChartView { chart: usize, highlight: Option<u8>, return_to: ChartReturn },
    Explain { scope: Scope, spot: Spot, given: Action, req_id: u32, text: Option<PagedText> },
    Stats,
    ConfirmReset,
}

#[derive(Debug, Clone)]
enum ChartReturn {
    Browse(Category),
    Verdict { scope: Scope, spot: Spot, given: Action, correct: bool },
}

pub struct PokerApp {
    view: View,
    main_menu: ListMenu,
    hu_menu: ListMenu,
    spots_menu: ListMenu,
    browse_menu: ListMenu,
    progress: Progress,
    pf_stats: (u16, u16, u16, usize),
    hu_pf_stats: (u16, u16, u16, usize),
    postflop: Option<Box<PostflopApp>>,
    rng: Rng,
    last_deal: Option<(usize, u8)>,
    /// Single-hand mode hosted inside `Dzisiaj`: advancing past Verdict ends.
    single: bool,
    single_done: bool,
}

impl Default for PokerApp {
    fn default() -> Self {
        Self::new()
    }
}

impl PokerApp {
    pub fn new() -> Self {
        Self {
            view: View::Main,
            main_menu: ListMenu::new(8, 34, true),
            hu_menu: ListMenu::new(3, 44, true),
            spots_menu: ListMenu::new(0, 34, true),
            browse_menu: ListMenu::new(4, 38, true),
            progress: Progress::default(),
            pf_stats: (0, 0, 0, 0),
            hu_pf_stats: (0, 0, 0, 0),
            postflop: None,
            rng: Rng::seed(0xC0FF_EE42),
            last_deal: None,
            single: false,
            single_done: false,
        }
    }

    /// Number of queued Poker mistakes (used by `Dzisiaj` for due weighting).
    pub fn mistake_count(ctx: &mut dyn Platform) -> usize {
        Progress::load(ctx).mistakes.len()
    }

    /// Opens directly into a single 9-max preflop hand across all categories (for `Dzisiaj`).
    pub fn single_drill(ctx: &mut dyn Platform, seed: u64) -> Self {
        let mut app = Self::new();
        app.single = true;
        app.progress = Progress::load(ctx);
        app.rng = Rng::seed(seed);
        app.start_drill(Scope::All);
        app
    }

    /// Opens directly into a single Heads-Up GTO preflop hand (for `Dzisiaj`).
    pub fn single_hu_drill(ctx: &mut dyn Platform, seed: u64) -> Self {
        let mut app = Self::new();
        app.single = true;
        app.progress = Progress::load(ctx);
        app.rng = Rng::seed(seed);
        app.start_drill(Scope::Category(Category::HeadsUp));
        app
    }

    pub fn is_done(&self) -> bool {
        self.single_done
    }

    pub fn is_spots(&self) -> bool {
        matches!(self.view, View::Spots { .. } | View::Main | View::HuMenu)
    }

    fn deal(&mut self, scope: Scope) -> Spot {
        // 1. Re-ask due mistakes in this scope.
        let mut due_idx = None;
        for (i, m) in self.progress.mistakes.iter_mut().enumerate() {
            if scope.contains(m.chart as usize) {
                if m.due_in == 0 && due_idx.is_none() && self.last_deal != Some((m.chart as usize, m.hand)) {
                    due_idx = Some(i);
                } else {
                    m.due_in = m.due_in.saturating_sub(1);
                }
            }
        }
        if let Some(i) = due_idx {
            let m = self.progress.mistakes[i];
            let spot = self.make_spot(m.chart as usize, m.hand);
            self.last_deal = Some((spot.chart, spot.hand));
            return spot;
        }

        // 2. Pick a chart in scope (slightly favoring weaker / less-practiced charts).
        // In Mix mode (`Scope::All`), balance categories 1/3 each so RFI (8 spots)
        // isn't drowned out by Facing RFI (31) and vs 3-Bet (29).
        let charts = match scope {
            Scope::All => charts_in(Category::ALL[self.rng.range(Category::ALL.len())]),
            _ => scope.charts(),
        };
        let chart = if charts.len() == 1 {
            charts[0]
        } else {
            let weights: Vec<u32> = charts
                .iter()
                .map(|&i| {
                    let (r, t) = self.progress.spot_stats(i);
                    if t < 3 { 8 } else { (10 - (r as u32 * 8 / t as u32)).max(2) }
                })
                .collect();
            let sum: u32 = weights.iter().sum();
            let mut pick = (self.rng.next() as u32) % sum.max(1);
            let mut chosen = charts[0];
            for (&ch, &w) in charts.iter().zip(&weights) {
                if pick < w {
                    chosen = ch;
                    break;
                }
                pick -= w;
            }
            chosen
        };

        // 3. Pick a hand: 75% borderline, 25% any eligible hand.
        let ch = &CHARTS[chart];
        let border: Vec<u8> = (0..169u8).filter(|&h| ch.is_border(h)).collect();
        let all: Vec<u8> = (0..169u8).filter(|&h| ch.eligible(h)).collect();
        let pool = if !border.is_empty() && (self.rng.next() % 100) < 75 { &border } else { &all };
        let mut hand = pool[self.rng.range(pool.len())];
        if self.last_deal == Some((chart, hand)) && pool.len() > 1 {
            hand = pool[(self.rng.range(pool.len() - 1) + 1) % pool.len()];
        }
        self.last_deal = Some((chart, hand));
        self.make_spot(chart, hand)
    }

    fn make_spot(&mut self, chart: usize, hand: u8) -> Spot {
        let (r, c) = hand_rc(hand);
        let s0 = (self.rng.next() & 3) as u8;
        let s1 = if c > r {
            s0 // suited
        } else {
            (s0 + 1 + (self.rng.next() % 3) as u8) & 3 // offsuit or pair: distinct suits
        };
        Spot { chart, hand, suits: [s0, s1] }
    }

    fn start_drill(&mut self, scope: Scope) {
        let spot = self.deal(scope);
        self.view = View::Drill { scope, spot, focus: 0 };
    }

    fn submit(&mut self, scope: Scope, spot: Spot, given: Action, ctx: &mut dyn Platform) {
        let expected = CHARTS[spot.chart].action(spot.hand);
        let correct = given == expected;
        self.progress.record(spot.chart, spot.hand, correct);
        self.progress.save(ctx);
        self.view = View::Verdict { scope, spot, given, correct };
    }

    fn open_spots(&mut self, cat: Category, browse: bool) {
        let n = charts_in(cat).len() + usize::from(!browse);
        self.spots_menu = ListMenu::new(n, 34, true);
        self.view = View::Spots { cat, browse };
    }

    fn ask_explain(&mut self, scope: Scope, spot: Spot, given: Action, ctx: &mut dyn Platform) {
        let ch = &CHARTS[spot.chart];
        let id = ctx.next_request_id();
        let hand = hand_name(spot.hand);
        let correct = ch.detail_label(spot.hand);
        let given_str = ch.action_label(given);
        let sent = ctx.send(ToPhone::PokerExplain {
            id,
            spot: &format!("{} ({})", ch.name, ch.cat.short()),
            hand: &hand,
            correct: &correct,
            given: given_str,
            why: ch.context(),
        });
        let text = if sent { None } else { Some(PagedText::line("Brak połączenia z telefonem.")) };
        self.view = View::Explain { scope, spot, given, req_id: id, text };
    }

    fn pct(r: u32, t: u32) -> String {
        if t == 0 { String::new() } else { format!("{}%", (r * 100 + t / 2) / t) }
    }

    // --- Rendering ---------------------------------------------------------

    fn render_main(&self, fb: &mut DisplayBuffer) {
        let cat_detail = |cat: Category| {
            let n = charts_in(cat).len();
            let (r, t) = self.progress.cat_stats(cat);
            if t == 0 {
                format!("{n} spotów")
            } else {
                format!("{n} spotów, {} ({r}/{t})", Self::pct(r, t))
            }
        };
        let n_9max = CHARTS.iter().filter(|c| c.cat != Category::HeadsUp).count();
        let (tr, tt) = self.progress.total_stats();
        let mix_detail = if tt == 0 {
            format!("{n_9max} spotów (RFI/vs RFI/3B)")
        } else {
            format!("{n_9max} spotów, {} ({tr}/{tt})", Self::pct(tr, tt))
        };
        let (pb, po, pl, _) = self.pf_stats;
        let pt = pb as u32 + po as u32 + pl as u32;
        let pf_detail = if pt == 0 {
            format!("{} rozdań (GTO solver)", postflop::hand_starts().len())
        } else {
            format!("{} Best, {} OK, {} Leak", pb, po, pl)
        };
        let hu_hands = postflop::hand_starts_for(postflop::PfPack::HeadsUp).len();
        let hu_charts = charts_in(Category::HeadsUp).len();
        let (hb, ho, hl, _) = self.hu_pf_stats;
        let ht = hb as u32 + ho as u32 + hl as u32;
        let hu_detail = if ht == 0 {
            format!("{hu_hands} postflop + {hu_charts} preflop")
        } else {
            format!("PF: {hb}B/{ho}O/{hl}L + {hu_charts} tab.")
        };
        let stat_detail = if tt == 0 {
            format!("Seria: {}", self.progress.streak)
        } else {
            format!("{}, seria {} (rek. {})", Self::pct(tr, tt), self.progress.streak, self.progress.best_streak)
        };
        let items = [
            MenuItem { title: "Mix (Preflop)".into(), detail: mix_detail },
            MenuItem { title: "Postflop (GTO)".into(), detail: pf_detail },
            MenuItem { title: "Heads-Up (GTO)".into(), detail: hu_detail },
            MenuItem { title: Category::Rfi.label().into(), detail: cat_detail(Category::Rfi) },
            MenuItem { title: Category::VsRfi.label().into(), detail: cat_detail(Category::VsRfi) },
            MenuItem { title: Category::Vs3Bet.label().into(), detail: cat_detail(Category::Vs3Bet) },
            MenuItem { title: "Wykresy (13x13)".into(), detail: format!("{} tabel", CHARTS.len()) },
            MenuItem { title: "Statystyki / Reset".into(), detail: stat_detail },
        ];
        self.main_menu.render(fb, "Poker", "", &items);
    }

    fn render_hu_menu(&self, fb: &mut DisplayBuffer) {
        let (hb, ho, hl, _) = self.hu_pf_stats;
        let ht = hb as u32 + ho as u32 + hl as u32;
        let pf_detail = if ht == 0 {
            format!("{} rozdań (GTO solver)", postflop::hand_starts_for(postflop::PfPack::HeadsUp).len())
        } else {
            format!("{hb} Best, {ho} OK, {hl} Leak")
        };
        let n_pre = charts_in(Category::HeadsUp).len();
        let (hr, htot) = self.progress.cat_stats(Category::HeadsUp);
        let pre_detail = if htot == 0 {
            format!("{n_pre} tabel (100bb & 50bb)")
        } else {
            format!("{} ({hr}/{htot})", Self::pct(hr, htot))
        };
        let items = [
            MenuItem { title: "HU Postflop".into(), detail: pf_detail },
            MenuItem { title: "HU Preflop".into(), detail: pre_detail },
            MenuItem { title: "HU Wykresy".into(), detail: format!("{n_pre} tabel 13x13 GTO") },
        ];
        self.hu_menu.render(fb, "< Heads-Up", "", &items);
    }

    fn render_spots(&self, fb: &mut DisplayBuffer, cat: Category, browse: bool) {
        let mut items = Vec::new();
        if !browse {
            let (r, t) = self.progress.cat_stats(cat);
            let detail = if t == 0 {
                String::from("Wszystkie pozycje")
            } else {
                format!("Mix - {} ({r}/{t})", Self::pct(r, t))
            };
            items.push(MenuItem { title: "Wszystkie (mix)".into(), detail });
        }
        for i in charts_in(cat) {
            let ch = &CHARTS[i];
            let (r, t) = self.progress.spot_stats(i);
            let detail = if browse {
                let active: u16 = (0..169u8)
                    .filter(|&h| matches!(ch.cell(h), Cell::Call | Cell::RaiseBluff | Cell::RaiseValue))
                    .map(hand_combos)
                    .sum();
                format!("{}% range ({active} combos)", (active as u32 * 100 + 663) / 1326)
            } else if t == 0 {
                String::from("Nowy spot")
            } else {
                format!("{} ({r}/{t})", Self::pct(r as u32, t as u32))
            };
            items.push(MenuItem { title: ch.name.into(), detail });
        }
        let title = if browse { format!("Wykresy: {}", cat.short()) } else { String::from(cat.label()) };
        self.spots_menu.render(fb, &title, "", &items);
    }

    fn render_drill(&self, fb: &mut DisplayBuffer, spot: Spot, focus: usize) {
        let ch = &CHARTS[spot.chart];
        let hdr = if self.progress.streak > 0 {
            format!("{} ({})", ch.cat.short(), self.progress.streak)
        } else {
            String::from(ch.cat.short())
        };
        widgets::header(fb, &hdr);

        text::draw_centered(fb, Face::Medium, &ch.drill_title(), HEADER_H as i32 + 3, WIDTH as i32);
        text::draw_centered(fb, Face::Small, ch.context(), HEADER_H as i32 + 20, WIDTH as i32);

        let ranks = spot.ranks();
        draw_card(fb, 24, 60, ranks[0], spot.suits[0]);
        draw_card(fb, 108, 60, ranks[1], spot.suits[1]);
        let label = format!("{} ({})", hand_name(spot.hand), spot.suited_kind());
        text::draw_centered(fb, Face::Small, &label, 148, WIDTH as i32);

        if ch.is_two_action() {
            let [a0, a1] = ch.two_actions();
            Bar::BIG.draw(fb, &[ch.action_label(a0), ch.action_label(a1)]);
        } else {
            let labels = [
                ch.action_label(Action::Fold),
                ch.action_label(Action::Call),
                ch.action_label(Action::Raise),
            ];
            for (i, label) in labels.iter().enumerate() {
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
    }

    fn render_verdict(&self, fb: &mut DisplayBuffer, spot: Spot, given: Action, correct: bool) {
        let ch = &CHARTS[spot.chart];
        let title = if correct { format!("Dobrze! ({})", self.progress.streak) } else { String::from("Źle") };
        widgets::header(fb, &title);

        let top = format!("{} - {}", ch.name, hand_name(spot.hand));
        text::draw_centered(fb, Face::Medium, &top, HEADER_H as i32 + 6, WIDTH as i32);

        let right_text = ch.detail_label(spot.hand);
        if correct {
            text::draw_centered(fb, Face::Large, &right_text, 66, WIDTH as i32);
        } else {
            text::draw_centered(fb, Face::Small, "Poprawnie:", 56, WIDTH as i32);
            text::draw_centered(fb, Face::Large, &right_text, 70, WIDTH as i32);
            let picked = format!("Wybrano: {}", ch.action_label(given));
            text::draw_centered(fb, Face::Body, &picked, 98, WIDTH as i32);
        }

        let (r, t) = self.progress.spot_stats(spot.chart);
        let acc = format!("Spot: {} ({r}/{t})", Self::pct(r as u32, t as u32));
        text::draw_centered(fb, Face::Small, &acc, 124, WIDTH as i32);
        let sub = if correct {
            format!("Seria: {} (rekord {})", self.progress.streak, self.progress.best_streak)
        } else {
            String::from("Wróci do powtórki")
        };
        text::draw_centered(fb, Face::Small, &sub, 140, WIDTH as i32);

        if correct {
            Bar::NORMAL.draw(fb, &["Wykres", "Dalej"]);
        } else {
            Bar::NORMAL.draw(fb, &["Wykres", "Wyjaśnij", "Dalej"]);
        }
    }

    fn render_chart(&self, fb: &mut DisplayBuffer, chart_idx: usize, highlight: Option<u8>) {
        let ch = &CHARTS[chart_idx];
        widgets::header(fb, &ch.chart_header());

        const GX: i32 = 18;
        const GY: i32 = 35;
        const CW: i32 = 13;
        const CH: i32 = 11;

        let rank_style = MonoTextStyle::new(&FONT_6X10, INK);
        for i in 0..13 {
            let mut buf = [0u8; 4];
            let s = RANKS[i].encode_utf8(&mut buf);
            let _ = Text::with_baseline(s, Point::new(GX + i as i32 * CW + 4, 25), rank_style, Baseline::Top).draw(fb);
            let _ = Text::with_baseline(s, Point::new(5, GY + i as i32 * CH + 1), rank_style, Baseline::Top).draw(fb);
        }

        // Outer frame of the 13x13 grid.
        let _ = Rectangle::new(Point::new(GX - 1, GY - 1), Size::new((13 * CW + 2) as u32, (13 * CH + 2) as u32))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);

        for r in 0..13usize {
            for c in 0..13usize {
                let h = (r * 13 + c) as u8;
                let cell = ch.cell(h);
                let x0 = GX + c as i32 * CW;
                let y0 = GY + r as i32 * CH;
                fill_chart_cell(fb, x0, y0, CW, CH, cell);
                // Diagonal hint dot on pocket pairs when white so the diagonal stays easy to scan.
                if r == c && cell == Cell::Out {
                    let _ = Pixel(Point::new(x0 + CW / 2, y0 + CH / 2), INK).draw(fb);
                }
            }
        }

        // Highlight the drilled hand with a crisp double-contrast box.
        if let Some(h) = highlight {
            let (r, c) = hand_rc(h);
            let x0 = GX + c as i32 * CW;
            let y0 = GY + r as i32 * CH;
            let _ = Rectangle::new(Point::new(x0 - 1, y0 - 1), Size::new((CW + 2) as u32, (CH + 2) as u32))
                .into_styled(PrimitiveStyle::with_stroke(INK, 2))
                .draw(fb);
            let _ = Rectangle::new(Point::new(x0 + 1, y0 + 1), Size::new((CW - 2) as u32, (CH - 2) as u32))
                .into_styled(PrimitiveStyle::with_stroke(PAPER, 1))
                .draw(fb);
        }

        // Compact legend at the bottom (y = 183..197).
        let ly = 184;
        let has_bluff = (0..169u8).any(|h| ch.cell(h) == Cell::RaiseBluff);
        let has_call = (0..169u8).any(|h| ch.cell(h) == Cell::Call);
        let mut lx = 6;
        let mut swatch = |cell: Cell, label: &str| {
            let _ = Rectangle::new(Point::new(lx, ly), Size::new(10, 9))
                .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                .draw(fb);
            fill_chart_cell(fb, lx + 1, ly + 1, 8, 7, cell);
            lx += 13;
            let _ = Text::with_baseline(label, Point::new(lx, ly), rank_style, Baseline::Top).draw(fb);
            lx += label.len() as i32 * 6 + 6;
        };
        swatch(Cell::RaiseValue, ch.raise_short());
        if has_bluff {
            swatch(Cell::RaiseBluff, "Blf");
        }
        if has_call {
            swatch(Cell::Call, ch.action_label(Action::Call));
        }
        if ch.cat == Category::Vs3Bet {
            swatch(Cell::FoldInRange, "Fld");
        } else if let Some(h) = highlight {
            let name = hand_name(h);
            let _ = Text::with_baseline(&name, Point::new(WIDTH as i32 - name.len() as i32 * 6 - 6, ly), rank_style, Baseline::Top).draw(fb);
        }
    }

    fn render_stats(&self, fb: &mut DisplayBuffer) {
        widgets::header(fb, "Poker: Statystyki");
        let (tr, tt) = self.progress.total_stats();
        let mut y = HEADER_H as i32 + 8;
        let mut line = |s: &str| {
            text::draw_line(fb, Face::Body, s, Point::new(8, y));
            y += text::line_height(Face::Body) + 3;
        };
        let overall = if tt == 0 { String::from("Razem: brak prób") } else { format!("Razem: {} ({tr}/{tt})", Self::pct(tr, tt)) };
        line(&overall);
        line(&format!("Seria: {} / Rekord: {}", self.progress.streak, self.progress.best_streak));
        for cat in Category::ALL_BROWSE {
            let (r, t) = self.progress.cat_stats(cat);
            let s = if t == 0 {
                format!("{}: -", cat.short())
            } else {
                format!("{}: {} ({r}/{t})", cat.short(), Self::pct(r, t))
            };
            line(&s);
        }
        line(&format!("Do powtórki: {}", self.progress.mistakes.len()));
        let (pb, po, pl, pm) = self.pf_stats;
        let pt = pb as u32 + po as u32 + pl as u32;
        if pt > 0 {
            line(&format!("PF 9m: {pb}B/{po}O/{pl}L ({pm})"));
        }
        let (hb, ho, hl, hm) = self.hu_pf_stats;
        let ht = hb as u32 + ho as u32 + hl as u32;
        if ht > 0 {
            line(&format!("PF HU: {hb}B/{ho}O/{hl}L ({hm})"));
        }
        Bar::NORMAL.draw(fb, &["Wróć", "Resetuj"]);
    }
}

impl App for PokerApp {
    fn id(&self) -> AppId {
        AppId::Poker
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.progress = Progress::load(ctx);
        self.pf_stats = PostflopApp::stats(ctx);
        self.hu_pf_stats = PostflopApp::stats_for(postflop::PfPack::HeadsUp, ctx);
        let seed = (ctx.now_unix() as u64) ^ ((self.progress.total_stats().1 as u64) << 16) ^ 0x5A17_93E1;
        self.rng = Rng::seed(seed);
    }

    fn coalesce_navigation(&self) -> bool {
        match &self.view {
            View::Main | View::HuMenu | View::Spots { .. } | View::BrowseCat => true,
            View::Drill { spot, .. } => !CHARTS[spot.chart].is_two_action(),
            View::Postflop => self.postflop.as_ref().is_some_and(|p| p.coalesce_navigation()),
            _ => false,
        }
    }

    fn back_zone(&self) -> bool {
        // On ChartView, tapping anywhere on the left third still means Back.
        true
    }

    fn button_row_top(&self) -> Option<i32> {
        match &self.view {
            View::Postflop => self.postflop.as_ref().and_then(|p| p.button_row_top()),
            View::Drill { spot, .. } => Some(if CHARTS[spot.chart].is_two_action() { Bar::BIG.hit_top() } else { Bar::NORMAL.hit_top() }),
            View::Verdict { .. } | View::Explain { .. } | View::Stats => Some(Bar::NORMAL.hit_top()),
            View::ConfirmReset => Some(Bar::BIG.hit_top()),
            _ => None,
        }
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        if matches!(self.view, View::Postflop) {
            return self.postflop.as_mut().and_then(|p| p.phone(msg, ctx));
        }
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
            View::Main => match self.main_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Select(0) => { self.start_drill(Scope::All); AppAction::REDRAW }
                MenuAction::Select(1) => {
                    let mut pf = Box::new(PostflopApp::new_pack(postflop::PfPack::FullRing));
                    pf.on_mount(ctx);
                    self.postflop = Some(pf);
                    self.view = View::Postflop;
                    AppAction::REDRAW
                }
                MenuAction::Select(2) => {
                    self.hu_pf_stats = PostflopApp::stats_for(postflop::PfPack::HeadsUp, ctx);
                    self.view = View::HuMenu;
                    AppAction::REDRAW
                }
                MenuAction::Select(3) => { self.open_spots(Category::Rfi, false); AppAction::REDRAW }
                MenuAction::Select(4) => { self.open_spots(Category::VsRfi, false); AppAction::REDRAW }
                MenuAction::Select(5) => { self.open_spots(Category::Vs3Bet, false); AppAction::REDRAW }
                MenuAction::Select(6) => { self.view = View::BrowseCat; AppAction::REDRAW }
                MenuAction::Select(_) => {
                    self.pf_stats = PostflopApp::stats(ctx);
                    self.hu_pf_stats = PostflopApp::stats_for(postflop::PfPack::HeadsUp, ctx);
                    self.view = View::Stats;
                    AppAction::REDRAW
                }
            },
            View::HuMenu => match self.hu_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => { self.view = View::Main; AppAction::REDRAW }
                MenuAction::Select(0) => {
                    let mut pf = Box::new(PostflopApp::new_pack(postflop::PfPack::HeadsUp));
                    pf.on_mount(ctx);
                    self.postflop = Some(pf);
                    self.view = View::Postflop;
                    AppAction::REDRAW
                }
                MenuAction::Select(1) => { self.open_spots(Category::HeadsUp, false); AppAction::REDRAW }
                MenuAction::Select(_) => { self.open_spots(Category::HeadsUp, true); AppAction::REDRAW }
            },
            View::Postflop => {
                if let Some(pf) = self.postflop.as_mut() {
                    let act = pf.handle_event(event, ctx);
                    if matches!(act, AppAction::SwitchApp(_)) {
                        let pack = pf.pack();
                        pf.on_unmount(ctx);
                        self.postflop = None;
                        if pack == postflop::PfPack::HeadsUp {
                            self.hu_pf_stats = PostflopApp::stats_for(postflop::PfPack::HeadsUp, ctx);
                            self.view = View::HuMenu;
                        } else {
                            self.pf_stats = PostflopApp::stats(ctx);
                            self.view = View::Main;
                        }
                        return AppAction::REDRAW;
                    }
                    act
                } else {
                    self.view = View::Main;
                    AppAction::REDRAW
                }
            }
            View::BrowseCat => match self.browse_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => { self.view = View::Main; AppAction::REDRAW }
                MenuAction::Select(i) => {
                    self.open_spots(Category::ALL_BROWSE[i.min(Category::ALL_BROWSE.len() - 1)], true);
                    AppAction::REDRAW
                }
            },
            View::Spots { cat, browse } => match self.spots_menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => {
                    self.view = if cat == Category::HeadsUp {
                        View::HuMenu
                    } else if browse {
                        View::BrowseCat
                    } else {
                        View::Main
                    };
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    let list = charts_in(cat);
                    if browse {
                        if let Some(&chart) = list.get(i) {
                            self.view = View::ChartView { chart, highlight: None, return_to: ChartReturn::Browse(cat) };
                        }
                    } else if i == 0 {
                        self.start_drill(Scope::Category(cat));
                    } else if let Some(&chart) = list.get(i - 1) {
                        self.start_drill(Scope::Single(chart));
                    }
                    AppAction::REDRAW
                }
            },
            View::Drill { scope, spot, focus } => {
                if *event == SystemEvent::Back {
                    self.view = match scope {
                        Scope::All => View::Main,
                        Scope::Category(c) => View::Spots { cat: c, browse: false },
                        Scope::Single(i) => View::Spots { cat: CHARTS[i].cat, browse: false },
                    };
                    return AppAction::REDRAW;
                }
                let two = CHARTS[spot.chart].is_two_action();
                if two {
                    let [a0, a1] = CHARTS[spot.chart].two_actions();
                    let chosen = match *event {
                        SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => Some(a0),
                        SystemEvent::ButtonPress { button: Button::Power, long_press: false } => Some(a1),
                        ev => Bar::BIG.hit_event(&ev, 2).map(|i| if i == 0 { a0 } else { a1 }),
                    };
                    if let Some(a) = chosen {
                        self.submit(scope, spot, a, ctx);
                        return AppAction::REDRAW;
                    }
                } else {
                    const ACTS: [Action; 3] = [Action::Fold, Action::Call, Action::Raise];
                    match *event {
                        SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                            self.view = View::Drill { scope, spot, focus: (focus + 1) % 3 };
                            return AppAction::REDRAW;
                        }
                        SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                            self.submit(scope, spot, ACTS[focus % 3], ctx);
                            return AppAction::REDRAW;
                        }
                        ev => {
                            if let Some(i) = Bar::NORMAL.hit_event(&ev, 3) {
                                self.submit(scope, spot, ACTS[i], ctx);
                                return AppAction::REDRAW;
                            }
                        }
                    }
                }
                AppAction::None
            }
            View::Verdict { scope, spot, given, correct } => {
                if *event == SystemEvent::Back {
                    self.view = match scope {
                        Scope::All => View::Main,
                        Scope::Category(c) => View::Spots { cat: c, browse: false },
                        Scope::Single(i) => View::Spots { cat: CHARTS[i].cat, browse: false },
                    };
                    return AppAction::REDRAW;
                }
                enum Choice { Chart, Explain, Next }
                let choice = match *event {
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => Some(Choice::Chart),
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } => Some(Choice::Next),
                    ev => {
                        if correct {
                            Bar::NORMAL.hit_event(&ev, 2).map(|i| if i == 0 { Choice::Chart } else { Choice::Next })
                        } else {
                            Bar::NORMAL.hit_event(&ev, 3).map(|i| match i {
                                0 => Choice::Chart,
                                1 => Choice::Explain,
                                _ => Choice::Next,
                            })
                        }
                    }
                };
                match choice {
                    Some(Choice::Chart) => {
                        self.view = View::ChartView {
                            chart: spot.chart,
                            highlight: Some(spot.hand),
                            return_to: ChartReturn::Verdict { scope, spot, given, correct },
                        };
                        AppAction::REDRAW
                    }
                    Some(Choice::Explain) => {
                        self.ask_explain(scope, spot, given, ctx);
                        AppAction::REDRAW
                    }
                    Some(Choice::Next) => {
                        if self.single {
                            self.single_done = true;
                        } else {
                            self.start_drill(scope);
                        }
                        AppAction::REDRAW
                    }
                    None => AppAction::None,
                }
            }
            View::ChartView { chart, highlight, return_to } => match return_to {
                ChartReturn::Verdict { scope, spot, given, correct } => match *event {
                    SystemEvent::Back | SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                        self.view = View::Verdict { scope, spot, given, correct };
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Power, long_press: false } | SystemEvent::TouchTap { .. } => {
                        if self.single {
                            self.single_done = true;
                        } else {
                            self.start_drill(scope);
                        }
                        AppAction::REDRAW
                    }
                    _ => AppAction::None,
                },
                ChartReturn::Browse(cat) => match *event {
                    SystemEvent::Back => {
                        self.view = View::Spots { cat, browse: true };
                        AppAction::REDRAW
                    }
                    SystemEvent::ButtonPress { button: Button::Boot, long_press: false }
                    | SystemEvent::ButtonPress { button: Button::Power, long_press: false }
                    | SystemEvent::TouchTap { .. } => {
                        let list = charts_in(cat);
                        let pos = list.iter().position(|&i| i == chart).unwrap_or(0);
                        let next = list[(pos + 1) % list.len()];
                        self.view = View::ChartView { chart: next, highlight, return_to: ChartReturn::Browse(cat) };
                        AppAction::REDRAW
                    }
                    _ => AppAction::None,
                },
            },
            View::Explain { scope, spot, given, req_id, mut text } => {
                if *event == SystemEvent::Back {
                    self.view = View::Verdict { scope, spot, given, correct: false };
                    return AppAction::REDRAW;
                }
                let advance = matches!(
                    *event,
                    SystemEvent::ButtonPress { button: Button::Power | Button::Boot, long_press: false }
                ) || Bar::NORMAL.hit_event(event, 1).is_some();
                if advance {
                    if let Some(ref mut p) = text {
                        if p.next() {
                            self.view = View::Explain { scope, spot, given, req_id, text };
                            return AppAction::REDRAW;
                        }
                    }
                    self.view = View::Verdict { scope, spot, given, correct: false };
                    return AppAction::REDRAW;
                }
                AppAction::None
            }
            View::Stats => match *event {
                SystemEvent::Back | SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => {
                    self.view = View::Main;
                    AppAction::REDRAW
                }
                SystemEvent::ButtonPress { button: Button::Power, long_press: false } => {
                    self.view = View::ConfirmReset;
                    AppAction::REDRAW
                }
                ev => match Bar::NORMAL.hit_event(&ev, 2) {
                    Some(0) => { self.view = View::Main; AppAction::REDRAW }
                    Some(1) => { self.view = View::ConfirmReset; AppAction::REDRAW }
                    _ => AppAction::None,
                },
            },
            View::ConfirmReset => match widgets::confirm_choice(event) {
                Some(true) => {
                    self.progress = Progress::default();
                    self.pf_stats = (0, 0, 0, 0);
                    self.hu_pf_stats = (0, 0, 0, 0);
                    ctx.remove(STORAGE_KEY);
                    ctx.remove(postflop::STORAGE_KEY);
                    ctx.remove(postflop::HU_STORAGE_KEY);
                    self.view = View::Stats;
                    AppAction::REDRAW
                }
                Some(false) => {
                    self.view = View::Stats;
                    AppAction::REDRAW
                }
                None => AppAction::None,
            },
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Main => self.render_main(fb),
            View::HuMenu => self.render_hu_menu(fb),
            View::Postflop => {
                if let Some(pf) = &self.postflop {
                    pf.render(fb);
                }
            }
            View::BrowseCat => {
                let items: Vec<MenuItem> = Category::ALL_BROWSE
                    .iter()
                    .map(|&c| MenuItem { title: c.label().into(), detail: format!("{} tabel", charts_in(c).len()) })
                    .collect();
                self.browse_menu.render(fb, "Wykresy 13x13", "", &items);
            }
            View::Spots { cat, browse } => self.render_spots(fb, *cat, *browse),
            View::Drill { spot, focus, .. } => self.render_drill(fb, *spot, *focus),
            View::Verdict { spot, given, correct, .. } => self.render_verdict(fb, *spot, *given, *correct),
            View::ChartView { chart, highlight, .. } => self.render_chart(fb, *chart, *highlight),
            View::Explain { text, .. } => match text {
                Some(p) => p.render(fb, "Wyjaśnienie", "Wróć"),
                None => PagedText::line("Pytam telefon…").render(fb, "Wyjaśnienie", "Wróć"),
            },
            View::Stats => self.render_stats(fb),
            View::ConfirmReset => {
                widgets::header(fb, "Resetuj statystyki?");
                text::draw_centered(fb, Face::Body, "Usunąć postęp i błędy", 72, WIDTH as i32);
                text::draw_centered(fb, Face::Body, "w Pokerze?", 92, WIDTH as i32);
                Bar::BIG.draw(fb, &["Nie", "Resetuj"]);
            }
        }
    }
}

// --- Playing card & chart cell graphics ------------------------------------

/// Draws a 68x84 playing card with a large rank and a 15x15 suit icon.
/// Spades/Clubs are solid black; Hearts/Diamonds are outlined so red vs.
/// black suits stay distinct on 1-bit e-ink.
fn draw_card(fb: &mut DisplayBuffer, x: i32, y: i32, rank: usize, suit: u8) {
    let _ = RoundedRectangle::with_equal_corners(Rectangle::new(Point::new(x, y), Size::new(68, 84)), Size::new(7, 7))
        .into_styled(PrimitiveStyle::with_stroke(INK, 2))
        .draw(fb);
    let mut rbuf = [0u8; 4];
    let rstr: &str = if RANKS[rank] == 'T' { "10" } else { RANKS[rank].encode_utf8(&mut rbuf) };
    let rw = text::width(Face::Huge, rstr);
    text::draw_line(fb, Face::Huge, rstr, Point::new(x + (68 - rw) / 2, y + 8));
    draw_suit(fb, x + (68 - 15) / 2, y + 52, suit);
}

#[rustfmt::skip]
const SUIT_SPADE: [u16; 15] = [
    0b000000010000000,
    0b000000111000000,
    0b000001111100000,
    0b000011111110000,
    0b000111111111000,
    0b001111111111100,
    0b011111111111110,
    0b111111111111111,
    0b111111111111111,
    0b111111111111111,
    0b011111010111110,
    0b001100010001100,
    0b000000111000000,
    0b000001111100000,
    0b000011111110000,
];

#[rustfmt::skip]
const SUIT_CLUB: [u16; 15] = [
    0b000001111100000,
    0b000011111110000,
    0b000011111110000,
    0b000011111110000,
    0b000001111100000,
    0b001110111011100,
    0b011111111111110,
    0b111111111111111,
    0b111111111111111,
    0b111111111111111,
    0b011111010111110,
    0b001100010001100,
    0b000000111000000,
    0b000001111100000,
    0b000011111110000,
];

#[rustfmt::skip]
const SUIT_HEART: [u16; 15] = [
    0b000000000000000,
    0b001111000111100,
    0b011111101111110,
    0b111001111100111,
    0b110000111000011,
    0b110000010000011,
    0b110000000000011,
    0b011000000000110,
    0b001100000001100,
    0b000110000011000,
    0b000011000110000,
    0b000001101100000,
    0b000000111000000,
    0b000000010000000,
    0b000000000000000,
];

#[rustfmt::skip]
const SUIT_DIAMOND: [u16; 15] = [
    0b000000010000000,
    0b000000111000000,
    0b000001101100000,
    0b000011000110000,
    0b000110000011000,
    0b001100000001100,
    0b011000000000110,
    0b110000000000011,
    0b011000000000110,
    0b001100000001100,
    0b000110000011000,
    0b000011000110000,
    0b000001101100000,
    0b000000111000000,
    0b000000010000000,
];

pub(crate) fn draw_suit(fb: &mut DisplayBuffer, x: i32, y: i32, suit: u8) {
    let rows = match suit & 3 {
        0 => &SUIT_SPADE,
        1 => &SUIT_HEART,
        2 => &SUIT_DIAMOND,
        _ => &SUIT_CLUB,
    };
    for (r, &bits) in rows.iter().enumerate() {
        for c in 0..15 {
            if bits & (1 << (14 - c)) != 0 {
                let _ = Pixel(Point::new(x + c, y + r as i32), INK).draw(fb);
            }
        }
    }
}

/// Fills one cell of the 13x13 range chart with a distinct 1-bit pattern.
fn fill_chart_cell(fb: &mut DisplayBuffer, x0: i32, y0: i32, w: i32, h: i32, cell: Cell) {
    let (ix0, iy0, ix1, iy1) = (x0 + 1, y0 + 1, x0 + w - 1, y0 + h - 1);
    match cell {
        Cell::Out => {}
        Cell::RaiseValue => {
            let _ = Rectangle::new(Point::new(ix0, iy0), Size::new((ix1 - ix0) as u32, (iy1 - iy0) as u32))
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
        }
        Cell::RaiseBluff => {
            let _ = Rectangle::new(Point::new(ix0, iy0), Size::new((ix1 - ix0) as u32, (iy1 - iy0) as u32))
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
            // White center dot marks a bluff raise/3-bet/4-bet vs. solid value.
            let cx = (ix0 + ix1) / 2 - 1;
            let cy = (iy0 + iy1) / 2 - 1;
            let _ = Rectangle::new(Point::new(cx, cy), Size::new(3, 3))
                .into_styled(PrimitiveStyle::with_fill(PAPER))
                .draw(fb);
        }
        Cell::Call => {
            for y in iy0..iy1 {
                for x in ix0..ix1 {
                    if (x + y) % 2 == 0 {
                        let _ = Pixel(Point::new(x, y), INK).draw(fb);
                    }
                }
            }
        }
        Cell::FoldInRange => {
            for y in (iy0..iy1).step_by(2) {
                for x in (ix0..ix1).step_by(2) {
                    let _ = Pixel(Point::new(x, y), INK).draw(fb);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn all_73_charts_compiled_with_expected_combos() {
        assert_eq!(CHARTS.len(), 73);
        assert_eq!(charts_in(Category::Rfi).len(), 8);
        assert_eq!(charts_in(Category::VsRfi).len(), 31);
        assert_eq!(charts_in(Category::Vs3Bet).len(), 29);
        assert_eq!(charts_in(Category::HeadsUp).len(), 5);

        let combos = |idx: usize, f: fn(Cell) -> bool| -> u16 {
            (0..169u8).filter(|&h| f(CHARTS[idx].cell(h))).map(hand_combos).sum()
        };
        // UTG RFI = 134 combos (AA..66, AKs..A9s, A5s, KQs..KTs, QJs..QTs, JTs, T9s, 98s, AKo, AQo).
        assert_eq!(CHARTS[0].name, "UTG");
        assert_eq!(combos(0, |c| c == Cell::RaiseValue), 134);
        // SB RFI has Raise Value (118) + Raise Bluff (172) + Limp (644).
        let sb = CHARTS.iter().position(|c| c.cat == Category::Rfi && c.name == "SB").unwrap();
        assert_eq!(combos(sb, |c| c == Cell::RaiseValue), 118);
        assert_eq!(combos(sb, |c| c == Cell::RaiseBluff), 172);
        assert_eq!(combos(sb, |c| c == Cell::Call), 644);
        // UTG vs UTG+1 3bet only has UTG's 134 RFI combos as eligible hands.
        let utg3 = CHARTS.iter().position(|c| c.name == "UTG vs UTG+1 3bet").unwrap();
        assert_eq!(combos(utg3, |c| c != Cell::Out), 134);
        // HU 100bb SB RFI opens ~80% of combos (RangeConverter 500z GTO).
        let hu_sb = CHARTS.iter().position(|c| c.cat == Category::HeadsUp && c.name == "SB RFI 100bb").unwrap();
        assert!(combos(hu_sb, |c| c == Cell::RaiseValue) >= 1040);
        // HU 50bb BB vs Limp uses Check / Iso (no folds).
        let hu_limp = CHARTS.iter().position(|c| c.cat == Category::HeadsUp && c.name == "BB v Limp 50bb").unwrap();
        assert!(CHARTS[hu_limp].is_two_action());
        assert_eq!(CHARTS[hu_limp].two_actions(), [Action::Call, Action::Raise]);
        assert_eq!(CHARTS[hu_limp].action_label(Action::Call), "Check");
        assert_eq!(CHARTS[hu_limp].action_label(Action::Raise), "Iso");
    }

    #[test]
    fn border_detection_finds_range_edges_not_aa_or_72o() {
        let utg = &CHARTS[0];
        assert!(!utg.is_border(0), "AA is deep inside UTG range");
        assert!(!utg.is_border(12 * 13 + 7), "72o is deep outside UTG range");
        let a9s = 5; // row 0 (A), col 5 (9) -> A9s (raised) next to A8s (folded)
        assert_eq!(hand_name(a9s), "A9s");
        assert!(utg.is_border(a9s), "A9s is right on the UTG boundary");
    }

    #[test]
    fn progress_persists_and_mistake_queue_reasks_missed_hand() {
        let mut p = MemoryPlatform::on_day(10);
        let mut app = PokerApp::new();
        app.on_mount(&mut p);
        app.start_drill(Scope::Single(0)); // UTG RFI
        let first_spot = match app.view { View::Drill { spot, .. } => spot, _ => panic!() };
        let wrong = if CHARTS[0].action(first_spot.hand) == Action::Raise { Action::Fold } else { Action::Raise };
        app.submit(Scope::Single(0), first_spot, wrong, &mut p);
        assert_eq!(app.progress.streak, 0);
        assert_eq!(app.progress.mistakes.len(), 1);

        // Reload in a fresh instance: mistake + stats survive NVS round-trip.
        let mut app2 = PokerApp::new();
        app2.on_mount(&mut p);
        assert_eq!(app2.progress.spot_stats(0), (0, 1));
        assert_eq!(app2.progress.mistakes.len(), 1);

        // After 3 hands, the missed hand is dealt back.
        let mut seen_again = false;
        for _ in 0..5 {
            let s = app2.deal(Scope::Single(0));
            if s.hand == first_spot.hand {
                seen_again = true;
                app2.submit(Scope::Single(0), s, CHARTS[0].action(s.hand), &mut p);
                break;
            }
        }
        assert!(seen_again, "missed hand should be re-asked soon");
        assert!(app2.progress.mistakes.is_empty(), "correct answer clears mistake");
        assert_eq!(app2.progress.streak, 1);
    }

    #[test]
    fn drill_flow_verdict_chart_and_explain() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..MemoryPlatform::on_day(10) };
        let mut app = PokerApp::new();
        app.on_mount(&mut p);
        let select = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        let next = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        // Main -> Mix (row 0) -> Back returns to Main.
        assert_eq!(app.handle_event(&select, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Drill { scope: Scope::All, .. }));
        let mut cats = [false; 3];
        for _ in 0..40 {
            let s = app.deal(Scope::All);
            let idx = match CHARTS[s.chart].cat {
                Category::Rfi => 0,
                Category::VsRfi => 1,
                Category::Vs3Bet => 2,
                Category::HeadsUp => panic!("9-max Mix must not deal Heads-Up"),
            };
            cats[idx] = true;
        }
        assert!(cats.iter().all(|&c| c), "Mix should cover all 3 categories");
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Main));

        // Main -> RFI (row 3) -> UTG (row 1)
        assert_eq!(app.handle_event(&next, &mut p), AppAction::REDRAW); // row 1 = Postflop
        assert_eq!(app.handle_event(&next, &mut p), AppAction::REDRAW); // row 2 = Heads-Up
        assert_eq!(app.handle_event(&next, &mut p), AppAction::REDRAW); // row 3 = RFI
        assert_eq!(app.handle_event(&select, &mut p), AppAction::REDRAW);
        assert_eq!(app.handle_event(&next, &mut p), AppAction::REDRAW); // row 1 = UTG
        assert_eq!(app.handle_event(&select, &mut p), AppAction::REDRAW);
        let spot = match app.view { View::Drill { spot, .. } => spot, _ => panic!("expected Drill") };
        assert_eq!(spot.chart, 0);
        // Submit the wrong action on purpose so Wyjaśnij appears.
        let wrong_btn = if CHARTS[0].action(spot.hand) == Action::Raise { next } else { select };
        assert_eq!(app.handle_event(&wrong_btn, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::Verdict { correct: false, .. }));
        // Peek at the 13x13 chart via BOOT, render it, return via Back.
        assert_eq!(app.handle_event(&next, &mut p), AppAction::REDRAW);
        assert!(matches!(app.view, View::ChartView { highlight: Some(_), .. }));
        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
        assert!(fb.as_bytes().iter().any(|&b| b != 0xFF));
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        // Tap Wyjaśnij (middle of 3 buttons) -> sends PX, receives GY.
        assert_eq!(app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p), AppAction::REDRAW);
        let px = p.chat_out.as_ref().unwrap().last().expect("PX sent").clone();
        assert!(px.starts_with("PX\t"), "{px}");
        let req_id: u32 = px.split('\t').nth(1).unwrap().parse().unwrap();
        assert_eq!(
            app.phone(&FromPhone::Explanation { id: req_id, text: "Test explanation".into() }, &mut p),
            Some(RedrawScope::Partial)
        );
        app.render(&mut fb);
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
        // 1. Launcher (7 apps)
        push(&crate::launcher::Launcher::new());
        // 2. Poker main menu
        let mut app = PokerApp::new();
        let mut p = MemoryPlatform::on_day(10);
        app.on_mount(&mut p);
        push(&app);
        // 3. Facing RFI 3-action drill (BTN vs CO, A5s)
        let btn_co = CHARTS.iter().position(|c| c.name == "BTN vs CO").unwrap();
        let a5s = 9u8; // row 0 (A), col 9 (5)
        let spot = Spot { chart: btn_co, hand: a5s, suits: [1, 1] }; // A♥ 5♥
        app.view = View::Drill { scope: Scope::Single(btn_co), spot, focus: 2 };
        push(&app);
        // 4. Verdict (wrong -> 3-Bet bluff)
        app.submit(Scope::Single(btn_co), spot, Action::Call, &mut p);
        push(&app);
        // 5. 13x13 Chart (BTN vs CO with A5s highlighted)
        app.view = View::ChartView { chart: btn_co, highlight: Some(a5s), return_to: ChartReturn::Browse(Category::VsRfi) };
        push(&app);
        // 6. 13x13 Chart (UTG vs UTG+1 3bet)
        let utg3 = CHARTS.iter().position(|c| c.name == "UTG vs UTG+1 3bet").unwrap();
        app.view = View::ChartView { chart: utg3, highlight: Some(1), return_to: ChartReturn::Browse(Category::Vs3Bet) };
        push(&app);
        std::fs::write("/tmp/poker_preview.bin", &out).unwrap();
    }

    #[test]
    fn vs3bet_never_deals_out_of_range_hands() {
        let mut app = PokerApp::new();
        let utg3 = CHARTS.iter().position(|c| c.name == "UTG vs UTG+1 3bet").unwrap();
        for _ in 0..100 {
            let s = app.deal(Scope::Single(utg3));
            assert_ne!(CHARTS[utg3].cell(s.hand), Cell::Out, "dealt out-of-range hand {}", hand_name(s.hand));
        }
    }
}
