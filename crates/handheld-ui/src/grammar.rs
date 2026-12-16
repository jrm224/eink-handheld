//! Grammar lessons (PRD FR-7.6): per course a list of topics; each topic is
//! 1–3 rule pages and 8–10 drill items. Lessons are compiled in from
//! `data/grammar_<lang>.tsv` (tools/deck/build_grammar.py, GRAMMAR.md).
//!
//! Drill formats for a 200×200 screen with two buttons and touch:
//! - **Choice:** sentence with a gap + 2–4 answer buttons (tap, or BOOT to
//!   move the highlight and PWR to answer). After answering the sentence is
//!   shown completed, with the reason.
//! - **Flip:** "Pokaż", then "Uczę się" (BOOT) / "Znam" (PWR).
//!
//! Missed items go to **Powtórka** (top of the topic list) with their own
//! FSRS schedule: each one comes back when due, at growing intervals once
//! answered right (like a separate Anki deck). The course menu shows how many
//! are due. Best scores and review states are saved.
//!
//! After a wrong answer **Wyjaśnij** (BOOT, or the button) asks Gemini via
//! the phone for a longer explanation (`GX\t<lang>\t<topic>\t<sentence>\t
//! <correct>\t<given>\t<reason>` → `GY\t<text>`, newlines as U+001F).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle, RoundedRectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{FromPhone, ToPhone};
use crate::srs::{CardState, Grade, CARD_STATE_BYTES};
use crate::text::{self, Face};
use crate::voice;
use crate::widgets::{self, Bar, PagedText, BTN_TOP, HEADER_H, INK, PAPER};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GKind {
    Choice,
    Flip,
}

/// One drill item. `extra`: wrong options (choice).
#[derive(Debug)]
pub struct GItem {
    pub kind: GKind,
    pub prompt: &'static str,
    pub answer: &'static str,
    pub extra: &'static [&'static str],
    pub reason: &'static str,
}

#[derive(Debug)]
pub struct Topic {
    pub title: &'static str,
    pub level: Level,
    /// Rule pages, each a list of lines.
    pub rule: &'static [&'static [&'static str]],
    pub items: &'static [GItem],
}

include!(concat!(env!("OUT_DIR"), "/grammar.rs"));

const MARGIN: i32 = 6;
const OPT_H: i32 = 40;
const NOT_DONE: u8 = 0xFF;

/// A missed item under review: (topic, item, FSRS state).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rev {
    t: u8,
    i: u8,
    card: CardState,
}

/// Saved state: best score per topic and the items under review.
struct Progress {
    best: Vec<u8>,
    review: Vec<Rev>,
}

impl Progress {
    fn key(prefix: &str) -> String {
        format!("{prefix}gram2")
    }

    fn load(ctx: &mut dyn Platform, prefix: &str, topics: &[Topic]) -> Self {
        let n_topics = topics.len();
        let max = 2 + n_topics + 255 * (2 + CARD_STATE_BYTES);
        let (b, old) = match ctx.load_vec(&Self::key(prefix), max) {
            Some(b) => (b, false),
            // Before review schedules: "<prefix>gram" with plain (topic, item) pairs.
            None => (ctx.load_vec(&format!("{prefix}gram"), max).unwrap_or_default(), true),
        };
        let mut r = Reader::new(&b);
        let n = r.u8().unwrap_or(0) as usize;
        let (mut best, rest) = match r.take(n) {
            Some(best) => (best.to_vec(), r.rest()),
            None => (Vec::new(), &[][..]),
        };
        best.resize(n_topics, NOT_DONE);
        for (b, t) in best.iter_mut().zip(topics) {
            if *b != NOT_DONE {
                *b = (*b).min(t.items.len() as u8);
            }
        }
        let review = if old {
            rest.chunks_exact(2).map(|c| Rev { t: c[0], i: c[1], card: CardState::default() }).collect()
        } else {
            rest.chunks_exact(2 + CARD_STATE_BYTES).map(|c| Rev { t: c[0], i: c[1], card: CardState::from_bytes(c[2..].try_into().unwrap()) }).collect()
        };
        let mut p = Self { best, review };
        // Corrupt saves, or a firmware update that shortened a topic: drop
        // what no longer exists instead of indexing past the end.
        p.review.retain(|r| topics.get(r.t as usize).is_some_and(|t| (r.i as usize) < t.items.len()));
        p
    }

