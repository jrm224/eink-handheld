//! Button debouncing and click / long-press detection.
//!
//! Pure logic driven by `(pressed, now_ms)` samples, so it can be tested on
//! the host and fed from any GPIO polling loop on the device. [`route`]
//! decides what the main loop does with each input message.

use crate::app::SystemEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// BOOT key (GPIO0). Used as the "navigate" key in the POC.
    Boot,
    /// PWR key (GPIO18). Used as the "select" key; long press = power off.
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// Pressed and released before the long-press threshold.
    Click,
    /// Two clicks within the double-click window (`double_click_ms`).
    DoubleClick,
    /// Held past the long-press threshold. Fires once per press; no `Click`
    /// follows on release.
    LongPress,
}

/// Number of identical consecutive samples needed to accept a state change.
const DEBOUNCE_SAMPLES: u8 = 3;

pub struct ButtonTracker {
    long_press_ms: u32,
    double_click_ms: u32,
    stable: bool,
    candidate: bool,
    candidate_count: u8,
    pressed_at: u32,
    long_fired: bool,
    pending_click_at: Option<u32>,
}

impl ButtonTracker {
    pub const fn new(long_press_ms: u32) -> Self {
        Self::with_double_click(long_press_ms, 0)
    }

    pub const fn with_double_click(long_press_ms: u32, double_click_ms: u32) -> Self {
        Self {
            long_press_ms,
            double_click_ms,
            stable: false,
            candidate: false,
            candidate_count: 0,
            pressed_at: 0,
            long_fired: false,
            pending_click_at: None,
        }
    }

    /// Whether the debounced state is currently "pressed".
    pub fn is_pressed(&self) -> bool {
        self.stable
    }

    /// Emits a click waiting on the double-click window immediately (e.g. when
    /// another button is pressed so rapid `BOOT -> PWR` never inverts order).
    pub fn flush_pending(&mut self) -> Option<Gesture> {
        if !self.stable && self.pending_click_at.take().is_some() {
            Some(Gesture::Click)
        } else {
            None
        }
    }

    /// Feed one sample. Call at a fixed rate (e.g. every 10 ms).
    pub fn update(&mut self, pressed: bool, now_ms: u32) -> Option<Gesture> {
        if pressed == self.candidate {
            self.candidate_count = self.candidate_count.saturating_add(1);
        } else {
            self.candidate = pressed;
            self.candidate_count = 1;
        }

        if self.candidate != self.stable && self.candidate_count >= DEBOUNCE_SAMPLES {
            self.stable = self.candidate;
            if self.stable {
                self.pressed_at = now_ms;
                self.long_fired = false;
            } else if !self.long_fired {
                if self.double_click_ms == 0 {
                    return Some(Gesture::Click);
                }
                if let Some(first_at) = self.pending_click_at.take() {
                    if now_ms.wrapping_sub(first_at) <= self.double_click_ms {
                        return Some(Gesture::DoubleClick);
                    }
                }
                self.pending_click_at = Some(now_ms);
            }
        }

        if self.stable
            && !self.long_fired
            && now_ms.wrapping_sub(self.pressed_at) >= self.long_press_ms
        {
            self.long_fired = true;
            self.pending_click_at = None;
            return Some(Gesture::LongPress);
        }

        if !self.stable {
            if let Some(first_at) = self.pending_click_at {
                if now_ms.wrapping_sub(first_at) >= self.double_click_ms {
                    self.pending_click_at = None;
                    return Some(Gesture::Click);
                }
            }
        }
        None
    }
}

/// A message from the input thread to the main loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMsg {
    Event(SystemEvent),
    /// PWR held for 2 s.
    PowerOff,
    /// PWR double-click: straight back to the launcher.
    Home,
    /// BOOT double-click: lock / unlock the screen.
    Lock,
}

/// A BOOT "next" press (list navigation).
pub fn is_nav(ev: &SystemEvent) -> bool {
    matches!(ev, SystemEvent::ButtonPress { button: Button::Boot, long_press: false })
}

/// What [`route`] decides from.
#[derive(Debug, Clone, Copy, Default)]
pub struct RouteState {
    /// The screen shows "Powered off" (on USB power).
    pub soft_off: bool,
    pub locked: bool,
    /// The speaker is playing.
    pub playing: bool,
    /// The open app takes input while the speaker plays (Rozmowa Live).
    pub input_while_speaking: bool,
    /// The open screen is a list that applies queued "next" presses at once.
    pub coalesce_navigation: bool,
    /// No event of this batch has reached the app yet.
    pub first: bool,
}

/// What the main loop does with one queued input message. All but
/// [`Route::Deliver`] and [`Route::Drop`] also drop the rest of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The first press after a soft power-off only turns the screen back on.
    Wake,
    PowerOff,
    ToggleLock,
    /// Stop the speaker (and tell the phone).
    StopPlayback,
    Home,
    /// Hand the event to the open app.
    Deliver(SystemEvent),
    /// Ignore it, for the given reason.
    Drop(&'static str),
}

