//! Media Remote: play/pause, skip and volume for the phone over BLE HID
//! (the phone sees a Bluetooth keyboard with media keys; no app needed).
//!
//! Touch: the six on-screen buttons (the whole screen is tappable, no
//! left-third back zone). BOOT = play/pause, BOOT long = previous,
//! PWR = next. Back: header tap; PWR double-click: launcher.
//!
//! The ♪ button opens the players (NTS Radio, Spotify, Libro.fm); each has
//! **Wznów** (resume: `MP`) and **Biblioteka** (browse its library folder by
//! folder: `MB` / `ML`, play an item: `MI`). The phone reports back with
//! `MS\t<message>` and sends what is playing as `MN` (see the companion
//! app's `MediaApps`), shown above and below the buttons.
//!
//! While NTS (played by the companion app itself) is on, skipping makes no
//! sense on a radio, so ⏮ / ⏭ become **sample** buttons (`MK`): "record
//! from 30 s back" and "record from now" (also BOOT long / PWR); either
//! stops and saves (WAV in the phone's Music/NTS Samples). The phone
//! reports the recording state as `MR`.

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle, RoundedRectangle, Triangle};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent};
use crate::display::{DisplayBuffer, WIDTH};
use crate::input::Button;
use crate::menu::{ListMenu, MenuAction, MenuItem};
use crate::proto::{FromPhone, LibraryItem, MediaLine, NowPlaying, Sample, ToPhone};
use crate::remote::{self, LinkStatus, MediaKey};
use crate::text::{self, Face};
use crate::widgets::{self, HEADER_H, INK};

const ROW1: Rectangle = Rectangle::new(Point::new(0, 48), Size::new(WIDTH, 64));
const ROW2: Rectangle = Rectangle::new(Point::new(0, 118), Size::new(WIDTH, 60));

/// Button rectangles and their keys, in drawing order.
fn buttons() -> [(Rectangle, MediaKey); 6] {
    let third = WIDTH as i32 / 3;
    let r1 = |i: i32| Rectangle::new(Point::new(i * third + 3, ROW1.top_left.y), Size::new(third as u32 - 6, ROW1.size.height));
    let r2 = |i: i32| Rectangle::new(Point::new(i * third + 3, ROW2.top_left.y), Size::new(third as u32 - 6, ROW2.size.height));
    [
        (r1(0), MediaKey::Previous),
        (r1(1), MediaKey::PlayPause),
        (r1(2), MediaKey::Next),
        (r2(0), MediaKey::VolumeDown),
        (r2(1), MediaKey::Music),
        (r2(2), MediaKey::VolumeUp),
    ]
}

/// A player the companion app can start.
pub struct Player {
    /// Protocol key.
    pub key: &'static str,
    pub label: &'static str,
}

pub const PLAYERS: [Player; 3] = [
    Player { key: "nts", label: "NTS Radio" },
    Player { key: "spotify", label: "Spotify" },
    Player { key: "libro", label: "Libro.fm" },
];

enum View {
    Remote,
    Players,
    /// Wznów / Biblioteka for player `.0`.
    Player(usize),
    /// Library of `player`: folder ids from the top (`""` = root), and the
    /// current folder's items (`None` while loading).
    Browse { player: usize, path: Vec<String>, items: Option<Vec<LibraryItem>> },
}

pub struct MediaRemoteApp {
    view: View,
    menu: ListMenu,
    /// Last message from the phone (cleared when "now playing" changes).
    status: String,
    now: Option<NowPlaying>,
    /// An NTS sample is being recorded on the phone.
    sampling: bool,
}

impl MediaRemoteApp {
    pub fn new() -> Self {
        Self { view: View::Remote, menu: ListMenu::new(1, 40, true), status: String::new(), now: None, sampling: false }
    }

    fn go(&mut self, view: View, rows: usize) -> AppAction {
        self.view = view;
        self.menu = ListMenu::new(rows.max(1), if rows > 4 { 29 } else { 40 }, true);
        AppAction::REDRAW
    }

