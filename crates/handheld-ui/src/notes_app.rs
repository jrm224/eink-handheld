//! Notatki: voice notes that double as a dated journal (see [`crate::notes`]).
//!
//! Home: "Nagraj" (also BOOT long-press anywhere in the app), the tag
//! filter, then notes newest first with date and tags. Recordings are kept
//! on the handheld until the phone has them, so this works offline.
//!
//! Note: BOOT = next page, tap the right edge = page up/down, tap a
//! checklist item to tick it; "Dopisz" (also PWR) appends by voice, "Usuń"
//! deletes. Back: header, left third (except on checklists). PWR
//! double-click: launcher.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle};

use crate::app::{App, AppAction, AppId, Platform, RecordError, RedrawScope, SystemEvent};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::notes::{self, Index};
use crate::proto::FromPhone;
use crate::text::{self, Face};
use crate::widgets::{self, Bar, BTN_TOP, HEADER_H, INK};

/// "Nagraj" and the tag filter.
const FIXED_ROWS: usize = 2;
const MARGIN: i32 = 5;
/// Right-edge strip for paging.
const PAGE_STRIP_X: i32 = 176;
const TEXT_W: i32 = PAGE_STRIP_X - MARGIN - 2;
const CHECK: i32 = 13;
const BODY_TOP: i32 = HEADER_H as i32 + 3;
const BODY_BOTTOM: i32 = BTN_TOP - 3;

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Home,
    Tags,
    Note { id: u32, page: usize },
    Recording { id: u32, append_to: Option<u32> },
    ConfirmDelete { id: u32 },
    Message(String),
}

/// One laid-out line of the note view.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    Title(String),
    Meta(String),
    Rule,
    Text(String),
    /// Checklist item line: body line index, ticked, checkbox (first line).
    Item(usize, bool, bool, String),
}

impl Row {
    fn height(&self) -> i32 {
        match self {
            Row::Title(_) => text::line_height(Face::Medium),
            Row::Meta(_) => text::line_height(Face::Small),
            Row::Rule => 5,
            _ => text::line_height(Face::Body),
        }
    }
}

fn record_error_text(e: RecordError) -> &'static str {
    match e {
        RecordError::Unavailable => "Nagrywanie niedostępne.",
        RecordError::NoStorage => "Pamięć nagrań niedostępna.",
        RecordError::Full => "Pamięć nagrań pełna. Połącz telefon, żeby wysłać nagrania.",
        RecordError::NoMicrophone => "Mikrofon niedostępny.",
    }
}

pub struct NotesApp {
    index: Index,
    view: View,
    menu: ListMenu,
    tags: ListMenu,
    filter: Option<String>,
    /// Open note: body, laid-out rows, index of each page's first row.
    body: String,
    rows: Vec<Row>,
    pages: Vec<usize>,
}

impl Default for NotesApp {
    fn default() -> Self {
        Self::new()
    }
}

impl NotesApp {
    pub fn new() -> Self {
        Self {
            index: Index::default(),
            view: View::Home,
            menu: ListMenu::new(FIXED_ROWS, 35, true),
            tags: ListMenu::new(1, 29, true),
            filter: None,
            body: String::new(),
            rows: Vec::new(),
            pages: alloc::vec![0],
        }
    }

    fn go(&mut self, view: View) -> AppAction {
        self.menu.set_len(FIXED_ROWS + self.visible().len());
        self.view = view;
        AppAction::REDRAW
    }

    /// Notes on the home screen (filtered), newest first.
    fn visible(&self) -> Vec<u32> {
        let f = self.filter.as_deref();
        self.index.recent().into_iter().filter(|n| f.is_none_or(|f| n.tags().any(|t| t == f))).map(|n| n.id).collect()
    }

    fn open(&mut self, id: u32, ctx: &mut dyn Platform, page: usize) -> AppAction {
        self.body = notes::load_body(ctx, id);
        self.layout(id);
        self.go(View::Note { id, page: page.min(self.pages.len() - 1) })
    }

