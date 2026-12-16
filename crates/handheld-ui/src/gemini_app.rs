//! Gemini: ask by voice, read short answers on the e-ink screen.
//!
//! The handheld records the question and streams it to the phone app, which
//! sends the audio to the Gemini API and returns `{question, answer}` (see
//! [`crate::chat`] for the `V begin … gemini` / `A` lines). Follow-up
//! questions keep the conversation context until a new one is started.
//!
//! Home: "Zapytaj" (new conversation), the spoken-answers checkbox, then past
//! questions (newest first). Answer: BOOT / tap lower half = next page, tap
//! upper half = previous page; bottom bar "Nowa" (new conversation),
//! "Dopytaj" (follow-up, also PWR) and "Usuń" (delete this entry).
//! Back: header, left third. PWR double-click: launcher.

use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::blob::{Reader, Writer};
use crate::chat::{self, ChatEvent};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem, LIST_TOP};
use crate::proto::{FromPhone, VoicePurpose};
use crate::text::{self, Face};
use crate::voice::{self, RecordingAction, Voice};
use crate::widgets::{self, Bar, BTN_TOP, HEADER_H, INK, PAPER};

const KEY: &str = "gm_log";
const VERSION: u8 = 1;
pub const MAX_ENTRIES: usize = 20;
const MAX_Q: usize = 300;
const MAX_A: usize = 1500;

const MARGIN: i32 = 5;
const TEXT_W: i32 = WIDTH as i32 - 2 * MARGIN - 8;
/// Rows of the home menu before the history entries.
const FIXED_ROWS: usize = 2;
/// Answer screen bottom bar.
const BAR: [&str; 3] = ["Nowa", "Dopytaj", "Usuń"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub question: String,
    pub answer: String,
    pub time: u32,
}

/// Past questions and answers (newest last), persisted in one NVS blob.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct History {
    pub entries: Vec<Entry>,
    /// Spoken answers (read aloud by the phone through the handheld speaker).
    pub speak: bool,
}

impl History {
    pub fn load(ctx: &mut dyn Platform) -> Self {
        ctx.load_vec(KEY, MAX_ENTRIES * (MAX_Q + MAX_A + 16) + 8).and_then(|b| Self::decode(&b)).unwrap_or_default()
    }

    pub fn save(&self, ctx: &mut dyn Platform) {
        let mut w = Writer::new();
        w.u8(VERSION).u8(self.speak as u8).u8(self.entries.len() as u8);
        for e in &self.entries {
            w.u32(e.time).str16(&e.question).str16(&e.answer);
        }
        ctx.save(KEY, &w.finish());
    }

    fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        r.version(VERSION)?;
        let (speak, n) = (r.u8()? != 0, r.u8()?);
        let entries = (0..n).map(|_| Some(Entry { time: r.u32()?, question: r.str16()?, answer: r.str16()? })).collect::<Option<_>>()?;
        Some(Self { entries, speak })
    }

    /// Adds an entry; true if the oldest one was dropped to make room
    /// (indices shift down by one).
    pub fn push(&mut self, question: &str, answer: &str, time: u32) -> bool {
        self.entries.push(Entry { question: text::cut(question, MAX_Q), answer: text::cut(answer, MAX_A), time });
        let full = self.entries.len() > MAX_ENTRIES;
        if full {
            self.entries.remove(0);
        }
        full
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Home,
    Recording,
    Thinking,
    /// History entry `idx`, showing page `page` of the answer.
    Answer { idx: usize, page: usize },
    Error(String),
}

pub struct GeminiApp {
    history: History,
    view: View,
    menu: ListMenu,
    voice: Voice,
    /// The next question starts a new conversation.
    new_chat: bool,
}

impl Default for GeminiApp {
    fn default() -> Self {
        Self::new()
    }
}

/// Lines of an answer page: question (up to 2 lines), rule, answer lines.
fn layout(e: &Entry) -> (Vec<String>, Vec<String>) {
    let mut q = text::wrap(Face::Small, &chat::display_text(&e.question), TEXT_W);
    if q.len() > 2 {
        q.truncate(2);
        q[1].push('…');
    }
    (q, text::wrap(Face::Body, &chat::display_text(&e.answer), TEXT_W))
}

