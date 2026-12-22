//! Firmware for the Waveshare ESP32-S3-Touch-ePaper-1.54 handheld.
//!
//! Controls:
//!   BOOT click      next item / left action
//!   BOOT long       reserved (push-to-talk)
//!   PWR  click      select / right action
//!   PWR  long (2s)  power off (only has an effect on battery)
//!   Touch           tap a row / button; tap the "<" header to go back

mod audio;
mod ble;
mod board;
mod console;
mod epd;
mod input;
mod notes_audio;
mod ota;
mod platform;
mod power;
mod rtc;
mod touch;
mod wallclock;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use embedded_graphics::mono_font::{ascii::FONT_10X20, MonoTextStyle};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{AnyIOPin, Output, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::spi::{config::Config as SpiConfig, SpiDeviceDriver, SpiDriver, SpiDriverConfig};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::nvs::{EspCustomNvsPartition, EspNvs, NvsCustom};

use esp_idf_svc::hal::adc::attenuation::DB_12;
use esp_idf_svc::hal::adc::oneshot::config::{AdcChannelConfig, Calibration};
use esp_idf_svc::hal::adc::oneshot::{AdcChannelDriver, AdcDriver};
use handheld_ui::battery::{self, BatteryFilter};
use handheld_ui::chat::ChatEvent;
use handheld_ui::proto::{FromPhone, ToPhone};
use handheld_ui::remote::LinkStatus;
use handheld_ui::{DisplayBuffer, RedrawScope, RefreshScheduler, Shell};

use handheld_ui::input::{is_nav, route, Route, RouteState};
use input::{InputMsg, InputShared};

/// After a BOOT "next" press in a list, wait this long for more presses and
/// apply them all before refreshing once.
const NAV_SETTLE: Duration = Duration::from_millis(180);
/// How often the heap is reported to the phone's log ([`health`]).
const HEALTH_PERIOD: Duration = Duration::from_secs(5 * 60);
/// Prototype: scroll the chat banner along the header bar when a new chat
/// message arrives (the B appears there), using the fast waveform (`epd::fast_begin`).
const BANNER_ON_NEW_MESSAGE: bool = true;
/// Banner speed: pixels per scan (~30 scans/s). The letters' strokes are
/// 3 px: slower is crisper (a pixel needs ~8 scans to fully change).
const BANNER_STEP: i32 = 2;
/// Console `banner`: play the banner now (testing).
pub static BANNER_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts a named thread with a `stack_kb` KiB stack.
pub fn spawn_named(name: &str, stack_kb: usize, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new().name(name.into()).stack_size(stack_kb * 1024).spawn(f).map(drop)
}

/// Opens a custom NVS partition from the partition table.
fn nvs_partition(name: &str) -> Option<EspCustomNvsPartition> {
    EspCustomNvsPartition::take(name)
        .map_err(|e| log::error!("no '{name}' NVS partition ({e}); flash with --partition-table"))
        .ok()
}

fn nvs_namespace(part: &Option<EspCustomNvsPartition>, name: &str) -> Option<EspNvs<NvsCustom>> {
    part.clone().and_then(|p| EspNvs::new(p, name, true).ok())
}

/// The e-paper panel; wakes itself from deep sleep before drawing.
struct Panel<'d> {
    epd: epd::Epd<'d>,
    asleep: bool,
}

impl Panel<'_> {
    fn show(&mut self, fb: &DisplayBuffer, scope: RedrawScope) -> Result<()> {
        if std::mem::take(&mut self.asleep) {
            if let Err(e) = self.epd.wake() {
                log::error!("EPD wake failed: {e:?}");
            }
        }
        match scope {
            RedrawScope::Full => self.epd.full_refresh(fb.as_bytes()),
            RedrawScope::Partial => self.epd.partial_refresh(fb.as_bytes()),
        }
    }

    fn sleep(&mut self) {
        if !self.asleep {
            let _ = self.epd.sleep();
            self.asleep = true;
        }
    }
}

/// Status icons in the header; a change redraws the screen.
#[derive(Clone, Copy, PartialEq)]
struct HeaderState {
    battery: Option<(u8, bool)>,
    link: LinkStatus,
    unread: bool,
}

impl HeaderState {
    fn now() -> Self {
        Self { battery: battery::display_key(), link: handheld_ui::remote::status(), unread: handheld_ui::chat::has_unread() }
    }
}