    fn save(&self, ctx: &mut dyn Platform, prefix: &str) {
        let mut w = Writer::new();
        w.u8(self.best.len() as u8).bytes(&self.best);
        for r in self.review.iter().take(255) {
            w.bytes(&[r.t, r.i]).bytes(&r.card.to_bytes());
        }
        ctx.save(&Self::key(prefix), &w.finish());
    }

    /// Items due on `today`, most overdue first.
    fn due(&self, today: u16) -> Vec<(u8, u8)> {
        let mut v: Vec<&Rev> = self.review.iter().filter(|r| r.card.due <= today).collect();
        v.sort_by_key(|r| r.card.due);
        v.into_iter().map(|r| (r.t, r.i)).collect()
    }

    /// Grades a reviewed item (adds it when first missed).
    fn grade(&mut self, key: (u8, u8), right: bool, today: u16) {
        let fsrs = crate::srs::Fsrs::default();
        let pos = self.review.iter().position(|r| (r.t, r.i) == key);
        match (pos, right) {
            (None, true) => {}
            (None, false) => {
                let mut card = CardState::default();
                crate::srs::answer(&fsrs, &mut card, 0, Grade::Again, today);
                card.due = today;
                self.review.push(Rev { t: key.0, i: key.1, card });
            }
            (Some(p), _) => {
                let card = &mut self.review[p].card;
                crate::srs::answer(&fsrs, card, 0, if right { Grade::Good } else { Grade::Again }, today);
                if !right {
                    card.due = today;
                }
            }
        }
    }
}

/// Grammar items due for review today (for the course menu).
pub fn due_count(topics: &'static [Topic], prefix: &str, ctx: &mut dyn Platform) -> usize {
    let today = ctx.today();
    Progress::load(ctx, prefix, topics).due(today).len()
}

/// For the conversation tutor: titles of finished topics (latest last) and
/// up to 5 recently missed items as "sentence → answer".
pub fn snapshot(topics: &'static [Topic], prefix: &str, ctx: &mut dyn Platform) -> (Vec<&'static str>, Vec<String>) {
    let p = Progress::load(ctx, prefix, topics);
    let done = topics.iter().zip(&p.best).filter(|(_, b)| **b != NOT_DONE).map(|(t, _)| t.title).collect();
    let missed = p.review.iter().rev().take(5).map(|&Rev { t, i, .. }| {
        let it = &topics[t as usize].items[i as usize];
        format!("{} → {}", text::strip_stress(it.prompt), text::strip_stress(it.answer))
    }).collect();
    (done, missed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    List,
    Rule { topic: usize, page: usize },
    /// The drill in [`GrammarApp::drill`].
    Drill,
    Summary { correct: usize, total: usize, review: bool },
    /// Gemini's explanation of a wrong answer (`None` while loading), then
    /// back to the drill.
    /// Request `id`; the text once it arrived.
    Explain(u32, Option<PagedText>),
}

/// A running drill. `set`: (topic, item) pairs; `review`: drilling the
/// Powtórka list.
#[derive(Debug, Clone, Default)]
struct Drill {
    set: Vec<(u8, u8)>,
    pos: usize,
    review: bool,
    state: Answer,
    sel: usize,
    correct: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Answer {
    #[default]
    Open,
    /// Flip card revealed.
    Shown,
    /// Answered; `picked` = option index (choice) or self-grade (flip: 1 = "Znam").
    Done { picked: usize, right: bool },
}

pub struct GrammarApp {
    topics: &'static [Topic],
    /// BCP-47 tag of the course language (for Wyjaśnij).
    lang: &'static str,
    prefix: &'static str,
    title: &'static str,
    progress: Progress,
    menu: ListMenu,
    view: View,
    drill: Drill,
    seed: u32,
    today: u16,
    /// Topic indices from easiest to hardest (by level, then as authored);
    /// saved progress stays indexed by topic.
    order: Vec<usize>,
    /// The library's rows ([`Self::refresh_menu`]).
    rows: Vec<Row>,
}

/// A row of the lesson library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// Powtórka (due review items).
    Review,
    /// "Następna lekcja": the easiest topic not done yet.
    Next(usize),
    Topic(usize),
}

/// CEFR level of a topic, easiest first (checked when the topics are built).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    A1,
    A2,
    B1,
    B2,
}