const ANSWER_TOP: i32 = HEADER_H as i32 + 4;

fn lines_per_page(q_lines: usize) -> usize {
    let top = ANSWER_TOP + q_lines as i32 * text::line_height(Face::Small) + 5;
    ((BTN_TOP - 3 - top) / text::line_height(Face::Body)).max(1) as usize
}

impl GeminiApp {
    pub fn new() -> Self {
        Self { history: History::default(), view: View::Home, menu: ListMenu::new(FIXED_ROWS, 29, true), voice: Voice::default(), new_chat: true }
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    fn refresh_menu(&mut self) {
        self.menu.set_len(FIXED_ROWS + self.history.entries.len());
    }

    fn ask(&mut self, new_chat: bool, ctx: &mut dyn Platform) -> AppAction {
        let purpose = VoicePurpose::Gemini { new_chat, speak: self.history.speak };
        if self.voice.start(purpose, ctx).is_some() {
            self.new_chat = false;
            self.go(View::Recording)
        } else {
            self.go(View::Error(String::from(voice::NO_PHONE)))
        }
    }

    /// Waiting for the answer to question `id`.
    fn waiting(&self, id: u32) -> bool {
        matches!(self.view, View::Recording | View::Thinking) && self.voice.is(id)
    }

    fn pages(&self, idx: usize) -> usize {
        let (q, a) = layout(&self.history.entries[idx]);
        a.len().div_ceil(lines_per_page(q.len())).max(1)
    }

    fn render_home(&self, fb: &mut DisplayBuffer) {
        let n = self.history.entries.len();
        self.menu.render_with(fb, "< Gemini", "", |i| match i {
            0 => MenuItem { title: "Zapytaj".into(), detail: String::new() },
            1 => MenuItem { title: "Czytaj na głos".into(), detail: String::new() },
            i => MenuItem { title: chat::display_text(&self.history.entries[n + 1 - i].question), detail: String::new() },
        });
        // Checkbox for "Czytaj na głos" (row 1, on screen while the selection is near the top).
        if self.menu.selected() < 6 {
            let color = if self.menu.selected() == 1 { PAPER } else { INK };
            widgets::checkbox(fb, WIDTH as i32 - 28, LIST_TOP as i32 + 29 + 7, 15, self.history.speak, color);
        }
    }

    fn render_answer(&self, fb: &mut DisplayBuffer, idx: usize, page: usize) {
        widgets::header(fb, "< Gemini");
        let e = &self.history.entries[idx];
        let (q, a) = layout(e);
        let mut y = ANSWER_TOP;
        for l in &q {
            text::draw_line(fb, Face::Small, l, Point::new(MARGIN, y));
            y += text::line_height(Face::Small);
        }
        y += 2;
        let _ = Line::new(Point::new(MARGIN, y), Point::new(WIDTH as i32 - MARGIN, y)).into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
        y += 3;
        let per = lines_per_page(q.len());
        for l in a.iter().skip(page * per).take(per) {
            text::draw_line(fb, Face::Body, l, Point::new(MARGIN, y));
            y += text::line_height(Face::Body);
        }
        let pages = a.len().div_ceil(per).max(1);
        if page > 0 {
            text::draw_line(fb, Face::Small, "^", Point::new(WIDTH as i32 - 10, ANSWER_TOP + q.len() as i32 * 13 + 5));
        }
        if page + 1 < pages {
            text::draw_line(fb, Face::Small, "v", Point::new(WIDTH as i32 - 10, BTN_TOP - 16));
        }
        Bar::NORMAL.draw(fb, &BAR);
    }
}

impl App for GeminiApp {
    fn id(&self) -> AppId {
        AppId::GeminiAssistant
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.history = History::load(ctx);
        self.refresh_menu();
        self.menu.select(0);
        self.view = View::Home;
        self.new_chat = true;
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
    }

    fn button_row_top(&self) -> Option<i32> {
        matches!(self.view, View::Answer { .. } | View::Recording).then_some(Bar::NORMAL.hit_top())
    }

