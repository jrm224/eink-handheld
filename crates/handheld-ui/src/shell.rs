//! The shell owns the launcher, the currently mounted app and the platform
//! services, routes events and enforces the mount / unmount lifecycle (FR-3.1).

use alloc::boxed::Box;
use alloc::string::ToString;

use crate::app::{App, AppAction, AppId, Platform, RedrawScope, SystemEvent, BACK_ZONE_X};
use crate::chat::{self, ChatEvent};
use crate::chat_app::ChatApp;
use crate::config::{DeviceConfig, DeviceMode};
use crate::display::DisplayBuffer;
use crate::gemini_app::{self, GeminiApp};
use crate::languages::LanguagesApp;
use crate::launcher::Launcher;
use crate::media::MediaRemoteApp;
use crate::notes;
use crate::notes_app::NotesApp;
use crate::poker::PokerApp;
use crate::proto::{FromPhone, MediaLine, ToPhone, TutorLine};
use crate::qr::{self, QrApp};
use crate::radar::RadarApp;
use crate::today::{self, TodayApp};
use crate::widgets::HEADER_H;

pub struct Shell {
    launcher: Launcher,
    active: Option<Box<dyn App>>,
    platform: Box<dyn Platform>,
    /// Latest "now playing" (`MN`) and sampling (`MR`) lines, replayed when
    /// Media Remote opens.
    media: [Option<FromPhone>; 2],
    /// Screen locked ([`Self::toggle_lock`]).
    locked: bool,
}

impl Shell {
    pub fn new(mut platform: Box<dyn Platform>) -> Self {
        chat::Log::restore(platform.as_mut());
        today::restore_badge(platform.as_mut());
        let cfg = DeviceConfig::load(platform.as_mut());
        let mut launcher = Launcher::new();
        launcher.set_config(cfg);
        let mut s = Self { launcher, active: None, platform, media: [None, None], locked: false };
        if cfg.mode == DeviceMode::TodayOnly {
            s.switch_to(AppId::Today);
        }
        s
    }

    /// A line from the phone. The app it belongs to handles it if open;
    /// otherwise chat messages, Gemini answers and notes are stored.
    pub fn phone(&mut self, msg: &FromPhone) -> Option<RedrawScope> {
        match msg {
            FromPhone::Chat(ChatEvent::Clock { utc_offset_s, .. }) => crate::time::set_utc_offset(*utc_offset_s),
            FromPhone::Config(cfg) => {
                cfg.save(self.platform.as_mut());
                self.launcher.set_config(*cfg);
                if cfg.mode == DeviceMode::TodayOnly && self.current() != AppId::Today {
                    self.switch_to(AppId::Today);
                } else if let Some(app) = self.active.as_mut() {
                    app.phone(msg, self.platform.as_mut());
                }
                return Some(RedrawScope::Partial);
            }
            FromPhone::DailyWeights { goal, weights, lang_mask } => {
                today::apply_weights(self.platform.as_mut(), *goal, *weights, *lang_mask);
            }
            FromPhone::Qr(line) => {
                let mut st = qr::QrStore::load(self.platform.as_mut());
                if st.apply(line) {
                    st.save(self.platform.as_mut());
                }
            }
            // Replayed when Media Remote opens.
            FromPhone::Media(MediaLine::NowPlaying(_)) => self.media[0] = Some(msg.clone()),
            FromPhone::Media(MediaLine::Sampling(_)) => self.media[1] = Some(msg.clone()),
            // Stored even if Rozmowa was left before the summary came.
            FromPhone::Tutor(TutorLine::Summary { text, title, conv }) if *conv != 0 => {
                crate::convs::Convs::summarized(self.platform.as_mut(), *conv, title, text)
            }
            _ => {}
        }
        let owner = msg.owner(self.current())?;
        if let Some(app) = self.active.as_mut().filter(|a| a.id() == owner) {
            return app.phone(msg, self.platform.as_mut());
        }
        let ctx = self.platform.as_mut();
        match msg {
            // Gemini answer after leaving the app: keep it in the history.
            FromPhone::Chat(ChatEvent::Answer { question, answer, .. }) => {
                let mut h = gemini_app::History::load(ctx);
                h.push(question, answer, ctx.now_unix().max(0) as u32);
                h.save(ctx);
            }
            FromPhone::Chat(ev) => {
                let mut log = chat::Log::load(ctx);
                if log.apply(ev, false) {
                    log.save(ctx);
                }
            }
            FromPhone::Note(line) => {
                notes::Index::load(ctx).apply(ctx, line);
            }
            _ => {}
        }
        None
    }

