//! 200x200 1-bpp framebuffer in the exact memory layout the panel expects.

use core::convert::Infallible;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;

pub const WIDTH: u32 = 200;
pub const HEIGHT: u32 = 200;
const BYTES_PER_ROW: usize = (WIDTH as usize) / 8;
pub const BUFFER_LEN: usize = BYTES_PER_ROW * HEIGHT as usize; // 5000

/// Row-major, MSB-first, `1` = white, `0` = black (SSD1681 RAM format).
///
/// `BinaryColor::On` is drawn as **black** ink, `Off` as white paper.
pub struct DisplayBuffer {
    buf: [u8; BUFFER_LEN],
}

impl Default for DisplayBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayBuffer {
    pub const fn new() -> Self {
        Self { buf: [0xFF; BUFFER_LEN] }
    }

    /// Fill with white paper.
    pub fn clear_white(&mut self) {
        self.buf.fill(0xFF);
    }

    pub fn as_bytes(&self) -> &[u8; BUFFER_LEN] {
        &self.buf
    }

    /// Returns true if the pixel is black ink. Out-of-range reads are white.
    pub fn is_black(&self, x: u32, y: u32) -> bool {
        if x >= WIDTH || y >= HEIGHT {
            return false;
        }
        let (idx, bit) = Self::locate(x, y);
        self.buf[idx] & bit == 0
    }

    #[inline]
    fn locate(x: u32, y: u32) -> (usize, u8) {
        let idx = y as usize * BYTES_PER_ROW + (x as usize >> 3);
        let bit = 0x80u8 >> (x & 7);
        (idx, bit)
    }
}

impl OriginDimensions for DisplayBuffer {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for DisplayBuffer {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, color) in pixels {
            if p.x < 0 || p.y < 0 || p.x as u32 >= WIDTH || p.y as u32 >= HEIGHT {
                continue;
            }
            let (idx, bit) = Self::locate(p.x as u32, p.y as u32);
            match color {
                BinaryColor::On => self.buf[idx] &= !bit,
                BinaryColor::Off => self.buf[idx] |= bit,
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.buf.fill(match color {
            BinaryColor::On => 0x00,
            BinaryColor::Off => 0xFF,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_white_and_sets_msb_first() {
        let mut fb = DisplayBuffer::new();
        assert!(fb.as_bytes().iter().all(|&b| b == 0xFF));
        Pixel(Point::new(0, 0), BinaryColor::On).draw(&mut fb).unwrap();
        Pixel(Point::new(9, 1), BinaryColor::On).draw(&mut fb).unwrap();
        assert_eq!(fb.as_bytes()[0], 0x7F);
        assert_eq!(fb.as_bytes()[25 + 1], 0xBF);
        assert!(fb.is_black(9, 1));
        assert!(!fb.is_black(10, 1));
    }

    #[test]
    fn out_of_bounds_is_ignored() {
        let mut fb = DisplayBuffer::new();
        Pixel(Point::new(-1, 5), BinaryColor::On).draw(&mut fb).unwrap();
        Pixel(Point::new(200, 5), BinaryColor::On).draw(&mut fb).unwrap();
        assert!(fb.as_bytes().iter().all(|&b| b == 0xFF));
    }
}