    fn layout(&mut self, id: u32) {
        let Some(s) = self.index.get(id) else { return };
        let mut rows: Vec<Row> = text::wrap(Face::Medium, &crate::chat::display_text(&s.title), TEXT_W).into_iter().take(2).map(Row::Title).collect();
        let mut meta: String = s.tags().map(|t| format!("#{t} ")).collect();
        if s.pending {
            meta.insert_str(0, "czeka na telefon… ");
        }
        if !meta.is_empty() {
            rows.push(Row::Meta(text::fit(Face::Small, meta.trim_end(), TEXT_W)));
        }
        rows.push(Row::Rule);
        for (i, l) in self.body.split('\n').enumerate() {
            let l = crate::chat::display_text(l);
            match notes::parse_item(&l) {
                Some((done, t)) => rows.extend(text::wrap(Face::Body, t, TEXT_W - CHECK - 5).into_iter().enumerate().map(|(k, w)| Row::Item(i, done, k == 0, w))),
                None if l.trim().is_empty() => rows.push(Row::Text(String::new())),
                None => rows.extend(text::wrap(Face::Body, &l, TEXT_W).into_iter().map(Row::Text)),
            }
        }
        // Greedy paging.
        let (mut pages, mut y) = (alloc::vec![0], BODY_TOP);
        for (i, r) in rows.iter().enumerate() {
            if y + r.height() > BODY_BOTTOM {
                pages.push(i);
                y = BODY_TOP;
            }
            y += r.height();
        }
        (self.rows, self.pages) = (rows, pages);
    }

    fn page_rows(&self, page: usize) -> &[Row] {
        let end = self.pages.get(page + 1).copied().unwrap_or(self.rows.len());
        &self.rows[self.pages[page]..end]
    }

    fn record(&mut self, append_to: Option<u32>, ctx: &mut dyn Platform) -> AppAction {
        let id = self.index.new_id(ctx.now_unix());
        match ctx.note_record_start(id, append_to.unwrap_or(0)) {
            Ok(()) => self.go(View::Recording { id, append_to }),
            Err(e) => self.go(View::Message(record_error_text(e).into())),
        }
    }

    fn finish_recording(&mut self, id: u32, append_to: Option<u32>, ctx: &mut dyn Platform) -> AppAction {
        let secs = ctx.note_record_stop(false);
        if secs == 0 {
            return self.go(View::Message("Za krótkie nagranie.".into()));
        }
        self.index.add_pending(ctx, append_to.unwrap_or(id), secs, append_to.is_some());
        match append_to {
            Some(target) => self.open(target, ctx, usize::MAX),
            None => {
                // The new recording, at the top of the (unfiltered) list.
                self.filter = None;
                let action = self.go(View::Home);
                self.menu.select(FIXED_ROWS);
                action
            }
        }
    }

    fn handle_home(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        if let SystemEvent::ButtonPress { button: Button::Boot, long_press: true } = event {
            return self.record(None, ctx);
        }
        match self.menu.handle(event) {
            MenuAction::Nav(a) => a,
            MenuAction::Back => AppAction::SwitchApp(AppId::Launcher),
            MenuAction::Select(0) => self.record(None, ctx),
            MenuAction::Select(1) => {
                self.tags = ListMenu::new(1 + self.index.all_tags().len(), 29, true);
                self.go(View::Tags)
            }
            MenuAction::Select(i) => match self.visible().get(i - FIXED_ROWS) {
                Some(&id) => self.open(id, ctx, 0),
                None => AppAction::None,
            },
        }
    }

