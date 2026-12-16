//! Powiedz to: speaking practice in context. Recognising a word on a
//! flashcard doesn't train producing it when a situation calls for it, so
//! each round is a short everyday situation, written by Gemini in the target
//! language around a word the learner already knows (or is learning), which
//! has to be answered aloud. Gemini then judges the answer and shows a
//! natural version; the word's FSRS card is updated (see
//! [`FlashcardApp::grade_spoken`]). Endless: it goes on until the learner
//! leaves.
//!
//! Lines (companion app `Practice`): `PS` asks for a situation (`PQ` back),
//! the answer is a voice recording with purpose `say <id>` (`PA` back); `PE`
//! reports a failure. The next situation is requested while the current
//! answer is being judged, so there is no wait between rounds.
//!
//! Screen: the situation (**PL** toggles a Polish translation, **Słuchaj**
//! reads it aloud), **Mów** (also PWR) records the answer; the verdict shows
//! what was heard, a better version, a note and the word, with **Jeszcze
//! raz** / **Dalej** (PWR).

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::deck::Language;
use crate::display::{DisplayBuffer, WIDTH};
use crate::flashcards::FlashcardApp;
use crate::input::Button;
use crate::proto::{FromPhone, PracticeLine, ToPhone, Verdict, VoicePurpose};
use crate::text::{self, Face};
use crate::voice::{self, RecordingAction, Voice};
use crate::widgets::{self, Bar, BTN_TOP, HEADER_H};

const MARGIN: i32 = 5;
/// A word isn't asked again within this many rounds.
const NO_REPEAT: usize = 15;
/// Known words sent as building material for the situations.
const KNOWN_SAMPLE: usize = 120;

/// A situation from the phone, for card `card`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Situation {
    id: u32,
    card: u16,
    text: String,
    pl: String,
    /// A round around a saved phrase ("target – Polish"): no card to grade.
    phrase: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    /// Waiting for the situation.
    Loading,
    Ask { show_pl: bool },
    Recording,
    /// Waiting for the verdict.
    Checking,
    Verdict { verdict: Verdict, heard: String, better: String, note: String },
    Message(String),
}

pub struct PowiedzApp {
    lang: &'static Language,
    cards: FlashcardApp,
    pool: Vec<u16>,
    recent: VecDeque<u16>,
    known: String,
    rng: u32,
    /// The situation on screen.
    current: Option<Situation>,
    /// The next one, requested in advance (`text` empty until it arrives).
    next: Option<Situation>,
    /// Graded already (only the first answer to a situation counts).
    graded: bool,
    view: View,
    voice: Voice,
}