    /// Locks or unlocks the screen (double BOOT): while locked, touches and
    /// button presses are ignored (a padlock shows in the header); PWR
    /// double-click (launcher) and power-off still work.
    pub fn toggle_lock(&mut self) -> Option<RedrawScope> {
        self.locked = !self.locked;
        Some(RedrawScope::Partial)
    }

    /// [`Self::phone`] for a raw line.
    pub fn phone_line(&mut self, line: &str) -> Option<RedrawScope> {
        self.phone(&FromPhone::parse(line)?)
    }

    /// After the hello: sends note edits made while the phone was away.
    pub fn notes_flush(&mut self) {
        notes::flush_outbox(self.platform.as_mut());
    }

    /// `H` hello line for the phone (asks for messages newer than we have).
    pub fn chat_hello(&mut self) -> alloc::string::String {
        ToPhone::Hello { last_id: chat::Log::load(self.platform.as_mut()).last_phone_id() }.to_string()
    }

    pub fn current(&self) -> AppId {
        self.active.as_ref().map_or(AppId::Launcher, |a| a.id())
    }

    /// Turns header taps and left-third taps (except in the launcher and on a
    /// bottom button row) into [`SystemEvent::Back`].
    fn normalize(&self, event: &SystemEvent) -> SystemEvent {
        if let SystemEvent::TouchTap { x, y } = *event {
            let app: &dyn App = match self.active.as_ref() {
                Some(app) => app.as_ref(),
                None => &self.launcher,
            };
            let on_button_row = app.button_row_top().is_some_and(|top| y as i32 >= top);
            if (y as u32) < HEADER_H || (app.back_zone() && x < BACK_ZONE_X && !on_button_row) {
                return SystemEvent::Back;
            }
        }
        *event
    }

    /// PWR double-click: leave the open app for home (Launcher in Launcher mode,
    /// or `Dzisiaj` Home in `TodayOnly` focus mode).
    pub fn go_home(&mut self) -> Option<RedrawScope> {
        let cfg = DeviceConfig::load(self.platform.as_mut());
        if cfg.mode == DeviceMode::TodayOnly {
            self.switch_to(AppId::Today);
            return Some(RedrawScope::Partial);
        }
        self.active.as_ref()?;
        self.switch_to(AppId::Launcher);
        Some(RedrawScope::Partial)
    }

    /// Handle one event. Returns `Some(scope)` if the screen must be redrawn.
    pub fn handle_event(&mut self, event: &SystemEvent) -> Option<RedrawScope> {
        if self.locked {
            return None; // see `toggle_lock`
        }
        self.dispatch(event)
    }

    fn dispatch(&mut self, event: &SystemEvent) -> Option<RedrawScope> {
        let event = &self.normalize(event);
        let action = match self.active.as_mut() {
            Some(app) => app.handle_event(event, self.platform.as_mut()),
            None => self.launcher.handle_event(event, self.platform.as_mut()),
        };
        match action {
            AppAction::None => None,
            AppAction::Redraw(scope) => Some(scope),
            AppAction::SwitchApp(target) => {
                self.switch_to(target);
                // Screen switches use the fast partial waveform too; the
                // RefreshScheduler still forces a full (anti-ghosting) refresh
                // every N partials.
                Some(RedrawScope::Partial)
            }
        }
    }