    fn coalesce_navigation(&self) -> bool {
        self.view == View::Home
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Chat(ev) = msg else { return None };
        match ev {
            ChatEvent::Answer { id, question, answer } => {
                let dropped = self.history.push(question, answer, ctx.now_unix().max(0) as u32);
                self.history.save(ctx);
                self.refresh_menu();
                // The open answer is addressed by position: follow the shift.
                if let (true, View::Answer { idx, .. }) = (dropped, &mut self.view) {
                    match idx.checked_sub(1) {
                        Some(i) => *idx = i,
                        None => self.view = View::Home,
                    }
                }
                if self.waiting(*id) {
                    self.view = View::Answer { idx: self.history.entries.len() - 1, page: 0 };
                }
                Some(RedrawScope::Partial)
            }
            ChatEvent::Transcript { id, text: Err(e) } if self.waiting(*id) => {
                self.view = View::Error(e.clone());
                Some(RedrawScope::Partial)
            }
            _ => None,
        }
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match self.view {
            View::Home => match self.menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Select(0) => self.ask(true, ctx),
                MenuAction::Select(1) => {
                    self.history.speak = !self.history.speak;
                    self.history.save(ctx);
                    AppAction::REDRAW
                }
                MenuAction::Select(i) => {
                    let idx = self.history.entries.len() - 1 - (i - FIXED_ROWS);
                    // Opening an old answer continues a new conversation.
                    self.new_chat = true;
                    self.go(View::Answer { idx, page: 0 })
                }
            },
            View::Recording => match self.voice.handle(event, ctx) {
                RecordingAction::Cancel => self.go(View::Home),
                RecordingAction::Ignore => AppAction::None,
                RecordingAction::Done => self.go(View::Thinking),
            },
            View::Thinking => match *event {
                SystemEvent::Back => self.go(View::Home),
                _ => AppAction::None,
            },
            View::Error(_) => match *event {
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                _ => self.go(View::Home),
            },
            View::Answer { idx, page } => {
                let pages = self.pages(idx);
                match *event {
                    SystemEvent::Back => {
                        self.refresh_menu();
                        self.go(View::Home)
                    }
                    SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                    SystemEvent::ButtonPress { button: Button::Boot, .. } => self.go(View::Answer { idx, page: (page + 1) % pages }),
                    SystemEvent::ButtonPress { button: Button::Power, .. } => self.ask(self.new_chat, ctx),
                    SystemEvent::TouchTap { x, y } => {
                        let y = y as i32;
                        if y < HEADER_H as i32 {
                            self.go(View::Home)
                        } else if y >= BTN_TOP - 4 {
                            match x as u32 * 3 / WIDTH {
                                0 => self.ask(true, ctx),
                                1 => self.ask(self.new_chat, ctx),
                                _ => {
                                    self.history.entries.remove(idx);
                                    self.history.save(ctx);
                                    self.refresh_menu();
                                    self.go(View::Home)
                                }
                            }
                        } else if y < (HEADER_H as i32 + BTN_TOP) / 2 {
                            if page == 0 { AppAction::None } else { self.go(View::Answer { idx, page: page - 1 }) }
                        } else if page + 1 < pages {
                            self.go(View::Answer { idx, page: page + 1 })
                        } else {
                            AppAction::None
                        }
                    }
                }
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Home => self.render_home(fb),
            View::Answer { idx, page } => self.render_answer(fb, *idx, *page),
            View::Recording => {
                widgets::header(fb, "< Gemini");
                widgets::recording_screen(fb, "Pytaj…", "nagrywanie, maks. 30 s", &["Gotowe"]);
            }
            View::Thinking => {
                widgets::header(fb, "< Gemini");
                text::draw_centered(fb, Face::Large, "Myślę…", 70, WIDTH as i32);
                text::draw_centered(fb, Face::Small, "Gemini odpowiada przez telefon", 100, WIDTH as i32);
            }
            View::Error(e) => {
                widgets::header(fb, "< Gemini");
                widgets::error_screen(fb, e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;
    use alloc::format;

    fn press(button: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press: false }
    }

    #[test]
    fn ask_answer_page_and_history() {
        let mut p = MemoryPlatform { now: 1_791_973_800, chat_out: Some(Vec::new()), ..Default::default() };
        let mut app = GeminiApp::new();
        app.on_mount(&mut p);
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Power), &mut p); // Zapytaj
        assert_eq!(app.view, View::Recording);
        let id = p.voice[0].1;
        assert_eq!(p.voice, alloc::vec![("ask", id)]);
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert_eq!(app.view, View::Thinking);
        let long = "Canberra jest stolicą Australii. ".repeat(20);
        let ev = FromPhone::Chat(ChatEvent::Answer { id, question: "Jaka jest stolica Australii?".into(), answer: long });
        assert_eq!(app.phone(&ev, &mut p), Some(RedrawScope::Partial));
        assert_eq!(app.view, View::Answer { idx: 0, page: 0 });
        assert!(app.pages(0) > 1);
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Boot), &mut p);
        assert_eq!(app.view, View::Answer { idx: 0, page: 1 });
        app.render(&mut DisplayBuffer::new());
        // Persisted; Back lists it on the home screen.
        assert_eq!(History::load(&mut p).entries.len(), 1);
        app.handle_event(&SystemEvent::Back, &mut p);
        assert_eq!(app.view, View::Home);
        app.render(&mut DisplayBuffer::new());
        // Toggle spoken answers (persisted).
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Power), &mut p);
        assert!(app.history.speak);
        assert!(History::load(&mut p).speak);
    }

    #[test]
    fn reads_the_saved_format() {
        let b = [1, 1, 1, 9, 0, 0, 0, 1, 0, b'Q', 2, 0, b'A', b'!'];
        let entry = Entry { question: "Q".into(), answer: "A!".into(), time: 9 };
        assert_eq!(History::decode(&b), Some(History { entries: alloc::vec![entry], speak: true }));
    }

    #[test]
    fn late_answer_keeps_the_open_entry() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut h = History::default();
        for i in 0..MAX_ENTRIES {
            h.push(&format!("Q{i}"), "A", i as u32);
        }
        h.save(&mut p);
        let mut app = GeminiApp::new();
        app.on_mount(&mut p);
        app.view = View::Answer { idx: 5, page: 0 };
        let ev = FromPhone::Chat(ChatEvent::Answer { id: 99, question: "Late?".into(), answer: "Yes.".into() });
        app.phone(&ev, &mut p);
        let View::Answer { idx, .. } = app.view else { panic!("{:?}", app.view) };
        assert_eq!(app.history.entries[idx].question, "Q5");
        // Usuń deletes the entry on screen.
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p);
        assert!(History::load(&mut p).entries.iter().all(|e| e.question != "Q5"));
        // The oldest entry open when it is dropped: back home.
        app.view = View::Answer { idx: 0, page: 0 };
        app.phone(&ev, &mut p);
        app.phone(&ev, &mut p);
        assert_eq!(app.view, View::Home);
    }

    #[test]
    fn bar_follow_up_and_delete() {
        let mut p = MemoryPlatform { now: 1_791_973_800, chat_out: Some(Vec::new()), ..Default::default() };
        let mut h = History::default();
        h.push("Pierwsze?", "Tak.", 1);
        h.push("Drugie?", "Nie.", 2);
        h.save(&mut p);
        let mut app = GeminiApp::new();
        app.on_mount(&mut p);
        // Home: Zapytaj, Czytaj na głos, then newest first -> "Drugie?".
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Power), &mut p);
        assert_eq!(app.view, View::Answer { idx: 1, page: 0 });
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Dopytaj
        assert_eq!(app.view, View::Recording);
        app.handle_event(&SystemEvent::Back, &mut p);
        app.view = View::Answer { idx: 1, page: 0 };
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Usuń
        assert_eq!(app.view, View::Home);
        let left = History::load(&mut p);
        assert_eq!(left.entries.len(), 1);
        assert_eq!(left.entries[0].question, "Pierwsze?");
        app.render(&mut DisplayBuffer::new());
    }

    #[test]
    fn errors_and_no_phone() {
        let mut p = MemoryPlatform::default();
        let mut app = GeminiApp::new();
        app.on_mount(&mut p);
        app.handle_event(&press(Button::Power), &mut p);
        assert!(matches!(app.view, View::Error(_)), "not connected");
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p);
        assert_eq!(app.view, View::Home);
    }
}
