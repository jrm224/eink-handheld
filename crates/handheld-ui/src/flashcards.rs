//! Flashcard course for one [`Language`] (PRD §9, generalised): frequency-
//! ordered cards scheduled by FSRS. Used for Russian, German and Italian.
//!
//! Front: headword + example sentence, `[Pokaż] [Znam]`.
//!   Pokaż (show) reveals the back; Znam ("I know it") grades Easy unseen.
//! Back: + Polish gloss, translated example, note, `[Uczę się] [Znam]`.
//!   Uczę się ("still learning") = Again, Znam ("known") = Good.
//! Left actions: BOOT click / left button. Right: PWR click / right button.
//! Tapping the header (or any key on the summary screen) leaves the course.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use embedded_graphics::mono_font::{ascii::FONT_6X10, ascii::FONT_9X15, MonoTextStyle};
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::proto::{FromPhone, PracticeLine, Verdict, VoicePurpose};
use crate::voice::{self, RecordingAction, Voice};
use crate::blob::{Reader, Writer};
use crate::deck::{Card, Front, Language};
use crate::display::{DisplayBuffer, HEIGHT, WIDTH};
use crate::input::Button;
use crate::srs::{self, CardState, DayStats, Fsrs, Grade, Outcome, Settings, CARD_STATE_BYTES};
use crate::text::{self, Face};
use crate::widgets::{self, Bar, HEADER_H, HEADER_RIGHT_X, INK, PAPER};

const CHUNK: u16 = 100;
const CHUNK_BYTES: usize = CHUNK as usize * CARD_STATE_BYTES;
const META_VERSION: u8 = 1;
/// Meta blob: version, 0, then day, new cards and reviews as u16.
const META_BYTES: usize = 8;

/// Which cards of `lang` have been seen at least once, read straight from
/// its saved chunks (phase byte 0 = new) without loading the whole course.
fn seen(lang: &Language, ctx: &mut dyn Platform) -> Vec<bool> {
    let (mut loaded, mut buf) = (u16::MAX, vec![0u8; CHUNK_BYTES]);
    lang.deck
        .iter()
        .map(|card| {
            if card.rank / CHUNK != loaded {
                loaded = card.rank / CHUNK;
                if ctx.load(&chunk_key(lang.key_prefix, loaded), &mut buf).is_none() {
                    buf.fill(0);
                }
            }
            buf[(card.rank % CHUNK) as usize * CARD_STATE_BYTES] != 0
        })
        .collect()
}

/// Storage key of a chunk of [`CHUNK`] card states.
fn chunk_key(prefix: &str, chunk: u16) -> alloc::string::String {
    format!("{prefix}c{chunk}")
}

const BTN_TOP: i32 = Bar::BIG.top;
const MARGIN: i32 = 6;
const TEXT_W: i32 = WIDTH as i32 - 2 * MARGIN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Front,
    Back,
    /// Sentence cards: the answer being said aloud (BOOT hold on the front).
    Recording,
    /// Waiting for the phone's verdict on the recording.
    Checking,
    /// The verdict ([`FlashcardApp::checked`]); leaving it grades the card.
    Checked,
    /// Bingo decks: one word from the back's list, with hooks + definition.
    Detail(u8),
    Done,
}

/// Bingo card back: rows start here, one per word.
const BINGO_TOP: i32 = HEADER_H as i32 + 18;
const BINGO_ROW_H: i32 = 23;

/// One word of a bingo card (`note` = "WORD|front hooks|back hooks|definition"
/// entries joined by '^', see tools/deck/build_scrabble.py).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BingoWord<'a> {
    word: &'a str,
    pre: &'a str,
    suf: &'a str,
    gloss: &'a str,
}

fn bingo_words(card: &Card) -> impl Iterator<Item = BingoWord<'static>> {
    card.note.split('^').filter(|e| !e.is_empty()).map(|e| {
        let mut f = e.splitn(4, '|');
        BingoWord {
            word: f.next().unwrap_or(""),
            pre: f.next().unwrap_or(""),
            suf: f.next().unwrap_or(""),
            gloss: f.next().unwrap_or(""),
        }
    })
}