impl PowiedzApp {
    pub fn new(lang: &'static Language) -> Self {
        Self {
            lang,
            cards: FlashcardApp::new(lang),
            pool: Vec::new(),
            recent: VecDeque::new(),
            known: String::new(),
            rng: 1,
            current: None,
            next: None,
            graded: false,
            view: View::Loading,
            voice: Voice::default(),
        }
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    /// A card for the next situation: due cards are picked more often, and
    /// none of the last [`NO_REPEAT`].
    fn pick(&mut self) -> u16 {
        let fresh: Vec<u16> = self.pool.iter().copied().filter(|c| !self.recent.contains(c)).collect();
        let from = if fresh.is_empty() { &self.pool } else { &fresh };
        let due: Vec<u16> = from.iter().copied().filter(|&c| self.cards.is_due(c)).collect();
        // xorshift32
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        let r = self.rng as usize;
        let card = if !due.is_empty() && r % 2 == 0 { due[(r / 2) % due.len()] } else { from[(r / 2) % from.len()] };
        self.recent.push_back(card);
        if self.recent.len() > NO_REPEAT {
            self.recent.pop_front();
        }
        card
    }

    /// Asks the phone for a situation; `None` if the phone isn't there.
    fn request(&mut self, ctx: &mut dyn Platform) -> Option<Situation> {
        let card = self.pick();
        let id = ctx.next_request_id();
        let c = self.cards.deck_card(card);
        let word = text::strip_stress(c.headword);
        let msg = ToPhone::PracticeSituation { id, lang: self.lang.tts, word: &word, pl: c.pl, known: &self.known };
        ctx.send(msg).then(|| Situation { id, card, text: String::new(), pl: String::new(), phrase: String::new() })
    }

    /// Shows the next situation (requesting it if needed).
    fn advance(&mut self, ctx: &mut dyn Platform) -> AppAction {
        self.graded = false;
        let next = match self.next.take() {
            Some(n) => Some(n),
            None => self.request(ctx),
        };
        let Some(next) = next else { return self.go(View::Message(voice::NO_PHONE.into())) };
        let ready = !next.text.is_empty();
        self.current = Some(next);
        self.go(if ready { View::Ask { show_pl: false } } else { View::Loading })
    }

    fn record(&mut self, ctx: &mut dyn Platform) -> AppAction {
        let Some(id) = self.current.as_ref().map(|s| s.id) else { return AppAction::None };
        if self.voice.start(VoicePurpose::Practice { id }, ctx).is_none() {
            return self.go(View::Message(voice::NO_PHONE.into()));
        }
        self.go(View::Recording)
    }
}

impl App for PowiedzApp {
    fn id(&self) -> AppId {
        AppId::Languages
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.pool = self.cards.practice_pool(ctx);
        let (known, _) = self.cards.vocab_snapshot(ctx, KNOWN_SAMPLE, 0);
        self.known = known.join(",");
        self.rng = (ctx.now_unix() as u32) | 1;
        if self.pool.is_empty() {
            self.view = View::Message("Najpierw poznaj kilka słów w „Ucz się”.".into());
        } else {
            self.advance(ctx);
        }
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Practice(line) = msg else { return None };
        match line {
            PracticeLine::Situation { id, text, pl, phrase } => {
                if let Some(n) = self.next.as_mut().filter(|n| n.id == *id) {
                    (n.text, n.pl, n.phrase) = (text.clone(), pl.clone(), phrase.clone());
                    return None; // shown after the verdict
                }
                let cur = self.current.as_mut().filter(|c| c.id == *id && self.view == View::Loading)?;
                (cur.text, cur.pl, cur.phrase) = (text.clone(), pl.clone(), phrase.clone());
                self.view = View::Ask { show_pl: false };
            }
            PracticeLine::Answer { id, verdict, heard, better, note } => {
                let cur = self.current.as_ref().filter(|c| c.id == *id && self.view == View::Checking)?;
                if !self.graded {
                    self.graded = true;
                    // Phrase rounds are scheduled on the phone.
                    if cur.phrase.is_empty() {
                        let card = cur.card;
                        self.cards.grade_spoken(card, *verdict != Verdict::Wrong, ctx);
                    }
                }
                self.view = View::Verdict { verdict: *verdict, heard: heard.clone(), better: better.clone(), note: note.clone() };
            }
            PracticeLine::Error { id, message } => {
                if self.next.as_ref().is_some_and(|n| n.id == *id) {
                    self.next = None; // requested again when needed
                    return None;
                }
                // Only while waiting: a late error must not break off a new attempt.
                self.current.as_ref().filter(|c| c.id == *id && matches!(self.view, View::Loading | View::Checking))?;
                self.view = View::Message(message.clone());
            }
        }
        Some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        if *event == SystemEvent::Back && self.view != View::Recording {
            return AppAction::SwitchApp(AppId::Launcher);
        }
        match self.view {
            View::Loading | View::Checking => AppAction::None,
            View::Ask { ref mut show_pl } => match (*event, Bar::NORMAL.hit_event(event, 3)) {
                (SystemEvent::ButtonPress { button: Button::Power, long_press: false }, _) | (_, Some(0)) => self.record(ctx),
                (SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, _) | (_, Some(1)) => {
                    *show_pl = !*show_pl;
                    AppAction::REDRAW
                }
                (_, Some(2)) => {
                    if let Some(s) = &self.current {
                        ctx.send(ToPhone::Speak { lang: self.lang.tts, text: &s.text });
                    }
                    AppAction::None
                }
                _ => AppAction::None,
            },
            View::Recording => match self.voice.handle(event, ctx) {
                RecordingAction::Ignore => AppAction::None,
                RecordingAction::Cancel => self.go(View::Ask { show_pl: false }),
                RecordingAction::Done => {
                    if self.next.is_none() {
                        self.next = self.request(ctx); // ready by the time the verdict is read
                    }
                    self.go(View::Checking)
                }
            },
            View::Verdict { .. } => match (*event, Bar::NORMAL.hit_event(event, 2)) {
                (SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, _) | (_, Some(0)) => self.record(ctx),
                (SystemEvent::ButtonPress { button: Button::Power, long_press: false }, _) | (_, Some(1)) => self.advance(ctx),
                _ => AppAction::None,
            },
            View::Message(_) => match event {
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                _ if self.pool.is_empty() => AppAction::SwitchApp(AppId::Launcher),
                _ => self.advance(ctx),
            },
        }
    }