    /// Sends a request to the phone; back to the remote with a message if
    /// that fails.
    fn request(&mut self, msg: ToPhone, ctx: &mut dyn Platform) -> bool {
        if ctx.send(msg) {
            return true;
        }
        self.status = crate::voice::NO_PHONE.into();
        self.go(View::Remote, 1);
        false
    }

    fn open_folder(&mut self, player: usize, path: Vec<String>, ctx: &mut dyn Platform) -> AppAction {
        let folder = path.last().map_or("", |s| s.as_str());
        if self.request(ToPhone::MediaBrowse { player: PLAYERS[player].key, folder }, ctx) {
            self.go(View::Browse { player, path, items: None }, 1);
        }
        AppAction::REDRAW
    }

    fn select(&mut self, i: usize, ctx: &mut dyn Platform) -> AppAction {
        match &self.view {
            View::Players => self.go(View::Player(i), 2),
            View::Player(p) => {
                let (player, p) = (&PLAYERS[*p], *p);
                if i == 1 {
                    return self.open_folder(p, alloc::vec![String::new()], ctx);
                }
                if self.request(ToPhone::MediaResume { player: player.key }, ctx) {
                    self.status = format!("{}: uruchamiam…", player.label);
                    self.go(View::Remote, 1);
                }
                AppAction::REDRAW
            }
            View::Browse { player, path, items: Some(items) } => {
                let Some(item) = items.get(i).cloned() else { return AppAction::None };
                let (player, mut path) = (*player, path.clone());
                if !item.playable {
                    path.push(item.id);
                    return self.open_folder(player, path, ctx);
                }
                if self.request(ToPhone::MediaPlay { player: PLAYERS[player].key, id: &item.id }, ctx) {
                    self.status = format!("{}: uruchamiam…", item.title);
                    self.go(View::Remote, 1);
                }
                AppAction::REDRAW
            }
            _ => AppAction::None,
        }
    }

    fn back(&mut self, ctx: &mut dyn Platform) -> AppAction {
        match &self.view {
            View::Remote => AppAction::SwitchApp(AppId::Launcher),
            View::Players => self.go(View::Remote, 1),
            View::Player(_) => self.go(View::Players, PLAYERS.len()),
            View::Browse { player, path, .. } => {
                let (player, mut path) = (*player, path.clone());
                path.pop();
                if path.is_empty() { self.go(View::Player(player), 2) } else { self.open_folder(player, path, ctx) }
            }
        }
    }

    fn send(&mut self, key: MediaKey, ctx: &mut dyn Platform) -> AppAction {
        // NTS: the skip keys sample instead (see the module doc).
        let sample = match key {
            MediaKey::Previous if self.nts() => Sample::Back,
            MediaKey::Next if self.nts() => Sample::Now,
            _ => {
                ctx.media_key(key);
                return AppAction::None;
            }
        };
        let cmd = if self.sampling { Sample::Stop } else { sample };
        if !self.request(ToPhone::MediaSample(cmd), ctx) {
            return AppAction::REDRAW;
        }
        AppAction::None
    }

    /// The companion app's own NTS player is the current one.
    fn nts(&self) -> bool {
        self.sampling || self.now.as_ref().is_some_and(|n| n.app == "NTS")
    }

    /// What the top-row side buttons show.
    fn side_icon(&self, key: MediaKey) -> Icon {
        match key {
            MediaKey::Previous | MediaKey::Next if self.sampling => Icon::Stop,
            MediaKey::Previous if self.nts() => Icon::SampleBack,
            MediaKey::Next if self.nts() => Icon::SampleNow,
            k => Icon::Key(k),
        }
    }
}

impl Default for MediaRemoteApp {
    fn default() -> Self {
        Self::new()
    }
}

