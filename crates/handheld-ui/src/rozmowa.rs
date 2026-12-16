//! Rozmowa (PRD FR-7.7): spoken practice with a tutor that knows the
//! learner's progress. Push-to-talk turns through the companion app, which
//! talks to Gemini and reads the tutor's replies aloud on the speaker.
//!
//! Protocol (lines, see the companion app's `Tutor`):
//! - handheld → phone: `RS\t<lang>\t<mode>\t<known>\t<learning>\t<grammar>\t<live>`
//!   starts a session (comma-separated words; grammar = finished topics and
//!   recent mistakes; live = 1 for Gemini Live, see below); each turn is a
//!   voice recording with purpose `tutor`; `RE` ends the session.
//! - phone → handheld: `RT\t<say>\t<pl>\t<heard>\t<correction>[\t<turn>]`
//!   (tutor turn), `RX\t<summary>` (end card, newlines as U+001F),
//!   `RQ\t<message>` (error), `RN\t<message>` (notice, e.g. Live fell back
//!   to the normal mode).
//! - Live mode: the recording streams to the model while the learner speaks
//!   and the reply streams back as speech; `RT` brings the transcripts with a
//!   turn id, and `RC\t<turn>\t<pl>\t<correction>` fills in the rest a moment
//!   later (ignored once the screen shows another turn).
//!
//! Screen: the tutor's line (target language), what was heard, the
//! correction; **Mów** (also PWR / BOOT hold) records, **PL** shows the
//! translation, **Koniec** ends with a summary (new words also land in
//! Notatki on the phone). In Live mode **Mów** also cuts the tutor short.
//! The last row of the mode list turns Live on or off (on by default).

use alloc::format;
use alloc::string::String;

use embedded_graphics::prelude::*;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::deck::Language;
use crate::display::{DisplayBuffer, WIDTH};
use crate::flashcards::FlashcardApp;
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{FromPhone, ToPhone, TutorLine, VoicePurpose};
use crate::text::{self, Face};
use crate::voice::{self, RecordingAction, Voice};
use crate::widgets::{self, confirm_choice, Bar, PagedText, BTN_TOP, HEADER_H};
use crate::convs::{Conv, Convs};
use alloc::vec::Vec;

/// A way to start a new conversation: menu label and protocol mode.
struct Mode {
    label: &'static str,
    key: &'static str,
}

/// The first rows of the home list; then the Live toggle, then the saved
/// conversations (the tutor itself sometimes suggests a scene).
const MODES: [Mode; 2] = [Mode { label: "Nowa rozmowa", key: "free" }, Mode { label: "Nowa: o lekcji", key: "lesson" }];
const LIVE_ROW: usize = MODES.len();
const FIRST_CONV: usize = LIVE_ROW + 1;
const MARGIN: i32 = 5;
/// NVS key of the Live setting (`[0]` = off; absent = on).
const LIVE_KEY: &str = "rz_live";

/// What the phone is working on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// Session start: the tutor's first line.
    Connecting,
    /// A recorded turn: the tutor's reply.
    Listening,
    /// Session end: the summary.
    Summarizing,
}

impl Wait {
    fn label(self) -> &'static str {
        match self {
            Wait::Connecting => "Łączę z nauczycielem…",
            Wait::Listening => "Nauczyciel słucha…",
            Wait::Summarizing => "Podsumowuję rozmowę…",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    /// New conversation, Live toggle, saved conversations.
    Home,
    /// A saved conversation: its last summary, Kontynuuj / Usuń.
    Conv { id: u32, text: PagedText },
    ConfirmDelete { id: u32 },
    Waiting(Wait),
    /// `turn`: Live turn id (0 in the normal mode).
    Talk { say: String, pl: String, heard: String, correction: String, show_pl: bool, turn: u32 },
    Recording,
    Summary(PagedText),
    Error(String),
}

pub struct RozmowaApp {
    lang: &'static Language,
    view: View,
    menu: ListMenu,
    voice: Voice,
    /// Last tutor turn, to return to after a failed or cancelled recording.
    last: Option<View>,
    /// A session runs on the phone (started, `RE` not sent yet).
    session: bool,
    /// Sessions use Gemini Live.
    live: bool,
    /// The phone's latest notice (`RN`), until the next recording.
    notice: String,
    /// This language's saved conversations, most recent first.
    convs: Vec<Conv>,
}

impl RozmowaApp {
    pub fn new(lang: &'static Language) -> Self {
        Self {
            lang,
            view: View::Home,
            menu: ListMenu::new(FIRST_CONV, 29, true),
            voice: Voice::default(),
            last: None,
            session: false,
            live: true,
            notice: String::new(),
            convs: Vec::new(),
        }
    }