    fn switch_to(&mut self, target: AppId) {
        if let Some(mut old) = self.active.take() {
            old.on_unmount(self.platform.as_mut());
        }
        let mut app: Box<dyn App> = match target {
            AppId::Launcher | AppId::Learning => {
                let cfg = DeviceConfig::load(self.platform.as_mut());
                self.launcher.set_config(cfg);
                return;
            }
            AppId::Today => Box::new(TodayApp::new()),
            AppId::Languages => Box::new(LanguagesApp::new()),
            AppId::Scrabble => Box::new(LanguagesApp::scrabble()),
            AppId::MediaRemote => Box::new(MediaRemoteApp::new()),
            AppId::WhatsApp => Box::new(ChatApp::new()),
            AppId::GeminiAssistant => Box::new(GeminiApp::new()),
            AppId::Notes => Box::new(NotesApp::new()),
            AppId::Poker => Box::new(PokerApp::new()),
            AppId::FlightRadar => Box::new(RadarApp::new()),
            AppId::Qr => Box::new(QrApp::new()),
        };
        app.on_mount(self.platform.as_mut());
        if target == AppId::MediaRemote {
            for msg in self.media.iter().flatten() {
                app.phone(msg, self.platform.as_mut());
            }
        }
        self.active = Some(app);
    }

    /// See [`App::coalesce_navigation`].
    pub fn coalesce_navigation(&self) -> bool {
        match self.active.as_ref() {
            Some(app) => app.coalesce_navigation(),
            None => self.launcher.coalesce_navigation(),
        }
    }

    /// See [`App::handles_input_while_speaking`].
    pub fn handles_input_while_speaking(&self) -> bool {
        self.active.as_ref().is_some_and(|app| app.handles_input_while_speaking())
    }