fn tri(fb: &mut DisplayBuffer, a: (i32, i32), b: (i32, i32), c: (i32, i32)) {
    let _ = Triangle::new(Point::new(a.0, a.1), Point::new(b.0, b.1), Point::new(c.0, c.1))
        .into_styled(PrimitiveStyle::with_fill(INK))
        .draw(fb);
}

fn bar(fb: &mut DisplayBuffer, x: i32, y: i32, w: u32, h: u32) {
    let _ = Rectangle::new(Point::new(x, y), Size::new(w, h)).into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
}

/// A button's face: a media key, or NTS sampling.
#[derive(Clone, Copy)]
enum Icon {
    Key(MediaKey),
    /// Record from 30 s back: "30" above a record dot.
    SampleBack,
    /// Record from now: a record dot.
    SampleNow,
    /// Stop and save.
    Stop,
}

fn dot(fb: &mut DisplayBuffer, c: Point, d: u32) {
    let _ = embedded_graphics::primitives::Circle::with_center(c, d).into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
}

/// Draws `icon` centred at `c`.
fn draw_icon(fb: &mut DisplayBuffer, icon: Icon, c: Point) {
    match icon {
        Icon::Key(k) => key_icon(fb, k, c),
        Icon::SampleNow => dot(fb, c, 22),
        Icon::SampleBack => {
            text::draw_centered(fb, Face::Small, "-30 s", c.y - 22, 2 * c.x);
            dot(fb, c + Point::new(0, 8), 18);
        }
        Icon::Stop => bar(fb, c.x - 9, c.y - 9, 18, 18),
    }
}

/// Draws the icon for `key` centred at `c`.
fn key_icon(fb: &mut DisplayBuffer, key: MediaKey, c: Point) {
    let (x, y) = (c.x, c.y);
    match key {
        MediaKey::PlayPause => {
            tri(fb, (x - 14, y - 11), (x - 14, y + 11), (x + 2, y));
            bar(fb, x + 5, y - 11, 4, 23);
            bar(fb, x + 12, y - 11, 4, 23);
        }
        MediaKey::Next => {
            tri(fb, (x - 15, y - 10), (x - 15, y + 10), (x - 2, y));
            tri(fb, (x - 2, y - 10), (x - 2, y + 10), (x + 11, y));
            bar(fb, x + 11, y - 10, 3, 21);
        }
        MediaKey::Previous => {
            bar(fb, x - 14, y - 10, 3, 21);
            tri(fb, (x + 1, y - 10), (x + 1, y + 10), (x - 11, y));
            tri(fb, (x + 14, y - 10), (x + 14, y + 10), (x + 1, y));
        }
        MediaKey::VolumeDown | MediaKey::VolumeUp | MediaKey::Mute => {
            // Speaker, then "-" / "+".
            bar(fb, x - 18, y - 4, 5, 9);
            tri(fb, (x - 13, y - 4), (x - 13, y + 4), (x - 5, y - 10));
            tri(fb, (x - 13, y + 4), (x - 5, y + 10), (x - 5, y - 10));
            bar(fb, x + 1, y - 2, 15, 4);
            if key == MediaKey::VolumeUp {
                bar(fb, x + 7, y - 8, 4, 16);
            }
        }
        MediaKey::Music => {
            // Two beamed eighth notes.
            let head = |fb: &mut DisplayBuffer, hx: i32, hy: i32| {
                let _ = embedded_graphics::primitives::Ellipse::new(Point::new(hx - 5, hy - 4), Size::new(10, 8))
                    .into_styled(PrimitiveStyle::with_fill(INK))
                    .draw(fb);
            };
            head(fb, x - 8, y + 9);
            head(fb, x + 8, y + 6);
            bar(fb, x - 5, y - 11, 3, 20);
            bar(fb, x + 11, y - 14, 3, 20);
            let _ = Triangle::new(Point::new(x - 5, y - 11), Point::new(x + 14, y - 14), Point::new(x + 14, y - 9))
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
            let _ = Triangle::new(Point::new(x - 5, y - 11), Point::new(x - 5, y - 6), Point::new(x + 14, y - 9))
                .into_styled(PrimitiveStyle::with_fill(INK))
                .draw(fb);
        }
    }
}