/// The shell and the screen it draws on.
struct Ui<'d> {
    shell: Shell,
    fb: DisplayBuffer,
    panel: Panel<'d>,
    refresh: RefreshScheduler,
    /// The header as last drawn.
    header: HeaderState,
    /// "Off" on USB power (the latch can't cut power): the screen says so
    /// until the next press.
    soft_off: bool,
    /// Manual OTA status card is on screen; any tap or button dismisses it.
    ota_status: bool,
}

impl Ui<'_> {
    fn draw(&mut self, scope: RedrawScope) {
        let mut scope = scope;
        if BANNER_ON_NEW_MESSAGE && handheld_ui::chat::has_unread() && !self.header.unread {
            match self.banner() {
                Ok(()) => return, // It ends on the freshly rendered screen.
                Err(e) => {
                    log::error!("banner failed: {e:?}");
                    scope = RedrawScope::Full;
                }
            }
        }
        self.shell.render(&mut self.fb);
        let kind = self.refresh.next(scope);
        let started = Instant::now();
        match self.panel.show(&self.fb, kind) {
            Ok(()) => log::info!("{kind:?} refresh in {:?} -> {:?}", started.elapsed(), self.shell.current()),
            Err(e) => log::error!("refresh failed: {e:?}"),
        }
        self.header = HeaderState::now();
    }

    /// Incoming-chat banner scrolled along the header bar in fast mode
    /// (`handheld_ui::fast`) over the freshly rendered screen, ending on that
    /// screen with its real header, back in normal partial mode (no flash).
    fn banner(&mut self) -> Result<()> {
        use handheld_ui::display::BUFFER_LEN;
        use handheld_ui::fast;
        let mut drive = fast::Drive::new(self.fb.as_bytes());
        self.shell.render(&mut self.fb);
        let mut masks = vec![0u8; 2 * BUFFER_LEN];
        let (black, white) = masks.split_at_mut(BUFFER_LEN);
        let (black, white): (&mut [u8; BUFFER_LEN], &mut [u8; BUFFER_LEN]) = (black.try_into()?, white.try_into()?);
        if std::mem::take(&mut self.panel.asleep) {
            self.panel.epd.wake()?;
        }
        let started = Instant::now();
        self.panel.epd.fast_begin()?;
        let mut scans = 0;
        // The word's frames (only the bar changes), then the real header
        // until every pixel has settled.
        for x in fast::banner_offsets(BANNER_STEP).map(Some).chain(std::iter::repeat(None)) {
            match x {
                Some(x) => fast::banner(&mut self.fb, x),
                None => self.shell.render(&mut self.fb),
            }
            if drive.prepare(self.fb.as_bytes(), black, white) == 0 && x.is_none() {
                break;
            }
            self.panel.epd.fast_scan(black, white)?;
            drive.complete(black, white);
            scans += 1;
        }
        self.panel.epd.fast_end(self.fb.as_bytes())?;
        self.header = HeaderState::now();
        let ms = started.elapsed().as_millis().max(1);
        log::info!("banner: {scans} scans in {ms} ms ({} fps) -> {:?}", scans as u128 * 1000 / ms, self.shell.current());
        Ok(())
    }

    fn draw_ota(&mut self, screen: &ota::OtaScreen) {
        self.fb.clear_white();
        match screen {
            ota::OtaScreen::Progress { label, percent, kb_done, kb_total } => {
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Large, "Aktualizacja", 34, 200);
                let tag = handheld_ui::text::fit(handheld_ui::text::Face::Body, label, 184);
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Body, &tag, 64, 200);
                // Progress bar
                let _ = Rectangle::new(Point::new(16, 94), Size::new(168, 18))
                    .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 2))
                    .draw(&mut self.fb);
                let fill_w = (162u32 * (*percent as u32).min(100)) / 100;
                if fill_w > 0 {
                    let _ = Rectangle::new(Point::new(19, 97), Size::new(fill_w, 12))
                        .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                        .draw(&mut self.fb);
                }
                let pct = format!("{percent}% ({kb_done}/{kb_total} KB)");
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Small, &pct, 122, 200);
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Small, "Nie wyłączaj urządzenia", 156, 200);
            }
            ota::OtaScreen::Rebooting { label } => {
                self.ota_status = false;
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Large, "Gotowe!", 62, 200);
                let tag = handheld_ui::text::fit(handheld_ui::text::Face::Body, label, 184);
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Body, &tag, 94, 200);
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Small, "Restart…", 126, 200);
            }
            ota::OtaScreen::Status { msg } => {
                self.ota_status = true;
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Large, "Aktualizacja", 38, 200);
                handheld_ui::text::draw_wrapped(&mut self.fb, handheld_ui::text::Face::Body, msg, Point::new(12, 82), 176, 4);
                handheld_ui::text::draw_centered(&mut self.fb, handheld_ui::text::Face::Small, "Dotknij, aby zamknąć", 172, 200);
            }
            ota::OtaScreen::Done => {
                self.ota_status = false;
                self.draw(RedrawScope::Full);
                return;
            }
        }
        if matches!(screen, ota::OtaScreen::Progress { .. }) {
            self.ota_status = false;
        }
        let _ = self.panel.show(&self.fb, RedrawScope::Partial);
    }

    fn power_off(&mut self, vbat_latch: &mut PinDriver<'_, Output>, message: &str) {
        log::info!("power off: {message}");
        self.fb.clear_white();
        let center = TextStyleBuilder::new().alignment(Alignment::Center).baseline(Baseline::Middle).build();
        let _ = Text::with_text_style(message, Point::new(100, 100), MonoTextStyle::new(&FONT_10X20, BinaryColor::On), center)
            .draw(&mut self.fb);
        let _ = self.panel.show(&self.fb, RedrawScope::Full);
        self.panel.sleep();
        FreeRtos::delay_ms(200);
        // Cuts power when on battery. On USB power the board keeps running.
        let _ = vbat_latch.set_low();
        FreeRtos::delay_ms(1000);
        log::info!("still powered (USB?) - continuing");
        let _ = vbat_latch.set_high();
    }
}

