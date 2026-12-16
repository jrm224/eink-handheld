//! "Basia": the WhatsApp conversation with one contact, bridged by the phone
//! companion app (see [`crate::chat`]).
//!
//! Conversation: newest message at the bottom. BOOT = older page (wraps
//! to the newest), tap upper / lower half = older / newer. Bottom bar:
//! "Odpowiedz" (or PWR) = reply menu, microphone = voice reply. Nothing is
//! sent without confirming "Wyślij". Back: header, left third. PWR
//! double-click: launcher.
//!
//! Voice reply: the handheld streams the microphone to the phone, which
//! transcribes it on-device and sends back the text for confirmation.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::chat::{self, ChatEvent, Log, Message, Status};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{FromPhone, ToPhone, VoicePurpose};
use crate::text::{self, Face};
use crate::voice::{self, RecordingAction, Voice};
use crate::widgets::{self, button, confirm_choice, mic_icon, Bar, BTN_TOP, HEADER_H, INK};

/// Quick replies (sent as-is; emoji shown as text on the device).
pub const QUICK_REPLIES: [&str; 5] = ["tak", "nie", "kc bbdn ❤️", "wracam", "sekundkę"];
/// First entry of the reply menu, before the quick replies.
const VOICE_ITEM: &str = "Nagraj głosem";

/// Width of the microphone button at the right end of the bottom bar.
const MIC_W: i32 = 46;
const AREA_TOP: i32 = HEADER_H as i32 + 2;
const AREA_BOTTOM: i32 = BTN_TOP - 3;
const MARGIN: i32 = 4;
/// Own messages are indented, like chat bubbles on the right.
const MINE_INDENT: i32 = 28;
const GAP: i32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Conversation,
    Replies,
    /// Send `text`? `voice`: it came from a recording (tap it to re-record).
    Confirm { text: String, voice: bool },
    Recording,
    /// Waiting for the transcript, or showing why it failed.
    Transcribing { error: Option<String> },
}

pub struct ChatApp {
    log: Log,
    /// Messages `..end` are candidates for display (bottom = `end - 1`).
    end: usize,
    view: View,
    menu: ListMenu,
    now: i64,
    voice: Voice,
}

impl Default for ChatApp {
    fn default() -> Self {
        Self::new()
    }
}

fn status_label(m: &Message) -> &'static str {
    match m.status {
        Status::Pending => " · wysyłanie…",
        Status::Failed => " · błąd",
        Status::Sent | Status::Received => "",
    }
}

fn block_text(m: &Message) -> String {
    chat::display_text(&m.text).replace('\n', " ")
}

fn block_x(m: &Message) -> (i32, i32) {
    if m.mine {
        // Leave room on the right for the ^ / v scroll arrows.
        (MARGIN + MINE_INDENT, WIDTH as i32 - 2 * MARGIN - MINE_INDENT - 8)
    } else {
        (MARGIN, WIDTH as i32 - 2 * MARGIN - MINE_INDENT)
    }
}

fn block_height(m: &Message) -> i32 {
    let (_, w) = block_x(m);
    let lines = text::wrapped_line_count(Face::Body, &block_text(m), w).max(1) as i32;
    text::line_height(Face::Small) + lines * text::line_height(Face::Body)
}

impl ChatApp {
    pub fn new() -> Self {
        Self {
            log: Log::default(),
            end: 0,
            view: View::Conversation,
            menu: ListMenu::new(QUICK_REPLIES.len() + 1, 29, true),
            now: 0,
            voice: Voice::default(),
        }
    }

    /// Index of the oldest message that fits when `end - 1` is at the bottom.
    fn first_shown(&self, end: usize) -> usize {
        let mut h = 0;
        let mut first = end;
        for i in (0..end).rev() {
            let bh = block_height(&self.log.messages[i]) + GAP;
            if h + bh > AREA_BOTTOM - AREA_TOP && first != end {
                break;
            }
            h += bh;
            first = i;
        }
        first
    }

    fn older(&mut self) -> AppAction {
        let first = self.first_shown(self.end);
        self.end = if first == 0 { self.log.messages.len() } else { first };
        AppAction::REDRAW
    }

