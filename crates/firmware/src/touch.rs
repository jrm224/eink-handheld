//! FocalTech FT6336 capacitive touch controller (I2C 0x38), polled.

use anyhow::Result;
use esp_idf_svc::hal::delay::{FreeRtos, BLOCK};
use esp_idf_svc::hal::gpio::{Output, PinDriver};
use esp_idf_svc::hal::i2c::I2cDriver;

use crate::board;

pub struct Touch<'d> {
    i2c: I2cDriver<'d>,
    was_down: bool,
}

impl<'d> Touch<'d> {
    /// Pulses the reset line and probes the chip.
    pub fn new(i2c: I2cDriver<'d>, rst: &mut PinDriver<'d, Output>) -> Result<Self> {
        rst.set_high()?;
        FreeRtos::delay_ms(50);
        rst.set_low()?;
        FreeRtos::delay_ms(50);
        rst.set_high()?;
        FreeRtos::delay_ms(150);

        let mut t = Self { i2c, was_down: false };
        let mut id = [0u8; 1];
        // 0xA8 = FocalTech vendor ID register (0x11 on FT6x36).
        t.i2c.write_read(board::FT6336_ADDR, &[0xA8], &mut id, BLOCK)?;
        log::info!("FT6336 detected, vendor id 0x{:02X}", id[0]);
        // G_MODE = 0 (polling): INT stays low while touched, so it can serve
        // as a level-triggered light-sleep wake source.
        t.i2c.write(board::FT6336_ADDR, &[0xA4, 0x00], BLOCK)?;
        Ok(t)
    }

    /// The shared I2C bus (RTC, sensors) for occasional use by the owner thread.
    pub fn i2c(&mut self) -> &mut I2cDriver<'d> {
        &mut self.i2c
    }

    /// Finger state as of the last [`Touch::poll_tap`] (no I2C access).
    pub fn is_down(&self) -> bool {
        self.was_down
    }

    /// Returns `Some((x, y))` in display coordinates on a new touch-down.
    pub fn poll_tap(&mut self) -> Option<(u16, u16)> {
        let mut buf = [0u8; 5];
        if self.i2c.write_read(board::FT6336_ADDR, &[0x02], &mut buf, BLOCK).is_err() {
            return None;
        }
        let points = buf[0] & 0x0F;
        let down = (1..=2).contains(&points);
        let tap = down && !self.was_down;
        self.was_down = down;
        if !tap {
            return None;
        }
        let raw_x = (((buf[1] & 0x0F) as u16) << 8) | buf[2] as u16;
        let raw_y = (((buf[3] & 0x0F) as u16) << 8) | buf[4] as u16;
        let (x, y) = transform(raw_x, raw_y);
        log::info!("touch raw=({raw_x},{raw_y}) -> display=({x},{y})");
        Some((x, y))
    }
}

fn transform(raw_x: u16, raw_y: u16) -> (u16, u16) {
    let max = (handheld_ui::WIDTH - 1) as u16;
    let (mut x, mut y) = (raw_x.min(max), raw_y.min(max));
    if board::TOUCH_SWAP_XY {
        core::mem::swap(&mut x, &mut y);
    }
    if board::TOUCH_MIRROR_X {
        x = max - x;
    }
    if board::TOUCH_MIRROR_Y {
        y = max - y;
    }
    (x, y)
}