impl App for MediaRemoteApp {
    fn id(&self) -> AppId {
        AppId::MediaRemote
    }

    fn back_zone(&self) -> bool {
        // The remote's buttons fill the screen; the lists use the usual left-third Back.
        !matches!(self.view, View::Remote)
    }

    fn phone(&mut self, msg: &FromPhone, _ctx: &mut dyn Platform) -> Option<RedrawScope> {
        let FromPhone::Media(msg) = msg else { return None };
        match msg {
            MediaLine::Status(status) => {
                self.status = status.clone();
                // A refused library request: back to the remote, where the message shows.
                if matches!(self.view, View::Browse { items: None, .. }) {
                    self.go(View::Remote, 1);
                }
            }
            MediaLine::NowPlaying(now) => {
                self.now = (!now.title.is_empty()).then(|| now.clone());
                self.status.clear();
                if !matches!(self.view, View::Remote) {
                    return None;
                }
            }
            MediaLine::Sampling(on) => {
                self.sampling = *on;
                if !matches!(self.view, View::Remote) {
                    return None;
                }
            }
            MediaLine::Library { player: key, folder, items: list } => {
                let View::Browse { player, path, items } = &mut self.view else { return None };
                if PLAYERS[*player].key != key || path.last() != Some(folder) {
                    return None;
                }
                *items = Some(list.clone());
                self.menu = ListMenu::new(list.len().max(1), 29, true);
            }
        }
        Some(RedrawScope::Partial)
    }

    fn coalesce_navigation(&self) -> bool {
        !matches!(self.view, View::Remote)
    }

    fn handle_event(&mut self, event: &SystemEvent, ctx: &mut dyn Platform) -> AppAction {
        if !matches!(self.view, View::Remote) {
            return match self.menu.handle(event) {
                MenuAction::Select(i) => self.select(i, ctx),
                MenuAction::Back => self.back(ctx),
                MenuAction::Nav(a) => a,
            };
        }
        match *event {
            SystemEvent::Back => self.back(ctx),
            SystemEvent::ButtonPress { button: Button::Boot, long_press: false } => self.send(MediaKey::PlayPause, ctx),
            SystemEvent::ButtonPress { button: Button::Boot, long_press: true } => self.send(MediaKey::Previous, ctx),
            SystemEvent::ButtonPress { button: Button::Power, long_press: false } => self.send(MediaKey::Next, ctx),
            SystemEvent::ButtonPress { .. } => AppAction::None,
            SystemEvent::TouchTap { x, y } => {
                // Back: the header plus the status line below it (a bigger target).
                if (y as i32) < ROW1.top_left.y - 2 {
                    return AppAction::SwitchApp(AppId::Launcher);
                }
                let p = Point::new(x as i32, y as i32);
                // Generous hit areas: whole row thirds / halves.
                let key = if ROW1.contains(p) {
                    [MediaKey::Previous, MediaKey::PlayPause, MediaKey::Next][(p.x / (WIDTH as i32 / 3)).clamp(0, 2) as usize]
                } else if p.y >= ROW1.top_left.y + ROW1.size.height as i32 {
                    [MediaKey::VolumeDown, MediaKey::Music, MediaKey::VolumeUp][(p.x / (WIDTH as i32 / 3)).clamp(0, 2) as usize]
                } else {
                    return AppAction::None;
                };
                if key == MediaKey::Music {
                    return self.go(View::Players, PLAYERS.len());
                }
                self.send(key, ctx)
            }
        }
    }