pub fn route(msg: InputMsg, s: &RouteState) -> Route {
    match msg {
        _ if s.soft_off => Route::Wake,
        InputMsg::PowerOff => Route::PowerOff,
        InputMsg::Lock => Route::ToggleLock,
        // Locked: presses and taps do nothing (not even stop the speaker).
        InputMsg::Event(_) if s.locked => Route::Drop("locked"),
        // Apps that want it get input while the speaker plays (Rozmowa Live:
        // Mów talks over the tutor); they stop the speech themselves.
        InputMsg::Event(ev) if s.playing && s.input_while_speaking && s.first => Route::Deliver(ev),
        // While the speaker plays, any other press or tap only stops it.
        InputMsg::Home | InputMsg::Event(_) if s.playing => Route::StopPlayback,
        InputMsg::Home => Route::Home,
        // After the first event only list navigation may follow; anything
        // else could act on a screen the user hasn't seen.
        InputMsg::Event(ev) if !s.first && !(is_nav(&ev) && s.coalesce_navigation) => Route::Drop("buffered"),
        InputMsg::Event(ev) => Route::Deliver(ev),
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    const TAP: SystemEvent = SystemEvent::TouchTap { x: 100, y: 100 };
    const NEXT: SystemEvent = SystemEvent::ButtonPress { button: Button::Boot, long_press: false };

    #[test]
    fn routes_input_by_screen_state() {
        let s = RouteState { first: true, ..Default::default() };
        assert_eq!(route(InputMsg::Event(TAP), &s), Route::Deliver(TAP));
        assert_eq!(route(InputMsg::Home, &s), Route::Home);
        assert_eq!(route(InputMsg::Event(TAP), &RouteState { soft_off: true, ..s }), Route::Wake, "only wakes");
        // Locked: nothing reaches the app or stops the speaker; the lock toggles and power-off still work.
        let locked = RouteState { locked: true, playing: true, ..s };
        assert_eq!(route(InputMsg::Event(TAP), &locked), Route::Drop("locked"));
        assert_eq!(route(InputMsg::Lock, &locked), Route::ToggleLock);
        assert_eq!(route(InputMsg::PowerOff, &locked), Route::PowerOff);
        // Speaking: a press stops it, unless the app takes input then (once per batch).
        let playing = RouteState { playing: true, ..s };
        assert_eq!(route(InputMsg::Event(TAP), &playing), Route::StopPlayback);
        assert_eq!(route(InputMsg::Home, &playing), Route::StopPlayback);
        let live = RouteState { input_while_speaking: true, ..playing };
        assert_eq!(route(InputMsg::Event(TAP), &live), Route::Deliver(TAP));
        assert_eq!(route(InputMsg::Event(TAP), &RouteState { first: false, ..live }), Route::StopPlayback);
        // Buffered presses: only list navigation follows the first.
        let later = RouteState { first: false, ..s };
        assert_eq!(route(InputMsg::Event(TAP), &later), Route::Drop("buffered"));
        assert_eq!(route(InputMsg::Event(NEXT), &later), Route::Drop("buffered"));
        assert_eq!(route(InputMsg::Event(NEXT), &RouteState { coalesce_navigation: true, ..later }), Route::Deliver(NEXT));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(t: &mut ButtonTracker, pressed: bool, from: u32, to: u32) -> Vec<(u32, Gesture)> {
        (from..to)
            .step_by(10)
            .filter_map(|ms| t.update(pressed, ms).map(|g| (ms, g)))
            .collect()
    }

    #[test]
    fn short_press_is_click() {
        let mut t = ButtonTracker::new(700);
        assert!(run(&mut t, true, 0, 200).is_empty());
        let ev = run(&mut t, false, 200, 300);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].1, Gesture::Click);
    }

    #[test]
    fn long_press_fires_once_and_suppresses_click() {
        let mut t = ButtonTracker::new(700);
        let ev = run(&mut t, true, 0, 2000);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].1, Gesture::LongPress);
        assert!(run(&mut t, false, 2000, 2100).is_empty());
    }

    #[test]
    fn glitches_are_debounced() {
        let mut t = ButtonTracker::new(700);
        for ms in (0..100).step_by(10) {
            assert_eq!(t.update(ms % 20 == 0, ms), None);
        }
        assert!(!t.is_pressed());
    }

    #[test]
    fn double_click_vs_single_click() {
        let mut t = ButtonTracker::with_double_click(2000, 280);
        // Single click: emitted after the 280 ms window expires.
        assert!(run(&mut t, true, 0, 100).is_empty());
        assert!(run(&mut t, false, 100, 350).is_empty());
        let ev = run(&mut t, false, 350, 450);
        assert_eq!(ev, vec![(400, Gesture::Click)]);

        // Double click: second release inside window emits DoubleClick immediately.
        assert!(run(&mut t, true, 500, 580).is_empty());
        assert!(run(&mut t, false, 580, 650).is_empty());
        assert!(run(&mut t, true, 650, 730).is_empty());
        let ev = run(&mut t, false, 730, 1100);
        assert_eq!(ev, vec![(750, Gesture::DoubleClick)]);

        // Flushing a click waiting on its double-click window emits immediately.
        assert_eq!(t.flush_pending(), None);
        assert!(run(&mut t, true, 1200, 1260).is_empty());
        assert!(run(&mut t, false, 1260, 1320).is_empty());
        assert_eq!(t.flush_pending(), Some(Gesture::Click));
        assert_eq!(t.flush_pending(), None);
    }
}