    /// Re-reads the saved conversations into the home list.
    fn reload(&mut self, ctx: &mut dyn Platform) {
        self.convs = Convs::load(ctx).of(self.lang.tts);
        let sel = self.menu.selected();
        self.menu = ListMenu::new(FIRST_CONV + self.convs.len(), 29, true);
        self.menu.select(sel);
    }

    fn home(&mut self, ctx: &mut dyn Platform) -> AppAction {
        self.reload(ctx);
        self.go(View::Home)
    }

    fn open(&mut self, id: u32, ctx: &mut dyn Platform) -> AppAction {
        let summary = Convs::summary(ctx, id).unwrap_or_else(|| "Rozmowa nie została zakończona, więc nie ma podsumowania. Kontynuuj – nauczyciel pamięta całą rozmowę.".into());
        self.go(View::Conv { id, text: PagedText::new(&summary) })
    }

    fn title(&self, id: u32) -> String {
        let c = self.convs.iter().find(|c| c.id == id);
        match c.map(|c| c.title.as_str()).filter(|t| !t.is_empty()) {
            Some(t) => t.into(),
            None => format!("Rozmowa {}", crate::time::format_date(id, false, crate::time::utc_offset_s())),
        }
    }

    fn toggle_live(&mut self, ctx: &mut dyn Platform) -> AppAction {
        self.live = !self.live;
        ctx.save(LIVE_KEY, &[self.live as u8]);
        AppAction::REDRAW
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    /// Starts conversation `conv` (`None`: a new one) in `mode` (the phone
    /// keeps a resumed conversation's own mode).
    fn start(&mut self, mode: &str, conv: Option<u32>, ctx: &mut dyn Platform) -> AppAction {
        let (known, learning) = FlashcardApp::new(self.lang).vocab_snapshot(ctx, 250, 60);
        let (done, missed) = crate::grammar::snapshot(self.lang.grammar, self.lang.key_prefix, ctx);
        let grammar = format!("Zrobione lekcje: {}. Ostatnie błędy: {}", done.join("; "), missed.join("; "));
        let (known, learning) = (known.join(","), learning.join(","));
        let all = Convs::load(ctx);
        // New: its start time, kept unique.
        let id = conv.unwrap_or_else(|| (ctx.now_unix().max(1) as u32).max(all.list.iter().map(|c| c.id.saturating_add(1)).max().unwrap_or(0)));
        let start = ToPhone::TutorStart { lang: self.lang.tts, mode, known: &known, learning: &learning, grammar: &grammar, live: self.live, conv: id };
        if !ctx.send(start) {
            return self.go(View::Error(voice::NO_PHONE.into()));
        }
        Convs::touch(ctx, id, self.lang.tts);
        self.session = true;
        self.notice.clear();
        if self.live {
            ctx.hold_link(true);
        }
        self.go(View::Waiting(Wait::Connecting))
    }

    fn record(&mut self, ctx: &mut dyn Platform) -> AppAction {
        if self.live {
            ctx.stop_speech(); // talking over the tutor
        }
        self.last = Some(self.view.clone());
        self.notice.clear();
        if self.voice.start(VoicePurpose::Tutor, ctx).is_none() {
            return self.go(View::Error(voice::NO_PHONE.into()));
        }
        self.go(View::Recording)
    }

    fn end(&mut self, ctx: &mut dyn Platform) -> AppAction {
        if self.live {
            ctx.stop_speech();
        }
        self.close_session(ctx);
        if ctx.send(ToPhone::TutorEnd) {
            self.go(View::Waiting(Wait::Summarizing))
        } else {
            self.home(ctx)
        }
    }

    fn close_session(&mut self, ctx: &mut dyn Platform) {
        self.session = false;
        self.last = None; // no going back to this session's turns
        ctx.hold_link(false);
    }
}

impl App for RozmowaApp {
    fn id(&self) -> AppId {
        AppId::Languages
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        let mut b = [1u8];
        ctx.load(LIVE_KEY, &mut b);
        self.live = b[0] != 0;
        self.reload(ctx);
    }