/// Speech, a recording, a note upload or an OTA in progress: no light sleep.
fn keep_awake() -> bool {
    audio::is_playing() || audio::is_capturing() || notes_audio::busy() || ota::busy()
}

/// Messages that wake the main loop immediately (input, BLE, or OTA UI).
pub enum MainMsg {
    Input(InputMsg),
    Link(ble::LinkMsg),
    OtaUi(ota::OtaScreen),
}

/// Handles the lines from the phone; returns the redraw they need.
fn drain_link(shell: &mut Shell, link_queue: &mut VecDeque<ble::LinkMsg>, rtc: &mpsc::Sender<console::RtcCmd>, charging: bool) -> Option<RedrawScope> {
    let mut redraw = None;
    while let Some(m) = link_queue.pop_front() {
        let line = match m {
            ble::LinkMsg::Ready => {
                ble::send_line(&shell.chat_hello());
                ble::send_line(&ota::version_line(charging));
                shell.notes_flush();
                notes_audio::upload_pending();
                health("connected");
                continue;
            }
            ble::LinkMsg::Line(line) => line,
        };
        if ota::on_line(&line) {
            continue;
        }
        match FromPhone::parse(&line) {
            Some(FromPhone::NoteAck { id, ok }) => notes_audio::on_ack(id, ok),
            Some(msg) => {
                // The phone's clock is authoritative (NTP-synced); it is
                // sent on connect and with every message.
                if let FromPhone::Chat(ChatEvent::Clock { unix, .. }) = msg {
                    let off = wallclock::now() - unix;
                    if off.abs() > 2 || !wallclock::trusted() {
                        log::info!("clock: off by {off:+} s, set from phone ({unix})");
                        wallclock::set(unix, true);
                        let _ = rtc.send(console::RtcCmd::Set(unix));
                    }
                }
                redraw = redraw.max(shell.phone(&msg));
            }
            None => log::warn!("phone: bad line {:?}", line.chars().take(40).collect::<String>()),
        }
    }
    redraw
}

