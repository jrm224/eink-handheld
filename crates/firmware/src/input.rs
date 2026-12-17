//! Input polling on its own thread, so presses during a (blocking, ~0.6 s)
//! e-paper refresh are not lost. Events go to the main loop over a channel.
//!
//! `gate` is held for every poll iteration; the main loop takes it before
//! light sleep so the thread is never interrupted mid-I2C-transaction.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{Input, PinDriver};
use handheld_ui::{Button, ButtonTracker, Gesture, SystemEvent};

use crate::board;
use crate::console::RtcCmd;
use crate::rtc;
use crate::touch::Touch;

const POLL_MS: u32 = 10;
const TOUCH_POLL_EVERY: u32 = 2; // 20 ms for settled single-finger touch sampling

pub use handheld_ui::input::InputMsg;

#[derive(Default)]
pub struct InputShared {
    /// Milliseconds since `t0` of the last press / touch.
    pub last_activity_ms: AtomicU32,
    /// No button pressed and no finger on the panel.
    pub idle: AtomicBool,
    pub gate: Mutex<()>,
}

pub fn spawn(
    boot: PinDriver<'static, Input>,
    pwr: PinDriver<'static, Input>,
    mut touch: Option<Touch<'static>>,
    t0: Instant,
    shared: Arc<InputShared>,
    tx: Sender<crate::MainMsg>,
    rtc_cmds: Receiver<RtcCmd>,
) -> anyhow::Result<()> {
    crate::spawn_named("input", 8, move || {
        let mut boot_btn = ButtonTracker::with_double_click(board::BOOT_LONG_PRESS_MS, board::BOOT_DOUBLE_CLICK_MS);
        let mut pwr_btn = ButtonTracker::with_double_click(board::PWR_LONG_PRESS_MS, board::PWR_DOUBLE_CLICK_MS);
        // On battery the user is still holding PWR from power-on; ignore that
        // press so it doesn't immediately trigger power-off.
        let mut pwr_armed = pwr.is_high();
        let mut tick: u32 = 0;
        loop {
            {
                let _gate = shared.gate.lock().unwrap();
                let now = t0.elapsed().as_millis() as u32;
                let mut active = false;

                if let Some(g) = boot_btn.update(boot.is_low(), now) {
                    let _ = tx.send(crate::MainMsg::Input(match g {
                        Gesture::DoubleClick => InputMsg::Lock,
                        g => InputMsg::Event(SystemEvent::ButtonPress { button: Button::Boot, long_press: g == Gesture::LongPress }),
                    }));
                    active = true;
                }

                let pwr_down = pwr.is_low();
                if pwr_down {
                    if let Some(Gesture::Click) = boot_btn.flush_pending() {
                        let _ = tx.send(crate::MainMsg::Input(InputMsg::Event(SystemEvent::ButtonPress {
                            button: Button::Boot,
                            long_press: false,
                        })));
                        active = true;
                    }
                }
                if !pwr_armed {
                    pwr_armed = !pwr_down;
                } else if let Some(g) = pwr_btn.update(pwr_down, now) {
                    let _ = tx.send(crate::MainMsg::Input(match g {
                        Gesture::Click => InputMsg::Event(SystemEvent::ButtonPress { button: Button::Power, long_press: false }),
                        Gesture::DoubleClick => InputMsg::Home,
                        Gesture::LongPress => InputMsg::PowerOff,
                    }));
                    active = true;
                }

                if tick.is_multiple_of(TOUCH_POLL_EVERY) {
                    if let Some((x, y)) = touch.as_mut().and_then(|t| t.poll_tap()) {
                        let _ = tx.send(crate::MainMsg::Input(InputMsg::Event(SystemEvent::TouchTap { x, y })));
                        active = true;
                    }
                }

                // Clock requests from the console / main loop (this thread owns the I2C bus).
                while let Ok(cmd) = rtc_cmds.try_recv() {
                    let Some(i2c) = touch.as_mut().map(|t| t.i2c()) else {
                        log::warn!("console: I2C bus unavailable (touch init failed)");
                        continue;
                    };
                    match cmd {
                        RtcCmd::Set(unix) => match rtc::write_unix(i2c, unix) {
                            Ok(()) => log::info!("console: RTC set to {unix}"),
                            Err(e) => log::error!("console: RTC write failed: {e}"),
                        },
                        RtcCmd::Sync => {
                            crate::wallclock::sync_from_rtc(i2c);
                        }
                        RtcCmd::Report => match rtc::read_unix(i2c) {
                            Ok(t) => log::info!("console: RTC time {t:?}"),
                            Err(e) => log::error!("console: RTC read failed: {e}"),
                        },
                    }
                }

                let pressed = boot.is_low() || pwr_down || touch.as_ref().is_some_and(|t| t.is_down());
                if pressed || active {
                    shared.last_activity_ms.store(now, Ordering::Relaxed);
                }
                shared.idle.store(!pressed, Ordering::Relaxed);
            }
            tick = tick.wrapping_add(1);
            FreeRtos::delay_ms(POLL_MS);
        }
    })?;
    Ok(())
}