    /// A line from the tutor. Late lines for a screen that has moved on
    /// (recording, ended session, another turn) are ignored.
    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Tutor(line) = msg else { return None };
        match (line, &mut self.view) {
            (TutorLine::Notice(text), View::Waiting(_) | View::Talk { .. }) if self.session => {
                self.notice = text.clone();
                return Some(RedrawScope::Partial);
            }
            (TutorLine::Extras { turn, pl, correction }, View::Talk { turn: shown, pl: p, correction: c, .. }) if *turn == *shown && *turn != 0 => {
                (*p, *c) = (pl.clone(), correction.clone());
                return Some(RedrawScope::Partial);
            }
            _ => {}
        }
        let View::Waiting(wait) = self.view else { return None };
        self.view = match (line, wait) {
            (TutorLine::Turn { say, pl, heard, correction, turn }, Wait::Connecting | Wait::Listening) => {
                View::Talk { say: say.clone(), pl: pl.clone(), heard: heard.clone(), correction: correction.clone(), show_pl: false, turn: *turn }
            }
            (TutorLine::Summary { text, .. }, Wait::Summarizing) => View::Summary(PagedText::new(text)),
            (TutorLine::Error(e), _) => {
                if wait == Wait::Connecting {
                    self.close_session(ctx); // it never started
                }
                View::Error(e.clone())
            }
            _ => return None,
        };
        Some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        let long = matches!(event, SystemEvent::ButtonPress { long_press: true, .. });
        match self.view {
            View::Home => match self.menu.handle(event) {
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Select(LIVE_ROW) => self.toggle_live(ctx),
                MenuAction::Select(i) if i < MODES.len() => self.start(MODES[i].key, None, ctx),
                MenuAction::Select(i) => match self.convs.get(i - FIRST_CONV) {
                    Some(c) => self.open(c.id, ctx),
                    None => AppAction::None,
                },
                MenuAction::Nav(a) => a,
            },
            View::Conv { id, ref mut text } => match (*event, Bar::NORMAL.hit_event(event, 2)) {
                (SystemEvent::Back, _) => self.home(ctx),
                (_, Some(1)) => self.go(View::ConfirmDelete { id }),
                (SystemEvent::ButtonPress { button: Button::Power, long_press: false }, _) | (_, Some(0)) => self.start(MODES[0].key, Some(id), ctx), // the phone keeps its saved mode
                (SystemEvent::ButtonPress { long_press: false, .. } | SystemEvent::TouchTap { .. }, _) => {
                    text.next_wrap();
                    AppAction::REDRAW
                }
                _ => AppAction::None,
            },
            View::ConfirmDelete { id } => match confirm_choice(event) {
                Some(true) => {
                    Convs::delete(ctx, id);
                    ctx.send(ToPhone::TutorDelete { conv: id });
                    self.home(ctx)
                }
                Some(false) => self.open(id, ctx),
                None => AppAction::None,
            },
            View::Waiting(wait) => match event {
                // The summary is already asked for: leave without asking again.
                SystemEvent::Back if wait == Wait::Summarizing => self.home(ctx),
                SystemEvent::Back => self.end(ctx),
                _ => AppAction::None,
            },
            View::Recording => match self.voice.handle(event, ctx) {
                RecordingAction::Ignore => AppAction::None,
                RecordingAction::Cancel => {
                    let last = self.last.take().unwrap_or(View::Home);
                    self.go(last)
                }
                RecordingAction::Done => self.go(View::Waiting(Wait::Listening)),
            },
            View::Talk { ref mut show_pl, .. } => match (*event, Bar::NORMAL.hit_event(event, 3)) {
                (SystemEvent::Back, _) | (_, Some(2)) => self.end(ctx),
                (SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, _) | (_, Some(1)) => {
                    *show_pl = !*show_pl;
                    AppAction::REDRAW
                }
                (SystemEvent::ButtonPress { .. }, _) | (_, Some(0)) => self.record(ctx),
                _ => AppAction::None,
            },
            View::Summary(ref mut text) => {
                if long {
                    AppAction::None
                } else if *event == SystemEvent::Back {
                    AppAction::SwitchApp(AppId::Launcher)
                } else if text.next() {
                    AppAction::REDRAW
                } else {
                    self.reload(ctx);
                    self.menu.select(FIRST_CONV); // the conversation just saved
                    self.go(View::Home)
                }
            }
            View::Error(_) => match event {
                _ if long => AppAction::None,
                _ => match self.last.take() {
                    Some(v @ View::Talk { .. }) => self.go(v),
                    _ => self.home(ctx),
                },
            },
        }
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
        if self.session {
            ctx.send(ToPhone::TutorEnd);
            self.close_session(ctx);
        }
    }