impl GrammarApp {
    /// Opens straight onto a single drill item for `Dzisiaj`: the most overdue
    /// review item if any, else a random item from a finished or next topic.
    pub fn single_item(
        topics: &'static [Topic],
        lang: &'static str,
        prefix: &'static str,
        title: &'static str,
        ctx: &mut dyn Platform,
        seed: u32,
    ) -> Option<Self> {
        if topics.is_empty() {
            return None;
        }
        let mut app = Self::new(topics, lang, prefix, title, ctx);
        app.seed = seed.max(1);
        let due = app.progress.due(app.today);
        let (pair, review) = if let Some(&first) = due.first() {
            (first, true)
        } else {
            let mut candidates: Vec<(u8, u8)> = Vec::new();
            for &t in &app.order {
                if app.progress.best[t] != NOT_DONE {
                    for i in 0..topics[t].items.len() {
                        candidates.push((t as u8, i as u8));
                    }
                }
            }
            if candidates.is_empty() {
                if let Some(&t) = app.order.first() {
                    for i in 0..topics[t].items.len() {
                        candidates.push((t as u8, i as u8));
                    }
                }
            }
            if candidates.is_empty() {
                return None;
            }
            (candidates[(seed as usize) % candidates.len()], false)
        };
        app.start_drill(alloc::vec![pair], review);
        Some(app)
    }

    pub fn is_summary(&self) -> bool {
        matches!(self.view, View::Summary { .. })
    }

    pub fn is_list(&self) -> bool {
        self.view == View::List
    }
    pub fn new(topics: &'static [Topic], lang: &'static str, prefix: &'static str, title: &'static str, ctx: &mut dyn Platform) -> Self {
        let progress = Progress::load(ctx, prefix, topics);
        let mut app = Self {
            topics,
            lang,
            prefix,
            title,
            progress,
            menu: ListMenu::new(1, 36, true),
            view: View::List,
            drill: Drill::default(),
            seed: ctx.now_unix() as u32 | 1,
            today: ctx.today(),
            order: Vec::new(),
            rows: Vec::new(),
        };
        app.order = (0..topics.len()).collect();
        app.order.sort_by_key(|&t| topics[t].level);
        app.refresh_menu();
        // Preselect "Następna lekcja" (or the first lesson when all are done).
        app.menu.select((app.rows[0] == Row::Review) as usize);
        app
    }

    fn row(&self, i: usize) -> Row {
        self.rows[i]
    }

    /// Powtórka if anything is due, "Następna lekcja" (the easiest topic not
    /// done yet), then every topic.
    fn refresh_menu(&mut self) {
        let review = (!self.progress.due(self.today).is_empty()).then_some(Row::Review);
        let next = self.order.iter().copied().find(|&t| self.progress.best[t] == NOT_DONE).map(Row::Next);
        self.rows = review.into_iter().chain(next).chain(self.order.iter().map(|&t| Row::Topic(t))).collect();
        self.menu.set_len(self.rows.len());
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    fn item(&self, (t, i): (u8, u8)) -> &'static GItem {
        &self.topics[t as usize].items[i as usize]
    }