    fn render(&self, fb: &mut DisplayBuffer) {
        let item = |t: &str| MenuItem { title: t.into(), detail: String::new() };
        match &self.view {
            View::Remote => {}
            View::Players => return self.menu.render_with(fb, "< Odtwarzacz", "", |i| item(PLAYERS[i].label)),
            View::Player(p) => return self.menu.render_with(fb, &format!("< {}", PLAYERS[*p].label), "", |i| item(["Wznów", "Biblioteka"][i])),
            View::Browse { player, items, .. } => {
                let title = format!("< {}", PLAYERS[*player].label);
                match items {
                    Some(list) if !list.is_empty() => {
                        return self.menu.render_with(fb, &title, "", |i| {
                            let it = &list[i];
                            item(&if it.playable { it.title.clone() } else { format!("{} >", it.title) })
                        })
                    }
                    _ => {
                        widgets::header(fb, &title);
                        let msg = if items.is_some() { "Pusty folder." } else { "Ładuję…" };
                        return widgets::waiting(fb, msg);
                    }
                }
            }
        }
        widgets::header(fb, "< Media Remote");
        let (top, bottom) = match (&self.now, remote::status()) {
            (_, LinkStatus::Waiting) => (String::from("Sparuj: \"E-Ink Remote\""), String::new()),
            (_, LinkStatus::Off) => (String::from("Bluetooth wyłączony"), String::new()),
            (_, _) if !self.status.is_empty() => (self.status.clone(), String::new()),
            (Some(n), _) => {
                let sep = if n.artist.is_empty() { "" } else { " · " };
                (format!("{} {}", if n.playing { ">" } else { "||" }, n.title), format!("{}{sep}{}", n.artist, n.app))
            }
            (None, _) => (String::from("Połączono z telefonem"), String::new()),
        };
        text::draw_centered(fb, Face::Small, &text::fit(Face::Small, &top, WIDTH as i32 - 8), HEADER_H as i32 + 5, WIDTH as i32);
        for (r, key) in buttons() {
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(8, 8))
                .into_styled(PrimitiveStyle::with_stroke(INK, 2))
                .draw(fb);
            draw_icon(fb, self.side_icon(key), r.center());
        }
        let bottom = match () {
            _ if self.sampling => String::from("● nagrywam – PWR: zapisz"),
            _ if !bottom.is_empty() => bottom,
            _ if self.nts() => String::from("BOOT: pauza   PWR: nagraj"),
            _ => String::from("BOOT: pauza   PWR: dalej"),
        };
        text::draw_centered(fb, Face::Small, &text::fit(Face::Small, &bottom, WIDTH as i32 - 8), 184, WIDTH as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemoryPlatform;

    #[test]
    fn taps_and_buttons_send_keys() {
        let mut p = MemoryPlatform::default();
        let mut app = MediaRemoteApp::new();
        let tap = |x, y| SystemEvent::TouchTap { x, y };
        assert_eq!(app.handle_event(&tap(180, 40), &mut p), AppAction::SwitchApp(AppId::Launcher), "status line = Back");
        app.handle_event(&tap(100, 80), &mut p);
        app.handle_event(&tap(10, 80), &mut p); // left third is a button, not Back
        app.handle_event(&tap(190, 80), &mut p);
        app.handle_event(&tap(20, 150), &mut p);
        app.handle_event(&tap(180, 150), &mut p);
        app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(
            p.media,
            alloc::vec![
                MediaKey::PlayPause,
                MediaKey::Previous,
                MediaKey::Next,
                MediaKey::VolumeDown,
                MediaKey::VolumeUp,
                MediaKey::Next
            ]
        );
        assert!(!app.back_zone());
        assert_eq!(app.handle_event(&SystemEvent::Back, &mut p), AppAction::SwitchApp(AppId::Launcher));
        let mut fb = DisplayBuffer::new();
        app.render(&mut fb);
    }

    #[test]
    fn nts_skip_keys_sample() {
        let mut p = MemoryPlatform { chat_out: Some(alloc::vec::Vec::new()), ..Default::default() };
        let mut app = MediaRemoteApp::new();
        app.phone(&FromPhone::parse("MN\tNTS\tNTS 1\tShow\t1").unwrap(), &mut p);
        app.handle_event(&SystemEvent::TouchTap { x: 10, y: 80 }, &mut p);
        assert_eq!(p.chat_out.as_deref().unwrap(), ["MK\tback"]);
        app.phone(&FromPhone::parse("MR\t1").unwrap(), &mut p);
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false }, &mut p);
        assert_eq!(p.chat_out.as_deref().unwrap().last().unwrap(), "MK\tstop", "either button stops");
        app.phone(&FromPhone::parse("MR\t0").unwrap(), &mut p);
        app.handle_event(&SystemEvent::TouchTap { x: 190, y: 80 }, &mut p);
        assert_eq!(p.chat_out.as_deref().unwrap().last().unwrap(), "MK\tnow");
        assert!(p.media.is_empty(), "no skip keys for NTS");
        app.render(&mut DisplayBuffer::new());
        // Another app: skip keys again.
        app.phone(&FromPhone::parse("MN\tSpotify\tSong\tA\t1").unwrap(), &mut p);
        app.handle_event(&SystemEvent::TouchTap { x: 190, y: 80 }, &mut p);
        assert_eq!(p.media, alloc::vec![MediaKey::Next]);
    }

    #[test]
    fn music_button_picks_a_player() {
        let mut p = MemoryPlatform { chat_out: Some(alloc::vec::Vec::new()), ..Default::default() };
        let mut app = MediaRemoteApp::new();
        let (next, select) = (SystemEvent::ButtonPress { button: Button::Boot, long_press: false }, SystemEvent::ButtonPress { button: Button::Power, long_press: false });
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 150 }, &mut p); // ♪
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&next, &mut p);
        app.handle_event(&select, &mut p); // Spotify
        app.handle_event(&select, &mut p); // Wznów
        assert_eq!(p.chat_out.as_deref().unwrap(), ["MP\tspotify"]);
        assert_eq!(app.phone(&FromPhone::parse("MS\tSpotify gra").unwrap(), &mut p), Some(RedrawScope::Partial));
        assert_eq!(app.status, "Spotify gra");
        app.phone(&FromPhone::parse("MN\tSpotify\tSong\tArtist\t1").unwrap(), &mut p);
        assert!(app.status.is_empty() && app.now.is_some());
        app.render(&mut DisplayBuffer::new());
        // Library: Libro.fm > Biblioteka > folder > item.
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 150 }, &mut p);
        app.handle_event(&next, &mut p);
        app.handle_event(&next, &mut p);
        app.handle_event(&select, &mut p);
        app.handle_event(&next, &mut p);
        app.handle_event(&select, &mut p); // Biblioteka
        assert_eq!(p.chat_out.as_deref().unwrap().last().unwrap(), "MB\tlibro\t");
        app.render(&mut DisplayBuffer::new());
        app.phone(&FromPhone::parse("ML\tlibro\t\tFMoje książki\u{1F}root/books\tPOstatnia\u{1F}b1").unwrap(), &mut p);
        app.render(&mut DisplayBuffer::new());
        app.handle_event(&select, &mut p); // folder
        assert_eq!(p.chat_out.as_deref().unwrap().last().unwrap(), "MB\tlibro\troot/books");
        app.phone(&FromPhone::parse("ML\tlibro\troot/books\tPDiuna\u{1F}b7").unwrap(), &mut p);
        app.handle_event(&select, &mut p);
        assert_eq!(p.chat_out.as_deref().unwrap().last().unwrap(), "MI\tlibro\tb7");
        assert!(matches!(app.view, View::Remote));
        assert!(!app.back_zone());
        app.handle_event(&SystemEvent::TouchTap { x: 100, y: 150 }, &mut p);
        assert!(app.back_zone(), "lists: left third = Back");
    }
}