    /// Live: Mów talks over the tutor, PL works while it speaks.
    fn handles_input_while_speaking(&self) -> bool {
        self.live && matches!(self.view, View::Talk { .. })
    }

    fn coalesce_navigation(&self) -> bool {
        self.view == View::Home
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::Talk { .. } | View::Recording | View::Summary(_) | View::Conv { .. } => Some(Bar::NORMAL.hit_top()),
            View::ConfirmDelete { .. } => Some(Bar::BIG.hit_top()),
            _ => None,
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        let header = format!("< Rozmowa · {}", self.lang.title);
        let w = WIDTH as i32 - 2 * MARGIN;
        match &self.view {
            View::Home => self.menu.render_with(fb, &header, "", |i| match i {
                LIVE_ROW => MenuItem { title: if self.live { "✓ Live" } else { "Live" }.into(), detail: String::new() },
                i if i < MODES.len() => MenuItem { title: MODES[i].label.into(), detail: String::new() },
                i => {
                    let c = &self.convs[i - FIRST_CONV];
                    let date = crate::time::format_date(c.id, false, crate::time::utc_offset_s());
                    if c.title.is_empty() {
                        MenuItem { title: format!("Rozmowa {date}"), detail: String::new() }
                    } else {
                        MenuItem { title: c.title.clone(), detail: date }
                    }
                }
            }),
            View::Conv { id, text } => text.render_bar(fb, &format!("< {}", text::fit(Face::Body, &self.title(*id), 120)), &["Kontynuuj", "Usuń"]),
            View::ConfirmDelete { id } => widgets::confirm_delete(fb, &header, &self.title(*id)),
            View::Waiting(wait) => {
                widgets::header(fb, &header);
                widgets::waiting(fb, wait.label());
                if !self.notice.is_empty() {
                    text::draw_wrapped(fb, Face::Small, &self.notice, Point::new(MARGIN, 125), w, 3);
                }
            }
            View::Recording => {
                widgets::header(fb, &header);
                widgets::speak_screen(fb);
            }
            View::Talk { say, pl, heard, correction, show_pl, .. } => {
                widgets::header(fb, &header);
                let mut y = HEADER_H as i32 + 4;
                let face = text::face_for(say, w, 4);
                y = text::draw_wrapped(fb, face, say, Point::new(MARGIN, y), w, 5) + 3;
                if *show_pl {
                    // (Live: the translation may still be on its way.)
                    y = text::draw_wrapped(fb, Face::Small, if pl.is_empty() { "…" } else { pl }, Point::new(MARGIN, y), w, 3) + 3;
                }
                if !self.notice.is_empty() && y < BTN_TOP - 26 {
                    y = text::draw_wrapped(fb, Face::Small, &self.notice, Point::new(MARGIN, y), w, 2) + 2;
                }
                if !heard.is_empty() && y < BTN_TOP - 26 {
                    y = text::draw_wrapped(fb, Face::Small, &format!("Ty: {heard}"), Point::new(MARGIN, y), w, 2) + 2;
                }
                if !correction.is_empty() && y < BTN_TOP - 14 {
                    let lines = ((BTN_TOP - 2 - y) / text::line_height(Face::Small)).max(1) as usize;
                    text::draw_wrapped(fb, Face::Small, &format!("Popr.: {correction}"), Point::new(MARGIN, y), w, lines);
                }
                Bar::NORMAL.draw(fb, &["Mów", if *show_pl { "Ukryj" } else { "PL" }, "Koniec"]);
            }
            View::Summary(text) => text.render(fb, "< Podsumowanie", "Gotowe"),
            View::Error(msg) => {
                widgets::header(fb, &header);
                widgets::error_screen(fb, msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;
    use alloc::vec::Vec;

    #[test]
    fn session_flow() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::RUSSIAN);
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p); // Nowa rozmowa
        assert!(p.chat_out.as_ref().unwrap()[0].starts_with("RS\tru-RU\tfree\t"));
        r.render(&mut DisplayBuffer::new());
        r.phone(&FromPhone::parse("RT\tПривет! Как дела?\tCześć! Jak leci?\t\t").unwrap(), &mut p);
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, &mut p); // PL
        assert!(matches!(r.view, View::Talk { show_pl: true, .. }));
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p); // Mów
        assert_eq!(r.view, View::Recording);
        // A late tutor line doesn't replace the recording screen.
        assert_eq!(r.phone(&FromPhone::parse("RT\tx\ty\t\t").unwrap(), &mut p), None);
        assert_eq!(p.voice.last(), Some(&("ask", 1)));
        r.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert!(matches!(r.view, View::Waiting(_)));
        r.phone(&FromPhone::parse("RT\tХорошо!\tDobrze!\tУ меня хорошо дела\tУ меня всё хорошо – tak się mówi").unwrap(), &mut p);
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Koniec
        assert_eq!(p.chat_out.as_ref().unwrap().last().unwrap(), "RE");
        assert_eq!(r.phone(&FromPhone::parse("RT\tlate\t\t\t").unwrap(), &mut p), None, "session ended");
        r.phone(&FromPhone::parse("RX\tDobrze: pytania\u{1F}Poprawki:\u{1F}- всё хорошо\u{1F}Nowe słowa:\u{1F}- дела – sprawy").unwrap(), &mut p);
        assert!(matches!(r.view, View::Summary(_)));
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(r.view, View::Home);
        r.on_unmount(&mut p);
        assert_eq!(p.chat_out.as_ref().unwrap().iter().filter(|l| *l == "RE").count(), 1, "no second RE");
    }

