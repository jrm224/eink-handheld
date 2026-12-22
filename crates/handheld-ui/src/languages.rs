//! Course-list apps ("Languages" and "Scrabble"): list of courses → per-course
//! menu (Ucz się / Resetuj postęp) → flashcards. Back is the header ("<") tap,
//! left-third screen tap (PWR double-click: launcher); buttons move and select.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::deck::{Language, LANGUAGES, SCRABBLE_COURSES};
use crate::display::{DisplayBuffer, HEIGHT, WIDTH};
use crate::flashcards::FlashcardApp;
use crate::grammar::GrammarApp;
use crate::menu::{ListMenu, MenuAction, MenuItem, LIST_TOP};
use crate::proto::FromPhone;
use crate::powiedz::PowiedzApp;
use crate::tlumacz::TlumaczApp;
use crate::rozmowa::RozmowaApp;
use crate::text::{self, Face};
use crate::widgets::{self, Bar};

/// Five entries per page (Resetuj postęp is on the second).
const COURSE_MENU_ROW_H: u32 = 35;

/// Per-course menu entries (add more here later).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CourseItem {
    Learn,
    Sentences,
    Speak,
    Translate,
    Grammar,
    Talk,
    Reset,
}

/// Menu entries of a course ("Gramatyka" only where lessons exist).
fn course_items(lang: &Language) -> Vec<CourseItem> {
    let mut v = vec![CourseItem::Learn];
    if lang.sentences.is_some() {
        v.push(CourseItem::Sentences);
    }
    if !lang.grammar.is_empty() {
        v.push(CourseItem::Speak);
        v.push(CourseItem::Translate);
        v.push(CourseItem::Grammar);
        v.push(CourseItem::Talk);
    }
    v.push(CourseItem::Reset);
    v
}

enum CourseView {
    Menu,
    /// Flashcards, grammar or the conversation tutor; it leaves with
    /// `SwitchApp`.
    Sub(Box<dyn App>),
    ConfirmReset,
}

struct Course {
    lang: &'static Language,
    menu: ListMenu,
    items: Vec<MenuItem>,
    learned: usize,
    view: CourseView,
}

impl Course {
    fn new(lang: &'static Language, ctx: &mut dyn Platform) -> Self {
        let mut c = Self {
            lang,
            menu: ListMenu::new(course_items(lang).len(), COURSE_MENU_ROW_H, true),
            items: Vec::new(),
            learned: 0,
            view: CourseView::Menu,
        };
        c.refresh(ctx);
        c
    }

    fn refresh(&mut self, ctx: &mut dyn Platform) {
        let s = crate::flashcards::stats(self.lang, ctx);
        self.learned = s.learned;
        let detail = |s: &crate::flashcards::Stats| {
            if s.due > 0 {
                format!("powtórki: {}   dziś: {}", s.due, s.today)
            } else {
                format!("dziś: {}   nowe: {}", s.today, s.total.saturating_sub(s.learned))
            }
        };
        self.items = course_items(self.lang)
            .into_iter()
            .map(|it| match it {
                CourseItem::Learn => MenuItem { title: String::from("Ucz się"), detail: detail(&s) },
                CourseItem::Sentences => {
                    let lang = self.lang.sentences.unwrap_or(self.lang);
                    MenuItem { title: String::from(lang.native), detail: detail(&crate::flashcards::stats(lang, ctx)) }
                }
                CourseItem::Speak => MenuItem { title: String::from("Powiedz to"), detail: String::from("sytuacje, na głos") },
                CourseItem::Translate => MenuItem { title: String::from("Tłumacz"), detail: String::from("powiedz, przetłumaczę") },
                CourseItem::Grammar => {
                    let due = crate::grammar::due_count(self.lang.grammar, self.lang.key_prefix, ctx);
                    let detail = if due > 0 { format!("do powtórki: {due}") } else { format!("{} lekcji", self.lang.grammar.len()) };
                    MenuItem { title: String::from("Gramatyka"), detail }
                }
                CourseItem::Talk => MenuItem { title: String::from("Rozmowa"), detail: String::from("z nauczycielem, na głos") },
                CourseItem::Reset => MenuItem { title: String::from("Resetuj postęp"), detail: format!("poznane: {}/{}", s.learned, s.total) },
            })
            .collect();
    }