    fn coalesce_navigation(&self) -> bool {
        false
    }

    fn button_row_top(&self) -> Option<i32> {
        matches!(self.view, View::Ask { .. } | View::Recording | View::Verdict { .. }).then_some(Bar::NORMAL.hit_top())
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        let header = "< Powiedz to";
        let w = WIDTH as i32 - 2 * MARGIN;
        let top = HEADER_H as i32 + 4;
        match &self.view {
            View::Loading => {
                widgets::header(fb, &header);
                widgets::waiting(fb, "Wymyślam sytuację…");
            }
            View::Checking => {
                widgets::header(fb, &header);
                widgets::waiting(fb, "Sprawdzam…");
            }
            View::Ask { show_pl } => {
                widgets::header(fb, &header);
                let Some(s) = &self.current else { return };
                let shown = if *show_pl { &s.pl } else { &s.text };
                let face = text::face_for(shown, w, 6);
                let lines = ((BTN_TOP - 4 - top) / text::line_height(face)).max(1) as usize;
                text::draw_wrapped(fb, face, shown, Point::new(MARGIN, top), w, lines);
                Bar::NORMAL.draw(fb, &["Mów", if *show_pl { "Oryg." } else { "PL" }, "Słuchaj"]);
            }
            View::Recording => {
                widgets::header(fb, &header);
                widgets::speak_screen(fb);
            }
            View::Verdict { verdict, heard, better, note } => {
                let title = match verdict {
                    Verdict::Good => "< Dobrze!",
                    Verdict::Close => "< Prawie",
                    Verdict::Wrong => "< Spróbuj jeszcze",
                };
                widgets::header(fb, title);
                let mut y = top;
                let small = text::line_height(Face::Small);
                let room = |y: i32| ((BTN_TOP - 2 - y) / small).max(0) as usize;
                if !heard.is_empty() {
                    y = text::draw_wrapped(fb, Face::Small, &format!("Ty: {heard}"), Point::new(MARGIN, y), w, room(y).min(3)) + 3;
                }
                if !better.is_empty() && room(y) > 0 {
                    y = text::draw_wrapped(fb, Face::Body, &format!("→ {better}"), Point::new(MARGIN, y), w, 3) + 3;
                }
                if !note.is_empty() && room(y) > 0 {
                    y = text::draw_wrapped(fb, Face::Small, note, Point::new(MARGIN, y), w, room(y).min(3)) + 2;
                }
                if let Some(s) = &self.current {
                    if room(y) > 0 {
                        let label = if s.phrase.is_empty() {
                            let c = self.cards.deck_card(s.card);
                            format!("Słowo: {} – {}", c.headword, c.pl)
                        } else {
                            format!("Fraza: {}", s.phrase)
                        };
                        text::draw_wrapped(fb, Face::Small, &label, Point::new(MARGIN, y), w, room(y).min(2));
                    }
                }
                Bar::NORMAL.draw(fb, &["Jeszcze raz", "Dalej"]);
            }
            View::Message(m) => {
                widgets::header(fb, &header);
                widgets::error_screen(fb, m);
            }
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

    fn line(app: &mut PowiedzApp, p: &mut MemoryPlatform, l: &str) -> Option<RedrawScope> {
        app.phone(&FromPhone::parse(l).unwrap(), p)
    }

    #[test]
    fn reopening_does_not_reuse_request_ids() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut seen = FlashcardApp::new(&crate::deck::GERMAN);
        seen.practice_pool(&mut p);
        seen.grade_spoken(0, false, &mut p);
        let mut first = PowiedzApp::new(&crate::deck::GERMAN);
        first.on_mount(&mut p);
        let old = first.current.as_ref().unwrap().id;
        let mut again = PowiedzApp::new(&crate::deck::GERMAN); // left and reopened
        again.on_mount(&mut p);
        assert!(again.current.as_ref().unwrap().id > old);
        assert_eq!(line(&mut again, &mut p, &format!("PQ\t{old}\tstara\tstara")), None, "late reply to the old visit");
        assert_eq!(again.view, View::Loading);
    }

    #[test]
    fn needs_known_words() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut app = PowiedzApp::new(&crate::deck::GERMAN);
        app.on_mount(&mut p);
        assert!(matches!(app.view, View::Message(_)));
        assert!(p.chat_out.as_ref().unwrap().is_empty());
        app.render(&mut DisplayBuffer::new());
        assert_eq!(app.handle_event(&press(Button::Power), &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn rounds_with_prefetch_and_grading() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), now: 1_800_000_000, ..Default::default() };
        // Two cards seen before (Learning, so due): first chunk, cards 0 and 1.
        let mut seen = FlashcardApp::new(&crate::deck::GERMAN);
        seen.practice_pool(&mut p);
        for i in 0..2 {
            seen.grade_spoken(i, false, &mut p);
        }
        let mut app = PowiedzApp::new(&crate::deck::GERMAN);
        app.on_mount(&mut p);
        assert_eq!(app.pool.len(), 2);
        assert_eq!(app.view, View::Loading);
        let ps = p.chat_out.as_ref().unwrap()[0].clone();
        assert!(ps.starts_with("PS\t1\tde-DE\t"), "{ps}");
        assert_eq!(line(&mut app, &mut p, "PQ\t9\tx\ty"), None, "another request");
        line(&mut app, &mut p, "PQ\t1\tDein Freund erzählt eine Geschichte. Frag, wann das war.\tKolega opowiada historię. Zapytaj, kiedy to było.");
        assert_eq!(app.view, View::Ask { show_pl: false });
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Boot), &mut p); // PL
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Słuchaj
        assert!(p.chat_out.as_ref().unwrap().last().unwrap().starts_with("Y\tde-DE\tDein Freund"));
        app.handle_event(&press(Button::Power), &mut p); // Mów
        assert_eq!(app.view, View::Recording);
        assert_eq!(p.voice.last().map(|v| v.0), Some("ask"));
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert_eq!(app.view, View::Checking);
        let next = app.next.as_ref().unwrap().id;
        assert!(next > 1 && p.chat_out.as_ref().unwrap().last().unwrap().starts_with(&format!("PS\t{next}\t")), "next one requested in advance");
        line(&mut app, &mut p, &format!("PQ\t{next}\tNext situation\tNastępna"));
        assert_eq!(app.view, View::Checking, "kept for later");
        let card = app.current.as_ref().unwrap().card;
        line(&mut app, &mut p, "PA\t1\tw\tWann war es\tWann war das?\tPotrzebny czasownik\u{A0}„sein”");
        assert!(matches!(app.view, View::Verdict { verdict: Verdict::Wrong, .. }));
        app.render(&mut DisplayBuffer::new());
        assert!(app.graded);
        assert!(app.cards.is_due(card), "a miss: back to learning");
        // Jeszcze raz: a second answer doesn't grade again.
        app.handle_event(&press(Button::Boot), &mut p);
        assert_eq!(line(&mut app, &mut p, "PE\t1\tlate error"), None, "doesn't break off the new attempt");
        assert_eq!(app.view, View::Recording);
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p);
        line(&mut app, &mut p, "PA\t1\tg\tWann war das?\t\t");
        assert!(matches!(app.view, View::Verdict { verdict: Verdict::Good, .. }));
        // Dalej: the prefetched situation, no new request.
        let sent = p.chat_out.as_ref().unwrap().len();
        app.handle_event(&press(Button::Power), &mut p);
        assert_eq!(app.view, View::Ask { show_pl: false });
        assert_eq!(app.current.as_ref().unwrap().text, "Next situation");
        assert_eq!(p.chat_out.as_ref().unwrap().len(), sent);
        // A phrase round: shown, but no flashcard graded.
        app.handle_event(&press(Button::Power), &mut p); // Mów
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p);
        let next_id = app.next.as_ref().unwrap().id;
        line(&mut app, &mut p, &format!("PQ\t{next_id}\tНа вокзале…\tNa dworcu…\tГде вокзал? – Gdzie jest dworzec?"));
        let card = app.current.as_ref().unwrap().card;
        let due_before = app.cards.is_due(card);
        line(&mut app, &mut p, &format!("PA\t{next}\tw\t\tx\t"));
        assert!(matches!(app.view, View::Verdict { .. }));
        assert_eq!(app.cards.is_due(card), due_before);
        app.handle_event(&press(Button::Power), &mut p); // Dalej: the phrase situation
        assert_eq!(app.current.as_ref().unwrap().phrase, "Где вокзал? – Gdzie jest dworzec?");
        app.render(&mut DisplayBuffer::new());
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }
}