    fn handle_note(&mut self, id: u32, page: usize, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        let pages = self.pages.len();
        // Also while the note still waits for the phone: recordings are queued
        // in order, so the phone transcribes the note before its addition.
        let can_append = self.index.get(id).is_some();
        match *event {
            SystemEvent::Back => self.go(View::Home),
            SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => self.go(View::Note { id, page: (page + 1) % pages }),
            SystemEvent::ButtonPress { button, long_press } if can_append && (button == Button::Power) != long_press => self.record(Some(id), ctx),
            SystemEvent::ButtonPress { .. } => AppAction::None,
            SystemEvent::TouchTap { x, y } => match Bar::NORMAL.hit(x, y, 2) {
                Some(0) if can_append => self.record(Some(id), ctx),
                Some(1) => self.go(View::ConfirmDelete { id }),
                Some(_) => AppAction::None,
                None if x as i32 >= PAGE_STRIP_X => {
                    let up = (y as i32) < (BODY_TOP + BODY_BOTTOM) / 2;
                    match (up, page) {
                        (true, 0) => AppAction::None,
                        (true, _) => self.go(View::Note { id, page: page - 1 }),
                        (false, p) if p + 1 < pages => self.go(View::Note { id, page: p + 1 }),
                        _ => AppAction::None,
                    }
                }
                None => {
                    let mut top = BODY_TOP;
                    let hit = self.page_rows(page).iter().find(|r| {
                        top += r.height();
                        (y as i32) < top
                    });
                    let Some(&Row::Item(item, ..)) = hit else { return AppAction::None };
                    self.body = notes::toggle_item(&self.body, item);
                    self.index.update_body(ctx, id, &self.body);
                    self.layout(id);
                    AppAction::REDRAW
                }
            },
        }
    }

    fn render_home(&self, fb: &mut DisplayBuffer) {
        let visible = self.visible();
        self.menu.render_with(fb, "< Notatki", "", |row| match row {
            0 => MenuItem { title: "Nagraj".into(), detail: "lub przytrzymaj BOOT".into() },
            1 => MenuItem { title: format!("Tag: {}", self.filter.as_deref().unwrap_or("wszystkie")), detail: String::new() },
            i => {
                let s = self.index.get(visible[i - FIXED_ROWS]).unwrap();
                let status = if s.pending { String::from("czeka na telefon") } else { s.tags().collect::<Vec<_>>().join(", ") };
                MenuItem { title: crate::chat::display_text(&s.title), detail: format!("{}  {status}", notes::format_date(s.id, false)) }
            }
        });
    }

    fn render_note(&self, fb: &mut DisplayBuffer, id: u32, page: usize) {
        widgets::header(fb, &format!("< {}", notes::format_date(id, true)));
        let mut y = BODY_TOP;
        for r in self.page_rows(page) {
            match r {
                Row::Title(t) => {
                    text::draw_line(fb, Face::Medium, t, Point::new(MARGIN, y));
                    text::draw_line(fb, Face::Medium, t, Point::new(MARGIN + 1, y));
                }
                Row::Meta(t) => drop(text::draw_line(fb, Face::Small, t, Point::new(MARGIN, y))),
                Row::Rule => drop(Line::new(Point::new(MARGIN, y + 2), Point::new(WIDTH as i32 - MARGIN, y + 2)).into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb)),
                Row::Text(t) => drop(text::draw_line(fb, Face::Body, t, Point::new(MARGIN, y))),
                Row::Item(_, done, first, t) => {
                    let lh = r.height();
                    if *first {
                        widgets::checkbox(fb, MARGIN, y + (lh - CHECK) / 2, CHECK, *done, INK);
                    }
                    let x = MARGIN + CHECK + 5;
                    text::draw_line(fb, Face::Body, t, Point::new(x, y));
                    if *done {
                        let end = Point::new(x + text::width(Face::Body, t), y + lh / 2);
                        let _ = Line::new(Point::new(x, y + lh / 2), end).into_styled(PrimitiveStyle::with_stroke(INK, 1)).draw(fb);
                    }
                }
            }
            y += r.height();
        }
        if self.pages.len() > 1 {
            let label = format!("{}/{}", page + 1, self.pages.len());
            text::draw_line(fb, Face::Small, &label, Point::new(WIDTH as i32 - text::width(Face::Small, &label) - 2, BTN_TOP - 14));
        }
        Bar::NORMAL.draw(fb, &["Dopisz", "Usuń"]);
    }
}