    fn sub(&self) -> Option<&dyn App> {
        match &self.view {
            CourseView::Sub(app) => Some(app.as_ref()),
            _ => None,
        }
    }

    fn open(&mut self, mut app: Box<dyn App>, ctx: &mut dyn Platform) -> AppAction {
        app.on_mount(ctx);
        self.view = CourseView::Sub(app);
        AppAction::REDRAW
    }

    /// Leaves the open sub-screen for the course menu.
    fn close(&mut self, ctx: &mut dyn Platform) {
        if let CourseView::Sub(mut app) = core::mem::replace(&mut self.view, CourseView::Menu) {
            app.on_unmount(ctx);
        }
        self.refresh(ctx);
    }

    /// `SwitchApp` means: leave the course.
    fn handle(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        match &mut self.view {
            CourseView::Sub(app) => match app.handle_event(event, ctx) {
                AppAction::SwitchApp(_) => {
                    self.close(ctx);
                    AppAction::REDRAW
                }
                a => a,
            },
            CourseView::Menu => match self.menu.handle(event) {
                MenuAction::Nav(a) => a,
                MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
                MenuAction::Select(i) => {
                    let lang = self.lang;
                    match course_items(lang)[i] {
                        CourseItem::Learn => self.open(Box::new(FlashcardApp::new(lang)), ctx),
                        CourseItem::Sentences => self.open(Box::new(FlashcardApp::new(lang.sentences.unwrap_or(lang))), ctx),
                        CourseItem::Speak => self.open(Box::new(PowiedzApp::new(lang)), ctx),
                        CourseItem::Translate => self.open(Box::new(TlumaczApp::new(lang)), ctx),
                        CourseItem::Grammar => self.open(Box::new(GrammarApp::new(lang.grammar, lang.tts, lang.key_prefix, lang.title, ctx)), ctx),
                        CourseItem::Talk => self.open(Box::new(RozmowaApp::new(lang)), ctx),
                        CourseItem::Reset => {
                            self.view = CourseView::ConfirmReset;
                            AppAction::REDRAW
                        }
                    }
                }
            },
            CourseView::ConfirmReset => match widgets::confirm_choice(event) {
                None => AppAction::None,
                Some(yes) => {
                    if yes {
                        FlashcardApp::new(self.lang).reset(ctx);
                        if let Some(sentences) = self.lang.sentences {
                            FlashcardApp::new(sentences).reset(ctx);
                        }
                        self.refresh(ctx);
                    }
                    self.view = CourseView::Menu;
                    AppAction::REDRAW
                }
            },
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        let title = format!("< {}", self.lang.title);
        match &self.view {
            CourseView::Sub(app) => app.render(fb),
            CourseView::Menu => self.menu.render(fb, &title, "", &self.items),
            CourseView::ConfirmReset => {
                widgets::header(fb, &title);
                text::draw_centered(fb, Face::Large, "Resetować postęp?", 44, WIDTH as i32);
                let msg = format!(
                    "{}: cały postęp (poznane: {}/{}) i historia powtórek zostaną usunięte.",
                    self.lang.native,
                    self.learned,
                    self.lang.deck.len()
                );
                text::draw_wrapped(fb, Face::Body, &msg, Point::new(10, 80), WIDTH as i32 - 20, 4);
                Bar::BIG.draw(fb, &["Anuluj", "Usuń"]);
            }
        }
    }
}

pub struct LanguagesApp {
    id: AppId,
    header_title: &'static str,
    courses: &'static [&'static Language],
    menu: ListMenu,
    items: Vec<MenuItem>,
    course: Option<Course>,
}

impl Default for LanguagesApp {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguagesApp {
    pub fn new() -> Self {
        Self::with_courses(AppId::Languages, "< Languages", &LANGUAGES)
    }

    pub fn scrabble() -> Self {
        Self::with_courses(AppId::Scrabble, "< Scrabble", &SCRABBLE_COURSES)
    }