fn main() -> Result<()> {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("E-Ink handheld POC v{} booting", env!("CARGO_PKG_VERSION"));
    let reason = log_reset_reason();

    let p = Peripherals::take()?;
    let pins = p.pins;

    // Keep the board powered when running from the LiPo (released on power-off).
    let mut vbat_latch = PinDriver::output(pins.gpio17)?;
    vbat_latch.set_high()?;
    // Panel power is active-low.
    let mut epd_pwr = PinDriver::output(pins.gpio6)?;
    epd_pwr.set_low()?;
    FreeRtos::delay_ms(10);

    // --- E-paper on SPI2 ---------------------------------------------------
    let spi = SpiDriver::new(
        p.spi2,
        pins.gpio12,                      // SCK
        pins.gpio13,                      // MOSI
        Option::<AnyIOPin<'_>>::None, // no MISO
        &SpiDriverConfig::new(),
    )?;
    // CS is driven manually so it stays asserted across command + data.
    let spi = SpiDeviceDriver::new(
        spi,
        Option::<AnyIOPin<'_>>::None,
        &SpiConfig::new().baudrate(20.MHz().into()),
    )?;
    let busy = PinDriver::input(pins.gpio8, Pull::Down)?;
    let epd = epd::Epd::new(
        spi,
        PinDriver::output(pins.gpio11)?,
        PinDriver::output(pins.gpio10)?,
        PinDriver::output(pins.gpio9)?,
        busy,
    )?;

    // --- Touch on the shared I2C bus -------------------------------------
    // The audio/sensor rail also powers the I2C pull-ups (touch, RTC, SHTC3).
    // SAFETY: plain register write on a pin we own, before its driver exists.
    unsafe { esp_idf_svc::sys::gpio_set_level(board::GPIO_AUDIO_POWER, 1) };
    let _audio_pwr = soft_start_rail(PinDriver::output(pins.gpio42)?)?;
    let mut i2c = I2cDriver::new(
        p.i2c0,
        pins.gpio47,
        pins.gpio48,
        &I2cConfig::new().baudrate(400.kHz().into()),
    )?;
    i2c_scan(&mut i2c);

    // Wall clock: the RTC (battery-backed) is the source of truth; the phone
    // corrects it whenever it connects or forwards a message.
    if !wallclock::sync_from_rtc(&mut i2c) {
        wallclock::set(env!("BUILD_UNIX_TIME").parse().unwrap_or(0), false);
    }
    let tutor_part = nvs_partition("tutor");
    log_boot_history(nvs_namespace(&tutor_part, "diag"), reason);
    // Notatki: note text (NVS) + recordings (raw `rec` partition).
    let notes_part = nvs_partition("notes");
    notes_audio::init(nvs_namespace(&notes_part, "rec"));
    // --- Audio: I2S (starts MCLK), then codec registers, then the player thread.
    let audio_tx = match audio::new_i2s(p.i2s0, pins.gpio15, pins.gpio16, pins.gpio45, pins.gpio14, pins.gpio38)
        .and_then(|i2s| audio::init_codec(&mut i2c).map(|_| i2s))
    {
        Ok(i2s) => audio::spawn(i2s, PinDriver::output(pins.gpio46)?)
            .map_err(|e| log::error!("audio thread: {e:?}"))
            .ok(),
        Err(e) => {
            log::error!("audio init failed: {e:?}");
            None
        }
    };
    let platform = platform::DevicePlatform::new(nvs_namespace(&tutor_part, "tutor"), nvs_namespace(&notes_part, "notes"), audio_tx.clone());
    log::info!(
        "clock: unix={} trusted={} study day {}",
        wallclock::now(), wallclock::trusted(), handheld_ui::Platform::today(&platform)
    );

    let mut touch_rst = PinDriver::output(pins.gpio7)?;
    let touch = match touch::Touch::new(i2c, &mut touch_rst) {
        Ok(t) => Some(t),
        Err(e) => {
            log::warn!("touch controller not found ({e}); buttons only");
            None
        }
    };

    // --- Buttons (both active-low) -----------------------------------------
    let boot_pin = PinDriver::input(pins.gpio0, Pull::Up)?;
    let pwr_pin = PinDriver::input(pins.gpio18, Pull::Up)?;
    // Touch INT: only used as a light-sleep wake source (keeps its pull-up).
    let _tp_int = PinDriver::input(pins.gpio21, Pull::Up)?;

    // --- Battery (VBAT/2 on GPIO4, ADC1 ch3) --------------------------------
    let adc = AdcDriver::new(p.adc1)?;
    let adc_cfg = AdcChannelConfig { attenuation: DB_12, calibration: Calibration::Curve, ..Default::default() };
    let mut bat_ch = AdcChannelDriver::new(&adc, pins.gpio4, &adc_cfg)?;
    let mut battery_filter = BatteryFilter::new();
    // Discard the first conversions after ADC start-up.
    for _ in 0..4 {
        let _ = adc.read(&mut bat_ch);
    }
    // Median of 9 conversions (rejects spikes), divider ×2, calibration.
    let mut sample_battery = |filter: &mut BatteryFilter, usb: bool, publish: bool| -> Option<u16> {
        // The first conversions after idle / light sleep read low: discard.
        for _ in 0..4 {
            let _ = adc.read(&mut bat_ch);
            esp_idf_svc::hal::delay::Ets::delay_us(500);
        }
        let mut v = [0u16; 9];
        for x in v.iter_mut() {
            *x = adc.read(&mut bat_ch).ok()?;
            esp_idf_svc::hal::delay::Ets::delay_us(500);
        }
        v.sort_unstable();
        let to_mv = |raw: u16| (raw as f32 * 2.0 * board::BATTERY_CAL) as u16;
        let mv = filter.push(to_mv(v[4]));
        log::info!("battery {mv} mV (median {}, spread {}..{})", to_mv(v[4]), to_mv(v[0]), to_mv(v[8]));
        if publish {
            battery::set(mv, usb);
            ble::set_battery(battery::percent_from_mv(mv));
        }
        Some(mv)
    };
    // Boot reading: only logged. It's taken right after the audio rail
    // soft-start and reads low; the header shows the level from the first
    // reading ~5 s after boot.
    if let Some(mv) = sample_battery(&mut battery_filter, power::usb_connected(), false) {
        log::info!("battery at boot {}% (not shown), usb={}", battery::percent_from_mv(mv), power::usb_connected());
    }
    battery::set_charging(power::usb_connected());

    power::configure_sleep();

    // --- Bluetooth (Media Remote) -------------------------------------------
    health("before BLE");
    let (tx, rx) = mpsc::channel::<MainMsg>();
    ota::spawn(tx.clone())?;
    if let Err(e) = ble::init(battery::get().map_or(100, |b| b.percent), tx.clone()) {
        log::error!("ble init: {e:?}");
    }
    health("after BLE");

    // --- Shell -------------------------------------------------------------
    let mut ui = Ui {
        shell: Shell::new(Box::new(platform)),
        fb: DisplayBuffer::new(),
        panel: Panel { epd, asleep: false },
        // No automatic full refresh: only at boot and on a left-third tap in
        // the launcher (the user's manual clean-up gesture).
        refresh: RefreshScheduler::manual_only(),
        header: HeaderState::now(),
        soft_off: false,
        ota_status: false,
    };
    ui.shell.render(&mut ui.fb);
    ui.panel.show(&ui.fb, RedrawScope::Full)?;
    ui.header = HeaderState::now();
    ota::confirm_boot();
    log::info!("launcher up");

    // --- Input thread ------------------------------------------------------
    let t0 = Instant::now();
    let shared = Arc::new(InputShared::default());
    let (rtc_tx, rtc_rx) = mpsc::channel::<console::RtcCmd>();
    let console_tx = tx.clone();
    input::spawn(boot_pin, pwr_pin, touch, t0, shared.clone(), tx, rtc_rx)?;
    let rtc_for_clock = rtc_tx.clone();
    console::spawn(rtc_tx, audio_tx, console_tx)?;

    let mut queue: VecDeque<InputMsg> = VecDeque::new();
    let mut link_queue: VecDeque<ble::LinkMsg> = VecDeque::new();
    let mut last_battery = Instant::now();
    let mut last_health = Instant::now();
    // One fresh reading ~5 s after boot, once the rail inrush has settled
    // (the reading taken during boot is pulled down by it).
    let boot_resample_at = Instant::now() + Duration::from_secs(5);
    let mut boot_resampled = false;
    let mut low_battery_reads = 0u8;
    let mut prev_bat_mv: Option<u16> = None;
    let mut high_v_reads = 0u8;
    let mut charger_detected = false;
    // ESP-IDF's SOF-based USB detection can glitch to "disconnected" for a few
    // ms (e.g. back-to-back catch-up ticks after a flash write), so only treat
    // USB as gone after it has been absent continuously for a while.
    let usb_grace = Duration::from_secs(board::USB_ABSENT_BEFORE_SLEEP_S);
    let mut on_usb = power::usb_connected();
    let mut usb_seen = if on_usb {
        Instant::now()
    } else {
        Instant::now().checked_sub(usb_grace + Duration::from_secs(1)).unwrap_or_else(Instant::now)
    };
    loop {
        let mut redraw: Option<RedrawScope> = None;
        if power::usb_connected() {
            usb_seen = Instant::now();
        }
        // Plug / unplug: update the header right away and restart smoothing,
        // so the battery-only voltage isn't averaged with the charger's.
        let usb_now = usb_seen.elapsed() < usb_grace;
        if usb_now != on_usb {
            let was_charging = on_usb || charger_detected;
            on_usb = usb_now;
            if on_usb {
                charger_detected = false;
            }
            log::info!("USB power {}", if on_usb { "connected" } else { "disconnected" });
            battery_filter.reset();
            prev_bat_mv = None;
            high_v_reads = 0;
            battery::set_charging(on_usb);
            // Notify phone right away on plug-in so it can check for OTA updates.
            if on_usb && !was_charging && ble::is_connected() {
                ble::send_line(&ota::version_line(true));
            }
            // Re-measure soon: give the voltage ~10 s to settle first.
            let now = Instant::now();
            last_battery = now.checked_sub(Duration::from_secs(board::BATTERY_PERIOD_S - 10)).unwrap_or(now);
        }

        let mut ota_ui: Option<ota::OtaScreen> = None;
        if queue.is_empty() && link_queue.is_empty() {
            if let Ok(m) = rx.recv_timeout(Duration::from_millis(100)) {
                match m {
                    MainMsg::Input(i) => queue.push_back(i),
                    MainMsg::Link(l) => link_queue.push_back(l),
                    MainMsg::OtaUi(s) => ota_ui = Some(s),
                }
            }
        }
        // Drain anything already queued so BLE + input arriving together are handled in one pass.
        while let Ok(m) = rx.try_recv() {
            match m {
                MainMsg::Input(i) => queue.push_back(i),
                MainMsg::Link(l) => link_queue.push_back(l),
                MainMsg::OtaUi(s) => ota_ui = Some(s),
            }
        }
        // Rapid "next" presses in a list: collect them all, refresh once.
        if matches!(queue.back(), Some(InputMsg::Event(ev)) if is_nav(ev)) && ui.shell.coalesce_navigation() {
            while let Ok(m) = rx.recv_timeout(NAV_SETTLE) {
                match m {
                    MainMsg::Input(i) => queue.push_back(i),
                    MainMsg::Link(l) => link_queue.push_back(l),
                    MainMsg::OtaUi(s) => ota_ui = Some(s),
                }
            }
        }

        let mut first = true;
        while let Some(m) = queue.pop_front() {
            if ui.ota_status {
                ui.ota_status = false;
                queue.clear();
                redraw = redraw.max(Some(RedrawScope::Partial));
                break;
            }
            let state = RouteState {
                soft_off: ui.soft_off,
                locked: ui.shell.is_locked(),
                playing: audio::is_playing(),
                input_while_speaking: ui.shell.handles_input_while_speaking(),
                coalesce_navigation: ui.shell.coalesce_navigation(),
                first,
            };
            let route = route(m, &state);
            if !matches!(route, Route::Deliver(_) | Route::Drop(_)) {
                queue.clear();
            }
            match route {
                Route::Deliver(ev) => {
                    first = false;
                    log::info!("{:?} on {:?}", ev, ui.shell.current());
                    redraw = redraw.max(ui.shell.handle_event(&ev));
                }
                Route::Drop(why) => log::info!("dropped {m:?} ({why})"),
                Route::Wake => {
                    log::info!("wake from soft power-off");
                    ui.soft_off = false;
                    ui.draw(RedrawScope::Full);
                }
                Route::PowerOff => {
                    ui.power_off(&mut vbat_latch, "Powered off");
                    // Still alive => on USB power: stay on the "Powered off"
                    // screen until the next press.
                    ui.soft_off = true;
                }
                Route::ToggleLock => {
                    log::info!("BOOT double-click: screen {}", if ui.shell.is_locked() { "unlocked" } else { "locked" });
                    redraw = redraw.max(ui.shell.toggle_lock());
                }
                Route::StopPlayback => {
                    log::info!("press: stop playback");
                    audio::stop_playback();
                    ble::send_msg(ToPhone::StopPlayback);
                }
                Route::Home => {
                    log::info!("PWR double-click: launcher");
                    redraw = redraw.max(ui.shell.go_home());
                }
            }
        }

        // Chat bridge (phone companion app). Keep BLE live whenever unlocked or
        // charging (so plugging in while locked still runs auto-OTA); drop it
        // cleanly once locked on battery (after any active audio / upload finishes).
        let charging = on_usb || charger_detected;
        ble::set_paused(ui.shell.is_locked() && !charging && !keep_awake());
        redraw = redraw.max(drain_link(&mut ui.shell, &mut link_queue, &rtc_for_clock, charging));
        ble::poll();

        if last_health.elapsed() >= HEALTH_PERIOD {
            last_health = Instant::now();
            health("periodic");
        }

        // Battery every 30 s (the header redraws only when what it shows changes).
        if last_battery.elapsed() >= Duration::from_secs(board::BATTERY_PERIOD_S)
            || (!boot_resampled && Instant::now() >= boot_resample_at)
        {
            if !boot_resampled {
                boot_resampled = true;
                battery_filter.reset();
            }
            last_battery = Instant::now();
            if let Some(mv) = sample_battery(&mut battery_filter, on_usb || charger_detected, true) {
                if !on_usb {
                    // Dumb wall-charger heuristic (no USB SOF): detect a sharp VBAT
                    // rise (+65 mV in 30 s) or sustained charger regulation (>= 4210 mV).
                    high_v_reads = if mv >= 4210 { high_v_reads.saturating_add(1) } else { 0 };
                    let jumped = prev_bat_mv.is_some_and(|p| mv >= p.saturating_add(65));
                    let dropped = prev_bat_mv.is_some_and(|p| p >= mv.saturating_add(45));
                    if !charger_detected && (jumped || high_v_reads >= 2) {
                        charger_detected = true;
                        battery::set_charging(true);
                        log::info!("wall charger detected ({mv} mV)");
                        if ble::is_connected() {
                            ble::send_line(&ota::version_line(true));
                        }
                    } else if charger_detected && dropped && mv < 4170 {
                        charger_detected = false;
                        battery::set_charging(false);
                        log::info!("wall charger removed ({mv} mV)");
                    }
                    prev_bat_mv = Some(mv);
                }
                let is_charging = on_usb || charger_detected;
                low_battery_reads = if !is_charging && mv < battery::CRITICAL_MV { low_battery_reads + 1 } else { 0 };
                if low_battery_reads >= 3 {
                    log::warn!("battery critically low ({mv} mV): powering off");
                    ui.power_off(&mut vbat_latch, "Battery empty");
                }
            }
        }

        if redraw.is_none() && HeaderState::now() != ui.header {
            redraw = Some(RedrawScope::Partial);
        }
        if BANNER_TEST.swap(false, Ordering::Relaxed) && !ui.soft_off {
            if let Err(e) = ui.banner() {
                log::error!("banner failed: {e:?}");
                redraw = Some(RedrawScope::Full);
            }
        }
        if let Some(screen) = ota_ui.take() {
            ui.draw_ota(&screen);
        } else if let Some(scope) = redraw.filter(|_| !ui.soft_off && !ota::busy() && !ui.ota_status) {
            ui.draw(scope);
            // Presses that arrived during the refresh: keep list navigation
            // (and power-off) plus all BLE lines, drop the rest.
            while let Ok(m) = rx.try_recv() {
                match m {
                    MainMsg::Link(l) => link_queue.push_back(l),
                    MainMsg::OtaUi(s) => ui.draw_ota(&s),
                    MainMsg::Input(InputMsg::Event(ev)) if !(is_nav(&ev) && ui.shell.coalesce_navigation()) => {
                        log::info!("dropped {ev:?} (arrived during refresh)");
                    }
                    MainMsg::Input(i) => queue.push_back(i),
                }
            }
        }

        // Light sleep only while locked (battery only). While unlocked, stay
        // awake so BLE remains continuously connected with zero reconnect lag.
        // Wait for the clean BLE disconnect to finish over the air before
        // freezing the radio (or at most 3 s).
        let idle_ms = (t0.elapsed().as_millis() as u32).wrapping_sub(shared.last_activity_ms.load(Ordering::Relaxed));
        if ui.shell.is_locked()
            && queue.is_empty()
            && link_queue.is_empty()
            && idle_ms as u64 >= board::LOCKED_SLEEP_S * 1000
            && (!ble::is_connected() || idle_ms >= 3000)
            && shared.idle.load(Ordering::Relaxed)
            && usb_seen.elapsed() >= usb_grace
            && !power::usb_connected()
            && !keep_awake()
        {
            // Pause the input thread between polls (no I2C transaction in flight).
            let gate = shared.gate.lock().unwrap();
            log::info!("locked: light sleep");
            ui.panel.sleep();
            let cause = power::light_sleep();
            drop(gate);
            log::info!("woke up ({cause})");
            // The CPU timer drifts during light sleep; reload from the RTC.
            let _ = rtc_for_clock.send(console::RtcCmd::Sync);
            shared.last_activity_ms.store(t0.elapsed().as_millis() as u32, Ordering::Relaxed);
            // Fresh battery reading 3 s after waking (the ADC reads low at first).
            let now = Instant::now();
            last_battery = now.checked_sub(Duration::from_secs(board::BATTERY_PERIOD_S - 3)).unwrap_or(now);
        }
    }
}

