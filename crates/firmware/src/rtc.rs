//! NXP PCF85063 real-time clock (I2C 0x51), kept in UTC.

use anyhow::Result;
use esp_idf_svc::hal::delay::BLOCK;
use esp_idf_svc::hal::i2c::I2cDriver;
use handheld_ui::time::{civil_from_days, days_from_civil};

const ADDR: u8 = 0x51;
const REG_SECONDS: u8 = 0x04;

fn bcd2bin(v: u8) -> u32 {
    ((v >> 4) * 10 + (v & 0x0F)) as u32
}

fn bin2bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// Reads the clock. Returns `None` if the oscillator-stop flag says the time
/// is invalid (first power-up, backup supply lost).
pub fn read_unix(i2c: &mut I2cDriver<'_>) -> Result<Option<i64>> {
    let mut r = [0u8; 7];
    i2c.write_read(ADDR, &[REG_SECONDS], &mut r, BLOCK)?;
    if r[0] & 0x80 != 0 {
        return Ok(None);
    }
    let sec = bcd2bin(r[0] & 0x7F);
    let min = bcd2bin(r[1] & 0x7F);
    let hour = bcd2bin(r[2] & 0x3F);
    let day = bcd2bin(r[3] & 0x3F);
    let month = bcd2bin(r[5] & 0x1F);
    let year = 2000 + bcd2bin(r[6]) as i64;
    let days = days_from_civil(year, month, day);
    Ok(Some(days * 86_400 + (hour * 3600 + min * 60 + sec) as i64))
}

/// Sets the clock (and clears the oscillator-stop flag).
pub fn write_unix(i2c: &mut I2cDriver<'_>, unix: i64) -> Result<()> {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as u32; // 1970-01-01 was a Thursday
    let buf = [
        REG_SECONDS,
        bin2bcd(secs % 60),
        bin2bcd(secs / 60 % 60),
        bin2bcd(secs / 3600),
        bin2bcd(d),
        bin2bcd(weekday),
        bin2bcd(m),
        bin2bcd((y - 2000).clamp(0, 99) as u32),
    ];
    i2c.write(ADDR, &buf, BLOCK)?;
    Ok(())
}
