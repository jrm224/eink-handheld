//! Minimal SSD1681 driver for the 1.54" 200x200 panel, ported from
//! Waveshare's `epaper_driver_bsp.cpp` (same init sequence and LUTs).

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use esp_idf_svc::hal::delay::FreeRtos;
use esp_idf_svc::hal::gpio::{Input, Output, PinDriver};
use esp_idf_svc::hal::spi::{SpiDeviceDriver, SpiDriver};

use handheld_ui::display::BUFFER_LEN;

const WIDTH: u16 = 200;
const HEIGHT: u16 = 200;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[rustfmt::skip]
const LUT_FULL: [u8; 159] = [
    0x80, 0x48, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x40, 0x48, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x80, 0x48, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x40, 0x48, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x08, 0x01, 0x00, 0x08, 0x01, 0x00, 0x02,
    0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x00, 0x00, 0x00,
    0x22, 0x17, 0x41, 0x00, 0x32, 0x20,
];

#[rustfmt::skip]
const LUT_PARTIAL: [u8; 159] = [
    0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x80, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x40, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x00, 0x00, 0x00,
    0x02, 0x17, 0x41, 0xB0, 0x32, 0x28,
];

pub struct Epd<'d> {
    spi: SpiDeviceDriver<'d, SpiDriver<'d>>,
    cs: PinDriver<'d, Output>,
    dc: PinDriver<'d, Output>,
    rst: PinDriver<'d, Output>,
    busy: PinDriver<'d, Input>,
}

impl<'d> Epd<'d> {
    pub fn new(
        spi: SpiDeviceDriver<'d, SpiDriver<'d>>,
        cs: PinDriver<'d, Output>,
        dc: PinDriver<'d, Output>,
        rst: PinDriver<'d, Output>,
        busy: PinDriver<'d, Input>,
    ) -> Result<Self> {
        let mut epd = Self { spi, cs, dc, rst, busy };
        epd.cs.set_high()?;
        epd.rst.set_high()?;
        Ok(epd)
    }

    /// Full refresh (flashes the panel, clears ghosting), then re-arms the
    /// controller for fast partial refreshes.
    pub fn full_refresh(&mut self, frame: &[u8; BUFFER_LEN]) -> Result<()> {
        self.init_full()?;
        // Write both RAM banks so the next partial update has a clean base.
        self.command(0x24, frame)?;
        self.command(0x26, frame)?;
        self.command(0x22, &[0xC7])?;
        self.command(0x20, &[])?;
        self.wait_busy()?;
        self.init_partial()
    }

    /// Fast partial refresh (~0.3 s, no flashing).
    pub fn partial_refresh(&mut self, frame: &[u8; BUFFER_LEN]) -> Result<()> {
        self.command(0x24, frame)?;
        self.command(0x22, &[0xCF])?;
        self.command(0x20, &[])?;
        self.wait_busy()
    }

    /// Put the controller into deep sleep mode 1 (image stays on the panel,
    /// controller RAM is retained, ~1 µA).
    pub fn sleep(&mut self) -> Result<()> {
        self.command(0x10, &[0x01])
    }

    /// Fast animation mode (after kuslota/InkBoy, MIT; see
    /// `handheld_ui::fast`): the partial waveform cut to a single frame, so
    /// each [`fast_scan`](Self::fast_scan) drives the masked pixels for one
    /// frame (~20 ms) and leaves the rest alone. The analog supply stays on
    /// between scans. Experimental: may wear the panel; finish with
    /// [`fast_end`](Self::fast_end), which restores normal mode.
    /// Never sends 0x30 (writes the waveform into OTP permanently).
    pub fn fast_begin(&mut self) -> Result<()> {
        let mut lut = LUT_PARTIAL;
        lut[1] = 0; // LUT0 (no mask bit): no drive.
        lut[37] = 0; // LUT3 (both bits): no drive.
        lut[60] = 0; // Group 0: no frames.
        lut[68] = 0; // Group 1: phase A only (one frame).
        self.hw_reset()?;
        self.wait_busy()?;
        self.set_lut(&lut)?;
        // No RAM ping-pong: every scan supplies both masks.
        self.command(0x37, &[0; 10])?;
        self.command(0x3C, &[0x80])?;
        self.command(0x22, &[0xC0])?; // Clock and analog on, kept on.
        self.command(0x20, &[])?;
        self.wait_busy()
    }

