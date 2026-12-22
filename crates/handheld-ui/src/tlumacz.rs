//! Tłumacz: a voice translator between Polish and the course language.
//! Say something in either; the phone's Gemini works out which, translates
//! it into the other and sends back what it heard, the translation and an
//! optional short note (stress, formal/informal…). **Słuchaj** reads the
//! translation aloud (silent otherwise), **Zapisz** adds the pair to a
//! Notatki note of phrases for the language. Works for talking to someone
//! too: no mode to switch.
//!
//! Lines (companion app `Translator`): a voice recording with purpose
//! `translate <lang>` → `TT\t<id>\t<heard>\t<translation>\t<note>\t<lang of
//! the translation>` or `TE\t<id>\t<message>`; `TS\t<lang>\t<Polish>\t
//! <course language>` saves a pair (also for Powiedz to).

use alloc::format;
use alloc::string::String;

use embedded_graphics::prelude::*;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::deck::Language;
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::proto::{FromPhone, ToPhone, TranslationLine, VoicePurpose};
use crate::text::{self, Face};
use crate::voice::{self, RecordingAction, Voice};
use crate::widgets::{self, Bar, BTN_TOP, HEADER_H};

const MARGIN: i32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    /// What to do (also after an error).
    Idle(String),
    Recording,
    Waiting,
    Result { heard: String, translation: String, note: String, lang: String, saved: bool },
}

pub struct TlumaczApp {
    lang: &'static Language,
    view: View,
    voice: Voice,
}

impl TlumaczApp {
    pub fn new(lang: &'static Language) -> Self {
        Self { lang, view: View::Idle(String::new()), voice: Voice::default() }
    }

    fn go(&mut self, view: View) -> AppAction {
        self.view = view;
        AppAction::REDRAW
    }

    fn record(&mut self, ctx: &mut dyn Platform) -> AppAction {
        if self.voice.start(VoicePurpose::Translate { lang: self.lang.tts }, ctx).is_none() {
            return self.go(View::Idle(voice::NO_PHONE.into()));
        }
        self.go(View::Recording)
    }
}

#[cfg(test)]
impl TlumaczApp {
    fn voice_id(&self) -> u32 {
        self.voice.id()
    }
}