/// Logs why the device (re)started (panics and brownouts show up here) and
/// returns ESP-IDF's reason code.
fn log_reset_reason() -> u32 {
    use esp_idf_svc::sys;
    // SAFETY: plain read of a value ESP-IDF set at boot.
    let reason = unsafe { sys::esp_reset_reason() };
    let name = match reason {
        sys::esp_reset_reason_t_ESP_RST_POWERON => "power-on",
        sys::esp_reset_reason_t_ESP_RST_SW => "software",
        sys::esp_reset_reason_t_ESP_RST_PANIC => "PANIC",
        sys::esp_reset_reason_t_ESP_RST_INT_WDT | sys::esp_reset_reason_t_ESP_RST_TASK_WDT | sys::esp_reset_reason_t_ESP_RST_WDT => "WATCHDOG",
        sys::esp_reset_reason_t_ESP_RST_BROWNOUT => "BROWNOUT",
        sys::esp_reset_reason_t_ESP_RST_USB => "usb",
        _ => "other",
    };
    log::info!("reset reason: {name} ({reason})");
    reason
}

/// Switches the (active-low) audio/sensor rail on. Switching it on hard
/// caused a brownout reset on USB power, so it soft-starts with short pulses
/// of rising duty. The pin's level must already be high (= off), so creating
/// the driver didn't switch it on abruptly.
fn soft_start_rail<'d>(mut pin: PinDriver<'d, Output>) -> Result<PinDriver<'d, Output>> {
    for duty in 1..=10u32 {
        pin.set_low()?;
        esp_idf_svc::hal::delay::Ets::delay_us(duty * 100);
        pin.set_high()?;
        esp_idf_svc::hal::delay::Ets::delay_us((10 - duty) * 100 + 1);
    }
    pin.set_low()?;
    FreeRtos::delay_ms(20);
    Ok(pin)
}