    fn newer(&mut self) -> AppAction {
        let len = self.log.messages.len();
        if self.end >= len {
            return AppAction::None;
        }
        // Furthest page that still continues right after the old one.
        let old_end = self.end;
        let mut end = old_end + 1;
        while end < len && self.first_shown(end + 1) <= old_end {
            end += 1;
        }
        self.end = end.min(len);
        AppAction::REDRAW
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    fn start_voice(&mut self, ctx: &mut dyn Platform) -> AppAction {
        match self.voice.start(VoicePurpose::Dictation, ctx) {
            Some(_) => self.go(View::Recording),
            None => self.go(View::Transcribing { error: Some(String::from(voice::NO_PHONE)) }),
        }
    }

    fn send(&mut self, text: &str, ctx: &mut dyn Platform) {
        let id = self.log.add_reply(text, ctx.now_unix().max(0) as u32, Status::Pending);
        if !ctx.send(ToPhone::Reply { id, text }) {
            let _ = self.log.apply(&ChatEvent::Status { id, ok: false }, true);
        }
        self.log.save(ctx);
        self.end = self.log.messages.len();
    }

    fn render_conversation(&self, fb: &mut DisplayBuffer) {
        if self.log.messages.is_empty() {
            text::draw_centered(fb, Face::Body, "Brak wiadomości.", 70, WIDTH as i32);
            text::draw_centered(fb, Face::Small, "Nowe przyjdą z telefonu", 92, WIDTH as i32);
            text::draw_centered(fb, Face::Small, "(aplikacja E-Ink Companion).", 106, WIDTH as i32);
        }
        let first = self.first_shown(self.end);
        let blocks: Vec<&Message> = self.log.messages[first..self.end].iter().collect();
        let total: i32 = blocks.iter().map(|m| block_height(m) + GAP).sum();
        // Bottom-aligned; a single over-tall message is cut at the bottom.
        let mut y = (AREA_BOTTOM - total).max(AREA_TOP);
        for m in blocks {
            let (x, w) = block_x(m);
            let who = if m.mine { "Ja" } else { "Basia" };
            let meta = format!("{who} · {}{}", crate::time::format_time(m.time, self.now, crate::time::utc_offset_s()), status_label(m));
            text::draw_line(fb, Face::Small, &meta, Point::new(x, y));
            y += text::line_height(Face::Small);
            let lines = ((AREA_BOTTOM - y) / text::line_height(Face::Body)).max(1) as usize;
            y = text::draw_wrapped(fb, Face::Body, &block_text(m), Point::new(x, y), w, lines) + GAP;
            if m.mine {
                let _ = Line::new(Point::new(x - 6, y - GAP - 2), Point::new(x - 6, y - GAP - block_height(m) + 2))
                    .into_styled(PrimitiveStyle::with_stroke(INK, 2))
                    .draw(fb);
            }
        }
        // Arrows: older messages above / newer below.
        if first > 0 {
            text::draw_line(fb, Face::Small, "^", Point::new(WIDTH as i32 - 10, AREA_TOP));
        }
        if self.end < self.log.messages.len() {
            text::draw_line(fb, Face::Small, "v", Point::new(WIDTH as i32 - 10, AREA_BOTTOM - text::line_height(Face::Small)));
        }
        let reply_w = WIDTH as i32 - 6 - MIC_W - 4;
        button(fb, Rectangle::new(Point::new(3, BTN_TOP), Size::new(reply_w as u32, Bar::NORMAL.h)));
        text::draw_centered(fb, Face::Medium, "Odpowiedz", BTN_TOP + 7, reply_w + 6);
        let mic = Rectangle::new(Point::new(WIDTH as i32 - 3 - MIC_W, BTN_TOP), Size::new(MIC_W as u32, Bar::NORMAL.h));
        button(fb, mic);
        mic_icon(fb, mic.center(), 1);
    }

    fn render_confirm(&self, fb: &mut DisplayBuffer, text: &str, voice: bool) {
        text::draw_centered(fb, Face::Large, "Wysłać do Basi?", 32, WIDTH as i32);
        let t = format!("\"{}\"", chat::display_text(text));
        let face = text::face_for(&t, WIDTH as i32 - 20, 4);
        let lines = if face == Face::Medium { 4 } else { 6 };
        text::draw_wrapped(fb, face, &t, Point::new(10, 62), WIDTH as i32 - 20, lines);
        if voice {
            text::draw_centered(fb, Face::Small, "(dotknij tekstu: nagraj ponownie)", 148, WIDTH as i32);
        }
        Bar::BIG.draw(fb, &["Anuluj", "Wyślij"]);
    }

    fn render_recording(&self, fb: &mut DisplayBuffer) {
        widgets::recording_screen(fb, "Mów…", "nagrywanie, maks. 30 s", &["Gotowe"]);
    }

    fn render_transcribing(&self, fb: &mut DisplayBuffer, error: Option<&str>) {
        match error {
            None => {
                text::draw_centered(fb, Face::Large, "Rozpoznawanie…", 70, WIDTH as i32);
                text::draw_centered(fb, Face::Small, "telefon zamienia mowę na tekst", 100, WIDTH as i32);
                text::draw_centered(fb, Face::Small, "dotknij, aby anulować", 176, WIDTH as i32);
            }
            Some(e) => widgets::error_screen(fb, e),
        }
    }
}

impl App for ChatApp {
    fn id(&self) -> AppId {
        AppId::WhatsApp
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.log = Log::load(ctx);
        self.now = ctx.now_unix();
        if self.log.unread > 0 {
            self.log.unread = 0;
            self.log.save(ctx);
        }
        self.end = self.log.messages.len();
        self.view = View::Conversation;
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::Replies => None,
            View::Confirm { .. } => Some(Bar::BIG.hit_top()),
            _ => Some(Bar::NORMAL.hit_top()),
        }
    }