    /// The current drill item.
    fn current(&self) -> &'static GItem {
        self.item(self.drill.set[self.drill.pos])
    }

    /// Answer options of the current choice item, in their shuffled order.
    fn options(&self) -> Vec<&'static str> {
        let it = self.current();
        let mut v: Vec<&'static str> = core::iter::once(it.answer).chain(it.extra.iter().copied()).collect();
        let r = (self.seed.wrapping_mul(2_654_435_761).wrapping_add(self.drill.pos as u32 * 40_503) >> 7) as usize;
        let n = v.len();
        v.rotate_left(r % n);
        v
    }

    fn n_options(&self) -> usize {
        let it = self.current();
        if it.kind == GKind::Choice { 1 + it.extra.len() } else { 2 }
    }

    fn start_drill(&mut self, set: Vec<(u8, u8)>, review: bool) -> AppAction {
        self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        if set.is_empty() {
            return self.go(View::List);
        }
        self.drill = Drill { set, review, ..Drill::default() };
        self.go(View::Drill)
    }

    fn answer(&mut self, picked: usize, ctx: &mut dyn Platform) -> AppAction {
        let it = self.current();
        let right = match it.kind {
            GKind::Choice => self.options()[picked] == it.answer,
            GKind::Flip => picked == 1,
        };
        let d = &mut self.drill;
        d.state = Answer::Done { picked, right };
        d.correct += right as usize;
        // Lessons add missed items; Powtórka (and misses anywhere) grade them.
        if d.review || !right {
            self.progress.grade(d.set[d.pos], right, self.today);
        }
        self.progress.save(ctx, self.prefix);
        AppAction::REDRAW
    }

    /// Asks the phone to explain the current (wrong) answer.
    fn explain(&mut self, ctx: &mut dyn Platform) -> AppAction {
        let Answer::Done { picked, right: false } = self.drill.state else { return AppAction::None };
        let it = self.current();
        let given = match it.kind {
            GKind::Choice => self.options()[picked],
            GKind::Flip => "nie wiem",
        };
        let correct = String::from(it.answer);
        let topic = self.topics[self.drill.set[self.drill.pos].0 as usize].title;
        let s = text::strip_stress;
        let (topic, sentence, correct, given, reason) = (s(topic), s(it.prompt), s(&correct), s(given), s(it.reason));
        let id = ctx.next_request_id();
        let line = ToPhone::Explain { id, lang: self.lang, topic: &topic, sentence: &sentence, correct: &correct, given: &given, reason: &reason };
        let text = (!ctx.send(line)).then(|| PagedText::line(voice::NO_PHONE));
        self.go(View::Explain(id, text))
    }

    fn next(&mut self, ctx: &mut dyn Platform) -> AppAction {
        let d = &mut self.drill;
        if d.pos + 1 < d.set.len() {
            *d = Drill { set: core::mem::take(&mut d.set), pos: d.pos + 1, review: d.review, correct: d.correct, ..Drill::default() };
            return AppAction::REDRAW;
        }
        let (total, correct, review) = (d.set.len(), d.correct, d.review);
        if !review {
            let b = &mut self.progress.best[d.set[0].0 as usize];
            if *b == NOT_DONE || (correct as u8) > *b {
                *b = correct as u8;
            }
            self.progress.save(ctx, self.prefix);
        }
        self.refresh_menu();
        self.go(View::Summary { correct, total, review })
    }

    fn handle_drill(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        let (kind, state, sel, n) = (self.current().kind, self.drill.state, self.drill.sel, self.n_options());
        let choice = kind == GKind::Choice;
        match (state, *event) {
            (Answer::Done { right: false, .. }, SystemEvent::ButtonPress { button: Button::Boot, .. }) => self.explain(ctx),
            // Choice: the right half of the feedback area (above the options).
            (Answer::Done { right: false, .. }, SystemEvent::TouchTap { x, y })
                if choice && x >= 110 && (y as i32) > HEADER_H as i32 + 14 && (y as i32) < option_rect(0, n).top_left.y - 2 =>
            {
                self.explain(ctx)
            }
            (Answer::Done { right: false, .. }, SystemEvent::TouchTap { x, y }) if !choice && Bar::NORMAL.hit(x, y, 2) == Some(0) => self.explain(ctx),
            (Answer::Done { .. }, _) => self.next(ctx),
            (Answer::Open, SystemEvent::ButtonPress { button: Button::Boot, .. }) if choice => {
                self.drill.sel = (sel + 1) % n;
                AppAction::REDRAW
            }
            (Answer::Open, SystemEvent::ButtonPress { .. }) if choice => self.answer(sel, ctx),
            (Answer::Open, SystemEvent::TouchTap { x, y }) if choice => match option_at(x, y, n) {
                Some(i) => self.answer(i, ctx),
                None => AppAction::None,
            },
            (Answer::Open, _) if kind == GKind::Flip => {
                self.drill.state = Answer::Shown;
                AppAction::REDRAW
            }
            (_, SystemEvent::ButtonPress { button, .. }) => self.answer((button == Button::Power) as usize, ctx),
            (_, SystemEvent::TouchTap { x, y }) => match Bar::NORMAL.hit(x, y, 2) {
                Some(i) => self.answer(i, ctx),
                None => AppAction::None,
            },
            _ => AppAction::None,
        }
    }

    fn render_drill(&self, fb: &mut DisplayBuffer, header: &str) {
        let Drill { ref set, pos, state, sel, .. } = self.drill;
        let it = self.current();
        widgets::header(fb, header);
        let prog = format!("{}/{}", pos + 1, set.len());
        text::draw_line(fb, Face::Small, &prog, Point::new(WIDTH as i32 - text::width(Face::Small, &prog) - 4, HEADER_H as i32 + 2));
        let w = WIDTH as i32 - 2 * MARGIN;
        let done = matches!(state, Answer::Done { .. });
        // The sentence (completed once answered).
        let shown = match (it.kind, state) {
            (GKind::Choice, Answer::Done { .. }) => it.prompt.replacen("___", it.answer, 1),
            _ => String::from(it.prompt),
        };
        let face = text::face_for(&shown, w, 2);
        let mut y = text::draw_wrapped(fb, face, &shown, Point::new(MARGIN, HEADER_H as i32 + 16), w, 3) + 4;
        if let Answer::Done { right, .. } = state {
            let verdict = if right { "Dobrze!" } else { "Źle" };
            text::draw_line(fb, Face::Medium, verdict, Point::new(MARGIN, y));
            if !right && it.kind == GKind::Choice {
                // Small "Wyjaśnij" button next to the verdict.
                let r = explain_rect();
                let r = Rectangle::new(Point::new(r.top_left.x, y - 2), r.size);
                let _ = RoundedRectangle::with_equal_corners(r, Size::new(5, 5)).into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
                text::draw_line(fb, Face::Small, "Wyjaśnij", Point::new(r.top_left.x + 6, y + 1));
            }
            y += text::line_height(Face::Medium);
            text::draw_wrapped(fb, Face::Small, it.reason, Point::new(MARGIN, y), w, 3);
        }
        match it.kind {
            GKind::Choice => {
                let opts = self.options();
                for (i, o) in opts.iter().enumerate() {
                    let r = option_rect(i, opts.len());
                    let (fill, color) = match state {
                        Answer::Done { picked, .. } if *o == it.answer || i == picked => (*o == it.answer, if *o == it.answer { PAPER } else { INK }),
                        _ => (false, INK),
                    };
                    let shape = RoundedRectangle::with_equal_corners(r, Size::new(6, 6));
                    let _ = if fill { shape.into_styled(PrimitiveStyle::with_fill(INK)).draw(fb) } else { shape.into_styled(PrimitiveStyle::with_stroke(INK, if !done && i == sel { 3 } else { 1 })).draw(fb) };
                    let lw = text::width(Face::Body, o);
                    let ly = r.top_left.y + (OPT_H - text::line_height(Face::Body)) / 2;
                    text::draw_line_color(fb, Face::Body, o, Point::new(r.center().x - lw / 2, ly), color);
                    if let Answer::Done { picked, right: false } = state {
                        if i == picked {
                            let _ = Line::new(Point::new(r.center().x - lw / 2, ly + 7), Point::new(r.center().x + lw / 2, ly + 7)).into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
                        }
                    }
                }
            }
            GKind::Flip => match state {
                Answer::Open => Bar::NORMAL.draw(fb, &["Pokaż"]),
                Answer::Shown => {
                    text::draw_wrapped(fb, Face::Medium, it.answer, Point::new(MARGIN, y), w, 2);
                    let y2 = y + 2 * text::line_height(Face::Medium);
                    text::draw_wrapped(fb, Face::Small, it.reason, Point::new(MARGIN, y2), w, 2);
                    Bar::NORMAL.draw(fb, &["Uczę się", "Znam"]);
                }
                Answer::Done { right, .. } => {
                    text::draw_wrapped(fb, Face::Medium, it.answer, Point::new(MARGIN, HEADER_H as i32 + 70), w, 2);
                    Bar::NORMAL.draw(fb, if right { &["Dalej"] } else { &["Wyjaśnij", "Dalej"] });
                }
            },
        }
    }
}