    #[test]
    fn failed_recording_keeps_the_turn() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::RUSSIAN);
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        r.phone(&FromPhone::parse("RT\tПривет!\tCześć!\t\t").unwrap(), &mut p);
        p.chat_out = None; // phone gone: recording can't start
        r.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert!(matches!(r.view, View::Error(_)));
        r.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p);
        assert!(matches!(r.view, View::Talk { .. }), "back to the tutor's line");
    }

    #[test]
    fn back_while_summarizing_leaves_and_a_failed_start_ends_the_session() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::RUSSIAN);
        r.handle_event(&press(Button::Power), &mut p);
        line(&mut r, &mut p, "RT\tПривет!\tCześć!\t\t");
        r.handle_event(&SystemEvent::Back, &mut p);
        assert_eq!(r.view, View::Waiting(Wait::Summarizing));
        r.handle_event(&SystemEvent::Back, &mut p);
        assert_eq!(r.view, View::Home);
        assert_eq!(p.chat_out.as_ref().unwrap().iter().filter(|l| *l == "RE").count(), 1, "RE sent once");
        // An error before the first turn: the session is over, nothing to go back to.
        r.handle_event(&press(Button::Power), &mut p);
        assert!(r.session);
        line(&mut r, &mut p, "RQ\tBrak klucza");
        assert!(!r.session);
        r.handle_event(&press(Button::Power), &mut p);
        assert_eq!(r.view, View::Home);
    }

    fn press(button: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press: false }
    }

    fn line(r: &mut RozmowaApp, p: &mut MemoryPlatform, l: &str) -> Option<RedrawScope> {
        r.phone(&FromPhone::parse(l).unwrap(), p)
    }

    #[test]
    fn live_toggle_is_the_last_row_and_persists() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::GERMAN);
        r.on_mount(&mut p);
        assert!(r.live, "on by default");
        for _ in 0..LIVE_ROW {
            r.handle_event(&press(Button::Boot), &mut p);
        }
        r.render(&mut DisplayBuffer::new());
        assert_eq!(r.handle_event(&press(Button::Power), &mut p), AppAction::REDRAW);
        assert!(!r.live);
        assert_eq!(r.view, View::Home);
        let mut again = RozmowaApp::new(&crate::deck::GERMAN);
        again.on_mount(&mut p);
        assert!(!again.live, "saved");
        again.handle_event(&press(Button::Power), &mut p); // Nowa rozmowa
        assert_eq!(p.chat_out.as_ref().unwrap()[0].split('\t').nth(6), Some("0"), "RS says: not live");
        assert!(!p.link_held);
    }

    #[test]
    fn live_session() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::RUSSIAN);
        r.on_mount(&mut p);
        r.handle_event(&press(Button::Power), &mut p); // Nowa rozmowa
        assert_eq!(p.chat_out.as_ref().unwrap()[0].split('\t').nth(6), Some("1"), "RS says: live");
        assert!(p.link_held, "fast link for the session");
        assert!(!r.handles_input_while_speaking(), "waiting: a press only stops the speech");
        line(&mut r, &mut p, "RT\tПривет! Как дела?\t\t\t\t1");
        assert!(r.handles_input_while_speaking(), "Mów can talk over the tutor");
        assert_eq!(line(&mut r, &mut p, "RC\t9\tstare\t"), None, "another turn's extras");
        assert_eq!(line(&mut r, &mut p, "RC\t1\tCześć! Jak leci?\t"), Some(RedrawScope::Partial));
        assert!(matches!(&r.view, View::Talk { pl, .. } if pl == "Cześć! Jak leci?"));
        r.handle_event(&press(Button::Boot), &mut p); // PL: no interruption
        assert_eq!(p.speech_stops, 0);
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&press(Button::Power), &mut p); // Mów
        assert_eq!((r.view.clone(), p.speech_stops), (View::Recording, 1), "speech stopped, recording");
        assert_eq!(line(&mut r, &mut p, "RC\t1\tx\ty"), None, "late extras");
        r.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        line(&mut r, &mut p, "RT\tХорошо!\t\tУ меня хорошо дела\t\t2");
        line(&mut r, &mut p, "RC\t2\tDobrze!\tУ меня всё хорошо – tak się mówi");
        assert!(matches!(&r.view, View::Talk { correction, turn: 2, .. } if correction.starts_with("У меня всё")));
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Koniec
        assert_eq!(p.chat_out.as_ref().unwrap().last().unwrap(), "RE");
        assert!(!p.link_held, "link released");
    }

    #[test]
    fn saved_conversations_resume_and_delete() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), now: 1_800_000_000, ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::GERMAN);
        r.on_mount(&mut p);
        r.handle_event(&press(Button::Power), &mut p); // Nowa rozmowa
        assert!(p.chat_out.as_ref().unwrap()[0].ends_with("\t1800000000"), "RS carries the new conversation's id");
        line(&mut r, &mut p, "RT\tHallo!\tCześć!\t\t");
        r.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Koniec
        // (The shell stores the summary; here directly.)
        Convs::summarized(&mut p, 1_800_000_000, "Weekend", "Dobrze: dużo");
        line(&mut r, &mut p, "RX\tDobrze: dużo\tWeekend\t1800000000");
        r.handle_event(&press(Button::Power), &mut p); // Gotowe
        assert_eq!(r.view, View::Home);
        assert_eq!(r.menu.selected(), FIRST_CONV, "the saved conversation is selected");
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&press(Button::Power), &mut p); // open it
        assert!(matches!(r.view, View::Conv { id: 1_800_000_000, .. }));
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&press(Button::Boot), &mut p); // page (wraps)
        r.handle_event(&SystemEvent::TouchTap { x: 50, y: 180 }, &mut p); // Kontynuuj
        let rs = p.chat_out.as_ref().unwrap().last().unwrap().clone();
        assert!(rs.starts_with("RS\tde-DE\t") && rs.ends_with("\t1800000000"), "{rs}");
        r.handle_event(&SystemEvent::Back, &mut p); // end again
        line(&mut r, &mut p, "RX\tx\tWeekend\t1800000000");
        r.handle_event(&press(Button::Power), &mut p);
        r.handle_event(&press(Button::Power), &mut p); // open
        r.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // Usuń
        assert!(matches!(r.view, View::ConfirmDelete { .. }));
        r.render(&mut DisplayBuffer::new());
        r.handle_event(&press(Button::Power), &mut p); // yes
        assert_eq!(p.chat_out.as_ref().unwrap().last().unwrap(), "RD\t1800000000");
        assert_eq!(r.view, View::Home);
        assert!(r.convs.is_empty());
    }

    #[test]
    fn live_fallback_notice() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut r = RozmowaApp::new(&crate::deck::ITALIAN);
        r.on_mount(&mut p);
        assert_eq!(line(&mut r, &mut p, "RN\tbez sesji"), None, "no session");
        r.handle_event(&press(Button::Power), &mut p);
        assert_eq!(line(&mut r, &mut p, "RN\tLive niedostępny – zwykła rozmowa."), Some(RedrawScope::Partial));
        r.render(&mut DisplayBuffer::new());
        line(&mut r, &mut p, "RT\tCiao!\tCześć!\t\t");
        r.render(&mut DisplayBuffer::new());
        assert!(!r.notice.is_empty(), "shown with the first line");
        r.handle_event(&press(Button::Power), &mut p); // Mów
        assert!(r.notice.is_empty(), "until the next recording");
        r.on_unmount(&mut p);
        assert!(!p.link_held);
    }
}