    pub fn render(&self, fb: &mut DisplayBuffer) {
        fb.clear_white();
        match self.active.as_ref() {
            Some(app) => app.render(fb),
            None => self.launcher.render(fb),
        }
        if self.locked {
            crate::widgets::padlock(fb);
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Button;
    use crate::platform::MemoryPlatform;

    fn shell() -> Shell {
        Shell::new(Box::new(MemoryPlatform::on_day(100)))
    }

    #[test]
    fn open_and_return() {
        let mut s = shell();
        assert_eq!(s.current(), AppId::Launcher);

        let next = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        let select = SystemEvent::ButtonPress { button: Button::Power, long_press: false };

        for _ in 0..6 {
            assert_eq!(s.handle_event(&next), Some(RedrawScope::Partial));
        }
        assert_eq!(s.handle_event(&select), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::GeminiAssistant);

        assert_eq!(s.handle_event(&SystemEvent::Back), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Launcher);
        // Selection is preserved when returning to the launcher.
        assert_eq!(s.handle_event(&select), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::GeminiAssistant);
    }

    #[test]
    fn languages_open_course_and_back_out() {
        let mut s = shell();
        let back = SystemEvent::TouchTap { x: 10, y: 5 }; // header "<"
        let next = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        let select = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        s.handle_event(&next); // FlightRadar (slot 0)
        s.handle_event(&next); // Nauka folder (slot 1)
        s.handle_event(&select); // enter Nauka folder (Languages selected)
        s.handle_event(&select); // open Languages
        assert_eq!(s.current(), AppId::Languages);
        s.handle_event(&select); // Russian course menu
        s.handle_event(&select); // Ucz się
        assert_eq!(s.handle_event(&back), Some(RedrawScope::Partial)); // -> course menu
        assert_eq!(s.handle_event(&back), Some(RedrawScope::Partial)); // -> language list
        assert_eq!(s.current(), AppId::Languages);
        assert_eq!(s.handle_event(&back), Some(RedrawScope::Partial)); // -> launcher
        assert_eq!(s.current(), AppId::Launcher);
    }

    #[test]
    fn left_third_is_back_everywhere_but_the_launcher() {
        let mut s = shell();
        // Launcher top-left slot 0 opens FlightRadar.
        let (x0, y0) = Launcher::tile_center(0);
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: x0, y: y0 }), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::FlightRadar);
        s.handle_event(&SystemEvent::TouchTap { x: 10, y: 5 }); // header back
        assert_eq!(s.current(), AppId::Launcher);
        // Launcher: no back zone, a left-column tile tap (slot 3 = WhatsApp) opens with partial refresh.
        let (x3, y3) = Launcher::tile_center(3);
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: x3, y: y3 }), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::WhatsApp);
        // Back to launcher via left third.
        s.handle_event(&SystemEvent::TouchTap { x: 20, y: 80 });
        assert_eq!(s.current(), AppId::Launcher);
        // Tap Today (slot 8, bottom-right).
        let (x8, y8) = Launcher::tile_center(8);
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: x8, y: y8 }), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Today);
        // Inside Today home: left third = back to launcher.
        s.handle_event(&SystemEvent::TouchTap { x: 20, y: 80 });
        assert_eq!(s.current(), AppId::Launcher);
        // Tap Nauka folder (slot 1, top-center) -> tap Languages (slot 0 inside folder).
        let (x1, y1) = Launcher::tile_center(1);
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: x1, y: y1 }), Some(RedrawScope::Partial));
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: x0, y: y0 }), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Languages);
        s.handle_event(&SystemEvent::TouchTap { x: 120, y: 50 }); // "Русский" (right part)
        s.handle_event(&SystemEvent::TouchTap { x: 120, y: 50 }); // "Ucz się" -> card front
        // Bottom-left "Pokaż" button still works although x is in the back zone.
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: 20, y: 180 }), Some(RedrawScope::Partial));
        // Left third of the card back = back to the card front...
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: 20, y: 90 }), Some(RedrawScope::Partial));
        // ...and from the front = back to the course menu.
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: 20, y: 90 }), Some(RedrawScope::Partial));
        // Course menu -> language list -> launcher, all via the left third.
        s.handle_event(&SystemEvent::TouchTap { x: 30, y: 60 });
        assert_eq!(s.current(), AppId::Languages);
        s.handle_event(&SystemEvent::TouchTap { x: 30, y: 60 });
        assert_eq!(s.current(), AppId::Launcher);
    }

    #[test]
    fn choice_answers_are_not_the_back_zone() {
        let mut s = shell();
        let press = |button| SystemEvent::ButtonPress { button, long_press: false };
        // Nauka (slot 1: 2x Boot from Today) > Languages > Русский > Gramatyka > first topic (rule page).
        for b in [
            Button::Boot,
            Button::Boot,
            Button::Power,
            Button::Power,
            Button::Power,
            Button::Boot,
            Button::Boot,
            Button::Boot,
            Button::Boot,
            Button::Power,
            Button::Power,
        ] {
            s.handle_event(&press(b));
        }
        let top = |s: &Shell| s.active.as_ref().unwrap().button_row_top();
        for _ in 0..10 {
            if top(&s) != Some(crate::widgets::Bar::NORMAL.hit_top()) {
                break;
            }
            s.handle_event(&press(Button::Power)); // rule pages, up to the first (choice) item
        }
        let y = top(&s).unwrap() as u16 + 10;
        assert!(y < 160, "upper answer row");
        // Left half of an answer button: answers instead of leaving the drill.
        s.handle_event(&SystemEvent::TouchTap { x: 30, y });
        assert!(top(&s).is_some(), "still in the drill");
    }

    #[test]
    fn lock_ignores_input_until_unlocked() {
        let mut s = shell();
        let pwr = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        s.toggle_lock();
        assert_eq!(s.handle_event(&pwr), None);
        assert_eq!(s.handle_event(&SystemEvent::TouchTap { x: 100, y: 50 }), None);
        assert_eq!(s.current(), AppId::Launcher, "nothing opened");
        let mut fb = DisplayBuffer::new();
        s.render(&mut fb); // header with the padlock
        s.toggle_lock();
        s.handle_event(&pwr);
        assert_ne!(s.current(), AppId::Launcher);
    }

    #[test]
    fn pwr_double_click_goes_home_from_any_depth() {
        let mut s = shell();
        let next = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };
        let select = SystemEvent::ButtonPress { button: Button::Power, long_press: false };
        s.handle_event(&next); // Odśwież
        s.handle_event(&next); // Languages
        s.handle_event(&select);
        s.handle_event(&select); // Русский
        s.handle_event(&select); // Ucz się
        assert_eq!(s.go_home(), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Launcher);
        assert_eq!(s.go_home(), None);
    }

    #[test]
    fn phone_lines_reach_closed_apps_and_bad_lines_are_ignored() {
        let mut s = shell();
        assert_eq!(s.phone_line(""), None);
        assert_eq!(s.phone_line("\t"), None);
        s.phone_line("M\t1\t0\t100\tHej");
        assert!(chat::has_unread());
        s.phone_line("NT\t5\tT\t\tbody");
        assert_eq!(notes::Index::load(s.platform.as_mut()).notes.len(), 1);
        s.phone_line("MN\tSpotify\tSong\tArtist\t1");
        assert!(s.media[0].is_some());
    }

    #[test]
    fn replies_for_closed_apps_are_kept_or_dropped() {
        let mut s = shell();
        // A Gemini answer after leaving Gemini goes into its history.
        s.phone_line("A\t3\tJaka pogoda?\tSłonecznie.");
        let h = gemini_app::History::load(s.platform.as_mut());
        assert_eq!((h.entries.len(), h.entries[0].question.as_str()), (1, "Jaka pogoda?"));
        // A Rozmowa summary after leaving Rozmowa is saved with its conversation.
        crate::convs::Convs::touch(s.platform.as_mut(), 77, "ru-RU");
        s.phone_line("RX\tDobrze\u{1F}Słowa: дом\tDom\t77");
        assert_eq!(crate::convs::Convs::load(s.platform.as_mut()).list[0].title, "Dom");
        assert!(crate::convs::Convs::summary(s.platform.as_mut(), 77).is_some());
        // Replies only an open screen can use go nowhere.
        for l in ["RT\ta\tb\tc\td", "PQ\t1\ta\tb", "TT\t1\ta\tb\t\tru-RU", "GY\t1\tx"] {
            assert_eq!(s.phone_line(l), None, "{l}");
        }
        assert_eq!(s.current(), AppId::Launcher);
    }

    #[test]
    fn render_changes_with_screen() {
        let mut s = shell();
        let mut a = DisplayBuffer::new();
        let mut b = DisplayBuffer::new();
        s.render(&mut a);
        s.handle_event(&SystemEvent::ButtonPress { button: Button::Power, long_press: false });
        s.render(&mut b);
        assert_ne!(a.as_bytes()[..], b.as_bytes()[..]);
    }

    #[test]
    fn today_only_mode_boots_directly_into_dzisiaj_and_ble_config_switches_modes() {
        // Persist TodayOnly mode before booting Shell -> opens directly into TodayApp!
        let mut p = MemoryPlatform::on_day(100);
        let cfg = DeviceConfig { mode: DeviceMode::TodayOnly, ..DeviceConfig::default() };
        cfg.save(&mut p);
        let mut s = Shell::new(Box::new(p));
        assert_eq!(s.current(), AppId::Today);
        // Back on Today Home stays in TodayOnly mode; PWR double-click also stays in Today.
        assert_eq!(s.handle_event(&SystemEvent::Back), None);
        assert_eq!(s.current(), AppId::Today);
        assert_eq!(s.go_home(), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Today);

        // Phone pushes CF switching back to Launcher mode with a 3-app custom layout!
        assert_eq!(s.phone_line("CF\t0\tradar,-,-,-,poker,-,-,-,today"), Some(RedrawScope::Partial));
        assert_eq!(s.handle_event(&SystemEvent::Back), Some(RedrawScope::Partial));
        assert_eq!(s.current(), AppId::Launcher);
        assert_eq!(s.launcher.config().installed_count(), 3);
    }
}