impl App for GrammarApp {
    fn id(&self) -> AppId {
        AppId::Languages
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match self.view {
            View::List => match self.menu.handle(event) {
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Nav(a) => a,
                MenuAction::Select(i) => match self.row(i) {
                    Row::Review => {
                        let set = self.progress.due(self.today).into_iter().take(10).collect();
                        self.start_drill(set, true)
                    }
                    Row::Next(topic) | Row::Topic(topic) => self.go(View::Rule { topic, page: 0 }),
                },
            },
            _ if matches!(event, SystemEvent::Back) => {
                self.refresh_menu();
                self.go(View::List)
            }
            _ if matches!(event, SystemEvent::ButtonPress { long_press: true, .. }) => AppAction::None,
            View::Rule { topic, page } => match *event {
                SystemEvent::TouchTap { y, .. } if (y as i32) < Bar::NORMAL.hit_top() => AppAction::None,
                _ if page + 1 < self.topics[topic].rule.len() => self.go(View::Rule { topic, page: page + 1 }),
                _ => {
                    let set = (0..self.topics[topic].items.len()).map(|i| (topic as u8, i as u8)).collect();
                    self.start_drill(set, false)
                }
            },
            View::Explain(_, ref mut text) => {
                if text.as_mut().is_some_and(PagedText::next) {
                    AppAction::REDRAW
                } else {
                    self.go(View::Drill)
                }
            }
            View::Drill => self.handle_drill(event, ctx),
            View::Summary { .. } => {
                self.refresh_menu();
                self.go(View::List)
            }
        }
    }

    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let (FromPhone::Explanation { id, text }, View::Explain(asked, shown @ None)) = (msg, &mut self.view) else { return None };
        if id != asked {
            return None; // for an earlier question
        }
        *shown = Some(PagedText::new(text));
        Some(RedrawScope::Partial)
    }

    fn coalesce_navigation(&self) -> bool {
        self.view == View::List
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::List => None,
            // Choice answers sit higher than the usual bar.
            View::Drill if self.current().kind == GKind::Choice => Some(option_rect(0, self.n_options()).top_left.y),
            _ => Some(Bar::NORMAL.hit_top()),
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        let header = format!("< {}", self.title);
        match &self.view {
            View::List => {
                self.menu.render_with(fb, "< Gramatyka", "", |i| match self.row(i) {
                    Row::Review => MenuItem { title: format!("Powtórka ({})", self.progress.due(self.today).len()), detail: "błędy, wracają w odstępach".into() },
                    Row::Next(t) => MenuItem { title: "Następna lekcja".into(), detail: format!("{} · {:?}", self.topics[t].title, self.topics[t].level) },
                    Row::Topic(t) => {
                        let (topic, best) = (&self.topics[t], self.progress.best[t]);
                        let detail = if best == NOT_DONE { format!("{:?}", topic.level) } else { format!("{:?}  zrobione {best}/{}", topic.level, topic.items.len()) };
                        MenuItem { title: topic.title.into(), detail }
                    }
                });
            }
            View::Rule { topic, page } => {
                let t = &self.topics[*topic];
                widgets::header(fb, &format!("< {}", t.title));
                let mut y = HEADER_H as i32 + 4;
                for line in t.rule[*page] {
                    text::draw_line(fb, Face::Body, line, Point::new(MARGIN, y));
                    y += text::line_height(Face::Body);
                }
                let last = page + 1 >= t.rule.len();
                Bar::NORMAL.draw(fb, &[if last { "Ćwiczenia" } else { "Dalej" }]);
                if t.rule.len() > 1 {
                    let p = format!("{}/{}", page + 1, t.rule.len());
                    text::draw_line(fb, Face::Small, &p, Point::new(WIDTH as i32 - text::width(Face::Small, &p) - 4, BTN_TOP - 14));
                }
            }
            View::Drill => self.render_drill(fb, &header),
            View::Explain(_, None) => {
                widgets::header(fb, "< Wyjaśnienie");
                widgets::waiting(fb, "Pytam Gemini…");
            }
            View::Explain(_, Some(t)) => t.render(fb, "< Wyjaśnienie", "Wróć"),
            View::Summary { correct, total, review } => {
                widgets::header(fb, &header);
                text::draw_centered(fb, Face::Large, &format!("{correct}/{total}"), 50, WIDTH as i32);
                let msg = match (*correct == *total, *review) {
                    (true, _) => "Świetnie, bez błędów!",
                    (false, false) => "Błędy trafiają do Powtórki.",
                    (false, true) => "Błędne wrócą jutro, dobre później.",
                };
                text::draw_centered(fb, Face::Body, msg, 90, WIDTH as i32);
                Bar::NORMAL.draw(fb, &["Gotowe"]);
            }
        }
    }
}