    fn coalesce_navigation(&self) -> bool {
        self.view == View::Replies
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Chat(ev) = msg else { return None };
        if let ChatEvent::Transcript { id, text } = ev {
            let waiting = matches!(self.view, View::Recording | View::Transcribing { error: None });
            if !(waiting && self.voice.is(*id)) {
                return None;
            }
            self.view = match text {
                Ok(t) if !t.is_empty() => View::Confirm { text: t.clone(), voice: true },
                Ok(_) => View::Transcribing { error: Some(String::from("Nie rozpoznano mowy.")) },
                Err(e) => View::Transcribing { error: Some(e.clone()) },
            };
            return Some(RedrawScope::Partial);
        }
        let at_bottom = self.end >= self.log.messages.len();
        self.now = ctx.now_unix();
        if !self.log.apply(ev, true) {
            return None;
        }
        self.log.save(ctx);
        if at_bottom {
            self.end = self.log.messages.len();
        }
        (self.view == View::Conversation).then_some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        self.now = ctx.now_unix();
        match self.view {
            View::Conversation => match *event {
                SystemEvent::Back => AppAction::SwitchApp(AppId::Launcher),
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                SystemEvent::ButtonPress { button: Button::Boot, .. } => self.older(),
                SystemEvent::ButtonPress { button: Button::Power, .. } => {
                    self.menu.select(0);
                    self.go(View::Replies)
                }
                SystemEvent::TouchTap { x, y } => {
                    let y = y as i32;
                    if y < HEADER_H as i32 {
                        AppAction::SwitchApp(AppId::Launcher)
                    } else if y >= Bar::NORMAL.hit_top() {
                        if x as i32 >= WIDTH as i32 - 3 - MIC_W - 2 {
                            self.start_voice(ctx)
                        } else {
                            self.menu.select(0);
                            self.go(View::Replies)
                        }
                    } else if y < (AREA_TOP + AREA_BOTTOM) / 2 {
                        self.older()
                    } else {
                        self.newer()
                    }
                }
            },
            View::Replies => match self.menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => self.go(View::Conversation),
                MenuAction::Select(0) => self.start_voice(ctx),
                MenuAction::Select(i) => self.go(View::Confirm { text: String::from(QUICK_REPLIES[i - 1]), voice: false }),
            },
            View::Confirm { ref text, voice } => {
                match confirm_choice(event) {
                    // Tapping the text of a voice reply records it again.
                    None if voice && matches!(event, SystemEvent::TouchTap { .. }) => self.start_voice(ctx),
                    None => AppAction::None,
                    Some(true) => {
                        let text = text.clone();
                        self.send(&text, ctx);
                        self.go(View::Conversation)
                    }
                    Some(false) if voice => self.go(View::Conversation),
                    Some(false) => self.go(View::Replies),
                }
            }
            View::Recording => match self.voice.handle(event, ctx) {
                RecordingAction::Cancel => self.go(View::Conversation),
                RecordingAction::Ignore => AppAction::None,
                RecordingAction::Done => self.go(View::Transcribing { error: None }),
            },
            View::Transcribing { ref error } => match *event {
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                // Any tap / Back while waiting cancels (a late result is ignored).
                SystemEvent::Back | SystemEvent::TouchTap { .. } => self.go(View::Conversation),
                _ if error.is_some() => self.go(View::Conversation),
                _ => AppAction::None,
            },
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        if self.view == View::Replies {
            let items: Vec<MenuItem> = core::iter::once(String::from(VOICE_ITEM))
                .chain(QUICK_REPLIES.iter().map(|r| chat::display_text(r)))
                .map(|title| MenuItem { title, detail: String::new() })
                .collect();
            self.menu.render(fb, "< Odpowiedz", "", &items);
            return;
        }
        widgets::header(fb, "< Basia");
        match &self.view {
            View::Conversation => self.render_conversation(fb),
            View::Confirm { text, voice } => self.render_confirm(fb, text, *voice),
            View::Recording => self.render_recording(fb),
            View::Transcribing { error } => self.render_transcribing(fb, error.as_deref()),
            View::Replies => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    fn press(button: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press: false }
    }

    fn incoming(id: u32, t: u32, text: &str) -> ChatEvent {
        ChatEvent::Message { id, mine: false, time: t, text: text.into() }
    }

    #[test]
    fn unread_cleared_on_open_and_reply_needs_confirmation() {
        let mut p = MemoryPlatform { now: 1_791_973_800, chat_out: Some(Vec::new()), ..Default::default() };
        let mut log = Log::load(&mut p);
        log.apply(&incoming(1, 1_791_973_700, "Hej, kupisz mleko?"), false);
        log.save(&mut p);
        assert_eq!(Log::load(&mut p).unread, 1);

        let mut app = ChatApp::new();
        app.on_mount(&mut p);
        assert_eq!(Log::load(&mut p).unread, 0, "opening the chat marks it read");
        app.render(&mut DisplayBuffer::new());

        app.handle_event(&press(Button::Power), &mut p); // -> reply menu
        assert_eq!(app.view, View::Replies);
        app.handle_event(&press(Button::Boot), &mut p); // skip "Nagraj głosem"
        app.handle_event(&press(Button::Power), &mut p); // pick "tak" -> confirm
        assert_eq!(app.view, View::Confirm { text: "tak".into(), voice: false });
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Boot), &mut p); // Anuluj
        assert_eq!(app.view, View::Replies);
        assert!(p.chat_out.as_ref().unwrap().is_empty(), "nothing sent without confirmation");
        app.handle_event(&press(Button::Power), &mut p);
        app.handle_event(&press(Button::Power), &mut p); // Wyślij
        let out = p.chat_out.as_ref().unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].starts_with("R\t") && out[0].ends_with("\ttak"));
        assert_eq!(app.log.messages.last().unwrap().status, Status::Pending);

        // Phone confirms.
        let id = app.log.messages.last().unwrap().id;
        assert_eq!(app.phone(&FromPhone::Chat(ChatEvent::Status { id, ok: true }), &mut p), Some(RedrawScope::Partial));
        assert_eq!(app.log.messages.last().unwrap().status, Status::Sent);
    }

    #[test]
    fn voice_reply_flow() {
        let mut p = MemoryPlatform { now: 1_791_973_800, chat_out: Some(Vec::new()), ..Default::default() };
        let mut app = ChatApp::new();
        app.on_mount(&mut p);
        // Microphone button in the bottom bar.
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p);
        assert_eq!(app.view, View::Recording);
        let id = p.voice[0].1;
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert_eq!(app.view, View::Transcribing { error: None });
        app.render(&mut DisplayBuffer::new());
        // A stale transcript is ignored; the right one opens the confirmation.
        assert_eq!(app.phone(&FromPhone::Chat(ChatEvent::Transcript { id: id + 7, text: Ok("x".into()) }), &mut p), None);
        let t = FromPhone::Chat(ChatEvent::Transcript { id, text: Ok("Będę za pięć minut, kupię chleb".into()) });
        assert_eq!(app.phone(&t, &mut p), Some(RedrawScope::Partial));
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // Wyślij
        assert!(p.chat_out.as_ref().unwrap()[0].ends_with("\tBędę za pięć minut, kupię chleb"));
        assert_eq!(p.voice, alloc::vec![("start", id), ("stop", 0)]);

        // Not connected: an error screen, any tap goes back.
        p.chat_out = None;
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p);
        assert!(matches!(app.view, View::Transcribing { error: Some(_), .. }));
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 100 }, &mut p);
        assert_eq!(app.view, View::Conversation);
    }

    #[test]
    fn reply_without_phone_fails_and_paging_wraps() {
        let mut p = MemoryPlatform { now: 1_791_973_800, ..Default::default() };
        let mut log = Log::default();
        for i in 0..20 {
            log.apply(&incoming(i + 1, 1_791_970_000 + i * 60, "Wiadomość numer coś tam, trochę dłuższa żeby się zawijała."), true);
        }
        log.save(&mut p);
        let mut app = ChatApp::new();
        app.on_mount(&mut p);
        let len = app.log.messages.len();
        assert_eq!(app.end, len);
        app.handle_event(&press(Button::Boot), &mut p);
        assert!(app.end < len, "older page");
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 150 }, &mut p);
        assert_eq!(app.end, len, "newer page back to the bottom");
        for _ in 0..30 {
            app.handle_event(&press(Button::Boot), &mut p);
            app.render(&mut DisplayBuffer::new());
        }
        // Not connected: the reply is marked failed.
        app.end = len;
        app.handle_event(&SystemEvent::TouchTap { x: 60, y: 180 }, &mut p); // Odpowiedz
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Power), &mut p);
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p);
        assert_eq!(app.log.messages.last().unwrap().status, Status::Failed);
    }
}