/// Keeps the last 8 reset reasons with their times in NVS and logs them, so
/// an unexpected restart in the field (panic, watchdog, brownout) can be
/// told apart later even after the device has been reset again.
fn log_boot_history(nvs: Option<EspNvs<NvsCustom>>, reason: u32) {
    let Some(nvs) = nvs else { return };
    let mut buf = [0u8; 40];
    let old = nvs.get_blob("boots", &mut buf).ok().flatten().map(|b| b.to_vec()).unwrap_or_default();
    let mut new = Vec::with_capacity(40);
    new.push(reason as u8);
    new.extend_from_slice(&(wallclock::now() as u32).to_le_bytes());
    new.extend_from_slice(&old[..old.len().min(35) / 5 * 5]);
    let _ = nvs.set_blob("boots", &new);
    let history: Vec<String> = new
        .chunks_exact(5)
        .map(|c| format!("{}@{}", c[0], u32::from_le_bytes([c[1], c[2], c[3], c[4]])))
        .collect();
    // esp_reset_reason_t: 1 power-on, 3 software, 4 panic, 5-7 watchdog, 9 brownout, 11 usb.
    log::info!("boot history (reason@unix, newest first): {}", history.join(" "));
}

/// Logs the heap (now, lowest since boot, largest free block) and dropped
/// voice blocks, and sends the same to the phone, whose log file keeps it.
pub fn health(at: &str) {
    use esp_idf_svc::sys::{heap_caps_get_free_size, heap_caps_get_largest_free_block, heap_caps_get_minimum_free_size, MALLOC_CAP_8BIT, MALLOC_CAP_INTERNAL};
    const CAPS: u32 = MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT;
    // SAFETY: read-only heap statistics.
    let (free, min_free, largest) = unsafe { (heap_caps_get_free_size(CAPS), heap_caps_get_minimum_free_size(CAPS), heap_caps_get_largest_free_block(CAPS)) };
    let dropped = ble::DROPPED.load(Ordering::Relaxed);
    let underruns = audio::UNDERRUNS.load(Ordering::Relaxed);
    let interval_us = ble::interval_us();
    log::info!("health {at}: heap {free} B free (lowest {min_free}), largest block {largest} B, {dropped} voice blocks dropped, {underruns} speech pauses, interval {interval_us} us");
    ble::send_msg(ToPhone::Health { free: free as u32, min_free: min_free as u32, largest: largest as u32, dropped, underruns, interval_us });
}

/// Logs every 7-bit address that ACKs (expect 0x18 ES8311, 0x38 FT6336,
/// 0x51 PCF85063, 0x70 SHTC3).
fn i2c_scan(i2c: &mut I2cDriver<'_>) {
    let found: Vec<String> = (0x08u8..0x78)
        .filter(|&a| i2c.write(a, &[], 10).is_ok())
        .map(|a| format!("0x{a:02X}"))
        .collect();
    log::info!("I2C scan: [{}]", found.join(", "));
}