impl App for NotesApp {
    fn id(&self) -> AppId {
        AppId::Notes
    }

    fn on_mount(&mut self, ctx: &mut dyn Platform) {
        self.index = Index::load(ctx);
        self.filter = None;
        self.menu.select(0);
        self.go(View::Home);
    }

    fn on_unmount(&mut self, ctx: &mut dyn Platform) {
        // Leaving mid-recording keeps it (like "Zapisz").
        if let View::Recording { id, append_to } = self.view {
            self.finish_recording(id, append_to, ctx);
        }
    }

    fn button_row_top(&self) -> Option<i32> {
        match self.view {
            View::Note { .. } | View::Recording { .. } => Some(Bar::NORMAL.hit_top()),
            View::ConfirmDelete { .. } => Some(Bar::BIG.hit_top()),
            _ => None,
        }
    }

    fn back_zone(&self) -> bool {
        // Checkboxes sit in the left third.
        !(matches!(self.view, View::Note { .. }) && self.rows.iter().any(|r| matches!(r, Row::Item(..))))
    }

    fn coalesce_navigation(&self) -> bool {
        matches!(self.view, View::Home | View::Tags)
    }

    fn phone(&mut self, msg: &FromPhone, ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Note(line) = msg else { return None };
        let id = self.index.apply(ctx, line)?;
        match self.view {
            View::Home => drop(self.go(View::Home)),
            View::Note { id: open, page } if open == id => drop(self.open(id, ctx, page)),
            _ => return None,
        }
        Some(RedrawScope::Partial)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        let tap_bar = |n| Bar::NORMAL.hit_event(event, n);
        match self.view {
            View::Home => self.handle_home(event, ctx),
            View::Tags => match self.tags.handle(event) {
                MenuAction::Select(i) => {
                    self.filter = i.checked_sub(1).map(|i| self.index.all_tags().swap_remove(i).0);
                    self.menu.select(1);
                    self.go(View::Home)
                }
                MenuAction::Back => self.go(View::Home),
                MenuAction::Nav(a) => a,
            },
            View::Note { id, page } => self.handle_note(id, page, event, ctx),
            View::Recording { id, append_to } => match (event, tap_bar(2)) {
                (SystemEvent::ButtonPress { long_press: true, .. }, _) => AppAction::None,
                (_, Some(0)) => {
                    ctx.note_record_stop(true);
                    match append_to {
                        Some(t) => self.open(t, ctx, usize::MAX),
                        None => self.go(View::Home),
                    }
                }
                _ => self.finish_recording(id, append_to, ctx),
            },
            View::ConfirmDelete { id } => match widgets::confirm_choice(event) {
                Some(true) => {
                    self.index.delete(ctx, id);
                    self.go(View::Home)
                }
                Some(false) => self.open(id, ctx, 0),
                None => AppAction::None,
            },
            View::Message(_) => match event {
                SystemEvent::ButtonPress { long_press: true, .. } => AppAction::None,
                _ => self.go(View::Home),
            },
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        match &self.view {
            View::Home => self.render_home(fb),
            View::Tags => {
                let tags = self.index.all_tags();
                self.tags.render_with(fb, "< Tagi", "", |i| {
                    let (t, n) = if i == 0 { ("wszystkie", self.index.notes.len()) } else { (tags[i - 1].0.as_str(), tags[i - 1].1) };
                    MenuItem { title: format!("{t} ({n})"), detail: String::new() }
                });
            }
            View::Note { id, page } => self.render_note(fb, *id, *page),
            View::Recording { append_to, .. } => {
                widgets::header(fb, "< Notatki");
                let title = if append_to.is_some() { "Dopisuję…" } else { "Nagrywam…" };
                widgets::recording_screen(fb, title, "maks. 5 min, działa bez telefonu", &["Anuluj", "Zapisz"]);
            }
            View::ConfirmDelete { id } => {
                let title = self.index.get(*id).map(|s| crate::chat::display_text(&s.title)).unwrap_or_default();
                widgets::confirm_delete(fb, "< Notatki", &title);
            }
            View::Message(m) => {
                widgets::header(fb, "< Notatki");
                widgets::error_screen(fb, m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::LIST_TOP;
    use crate::platform::MemoryPlatform;

    fn press(button: Button, long_press: bool) -> SystemEvent {
        SystemEvent::ButtonPress { button, long_press }
    }

    #[test]
    fn record_transcribe_tick_append_delete() {
        let mut p = MemoryPlatform { now: 1_792_489_000, record_secs: 12, ..Default::default() };
        let mut app = NotesApp::new();
        app.on_mount(&mut p);
        let draw = |app: &NotesApp| app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Boot, true), &mut p); // record, no phone needed
        let View::Recording { id, append_to: None } = app.view else { panic!("{:?}", app.view) };
        draw(&app);
        app.handle_event(&press(Button::Power, false), &mut p); // stop
        assert!(app.index.get(id).unwrap().pending);
        assert_eq!(app.menu.selected(), FIXED_ROWS, "the new recording is selected");
        draw(&app);
        let line = format!("NT\t{id}\tZakupy\tdom\tKupić:\u{1F}[ ] mleko\u{1F}[ ] chleb");
        assert_eq!(app.phone(&FromPhone::parse(&line).unwrap(), &mut p), Some(RedrawScope::Partial));
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: (LIST_TOP + 2 * 35 + 5) as u16 }, &mut p);
        assert_eq!(app.view, View::Note { id, page: 0 });
        assert!(!app.back_zone());
        draw(&app);
        // Rows: title, meta, rule, "Kupić:", mleko.
        let y = BODY_TOP + app.rows[..4].iter().map(Row::height).sum::<i32>() + 2;
        app.handle_event(&SystemEvent::TouchTap { x: 10, y: y as u16 }, &mut p);
        assert_eq!(notes::load_body(&mut p, id), "Kupić:\n[x] mleko\n[ ] chleb");
        app.handle_event(&press(Button::Power, false), &mut p); // Dopisz
        assert!(matches!(app.view, View::Recording { append_to: Some(t), .. } if t == id));
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // Zapisz
        assert!(app.index.get(id).unwrap().pending);
        draw(&app);
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // Usuń
        app.handle_event(&SystemEvent::TouchTap { x: 150, y: 180 }, &mut p); // confirm
        assert!(app.index.notes.is_empty());
        draw(&app);
    }

    #[test]
    fn tags_paging_and_errors() {
        let mut p = MemoryPlatform::default();
        let mut app = NotesApp::new();
        app.on_mount(&mut p);
        let long: Vec<String> = (0..60).map(|i| format!("Zdanie numer {i} w dzienniku.")).collect();
        for line in [format!("NT\t100\tDziennik\tdziennik\t{}", long.join(" ")), "NT\t200\tPraca\tpraca,projekt\tx".into()] {
            app.phone(&FromPhone::parse(&line).unwrap(), &mut p);
        }
        app.handle_event(&press(Button::Boot, false), &mut p);
        app.handle_event(&press(Button::Power, false), &mut p); // Tag
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&press(Button::Boot, false), &mut p);
        app.handle_event(&press(Button::Power, false), &mut p); // first tag
        assert_eq!(app.visible().len(), 1);
        app.open(100, &mut p, 0);
        assert!(app.pages.len() > 2);
        app.handle_event(&press(Button::Boot, false), &mut p);
        assert_eq!(app.view, View::Note { id: 100, page: 1 });
        app.render(&mut DisplayBuffer::new());
        p.record_error = Some(RecordError::Full);
        app.handle_event(&press(Button::Power, false), &mut p);
        assert!(matches!(app.view, View::Message(_)));
        app.render(&mut DisplayBuffer::new());
    }
}