/// "[UWZ]WORD[Ą]", brackets only where hooks exist. Hooks are shortened
/// (with '…') until the row fits `max_w` in `face`.
fn bingo_row(w: &BingoWord, face: Face, max_w: i32) -> alloc::string::String {
    let fmt = |pre: &str, suf: &str, cut_pre: bool, cut_suf: bool| {
        let mut s = alloc::string::String::new();
        if !pre.is_empty() {
            s.push('[');
            s.push_str(pre);
            if cut_pre {
                s.push('…');
            }
            s.push(']');
        }
        s.push_str(w.word);
        if !suf.is_empty() {
            s.push('[');
            s.push_str(suf);
            if cut_suf {
                s.push('…');
            }
            s.push(']');
        }
        s
    };
    let (mut pre, mut suf) = (w.pre, w.suf);
    loop {
        let s = fmt(pre, suf, pre.len() < w.pre.len(), suf.len() < w.suf.len());
        if text::width(face, &s) <= max_w || (pre.is_empty() && suf.is_empty()) {
            return s;
        }
        // Drop one letter from the longer hook list.
        let longer = if pre.chars().count() >= suf.chars().count() { &mut pre } else { &mut suf };
        let cut = longer.char_indices().last().map_or(0, |(i, _)| i);
        *longer = &longer[..cut];
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct SessionStats {
    answered: u16,
    new_cards: u16,
    again: u16,
}

/// Progress counts for the course menus.
pub struct Stats {
    pub due: usize,
    pub learned: usize,
    pub total: usize,
    /// Cards graded today.
    pub today: u16,
}

/// Loads `lang`'s saved progress and counts it.
pub fn stats(lang: &'static Language, ctx: &mut dyn Platform) -> Stats {
    let mut app = FlashcardApp::new(lang);
    let (due, learned, total) = app.summary(ctx);
    Stats { due, learned, total, today: app.done_today() }
}

pub struct FlashcardApp {
    lang: &'static Language,
    deck: &'static [Card],
    fsrs: Fsrs,
    settings: Settings,
    cards: Vec<CardState>,
    chunks: BTreeMap<u16, Vec<u8>>,
    day: DayStats,
    today: u16,
    queue: VecDeque<u16>,
    current: Option<u16>,
    view: View,
    session: SessionStats,
    clock_ok: bool,
    /// Sentence cards whose word isn't learned yet (empty for other decks).
    locked: Vec<bool>,
    voice: Voice,
    /// The phone's verdict on the spoken answer: (verdict, what it heard, note).
    checked: Option<(Verdict, String, String)>,
    /// Why the last spoken answer couldn't be checked (shown on the front).
    notice: String,
}

impl FlashcardApp {
    pub fn new(lang: &'static Language) -> Self {
        let deck = lang.deck;
        Self {
            lang,
            deck,
            fsrs: Fsrs::default(),
            settings: Settings::default(),
            cards: vec![CardState::default(); deck.len()],
            chunks: BTreeMap::new(),
            day: DayStats::default(),
            today: 0,
            queue: VecDeque::new(),
            current: None,
            view: View::Done,
            session: SessionStats::default(),
            clock_ok: true,
            locked: Vec::new(),
            voice: Voice::default(),
            checked: None,
            notice: String::new(),
        }
    }

    /// Shows deck card `idx` (front or back) without touching progress.
    /// Used by the host preview tool.
    pub fn preview_card(&mut self, idx: u16, back: bool) {
        self.current = Some(idx);
        self.view = if back { View::Back } else { View::Front };
    }

    /// Cards graded in this session (used by `Dzisiaj` to detect completion).
    pub fn answered(&self) -> u16 {
        self.session.answered
    }

    /// True when no cards are left to study.
    pub fn is_done(&self) -> bool {
        self.view == View::Done
    }

    /// True when this flashcard session is a `Zdania` (PL -> target sentence) deck.
    pub fn is_sentence(&self) -> bool {
        matches!(self.lang.front, Front::Sentence { .. })
    }

    fn meta_key(&self) -> alloc::string::String {
        format!("{}meta", self.lang.key_prefix)
    }

    /// Back one level: card back (or bingo list) -> front; front -> leave.
    fn back(&mut self) -> AppAction {
        match self.view {
            View::Back => {
                self.view = View::Front;
                AppAction::REDRAW
            }
            View::Detail(_) => {
                self.view = View::Back;
                AppAction::REDRAW
            }
            View::Front | View::Done => AppAction::SwitchApp(AppId::Launcher),
            // Handled in `handle_event` before this.
            View::Recording | View::Checking | View::Checked => AppAction::None,
        }
    }

    /// Deletes all saved progress for this language.
    pub fn reset(&mut self, ctx: &mut dyn Platform) {
        let max_chunk = self.deck.iter().map(|c| c.rank / CHUNK).max().unwrap_or(0);
        for chunk in 0..=max_chunk {
            ctx.remove(&chunk_key(self.lang.key_prefix, chunk));
        }
        ctx.remove(&self.meta_key());
        self.cards.iter_mut().for_each(|c| *c = CardState::default());
        self.chunks.clear();
        self.day = DayStats::default();
    }

    /// Loads saved progress and returns (due reviews today, learned, total)
    /// without starting a session. Used by the language menu.
    pub fn summary(&mut self, ctx: &mut dyn Platform) -> (usize, usize, usize) {
        self.today = ctx.today();
        self.load(ctx);
        let due = self.due_on(self.today);
        let learned = self.cards.iter().filter(|c| c.phase != srs::Phase::New).count();
        (due, learned, self.deck.len() - self.locked.iter().filter(|&&l| l).count())
    }

    /// Words for the conversation tutor: (well known: review interval ≥ 3
    /// weeks, being learned), most frequent first, without stress marks.
    pub fn vocab_snapshot(&mut self, ctx: &mut dyn Platform, max_known: usize, max_learning: usize) -> (Vec<alloc::string::String>, Vec<alloc::string::String>) {
        self.today = ctx.today();
        self.load(ctx);
        let word = |i: usize| text::strip_stress(self.deck[i].headword);
        let (mut known, mut learning) = (Vec::new(), Vec::new());
        for (i, c) in self.cards.iter().enumerate() {
            match c.phase {
                srs::Phase::New => {}
                srs::Phase::Review if c.stability >= 21.0 => {
                    if known.len() < max_known {
                        known.push(word(i));
                    }
                }
                _ => {
                    if learning.len() < max_learning {
                        learning.push(word(i));
                    }
                }
            }
        }
        (known, learning)
    }

    /// Number of cards graded today (`new_seen + reviews`).
    pub fn done_today(&self) -> u16 {
        if self.day.day == self.today {
            self.day.new_seen.saturating_add(self.day.reviews)
        } else {
            0
        }
    }

    fn load(&mut self, ctx: &mut dyn Platform) {
        self.locked = match self.lang.front {
            Front::Sentence { words } => seen(words, ctx).into_iter().map(|seen| !seen).collect(),
            _ => Vec::new(),
        };
        self.chunks.clear();
        let prefix = self.lang.key_prefix;
        for (i, card) in self.deck.iter().enumerate() {
            let chunk = card.rank / CHUNK;
            let buf = self.chunks.entry(chunk).or_insert_with(|| {
                let mut b = vec![0u8; CHUNK_BYTES];
                if ctx.load(&chunk_key(prefix, chunk), &mut b).is_none() {
                    b.fill(0);
                }
                b
            });
            let off = (card.rank % CHUNK) as usize * CARD_STATE_BYTES;
            self.cards[i] = CardState::from_bytes(buf[off..off + CARD_STATE_BYTES].try_into().unwrap());
        }
        let meta = ctx.load_vec(&self.meta_key(), META_BYTES).filter(|m| m.len() == META_BYTES);
        self.day = meta
            .and_then(|m| {
                let mut r = Reader::new(&m);
                r.version(META_VERSION)?;
                r.u8()?;
                Some(DayStats { day: r.u16()?, new_seen: r.u16()?, reviews: r.u16()? })
            })
            .unwrap_or_default();
    }

    fn save_card(&mut self, idx: u16, ctx: &mut dyn Platform) {
        let card = &self.deck[idx as usize];
        let chunk = card.rank / CHUNK;
        let off = (card.rank % CHUNK) as usize * CARD_STATE_BYTES;
        let bytes = self.cards[idx as usize].to_bytes();
        if let Some(buf) = self.chunks.get_mut(&chunk) {
            buf[off..off + CARD_STATE_BYTES].copy_from_slice(&bytes);
            ctx.save(&chunk_key(self.lang.key_prefix, chunk), buf);
        }
        let d = &self.day;
        ctx.save(&self.meta_key(), &Writer::new().u8(META_VERSION).u8(0).u16(d.day).u16(d.new_seen).u16(d.reviews).finish());
    }

    fn next_card(&mut self) {
        self.notice.clear();
        self.current = self.queue.pop_front();
        self.view = if self.current.is_some() { View::Front } else { View::Done };
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    /// Sentence cards: records the answer for the phone to check.
    fn record(&mut self, ctx: &mut dyn Platform) -> AppAction {
        let Some(i) = self.current else { return AppAction::None };
        let card = &self.deck[i as usize];
        let purpose = VoicePurpose::Check { lang: self.lang.tts, expected: card.ru, pl: card.pl_ex };
        self.notice = match self.voice.start(purpose, ctx) {
            Some(_) => String::new(),
            None => voice::NO_PHONE.into(),
        };
        if self.notice.is_empty() {
            self.view = View::Recording;
        }
        AppAction::REDRAW
    }

    fn grade(&mut self, grade: Grade, ctx: &mut dyn Platform) {
        let Some(idx) = self.current else { return };
        let was_new = self.cards[idx as usize].phase == srs::Phase::New;
        let outcome = self.apply(idx, grade, ctx);
        if was_new {
            self.session.new_cards += 1;
        }
        self.session.answered += 1;
        if outcome == Outcome::Relearn {
            self.session.again += 1;
            let pos = self.settings.relearn_gap.min(self.queue.len());
            self.queue.insert(pos, idx);
        }
        self.next_card();
    }

    /// Grades card `idx`, counts it for today and saves it.
    fn apply(&mut self, idx: u16, grade: Grade, ctx: &mut dyn Platform) -> Outcome {
        if self.day.day != self.today {
            self.day = DayStats { day: self.today, ..Default::default() };
        }
        let c = &mut self.cards[idx as usize];
        if c.phase == srs::Phase::New {
            self.day.new_seen += 1;
        } else {
            self.day.reviews += 1;
        }
        let outcome = srs::answer(&self.fsrs, c, idx, grade, self.today);
        self.save_card(idx, ctx);
        outcome
    }

    // --- Spoken practice (Powiedz to) ---------------------------------------

    /// Loads progress; the deck indices of cards already seen, for spoken
    /// practice.
    pub fn practice_pool(&mut self, ctx: &mut dyn Platform) -> Vec<u16> {
        self.today = ctx.today();
        self.load(ctx);
        (0..self.cards.len() as u16).filter(|&i| self.cards[i as usize].phase != srs::Phase::New).collect()
    }

    pub fn deck_card(&self, idx: u16) -> &'static Card {
        &self.deck[idx as usize]
    }

    /// Card `idx` is due today (or still being learned).
    pub fn is_due(&self, idx: u16) -> bool {
        let c = &self.cards[idx as usize];
        c.phase == srs::Phase::Learning || (c.phase == srs::Phase::Review && c.due <= self.today)
    }

    /// Grades card `idx` from a spoken answer (after [`Self::practice_pool`]):
    /// producing a word is harder than recognising it, so a miss always
    /// counts (Again), while a hit only counts when the card is due (Good),
    /// so practice doesn't push intervals out early.
    pub fn grade_spoken(&mut self, idx: u16, hit: bool, ctx: &mut dyn Platform) {
        if !hit {
            self.apply(idx, Grade::Again, ctx);
        } else if self.is_due(idx) {
            self.apply(idx, Grade::Good, ctx);
        }
    }

    fn due_on(&self, day: u16) -> usize {
        self.cards
            .iter()
            .filter(|c| matches!(c.phase, srs::Phase::Review if c.due <= day) || c.phase == srs::Phase::Learning)
            .count()
    }

    /// Left action: Pokaż on the front, Uczę się on the back.
    fn left(&mut self, ctx: &mut dyn Platform) -> AppAction {
        match self.view {
            View::Front => self.view = View::Back,
            View::Back => self.grade(Grade::Again, ctx),
            View::Detail(_) => self.view = View::Back,
            View::Done => return AppAction::SwitchApp(AppId::Launcher),
            View::Recording | View::Checking | View::Checked => return AppAction::None,
        }
        AppAction::REDRAW
    }

    /// Right action: Znam (Easy on the front, Good on the back).
    fn right(&mut self, ctx: &mut dyn Platform) -> AppAction {
        match self.view {
            View::Front => self.grade(Grade::Easy, ctx),
            View::Back => self.grade(Grade::Good, ctx),
            View::Detail(_) => self.view = View::Back,
            View::Done => return AppAction::SwitchApp(AppId::Launcher),
            View::Recording | View::Checking | View::Checked => return AppAction::None,
        }
        AppAction::REDRAW
    }

    fn render_header(&self, fb: &mut DisplayBuffer) {
        let title = format!("< {}{}", self.lang.title, if self.clock_ok { "" } else { " (!)" });
        widgets::header(fb, &title);
        if self.view != View::Done {
            let s = format!("{}", self.done_today());
            let title_end = 7 + text::width(Face::Medium, &title);
            let font = if title_end + 4 + s.len() as i32 * 9 <= HEADER_RIGHT_X { &FONT_9X15 } else { &FONT_6X10 };
            let style = TextStyleBuilder::new().alignment(Alignment::Right).baseline(Baseline::Middle).build();
            let _ = Text::with_text_style(
                &s,
                Point::new(HEADER_RIGHT_X, (HEADER_H / 2) as i32),
                MonoTextStyle::new(font, PAPER),
                style,
            )
            .draw(fb);
        }
    }

    fn render_meta_line(&self, fb: &mut DisplayBuffer, card: &Card) {
        let y = HEADER_H as i32 + 3;
        if matches!(self.lang.front, Front::Sentence { .. }) {
            let prompt = format!("Powiedz {}", self.lang.adverb);
            text::draw_line(fb, Face::Small, &prompt, Point::new(MARGIN, y));
        } else {
            text::draw_line(fb, Face::Small, card.pos, Point::new(MARGIN, y));
        }
        let rank = format!("#{}", card.rank);
        let w = text::width(Face::Small, &rank);
        text::draw_line(fb, Face::Small, &rank, Point::new(WIDTH as i32 - MARGIN - w, y));
    }

    fn headword_face(card: &Card, faces: &[Face]) -> Face {
        *faces
            .iter()
            .find(|&&f| text::width(f, card.headword) <= TEXT_W)
            .unwrap_or(faces.last().unwrap())
    }

    fn render_front(&self, fb: &mut DisplayBuffer, card: &Card) {
        self.render_meta_line(fb, card);
        if matches!(self.lang.front, Front::Rack) {
            // Only the rack: finding the word(s) is the exercise.
            let face = if text::width(Face::Huge, card.ru) <= TEXT_W { Face::Huge } else { Face::Large };
            text::draw_centered(fb, face, card.ru, 64, WIDTH as i32);
            text::draw_centered(fb, Face::Body, "Ułóż bingo z tych liter", 116, WIDTH as i32);
            Bar::BIG.draw(fb, &["Pokaż", "Znam"]);
            return;
        }
        if let Front::Sentence { .. } = self.lang.front {
            // The Polish sentence; saying it in the course language is the exercise.
            let face = text::face_for(card.pl_ex, TEXT_W, 4);
            text::draw_wrapped(fb, face, card.pl_ex, Point::new(MARGIN, 44), TEXT_W, 4);
            let hint = if self.notice.is_empty() { "Przytrzymaj BOOT i mów" } else { self.notice.as_str() };
            text::draw_wrapped(fb, Face::Small, hint, Point::new(MARGIN, BTN_TOP - 30), TEXT_W, 2);
            Bar::BIG.draw(fb, &["Pokaż", "Znam"]);
            return;
        }
        let face = Self::headword_face(card, &[Face::Huge, Face::Large, Face::Medium]);
        text::draw_centered(fb, face, card.headword, 52, WIDTH as i32);
        let lines = ((BTN_TOP - 4 - 96) / text::line_height(Face::Body)) as usize;
        text::draw_wrapped(fb, Face::Body, card.ru, Point::new(MARGIN, 96), TEXT_W, lines);
        Bar::BIG.draw(fb, &["Pokaż", "Znam"]);
    }

    fn render_back(&self, fb: &mut DisplayBuffer, card: &Card) {
        self.render_meta_line(fb, card);
        if matches!(self.lang.front, Front::Rack) {
            self.render_bingo_list(fb, card);
            Bar::BIG.draw(fb, &["Uczę się", "Znam"]);
            return;
        }
        if let Front::Sentence { .. } = self.lang.front {
            // The answer (faux-bold), the Polish again, then the word as a hint.
            let face = text::face_for(card.ru, TEXT_W - 1, 3);
            text::draw_wrapped(fb, face, card.ru, Point::new(MARGIN, 40), TEXT_W - 1, 3);
            let mut y = text::draw_wrapped(fb, face, card.ru, Point::new(MARGIN + 1, 40), TEXT_W - 1, 3) + 2;
            let _ = Line::new(Point::new(MARGIN, y), Point::new(WIDTH as i32 - MARGIN, y))
                .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                .draw(fb);
            y = text::draw_wrapped(fb, Face::Body, card.pl_ex, Point::new(MARGIN, y + 3), TEXT_W, 2);
            let word = format!("{} – {}", card.headword, card.pl);
            text::draw_wrapped(fb, Face::Small, &word, Point::new(MARGIN, y + 1), TEXT_W, 2);
            Bar::BIG.draw(fb, &["Uczę się", "Znam"]);
            return;
        }
        let face = Self::headword_face(card, &[Face::Large, Face::Medium]);
        text::draw_line(fb, face, card.headword, Point::new(MARGIN, 42));
        // Gloss in faux-bold (drawn twice, 1 px apart). Long glosses drop to
        // the body font and wrap onto a second line.
        let gy = 42 + text::line_height(face);
        let gface = if text::width(Face::Medium, card.pl) < TEXT_W { Face::Medium } else { Face::Body };
        text::draw_wrapped(fb, gface, card.pl, Point::new(MARGIN, gy), TEXT_W - 1, 2);
        let mut y = text::draw_wrapped(fb, gface, card.pl, Point::new(MARGIN + 1, gy), TEXT_W - 1, 2) + 2;
        let _ = Line::new(Point::new(MARGIN, y), Point::new(WIDTH as i32 - MARGIN, y))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        y += 3;
        let budget = |y: i32, face: Face| ((BTN_TOP - 2 - y) / text::line_height(face)).max(0) as usize;
        y = text::draw_wrapped(fb, Face::Body, card.ru, Point::new(MARGIN, y), TEXT_W, budget(y, Face::Body).min(2));
        y = text::draw_wrapped(fb, Face::Body, card.pl_ex, Point::new(MARGIN, y), TEXT_W, budget(y, Face::Body).min(2));
        if !card.note.is_empty() {
            let n = budget(y, Face::Small).min(2);
            if n > 0 {
                text::draw_wrapped(fb, Face::Small, card.note, Point::new(MARGIN, y + 1), TEXT_W, n);
            }
        }
        Bar::BIG.draw(fb, &["Uczę się", "Znam"]);
    }

    /// The verdict on a spoken sentence, then the answer.
    fn render_checked(&self, fb: &mut DisplayBuffer, card: &Card) {
        let Some((verdict, heard, note)) = &self.checked else { return };
        let (title, button) = match verdict {
            Verdict::Good => ("Dobrze!", "Zaliczone"),
            Verdict::Close => ("Prawie – zaliczone", "Zaliczone"),
            Verdict::Wrong => ("Jeszcze nie", "Powtórzę"),
        };
        text::draw_line(fb, Face::Medium, title, Point::new(MARGIN, HEADER_H as i32 + 3));
        let small = text::line_height(Face::Small);
        let room = |y: i32| ((Bar::NORMAL.top - 2 - y) / small).max(0) as usize;
        let mut y = HEADER_H as i32 + 5 + text::line_height(Face::Medium);
        if !heard.is_empty() {
            y = text::draw_wrapped(fb, Face::Small, &format!("Ty: {heard}"), Point::new(MARGIN, y), TEXT_W, 2) + 2;
        }
        // The deck's sentence (with stress marks), in faux-bold.
        text::draw_wrapped(fb, Face::Body, card.ru, Point::new(MARGIN, y), TEXT_W - 1, 3);
        y = text::draw_wrapped(fb, Face::Body, card.ru, Point::new(MARGIN + 1, y), TEXT_W - 1, 3) + 2;
        if !note.is_empty() && room(y) > 0 {
            text::draw_wrapped(fb, Face::Small, note, Point::new(MARGIN, y), TEXT_W, room(y).min(3));
        }
        Bar::NORMAL.draw(fb, &[button]);
    }

    /// Bingo back: every bingo from the rack, one tappable row each.
    fn render_bingo_list(&self, fb: &mut DisplayBuffer, card: &Card) {
        for (i, w) in bingo_words(card).enumerate() {
            let y = BINGO_TOP + i as i32 * BINGO_ROW_H;
            if y + BINGO_ROW_H > BTN_TOP {
                break;
            }
            let face = if text::width(Face::Medium, &bingo_row(&w, Face::Medium, i32::MAX)) <= TEXT_W {
                Face::Medium
            } else {
                Face::Body
            };
            let row = bingo_row(&w, face, TEXT_W);
            let ty = y + (BINGO_ROW_H - text::line_height(face)) / 2;
            text::draw_line(fb, face, &row, Point::new(MARGIN, ty));
            if i > 0 {
                let _ = Line::new(Point::new(MARGIN, y), Point::new(WIDTH as i32 - MARGIN, y))
                    .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                    .draw(fb);
            }
        }
    }

    /// One bingo: the word, all its hooks, and its definition.
    fn render_bingo_detail(&self, fb: &mut DisplayBuffer, card: &Card, idx: u8) {
        let Some(w) = bingo_words(card).nth(idx as usize) else { return };
        let mut y = HEADER_H as i32 + 6;
        text::draw_centered(fb, Face::Large, w.word, y, WIDTH as i32);
        y += text::line_height(Face::Large) + 4;
        for (label, hooks) in [("z przodu: ", w.pre), ("z tyłu: ", w.suf)] {
            if hooks.is_empty() {
                continue;
            }
            let line = format!("{label}{hooks}");
            y = text::draw_wrapped(fb, Face::Body, &line, Point::new(MARGIN, y), TEXT_W, 2);
        }
        y += 2;
        let _ = Line::new(Point::new(MARGIN, y), Point::new(WIDTH as i32 - MARGIN, y))
            .into_styled(PrimitiveStyle::with_stroke(INK, 1))
            .draw(fb);
        y += 4;
        let lines = ((HEIGHT as i32 - 2 - y) / text::line_height(Face::Body)).max(0) as usize;
        text::draw_wrapped(fb, Face::Body, w.gloss, Point::new(MARGIN, y), TEXT_W, lines);
    }

    fn render_done(&self, fb: &mut DisplayBuffer) {
        text::draw_centered(fb, Face::Large, "Na dziś koniec!", 40, WIDTH as i32);
        let learned = self.cards.iter().filter(|c| c.phase != srs::Phase::New).count();
        let lines = [
            format!("Odpowiedzi: {}", self.session.answered),
            format!("Nowe słowa: {}", self.session.new_cards),
            format!("Uczę się: {}", self.session.again),
            format!("Jutro: {} kart", self.due_on(self.today + 1)),
            format!("Poznane: {}/{}", learned, self.deck.len()),
        ];
        if !self.clock_ok {
            text::draw_centered(fb, Face::Small, "(!) Zegar niepewny - daty mogą", 136, WIDTH as i32);
            text::draw_centered(fb, Face::Small, "być przesunięte. Podłącz baterię.", 149, WIDTH as i32);
        }
        let mut y = 74;
        for l in &lines {
            text::draw_line(fb, Face::Body, l, Point::new(24, y));
            y += text::line_height(Face::Body) + 1;
        }
        widgets::button(fb, Rectangle::new(Point::new(50, BTN_TOP), Size::new(100, Bar::BIG.h)));
        text::draw_centered(fb, Face::Medium, "Wróć", BTN_TOP + 8, WIDTH as i32);
    }
}

impl App for FlashcardApp {
    fn id(&self) -> AppId {
        AppId::Languages
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::Front | View::Back => Some(Bar::BIG.hit_top()),
            View::Recording | View::Checked => Some(Bar::NORMAL.hit_top()),
            _ => None,
        }
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
    }

    /// The verdict on a spoken sentence (`PA` / `PE` for the latest recording).
    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Practice(line) = msg else { return None };
        if self.view != View::Checking {
            return None;
        }
        match line {
            PracticeLine::Answer { id, verdict, heard, note, .. } if self.voice.is(*id) => {
                self.checked = Some((*verdict, heard.clone(), note.clone()));
                self.view = View::Checked;
            }
            PracticeLine::Error { id, message } if self.voice.is(*id) => {
                self.notice = message.clone();
                self.view = View::Front;
            }
            _ => return None,
        }
        Some(RedrawScope::Partial)
    }

    /// The bingo word list is fully tappable (no unmarked back zone on the
    /// left); Back is the header there (PWR double-click: launcher).
    fn back_zone(&self) -> bool {
        !(matches!(self.lang.front, Front::Rack) && self.view == View::Back)
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.today = ctx.today();
        self.clock_ok = ctx.clock_trusted();
        self.load(ctx);
        self.session = SessionStats::default();
        self.queue = srs::build_queue(&self.fsrs, &self.settings, &self.cards, self.today, &self.day);
        let locked = &self.locked;
        self.queue.retain(|&i| !locked.get(i as usize).copied().unwrap_or(false));
        self.next_card();
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        let long = matches!(event, SystemEvent::ButtonPress { long_press: true, .. });
        let boot_long = *event == SystemEvent::ButtonPress { button: Button::Boot, long_press: true };
        match self.view {
            View::Recording => {
                return match self.voice.handle(event, ctx) {
                    RecordingAction::Ignore => AppAction::None,
                    RecordingAction::Cancel => self.go(View::Front),
                    RecordingAction::Done => self.go(View::Checking),
                }
            }
            // Back or a tap gives up waiting (a late verdict is ignored).
            View::Checking => {
                return match event {
                    SystemEvent::Back | SystemEvent::TouchTap { .. } => self.go(View::Front),
                    _ => AppAction::None,
                }
            }
            // Leaving the verdict grades the card: close enough is a pass.
            View::Checked if !long => {
                let pass = !matches!(self.checked, Some((Verdict::Wrong, ..)));
                self.checked = None;
                self.grade(if pass { Grade::Good } else { Grade::Again }, ctx);
                return AppAction::REDRAW;
            }
            View::Front if boot_long && matches!(self.lang.front, Front::Sentence { .. }) => return self.record(ctx),
            _ => {}
        }
        // Detail view: Back, any tap or any button returns to the word list
        // (BOOT long still speaks).
        if let View::Detail(_) = self.view {
            match *event {
                SystemEvent::ButtonPress { button: Button::Boot, long_press: true } => {}
                SystemEvent::ButtonPress { long_press: true, .. } => return AppAction::None,
                _ => {
                    self.view = View::Back;
                    return AppAction::REDRAW;
                }
            }
        }
        match *event {
            SystemEvent::Back => self.back(),
            // BOOT long: speak the example sentence (or headword for Polish Scrabble).
            SystemEvent::ButtonPress { button: Button::Boot, long_press: true } => {
                let hidden = matches!(self.lang.front, Front::Sentence { .. }) && self.view == View::Front;
                if let (View::Front | View::Back | View::Checked | View::Detail(_), Some(i), false) = (self.view, self.current, hidden) {
                    let card = &self.deck[i as usize];
                    let raw = if let View::Detail(d) = self.view {
                        bingo_words(card).nth(d as usize).map_or(card.headword, |w| w.word)
                    } else if self.lang.tts == "pl-PL" {
                        card.headword
                    } else {
                        self.deck[i as usize].ru
                    };
                    ctx.speak(self.lang.tts, &text::strip_stress(raw));
                }
                AppAction::None
            }
            // PWR long = power off (handled by the firmware).
            SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
            SystemEvent::ButtonPress { button: Button::Boot, .. } => self.left(ctx),
            SystemEvent::ButtonPress { button: Button::Power, .. } => self.right(ctx),
            SystemEvent::TouchTap { x, y } => {
                let y = y as i32;
                if y < HEADER_H as i32 {
                    self.back()
                } else if y >= Bar::BIG.hit_top() {
                    if self.view == View::Done || (x as u32) < WIDTH / 2 {
                        self.left(ctx)
                    } else {
                        self.right(ctx)
                    }
                } else if self.view == View::Front {
                    self.left(ctx) // tap the card to reveal
                } else if self.view == View::Back && matches!(self.lang.front, Front::Rack) && y >= BINGO_TOP {
                    let row = ((y - BINGO_TOP) / BINGO_ROW_H) as usize;
                    let card = &self.deck[self.current.unwrap_or(0) as usize];
                    if row < bingo_words(card).count() {
                        self.view = View::Detail(row as u8);
                        AppAction::REDRAW
                    } else {
                        AppAction::None
                    }
                } else {
                    AppAction::None
                }
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        self.render_header(fb);
        match (self.view, self.current) {
            (View::Front, Some(i)) => self.render_front(fb, &self.deck[i as usize]),
            (View::Back, Some(i)) => self.render_back(fb, &self.deck[i as usize]),
            (View::Recording, Some(_)) => widgets::speak_screen(fb),
            (View::Checking, Some(_)) => widgets::waiting(fb, "Sprawdzam…"),
            (View::Checked, Some(i)) => self.render_checked(fb, &self.deck[i as usize]),
            (View::Detail(d), Some(i)) => self.render_bingo_detail(fb, &self.deck[i as usize], d),
            _ => self.render_done(fb),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::{DECK_RU, GERMAN, RUSSIAN};
    use crate::platform::MemoryPlatform as MemPlatform;

    fn press(b: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button: b, long_press: false }
    }

    fn press_long(b: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button: b, long_press: true }
    }

    #[test]
    fn reads_the_saved_format() {
        // Card states in chunks of 100 by rank ("c<n>", 12 bytes each); the
        // day's counts in "meta": version 1, 0, day, new cards, reviews (u16 LE).
        let mut p = MemPlatform::on_day(100);
        let card = 3;
        let rank = DECK_RU[card].rank;
        let mut chunk = vec![0u8; CHUNK_BYTES];
        let state = [2, 4, 0, 125, 0, 0, 0x80, 0x3F, 150, 0, 99, 0]; // Review, due day 150
        let off = (rank % CHUNK) as usize * CARD_STATE_BYTES;
        chunk[off..off + CARD_STATE_BYTES].copy_from_slice(&state);
        p.save(&chunk_key("", rank / CHUNK), &chunk);
        p.save("meta", &[1, 0, 100, 0, 7, 0, 5, 0]);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.load(&mut p);
        assert_eq!(t.cards[card].to_bytes(), state);
        assert_eq!(t.cards[card].phase, crate::srs::Phase::Review);
        assert_eq!((t.day.day, t.day.new_seen, t.day.reviews), (100, 7, 5));
    }

    #[test]
    fn first_session_queues_new_cards_in_frequency_order_without_cap() {
        let mut p = MemPlatform::on_day(100);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        assert_eq!(t.view, View::Front);
        assert_eq!(t.current, Some(0));
        assert_eq!(t.queue.len() + 1, DECK_RU.len());
        assert_eq!(t.done_today(), 0);
    }

    #[test]
    fn sentence_cards_unlock_with_their_words_and_hide_the_answer() {
        use crate::deck::RUSSIAN_SENTENCES;
        let mut p = MemPlatform::on_day(100);
        let mut z = FlashcardApp::new(&RUSSIAN_SENTENCES);
        assert_eq!(z.summary(&mut p).2, 0, "nothing unlocked before any word is learned");
        // Learn the first two words.
        let mut words = FlashcardApp::new(&RUSSIAN);
        words.on_mount(&mut p);
        for _ in 0..2 {
            words.handle_event(&press(Button::Power), &mut p); // Znam
        }
        let mut z = FlashcardApp::new(&RUSSIAN_SENTENCES);
        assert_eq!(z.summary(&mut p).2, 2);
        z.on_mount(&mut p);
        assert_eq!((z.current, z.queue.len()), (Some(0), 1), "only the unlocked sentences");
        let mut fb = DisplayBuffer::new();
        z.render(&mut fb);
        z.handle_event(&press_long(Button::Boot), &mut p);
        assert!(p.spoken.is_empty(), "the front doesn't read out the answer");
        z.handle_event(&press(Button::Boot), &mut p); // Pokaż
        z.render(&mut fb);
        z.handle_event(&press_long(Button::Boot), &mut p);
        assert_eq!(p.spoken[0].1, crate::text::strip_stress(DECK_RU[0].ru));
        z.handle_event(&press(Button::Power), &mut p); // Znam
        // Its own progress: the words' cards are untouched.
        assert_eq!(z.cards[0].phase, srs::Phase::Review);
        assert_eq!(FlashcardApp::new(&RUSSIAN).summary(&mut p).1, 2);
    }

    #[test]
    fn a_spoken_sentence_close_enough_passes() {
        use crate::deck::RUSSIAN_SENTENCES;
        let mut p = MemPlatform { chat_out: Some(Vec::new()), ..MemPlatform::on_day(100) };
        let mut words = FlashcardApp::new(&RUSSIAN);
        words.on_mount(&mut p);
        for _ in 0..2 {
            words.handle_event(&press(Button::Power), &mut p); // learn two words
        }
        let mut z = FlashcardApp::new(&RUSSIAN_SENTENCES);
        z.on_mount(&mut p);
        let line = |z: &mut FlashcardApp, p: &mut MemPlatform, l: &str| z.phone(&FromPhone::parse(l).unwrap(), p);
        let mut fb = DisplayBuffer::new();
        // BOOT hold on the front: say it.
        z.handle_event(&press_long(Button::Boot), &mut p);
        assert_eq!(z.view, View::Recording);
        z.render(&mut fb);
        z.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert_eq!(z.view, View::Checking);
        let id = z.voice.id();
        assert_eq!(line(&mut z, &mut p, &format!("PA\t{}\tg\tx\t\t", id + 7)), None, "another recording");
        line(&mut z, &mut p, &format!("PA\t{id}\tc\tЯ живу в Москва\tЯ живу в Москве.\tKońcówka: в Москве"));
        assert_eq!(z.view, View::Checked);
        z.render(&mut fb);
        z.handle_event(&press(Button::Power), &mut p); // Zaliczone
        assert_eq!(z.cards[0].phase, srs::Phase::Review, "close counts as a pass");
        assert_eq!(z.current, Some(1));
        // A wrong answer sends the card back to learning; an error returns to the front.
        z.handle_event(&press_long(Button::Boot), &mut p);
        z.handle_event(&press(Button::Power), &mut p);
        let id = z.voice.id();
        line(&mut z, &mut p, &format!("PE\t{id}\tBrak sieci"));
        assert_eq!((z.view, z.notice.as_str()), (View::Front, "Brak sieci"));
        z.handle_event(&press_long(Button::Boot), &mut p);
        z.handle_event(&press(Button::Power), &mut p);
        let id = z.voice.id();
        line(&mut z, &mut p, &format!("PA\t{id}\tw\t\t\t"));
        z.handle_event(&press(Button::Power), &mut p); // Powtórzę
        assert_eq!(z.cards[1].phase, srs::Phase::Learning);
    }

    #[test]
    fn show_then_known_schedules_and_persists() {
        let mut p = MemPlatform::on_day(100);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        t.handle_event(&press(Button::Boot), &mut p); // Pokaż
        assert_eq!(t.view, View::Back);
        t.handle_event(&press(Button::Power), &mut p); // Znam
        assert_eq!(t.cards[0].phase, srs::Phase::Review);
        assert_eq!(t.cards[0].due, 103);
        assert_eq!(t.current, Some(1));
        assert_eq!(t.done_today(), 1);

        // A fresh instance restores the state from the store.
        let mut t2 = FlashcardApp::new(&RUSSIAN);
        t2.on_mount(&mut p);
        assert_eq!(t2.cards[0].due, 103);
        assert_eq!(t2.day.new_seen, 1);
        assert_eq!(t2.done_today(), 1);
        assert_eq!(t2.current, Some(1));
    }

    #[test]
    fn still_learning_requeues_and_skip_is_easy() {
        let mut p = MemPlatform::on_day(5);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        // Card 0: show + still learning -> comes back after 4 other cards
        // (card 1 is current now, then 2, 3, 4, then 0).
        t.handle_event(&press(Button::Boot), &mut p);
        t.handle_event(&press(Button::Boot), &mut p);
        assert_eq!(t.queue.get(3), Some(&0));
        // Card 1: skip (I know it) without revealing -> Easy, ~2 weeks.
        assert_eq!(t.current, Some(1));
        t.handle_event(&press(Button::Power), &mut p);
        assert!(t.cards[1].due >= 5 + 14);
    }

    #[test]
    fn can_learn_more_than_ten_and_next_day_brings_reviews() {
        let mut p = MemPlatform::on_day(10);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        for _ in 0..15 {
            t.handle_event(&press(Button::Boot), &mut p); // Pokaż
            t.handle_event(&press(Button::Power), &mut p); // Znam
        }
        assert_eq!(t.session.new_cards, 15);
        assert_eq!(t.done_today(), 15);
        assert_eq!(t.view, View::Front);

        // Three days later those 15 cards are due for review.
        p.today = 13;
        let mut t = FlashcardApp::new(&RUSSIAN);
        assert_eq!(t.summary(&mut p).0, 15);
    }

    #[test]
    fn reset_clears_only_this_language() {
        let mut p = MemPlatform::on_day(100);
        let mut ru = FlashcardApp::new(&RUSSIAN);
        ru.on_mount(&mut p);
        ru.handle_event(&press(Button::Power), &mut p);
        p.save("de_meta", &[1, 0, 0, 0, 0, 0, 0, 0]);
        FlashcardApp::new(&RUSSIAN).reset(&mut p);
        assert!(!p.store.contains_key("c0") && !p.store.contains_key("meta"));
        assert!(p.store.contains_key("de_meta"));
        assert_eq!(FlashcardApp::new(&RUSSIAN).summary(&mut p).1, 0);
    }

    #[test]
    fn long_boot_speaks_sentence_and_header_tap_leaves() {
        let mut p = MemPlatform::on_day(100);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        let long = SystemEvent::ButtonPress { button: Button::Boot, long_press: true };
        assert_eq!(t.handle_event(&long, &mut p), AppAction::None);
        assert_eq!(p.spoken, alloc::vec![("ru-RU".into(), "Я живу в Москве.".into())]);
        assert_eq!(t.handle_event(&SystemEvent::TouchTap { x: 10, y: 5 }, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn languages_keep_separate_progress() {
        let mut p = MemPlatform::on_day(100);
        let mut ru = FlashcardApp::new(&RUSSIAN);
        ru.on_mount(&mut p);
        ru.handle_event(&press(Button::Power), &mut p); // skip -> Easy
        assert!(p.store.contains_key("c0") && p.store.contains_key("meta"));
        let mut de = FlashcardApp::new(&GERMAN);
        let (_, learned, _) = de.summary(&mut p);
        assert_eq!(learned, 0, "German must not see Russian progress");
        let mut ru2 = FlashcardApp::new(&RUSSIAN);
        assert_eq!(ru2.summary(&mut p).1, 1);
    }

    #[test]
    fn untrusted_clock_is_flagged() {
        let mut p = MemPlatform::on_day(1);
        p.clock_untrusted = true;
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        assert!(!t.clock_ok);
        t.view = View::Done;
        let mut fb = DisplayBuffer::new();
        t.render(&mut fb);
    }

    #[test]
    fn bingo_back_lists_words_and_tap_opens_detail() {
        use crate::deck::SCRABBLE_7;
        let mut p = MemPlatform::on_day(100);
        let mut t = FlashcardApp::new(&SCRABBLE_7);
        t.on_mount(&mut p);
        let card = &t.deck[t.current.unwrap() as usize];
        assert!(bingo_words(card).count() >= 1);
        t.handle_event(&press(Button::Boot), &mut p); // Pokaż
        assert_eq!(t.view, View::Back);
        assert!(!t.back_zone(), "word list has no unmarked back zone");
        t.handle_event(&SystemEvent::TouchTap { x: 30, y: (BINGO_TOP + 5) as u16 }, &mut p);
        assert_eq!(t.view, View::Detail(0));
        let mut fb = DisplayBuffer::new();
        t.render(&mut fb);
        // Back (left third / header / PWR double) returns to the list, not out of the course.
        assert_eq!(t.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        assert_eq!(t.view, View::Back);
        // Rows render for every card without panicking.
        for i in 0..t.deck.len() as u16 {
            t.preview_card(i, true);
            t.render(&mut DisplayBuffer::new());
            for d in 0..bingo_words(&t.deck[i as usize]).count() as u8 {
                t.view = View::Detail(d);
                t.render(&mut DisplayBuffer::new());
            }
        }
    }

    #[test]
    fn bingo_row_brackets_only_existing_hooks() {
        let w = BingoWord { word: "MYŚLISZ", pre: "UWZ", suf: "", gloss: "" };
        assert_eq!(bingo_row(&w, Face::Medium, i32::MAX), "[UWZ]MYŚLISZ");
        let w = BingoWord { word: "WYGLĄDA", pre: "", suf: "ĆJŁMŃ", gloss: "" };
        assert_eq!(bingo_row(&w, Face::Medium, i32::MAX), "WYGLĄDA[ĆJŁMŃ]");
        let w = BingoWord { word: "ABCDEFG", pre: "ABCDEFGHIJKLMN", suf: "ABCDEFGHIJKLMN", gloss: "" };
        assert!(text::width(Face::Body, &bingo_row(&w, Face::Body, TEXT_W)) <= TEXT_W);
    }

    #[test]
    fn back_flips_to_front_then_leaves() {
        let mut p = MemPlatform::on_day(100);
        let mut t = FlashcardApp::new(&RUSSIAN);
        t.on_mount(&mut p);
        // Grade "still learning" so a Learning card would normally jump the queue.
        t.handle_event(&press(Button::Boot), &mut p); // Pokaż
        t.handle_event(&press(Button::Boot), &mut p); // Uczę się (card 0 -> Learning)
        assert_eq!(t.current, Some(1));
        t.handle_event(&press(Button::Boot), &mut p); // Pokaż card 1
        assert_eq!(t.handle_event(&SystemEvent::Back, &mut p), AppAction::REDRAW);
        assert_eq!(t.view, View::Front, "back side -> front");
        assert_eq!(t.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
        // Leaving without answering card 1 leaves it untouched (still new).
        assert_eq!(t.cards[1].phase, srs::Phase::New);
    }

    #[test]
    fn renders_every_card_front_and_back() {
        let mut t = FlashcardApp::new(&RUSSIAN);
        for i in 0..DECK_RU.len() as u16 {
            t.current = Some(i);
            for v in [View::Front, View::Back] {
                t.view = v;
                let mut fb = DisplayBuffer::new();
                t.render(&mut fb);
            }
        }
    }
}