/// The "Wyjaśnij" button on choice drills, drawn right of the verdict (its
/// y follows the sentence; taps anywhere right of x = 110 above the options count).
fn explain_rect() -> Rectangle {
    Rectangle::new(Point::new(118, 0), Size::new(78, 18))
}

/// Answer buttons: two columns, bottom-aligned.
fn option_rect(i: usize, n: usize) -> Rectangle {
    let rows = n.div_ceil(2) as i32;
    let top = 198 - rows * (OPT_H + 4);
    let half = WIDTH as i32 / 2;
    let (row, col) = (i as i32 / 2, i as i32 % 2);
    Rectangle::new(Point::new(col * half + 3, top + row * (OPT_H + 4)), Size::new(half as u32 - 6, OPT_H as u32))
}

fn option_at(x: u16, y: u16, n: usize) -> Option<usize> {
    (0..n).find(|&i| option_rect(i, n).contains(Point::new(x as i32, y as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    fn press(button: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press: false }
    }

    #[test]
    fn lessons_compile_and_validate() {
        for topics in [GRAMMAR_RU, GRAMMAR_DE, GRAMMAR_IT] {
            assert!(!topics.is_empty());
            for t in topics {
                assert!(!t.rule.is_empty() && !t.items.is_empty(), "{}", t.title);
                for it in t.items {
                    match it.kind {
                        GKind::Choice => assert!(it.prompt.contains("___") && !it.extra.is_empty(), "{}", it.prompt),
                        GKind::Flip => {}
                    }
                }
            }
        }
    }

    #[test]
    fn lesson_flow_and_review() {
        let mut p = MemoryPlatform::default();
        let mut g = GrammarApp::new(GRAMMAR_RU, "ru-RU", "", "Russian", &mut p);
        g.render(&mut DisplayBuffer::new());
        g.handle_event(&press(Button::Power), &mut p); // topic 1 → rule
        assert!(matches!(g.view, View::Rule { topic: 0, page: 0 }));
        while matches!(g.view, View::Rule { .. }) {
            g.render(&mut DisplayBuffer::new());
            g.handle_event(&press(Button::Power), &mut p);
        }
        let n = GRAMMAR_RU[0].items.len();
        // Answer everything with PWR (first/"Dobrze"/"Znam"), revealing flips.
        for _ in 0..n * 3 {
            if !matches!(g.view, View::Drill) {
                break;
            }
            g.render(&mut DisplayBuffer::new());
            g.handle_event(&press(Button::Power), &mut p);
        }
        let View::Summary { total, correct, .. } = g.view else { panic!("{:?}", g.view) };
        assert_eq!(total, n);
        g.render(&mut DisplayBuffer::new());
        g.handle_event(&press(Button::Power), &mut p);
        assert_eq!(g.view, View::List);
        // Wrong answers went to Powtórka, saved.
        assert_eq!(g.progress.review.len(), n - correct);
        assert_eq!(g.progress.due(g.today).len(), n - correct);
        let again = GrammarApp::new(GRAMMAR_RU, "ru-RU", "", "Russian", &mut p);
        assert_eq!(again.progress.due(g.today), g.progress.due(g.today));
        assert_eq!(due_count(GRAMMAR_RU, "", &mut p), n - correct);
        // A right answer in Powtórka schedules the item days ahead.
        if let Some(&key) = g.progress.due(g.today).first() {
            g.progress.grade(key, true, g.today);
            assert!(!g.progress.due(g.today).contains(&key));
            assert!(g.progress.due(g.today + 30).contains(&key));
        }
        assert_eq!(again.progress.best[0] as usize, correct);
        assert_eq!(g.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn explain_wrong_answer() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut g = GrammarApp::new(GRAMMAR_RU, "ru-RU", "", "Russian", &mut p);
        let set: Vec<(u8, u8)> = (0..GRAMMAR_RU[0].items.len() as u8).map(|i| (0, i)).collect();
        g.start_drill(set, false);
        // Pick a wrong option for item 0 (a choice item).
        let opts = g.options();
        let wrong = opts.iter().position(|o| *o != GRAMMAR_RU[0].items[0].answer).unwrap();
        g.answer(wrong, &mut p);
        g.handle_event(&press(Button::Boot), &mut p); // Wyjaśnij
        let gx = p.chat_out.as_ref().unwrap()[0].clone();
        let id: u32 = gx.split('\t').nth(1).unwrap().parse().unwrap();
        assert!(gx.starts_with(&alloc::format!("GX\t{id}\tru-RU\t")), "{gx}");
        assert_eq!(g.view, View::Explain(id, None));
        g.render(&mut DisplayBuffer::new());
        let explanation = |id| FromPhone::Explanation { id, text: "Biernik, bo czytam co?\u{1F}\u{1F}Np. Я читаю книгу.".into() };
        assert_eq!(g.phone(&explanation(id - 1), &mut p), None, "for an earlier question");
        assert_eq!(g.phone(&explanation(id), &mut p), Some(RedrawScope::Partial));
        assert_eq!(g.phone(&explanation(id), &mut p), None, "already shown");
        g.render(&mut DisplayBuffer::new());
        g.handle_event(&press(Button::Power), &mut p); // back to the drill
        assert_eq!(g.view, View::Drill);
        assert!(matches!(g.drill.state, Answer::Done { right: false, .. }));
    }

    #[test]
    fn library_easiest_first_with_next_lesson() {
        let mut p = MemoryPlatform::default();
        let g = GrammarApp::new(GRAMMAR_RU, "ru-RU", "", "Русский", &mut p);
        let levels: Vec<Level> = g.order.iter().map(|&t| GRAMMAR_RU[t].level).collect();
        assert!(levels.windows(2).all(|w| w[0] <= w[1]), "A1 → A2 → B1");
        assert_eq!(g.row(0), Row::Next(g.order[0]));
        assert_eq!(g.row(1), Row::Topic(g.order[0]));
        assert_eq!(g.menu.selected(), 0, "Następna lekcja preselected");
        g.render(&mut DisplayBuffer::new());
    }

    #[test]
    fn saved_reviews_out_of_range_are_dropped() {
        let mut p = MemoryPlatform::default();
        // best: 1 topic done; reviews: (0, 250) = item past the end, (99, 0) = no such topic, (0, 1) valid.
        let mut w = Writer::new();
        w.u8(1).u8(5);
        for (t, i) in [(0u8, 250u8), (99, 0), (0, 1)] {
            w.u8(t).u8(i).bytes(&CardState::default().to_bytes());
        }
        p.save("rugram2", &w.finish());
        let prog = Progress::load(&mut p, "ru", GRAMMAR_RU);
        assert_eq!(prog.review.len(), 1);
        let (_, missed) = snapshot(GRAMMAR_RU, "ru", &mut p); // used to index past the end
        assert_eq!(missed.len(), 1);
    }

    #[test]
    fn reads_progress_saved_before_review_schedules() {
        // "gram": topic count, best scores, then plain (topic, item) pairs.
        let mut p = MemoryPlatform::default();
        p.save("gram", &[2, 7, NOT_DONE, 0, 1]);
        let prog = Progress::load(&mut p, "", GRAMMAR_RU);
        assert_eq!(&prog.best[..2], [7, NOT_DONE]);
        assert_eq!(prog.best.len(), GRAMMAR_RU.len());
        assert_eq!(prog.review, [Rev { t: 0, i: 1, card: CardState::default() }]);
        // Saved again in the current format, it reads back the same.
        prog.save(&mut p, "");
        assert_eq!(Progress::load(&mut p, "", GRAMMAR_RU).review, prog.review);
    }
}