impl App for TlumaczApp {
    fn id(&self) -> AppId {
        AppId::Languages
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        self.voice.finish(true, ctx);
    }

    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Translation(line) = msg else { return None };
        if self.view != View::Waiting {
            return None;
        }
        self.view = match line {
            TranslationLine::Result { id, heard, translation, note, lang } if self.voice.is(*id) => {
                View::Result { heard: heard.clone(), translation: translation.clone(), note: note.clone(), lang: lang.clone(), saved: false }
            }
            TranslationLine::Error { id, message } if self.voice.is(*id) => View::Idle(message.clone()),
            _ => return None,
        };
        Some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        if *event == SystemEvent::Back && self.view != View::Recording {
            return AppAction::SwitchApp(AppId::Launcher);
        }
        match self.view {
            View::Waiting => AppAction::None,
            View::Idle(_) => match (*event, Bar::NORMAL.hit_event(event, 1)) {
                (SystemEvent::ButtonPress { long_press: false, .. }, _) | (_, Some(_)) => self.record(ctx),
                _ => AppAction::None,
            },
            View::Recording => match self.voice.handle(event, ctx) {
                RecordingAction::Ignore => AppAction::None,
                RecordingAction::Cancel => self.go(View::Idle(String::new())),
                RecordingAction::Done => self.go(View::Waiting),
            },
            View::Result { ref translation, ref lang, ref heard, ref mut saved, .. } => match (*event, Bar::NORMAL.hit_event(event, 3)) {
                (SystemEvent::ButtonPress { button: Button::Power, long_press: false }, _) | (_, Some(0)) => self.record(ctx),
                (SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, _) | (_, Some(1)) => {
                    ctx.send(ToPhone::Speak { lang, text: translation });
                    AppAction::None
                }
                (_, Some(2)) if !*saved => {
                    // Polish first, then the course language, whichever way it was translated.
                    let (pl, target) = if lang == self.lang.tts { (heard, translation) } else { (translation, heard) };
                    if ctx.send(ToPhone::TranslationSave { lang: self.lang.tts, pl, target }) {
                        *saved = true;
                    }
                    AppAction::REDRAW
                }
                _ => AppAction::None,
            },
        }
    }

    fn button_row_top(&self) -> Option<i32> {
        (!matches!(self.view, View::Waiting)).then_some(Bar::NORMAL.hit_top())
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        widgets::header(fb, "< Tłumacz");
        let w = WIDTH as i32 - 2 * MARGIN;
        let top = HEADER_H as i32 + 4;
        match &self.view {
            View::Idle(msg) => {
                let hint = if msg.is_empty() { format!("Powiedz coś po polsku albo {} – przetłumaczę.", self.lang.adverb) } else { msg.clone() };
                text::draw_wrapped(fb, Face::Body, &hint, Point::new(MARGIN, top + 20), w, 6);
                Bar::NORMAL.draw(fb, &["Mów"]);
            }
            View::Recording => widgets::speak_screen(fb),
            View::Waiting => widgets::waiting(fb, "Tłumaczę…"),
            View::Result { heard, translation, note, saved, .. } => {
                let small = text::line_height(Face::Small);
                let mut y = text::draw_wrapped(fb, Face::Small, heard, Point::new(MARGIN, top), w, 2) + 4;
                let face = text::face_for(translation, w, 4);
                y = text::draw_wrapped(fb, face, translation, Point::new(MARGIN, y), w, 5) + 4;
                if !note.is_empty() && y < BTN_TOP - small {
                    text::draw_wrapped(fb, Face::Small, note, Point::new(MARGIN, y), w, ((BTN_TOP - 2 - y) / small) as usize);
                }
                Bar::NORMAL.draw(fb, &["Mów", "Słuchaj", if *saved { "Zapisano" } else { "Zapisz" }]);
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
    fn translate_listen_save() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let mut app = TlumaczApp::new(&crate::deck::RUSSIAN);
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(app.view, View::Recording);
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Gotowe
        assert_eq!(app.view, View::Waiting);
        let line = |app: &mut TlumaczApp, p: &mut MemoryPlatform, l: &str| app.phone(&FromPhone::parse(l).unwrap(), p);
        assert_eq!(line(&mut app, &mut p, "TT\t9\tx\ty\t\tru-RU"), None, "stale recording");
        line(&mut app, &mut p, "TT\t1\tGdzie jest dworzec?\tГде вокза́л?\tвокзал = dworzec kolejowy\tru-RU");
        assert!(matches!(app.view, View::Result { .. }));
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // Słuchaj
        assert!(p.chat_out.as_ref().unwrap().last().unwrap().starts_with("Y\tru-RU\tГде"));
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p); // Zapisz
        assert_eq!(p.chat_out.as_ref().unwrap().last().unwrap(), "TS\tru-RU\tGdzie jest dworzec?\tГде вокза́л?", "Polish, then Russian");
        app.handle_event(&SystemEvent::TouchTap { x: 180, y: 180 }, &mut p);
        assert_eq!(p.chat_out.as_ref().unwrap().iter().filter(|l| l.starts_with("TS")).count(), 1, "saved once");
        app.render(&mut DisplayBuffer::new());
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn late_reply_from_an_earlier_visit_is_ignored() {
        let mut p = MemoryPlatform { chat_out: Some(Vec::new()), ..Default::default() };
        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        let mut first = TlumaczApp::new(&crate::deck::RUSSIAN);
        first.handle_event(&pwr, &mut p);
        first.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p); // waiting…
        let old = first.voice_id();
        let mut again = TlumaczApp::new(&crate::deck::RUSSIAN); // Back, reopened
        again.handle_event(&pwr, &mut p);
        again.handle_event(&SystemEvent::TouchTap { x: 100, y: 180 }, &mut p);
        let late = format!("TT\t{old}\tstare\tстарое\t\tru-RU");
        assert_eq!(again.phone(&FromPhone::parse(&late).unwrap(), &mut p), None);
        assert_eq!(again.view, View::Waiting);
        // An error for the current recording goes back to Idle with the message.
        let err = format!("TE\t{}\tNie rozpoznano mowy.", again.voice_id());
        again.phone(&FromPhone::parse(&err).unwrap(), &mut p);
        assert_eq!(again.view, View::Idle("Nie rozpoznano mowy.".into()));
    }
}