    pub fn with_courses(
        id: AppId,
        header_title: &'static str,
        courses: &'static [&'static Language],
    ) -> Self {
        let row_h = ((HEIGHT - LIST_TOP) / courses.len().max(1) as u32).min(COURSE_MENU_ROW_H);
        Self { id, header_title, courses, menu: ListMenu::new(courses.len(), row_h, true), items: Vec::new(), course: None }
    }

    /// Rebuilds the per-language "due / learned" lines.
    fn refresh_items(&mut self, ctx: &mut dyn Platform) {
        self.items = self
            .courses
            .iter()
            .map(|lang| {
                let detail = if lang.deck.is_empty() {
                    String::from("brak kart")
                } else {
                    let s = crate::flashcards::stats(lang, ctx);
                    let learned = format!("poznane: {}/{}", s.learned, s.total);
                    if s.due > 0 {
                        format!("powt.: {}   {learned}", s.due)
                    } else if s.today > 0 {
                        format!("dziś: {}   {learned}", s.today)
                    } else {
                        learned
                    }
                };
                MenuItem { title: String::from(lang.native), detail }
            })
            .collect();
    }

    fn view(&self) -> Option<&CourseView> {
        self.course.as_ref().map(|c| &c.view)
    }
}

impl App for LanguagesApp {
    fn id(&self) -> AppId {
        self.id
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.refresh_items(ctx);
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        if let Some(course) = self.course.as_mut() {
            return match course.handle(event, ctx) {
                AppAction::SwitchApp(_) => {
                    self.course = None;
                    self.refresh_items(ctx);
                    AppAction::REDRAW
                }
                a => a,
            };
        }
        match self.menu.handle(event) {
            MenuAction::Nav(a) => a,
            MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
            MenuAction::Select(i) => {
                if self.courses[i].deck.is_empty() {
                    return AppAction::None;
                }
                self.course = Some(Course::new(self.courses[i], ctx));
                AppAction::REDRAW
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match self.course.as_ref() {
            Some(c) => c.render(fb),
            None => self.menu.render(fb, self.header_title, "", &self.items),
        }
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view() {
            Some(CourseView::Sub(app)) => app.button_row_top(),
            Some(CourseView::ConfirmReset) => Some(Bar::BIG.hit_top()),
            _ => None,
        }
    }

    fn back_zone(&self) -> bool {
        self.course.as_ref().and_then(Course::sub).is_none_or(|app| app.back_zone())
    }

    fn coalesce_navigation(&self) -> bool {
        match self.view() {
            None | Some(CourseView::Menu) => true,
            Some(CourseView::Sub(app)) => app.coalesce_navigation(),
            Some(CourseView::ConfirmReset) => false,
        }
    }

    fn handles_input_while_speaking(&self) -> bool {
        matches!(self.view(), Some(CourseView::Sub(app)) if app.handles_input_while_speaking())
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        match self.course.as_mut().map(|c| &mut c.view) {
            Some(CourseView::Sub(app)) => app.phone(msg, ctx),
            _ => None,
        }
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        if let Some(Course { view: CourseView::Sub(mut app), .. }) = self.course.take() {
            app.on_unmount(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Button;
    use crate::platform::MemoryPlatform;

    fn press(button: Button) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press: false }
    }
    const HEADER: SystemEvent = SystemEvent::TouchTap { x: 10, y: 5 };

    #[test]
    fn learn_then_back_out_via_header() {
        let mut p = MemoryPlatform::on_day(100);
        let mut app = LanguagesApp::new();
        app.on_mount(&mut p);
        assert!(app.items[0].detail.starts_with("poznane: 0/"));
        app.handle_event(&press(Button::Power), &mut p); // Русский -> course menu
        assert!(matches!(app.course.as_ref().unwrap().view, CourseView::Menu));
        app.handle_event(&press(Button::Power), &mut p); // Ucz się
        assert!(matches!(app.course.as_ref().unwrap().view, CourseView::Sub(_)));
        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
        app.handle_event(&press(Button::Power), &mut p); // Znam (skip) one card
        // Header tap: cards -> course menu -> language list -> launcher.
        assert_eq!(app.handle_event(&HEADER, &mut p), AppAction::REDRAW);
        assert!(app.course.as_ref().unwrap().items[6].detail.starts_with("poznane: 1/"));
        assert_eq!(app.handle_event(&HEADER, &mut p), AppAction::REDRAW);
        assert!(app.course.is_none());
        assert_eq!(app.handle_event(&HEADER, &mut p), AppAction::SwitchApp(AppId::Launcher));
    }

    #[test]
    fn only_lists_coalesce_navigation() {
        let mut p = MemoryPlatform::on_day(100);
        let mut app = LanguagesApp::new();
        app.on_mount(&mut p);
        assert!(app.coalesce_navigation());
        app.handle_event(&press(Button::Power), &mut p); // course menu
        assert!(app.coalesce_navigation());
        app.handle_event(&press(Button::Power), &mut p); // cards
        assert!(!app.coalesce_navigation());
        app.handle_event(&HEADER, &mut p);
        for _ in 0..4 {
            app.handle_event(&press(Button::Boot), &mut p);
        }
        app.handle_event(&press(Button::Power), &mut p); // Gramatyka: topic list
        assert!(app.coalesce_navigation());
        app.handle_event(&HEADER, &mut p);
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Boot), &mut p);
        app.handle_event(&press(Button::Power), &mut p); // reset confirmation
        assert!(!app.coalesce_navigation());
        app.handle_event(&HEADER, &mut p);
        for _ in 0..5 {
            app.handle_event(&press(Button::Boot), &mut p); // Resetuj (wraps) -> Gramatyka
        }
        app.handle_event(&press(Button::Power), &mut p); // Gramatyka
        app.handle_event(&press(Button::Power), &mut p); // topic -> rule page
        assert!(!app.coalesce_navigation(), "only the topic list coalesces");
    }

    #[test]
    fn course_menu_pages_by_touch() {
        let mut p = MemoryPlatform::on_day(100);
        let mut app = LanguagesApp::new();
        app.on_mount(&mut p);
        app.handle_event(&press(Button::Power), &mut p); // Русский -> course menu
        let tap = |x: u16, row: u32| SystemEvent::TouchTap { x, y: (crate::menu::LIST_TOP + row * COURSE_MENU_ROW_H + 10) as u16 };
        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
        assert_eq!(app.handle_event(&tap(190, 4), &mut p), AppAction::REDRAW, "v on the 5th row: page 2");
        app.render(&mut fb);
        // Page 2 holds Rozmowa and "Resetuj postęp"; below them is empty (Back).
        assert_eq!(app.handle_event(&tap(100, 2), &mut p), AppAction::REDRAW);
        assert!(app.course.is_none(), "empty area went back to the language list");
        app.handle_event(&press(Button::Power), &mut p);
        app.handle_event(&tap(190, 4), &mut p);
        app.handle_event(&tap(100, 1), &mut p);
        assert!(matches!(app.course.as_ref().unwrap().view, CourseView::ConfirmReset));
    }

    #[test]
    fn reset_needs_confirmation() {
        let mut p = MemoryPlatform::on_day(100);
        let mut app = LanguagesApp::new();
        app.on_mount(&mut p);
        app.handle_event(&press(Button::Power), &mut p); // course
        app.handle_event(&press(Button::Power), &mut p); // learn
        app.handle_event(&press(Button::Power), &mut p); // skip a card
        app.handle_event(&HEADER, &mut p); // back to course menu
        let course = |a: &LanguagesApp| a.course.as_ref().unwrap().learned;
        assert_eq!(course(&app), 1);

        for _ in 0..6 {
            app.handle_event(&press(Button::Boot), &mut p); // select "Resetuj postęp" (after Zdania, Powiedz to, Tłumacz, Gramatyka, Rozmowa)
        }
        app.handle_event(&press(Button::Power), &mut p); // -> confirm screen
        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
        app.handle_event(&press(Button::Boot), &mut p); // Anuluj
        assert_eq!(course(&app), 1);

        app.handle_event(&press(Button::Power), &mut p); // confirm screen again
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // Usuń
        assert_eq!(course(&app), 0);
        assert!(matches!(app.course.as_ref().unwrap().view, CourseView::Menu));
    }
}
