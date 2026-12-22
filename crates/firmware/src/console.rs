//! Line-based serial console over the USB-Serial/JTAG port.
//!
//! Commands (newline-terminated):
//!   time              log device time and the RTC chip's time
//!   settime <unix>    set the clock (device + RTC) to a UTC unix time
//!   beep              play the confirmation chime on the speaker
//!   tap <x> <y>       inject a touch tap (testing)
//!   btn boot|pwr|bootlong|boot2|pwr2|pwrlong   inject a button press / PWR double-click (launcher)
//!
//! Host side: `tools/clock.py check|sync`.

use std::sync::mpsc::Sender;

use esp_idf_svc::hal::delay::FreeRtos;

use handheld_ui::{Button, SystemEvent};

use crate::audio::AudioCmd;
use crate::input::InputMsg;
use crate::wallclock;

/// Requests for the thread that owns the I2C bus (the input thread).
pub enum RtcCmd {
    Set(i64),
    Report,
    /// Reload the wall clock from the RTC.
    Sync,
}

pub fn spawn(
    rtc: Sender<RtcCmd>,
    audio: Option<Sender<AudioCmd>>,
    input: Sender<crate::MainMsg>,
) -> anyhow::Result<()> {
    crate::spawn_named("console", 6, move || {
        let mut line = Vec::<u8>::with_capacity(64);
        let mut buf = [0u8; 32];
        loop {
            // In no-driver mode the USB-Serial/JTAG VFS read is non-blocking:
            // it returns -1 when no byte is waiting.
            // SAFETY: reads at most `buf.len()` bytes into `buf`.
            let n = unsafe { esp_idf_svc::sys::read(0, buf.as_mut_ptr() as *mut _, buf.len()) };
            if n > 0 {
                for &b in &buf[..n as usize] {
                    match b {
                        b'\r' | b'\n' => {
                            if !line.is_empty() {
                                handle(&String::from_utf8_lossy(&line), &rtc, audio.as_ref(), &input);
                                line.clear();
                            }
                        }
                        _ if line.len() < 64 => line.push(b),
                        _ => line.clear(),
                    }
                }
            } else {
                FreeRtos::delay_ms(50);
            }
        }
    })?;
    Ok(())
}

/// Records 2 s, logs the level and plays it back.
fn mic_test(audio: &Sender<AudioCmd>) {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    let (tx, rx) = std::sync::mpsc::sync_channel(200); // the whole 2 s
    log::info!("console: mic test - speak now (2 s)");
    let _ = audio.send(AudioCmd::Capture { sink: tx, stop: Arc::new(AtomicBool::new(false)), max_ms: 2000 });
    let mut pcm = Vec::with_capacity(2 * 16_000);
    while let Ok(chunk) = rx.recv() {
        if chunk.is_empty() {
            break;
        }
        pcm.extend_from_slice(&chunk);
    }
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let rms = (pcm.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt();
    let dc = pcm.iter().map(|&s| s as i64).sum::<i64>() / pcm.len().max(1) as i64;
    log::info!("console: mic {} samples, peak {peak}, rms {rms:.0}, dc {dc}; playing back", pcm.len());
    let _ = audio.send(AudioCmd::Pcm(pcm));
}

fn handle(
    cmd: &str,
    rtc: &Sender<RtcCmd>,
    audio: Option<&Sender<AudioCmd>>,
    input: &Sender<crate::MainMsg>,
) {
    let mut parts = cmd.split_whitespace();
    let ev = |e: SystemEvent| {
        log::info!("console: inject {e:?}");
        let _ = input.send(crate::MainMsg::Input(InputMsg::Event(e)));
    };
    match (parts.next(), parts.next()) {
        (Some("tap"), Some(x)) => match (x.parse::<u16>(), parts.next().and_then(|y| y.parse::<u16>().ok())) {
            (Ok(x), Some(y)) => ev(SystemEvent::TouchTap { x, y }),
            _ => log::warn!("console: usage: tap <x> <y>"),
        },
        (Some("btn"), Some(b)) => match b {
            "boot" => ev(SystemEvent::ButtonPress { button: Button::Boot, long_press: false }),
            "bootlong" => ev(SystemEvent::ButtonPress { button: Button::Boot, long_press: true }),
            "pwr" => ev(SystemEvent::ButtonPress { button: Button::Power, long_press: false }),
            "pwr2" => {
                log::info!("console: inject Home");
                let _ = input.send(crate::MainMsg::Input(InputMsg::Home));
            }
            "boot2" => {
                log::info!("console: inject Lock");
                let _ = input.send(crate::MainMsg::Input(InputMsg::Lock));
            }
            "pwrlong" => {
                log::info!("console: inject PowerOff");
                let _ = input.send(crate::MainMsg::Input(InputMsg::PowerOff));
            }
            _ => log::warn!("console: usage: btn boot|pwr|bootlong|boot2|pwr2|pwrlong"),
        },
        (Some("time"), _) => {
            log::info!("console: device time {} (trusted={})", wallclock::now(), wallclock::trusted());
            let _ = rtc.send(RtcCmd::Report);
        }
        (Some("settime"), Some(v)) => match v.parse::<i64>() {
            Ok(unix) if handheld_ui::time::plausible(unix) => {
                wallclock::set(unix, true);
                let _ = rtc.send(RtcCmd::Set(unix));
                log::info!("console: clock set to {unix}");
            }
            _ => log::warn!("console: bad time {v:?}"),
        },
        (Some("mute"), _) => {
            crate::audio::mute();
            log::info!("console: speaker muted until reboot");
        }
        (Some("banner"), _) => {
            crate::BANNER_TEST.store(true, std::sync::atomic::Ordering::Relaxed);
            log::info!("console: banner requested");
        }
        (Some("mic"), _) => match audio {
            Some(a) => mic_test(a),
            None => log::warn!("console: audio unavailable"),
        },
        (Some("beep"), _) => match audio {
            Some(a) => {
                let _ = a.send(AudioCmd::Chime);
                log::info!("console: beep");
            }
            None => log::warn!("console: audio unavailable"),
        },
        _ => log::warn!("console: unknown command {cmd:?} (try: time | settime <unix> | beep | mic | mute | tap x y | btn boot|pwr|bootlong|boot2|pwr2|pwrlong)"),
    }
}