    /// One fast scan: drives `black` mask pixels black and `white` ones white.
    pub fn fast_scan(&mut self, black: &[u8; BUFFER_LEN], white: &[u8; BUFFER_LEN]) -> Result<()> {
        // Like `partial_refresh`: no cursor writes; the address counter wraps
        // to the start after each whole frame.
        self.command(0x26, black)?;
        self.command(0x24, white)?;
        self.command(0x22, &[0x0C])?;
        self.command(0x20, &[])?;
        let start = Instant::now();
        while self.busy.is_high() {
            if start.elapsed() > BUSY_TIMEOUT {
                bail!("EPD BUSY stuck high for {BUSY_TIMEOUT:?}");
            }
            FreeRtos::delay_ms(1);
        }
        Ok(())
    }

    /// Ends fast mode with `shown` on the panel: analog supply off, `shown`
    /// in both RAM banks (the base for the next partial refresh) and
    /// partial mode re-armed.
    pub fn fast_end(&mut self, shown: &[u8; BUFFER_LEN]) -> Result<()> {
        self.command(0x22, &[0x03])?;
        self.command(0x20, &[])?;
        self.wait_busy()?;
        self.command(0x24, shown)?;
        self.command(0x26, shown)?;
        self.init_partial()
    }

    /// Leave deep sleep (hardware reset) and re-arm partial refresh. RAM was
    /// retained, so the next partial update needs no full flash.
    pub fn wake(&mut self) -> Result<()> {
        self.init_partial()
    }

    fn init_full(&mut self) -> Result<()> {
        self.hw_reset()?;
        self.wait_busy()?;
        self.command(0x12, &[])?; // SWRESET
        self.wait_busy()?;
        self.command(0x01, &[0xC7, 0x00, 0x01])?; // Driver output control (200 gates)
        self.command(0x11, &[0x01])?; // Data entry: X+, Y-
        self.set_window(0, HEIGHT - 1, WIDTH - 1, 0)?;
        self.command(0x3C, &[0x01])?; // Border waveform
        self.command(0x18, &[0x80])?; // Internal temperature sensor
        self.command(0x22, &[0xB1])?; // Load temperature + waveform
        self.command(0x20, &[])?;
        self.set_cursor(0, HEIGHT - 1)?;
        self.wait_busy()?;
        self.set_lut(&LUT_FULL)
    }

    fn init_partial(&mut self) -> Result<()> {
        self.hw_reset()?;
        self.wait_busy()?;
        self.set_lut(&LUT_PARTIAL)?;
        self.command(0x37, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00])?;
        self.command(0x3C, &[0x80])?;
        self.command(0x22, &[0xC0])?;
        self.command(0x20, &[])?;
        self.wait_busy()
    }

    fn set_lut(&mut self, lut: &[u8; 159]) -> Result<()> {
        self.command(0x32, &lut[..153])?;
        self.wait_busy()?;
        self.command(0x3F, &lut[153..154])?;
        self.command(0x03, &lut[154..155])?; // Gate voltage
        self.command(0x04, &lut[155..158])?; // Source voltage
        self.command(0x2C, &lut[158..159]) // VCOM
    }

    fn set_window(&mut self, x_start: u16, y_start: u16, x_end: u16, y_end: u16) -> Result<()> {
        self.command(0x44, &[(x_start >> 3) as u8, (x_end >> 3) as u8])?;
        self.command(
            0x45,
            &[y_start as u8, (y_start >> 8) as u8, y_end as u8, (y_end >> 8) as u8],
        )
    }

    fn set_cursor(&mut self, x: u16, y: u16) -> Result<()> {
        self.command(0x4E, &[x as u8])?;
        self.command(0x4F, &[y as u8, (y >> 8) as u8])
    }

    fn hw_reset(&mut self) -> Result<()> {
        self.rst.set_high()?;
        FreeRtos::delay_ms(50);
        self.rst.set_low()?;
        FreeRtos::delay_ms(20);
        self.rst.set_high()?;
        FreeRtos::delay_ms(50);
        Ok(())
    }

    fn wait_busy(&mut self) -> Result<()> {
        let start = Instant::now();
        while self.busy.is_high() {
            if start.elapsed() > BUSY_TIMEOUT {
                bail!("EPD BUSY stuck high for {BUSY_TIMEOUT:?}");
            }
            FreeRtos::delay_ms(5);
        }
        Ok(())
    }

    /// Send a command byte (DC low) followed by optional data (DC high).
    fn command(&mut self, cmd: u8, data: &[u8]) -> Result<()> {
        self.cs.set_low()?;
        self.dc.set_low()?;
        let r = self.spi.write(&[cmd]);
        if r.is_ok() && !data.is_empty() {
            self.dc.set_high()?;
            self.spi.write(data)?;
        }
        self.cs.set_high()?;
        r?;
        Ok(())
    }
}
