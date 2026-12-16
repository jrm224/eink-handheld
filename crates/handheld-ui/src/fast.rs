//! Fast (~30 fps) animation on the e-paper, ported from kuslota/InkBoy
//! (MIT, `main/drive_counters.c`). The panel is driven in one-frame scans;
//! every pixel that changes gets a budget of [`PULSES`] scans towards its new
//! colour and is left alone once that is spent. The firmware sends the two
//! masks from [`Drive::prepare`] to the panel each scan (`epd::fast_scan`).
//!
//! [`banner`] draws the one animation so far: a word scrolled along the
//! header bar when a new Bebidon message arrives.

use alloc::vec;
use alloc::vec::Vec;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;

use crate::display::{BUFFER_LEN, WIDTH};
use crate::widgets::HEADER_H;
use crate::DisplayBuffer;

/// Scans per pixel change (InkBoy's tuned default: clean black and white).
pub const PULSES: u32 = 8;

const WORDS: usize = BUFFER_LEN / 4;

/// Per-pixel remaining scans, as four bit planes of 32 pixels per word.
/// About 25 KB: allocate for an animation only.
pub struct Drive {
    /// The image the counters drive towards (panel RAM format, 1 = white).
    target: Vec<u32>,
    count: Vec<[u32; 4]>,
}

fn word(frame: &[u8; BUFFER_LEN], i: usize) -> u32 {
    u32::from_le_bytes(frame[i * 4..i * 4 + 4].try_into().unwrap())
}

fn put(mask: &mut [u8; BUFFER_LEN], i: usize, v: u32) {
    mask[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
}

impl Drive {
    /// Starts from `shown`, the image already on the panel.
    pub fn new(shown: &[u8; BUFFER_LEN]) -> Self {
        Self { target: (0..WORDS).map(|i| word(shown, i)).collect(), count: vec![[0; 4]; WORDS] }
    }

    /// The masks for the next scan towards `next`: pixels to drive black and
    /// white. Returns how many pixels are still being driven (0 = settled).
    pub fn prepare(&mut self, next: &[u8; BUFFER_LEN], black: &mut [u8; BUFFER_LEN], white: &mut [u8; BUFFER_LEN]) -> u32 {
        let mut pending = 0;
        for i in 0..WORDS {
            let n = word(next, i);
            let changed = n ^ self.target[i];
            let mut active = 0;
            for (plane, value) in self.count[i].iter_mut().enumerate() {
                if changed != 0 {
                    // Both colours get the same budget.
                    let budget = if PULSES & (1 << plane) != 0 { u32::MAX } else { 0 };
                    *value = (*value & !changed) | (budget & changed);
                }
                active |= *value;
            }
            self.target[i] = n;
            put(black, i, active & !n);
            put(white, i, active & n);
            pending += active.count_ones();
        }
        pending
    }

    /// Counts a delivered scan: one less to go for every driven pixel.
    pub fn complete(&mut self, black: &[u8; BUFFER_LEN], white: &[u8; BUFFER_LEN]) {
        for i in 0..WORDS {
            let t = self.target[i];
            let planes = &mut self.count[i];
            let active = planes.iter().fold(0, |a, p| a | p);
            // Decrement only the delivered, still counting pixels (0 would wrap to 15).
            let mut borrow = active & ((word(black, i) & !t) | (word(white, i) & t));
            for p in planes.iter_mut() {
                let old = *p;
                *p = old ^ borrow;
                borrow &= !old;
            }
        }
    }
}

/// The scrolled word: white lowercase pixel glyphs (7 rows, ascenders in
/// the top two) on the black header bar. Cells are wider than tall, so the
/// vertical strokes are bold.
pub const WORD: &str = "bebidon";
const CELL_W: i32 = 4;
const CELL_H: i32 = 3;
const TOP: i32 = (HEADER_H as i32 - 7 * CELL_H) / 2;

/// A glyph's width in cells and its rows (bit `width - 1` = leftmost cell).
fn glyph(c: char) -> (i32, [u8; 7]) {
    match c {
        'b' => (4, [0b1000, 0b1000, 0b1110, 0b1001, 0b1001, 0b1001, 0b1110]),
        'e' => (4, [0b0000, 0b0000, 0b0110, 0b1001, 0b1111, 0b1000, 0b0111]),
        'i' => (1, [0b1, 0b0, 0b1, 0b1, 0b1, 0b1, 0b1]),
        'd' => (4, [0b0001, 0b0001, 0b0111, 0b1001, 0b1001, 0b1001, 0b0111]),
        'o' => (4, [0b0000, 0b0000, 0b0110, 0b1001, 0b1001, 0b1001, 0b0110]),
        'n' => (4, [0b0000, 0b0000, 0b1110, 0b1001, 0b1001, 0b1001, 0b1001]),
        _ => (0, [0; 7]),
    }
}

/// Each letter's left edge (relative to the word's) and its glyph; one
/// blank cell between letters.
fn letters() -> impl Iterator<Item = (i32, (i32, [u8; 7]))> {
    WORD.chars().scan(0, |left, c| {
        let g = glyph(c);
        let at = *left;
        *left += (g.0 + 1) * CELL_W;
        Some((at, g))
    })
}

/// Banner positions, one per animation frame: the word enters on the
/// right and leaves on the left, moving `step` px per frame.
pub fn banner_offsets(step: i32) -> impl Iterator<Item = i32> {
    let width = letters().map(|(left, (w, _))| left + w * CELL_W).max().unwrap_or(0);
    (0..).map(move |k| WIDTH as i32 - k * step).take_while(move |&x| x > -width)
}

/// Draws the banner over the header bar with the word's left edge at `x`;
/// the rest of `fb` is left as it is.
pub fn banner(fb: &mut DisplayBuffer, x: i32) {
    let _ = fb.fill_solid(&Rectangle::new(Point::zero(), Size::new(WIDTH, HEADER_H)), BinaryColor::On);
    for (left, (width, rows)) in letters() {
        let left = x + left;
        if left >= WIDTH as i32 || left + width * CELL_W <= 0 {
            continue;
        }
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..width {
                if bits & (1 << (width - 1 - col)) != 0 {
                    let cell = Rectangle::new(Point::new(left + col * CELL_W, TOP + row as i32 * CELL_H), Size::new(CELL_W as u32, CELL_H as u32));
                    let _ = fb.fill_solid(&cell, BinaryColor::Off);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(fb: &DisplayBuffer) -> [u8; BUFFER_LEN] {
        *fb.as_bytes()
    }

    #[test]
    fn a_change_is_driven_for_exactly_pulses_scans() {
        let mut fb = DisplayBuffer::new();
        let mut drive = Drive::new(&frame(&fb));
        let (mut black, mut white) = ([0; BUFFER_LEN], [0; BUFFER_LEN]);
        assert_eq!(drive.prepare(&frame(&fb), &mut black, &mut white), 0, "nothing changed");
        let _ = fb.fill_solid(&Rectangle::new(Point::new(0, 0), Size::new(8, 1)), BinaryColor::On);
        let target = frame(&fb);
        for scan in 0..PULSES {
            assert_eq!(drive.prepare(&target, &mut black, &mut white), 8, "scan {scan}");
            assert_eq!(black[0], 0xFF, "the 8 new black pixels are driven black");
            assert!(white.iter().all(|&b| b == 0) && black[1..].iter().all(|&b| b == 0));
            drive.complete(&black, &white);
        }
        assert_eq!(drive.prepare(&target, &mut black, &mut white), 0, "settled after PULSES scans");
    }

    #[test]
    fn changing_back_restarts_the_budget_towards_white() {
        let white_fb = DisplayBuffer::new();
        let mut fb = DisplayBuffer::new();
        let _ = fb.fill_solid(&Rectangle::new(Point::new(0, 0), Size::new(1, 1)), BinaryColor::On);
        let mut drive = Drive::new(&frame(&white_fb));
        let (mut black, mut white) = ([0; BUFFER_LEN], [0; BUFFER_LEN]);
        for _ in 0..3 {
            drive.prepare(&frame(&fb), &mut black, &mut white);
            drive.complete(&black, &white);
        }
        let mut scans = 0;
        while drive.prepare(&frame(&white_fb), &mut black, &mut white) > 0 {
            assert_eq!((black[0], white[0]), (0, 0x80));
            drive.complete(&black, &white);
            scans += 1;
        }
        assert_eq!(scans, PULSES);
    }

    #[test]
    fn banner_crosses_the_header_bar_only() {
        let offsets: Vec<i32> = banner_offsets(2).collect();
        assert_eq!(offsets[0], WIDTH as i32, "starts just off the right edge");
        let bar = |fb: &DisplayBuffer| (0..HEADER_H).flat_map(|y| (0..WIDTH).map(move |x| (x, y))).filter(|&(x, y)| !fb.is_black(x, y)).count();
        let mut fb = DisplayBuffer::new();
        banner(&mut fb, offsets[0]);
        assert_eq!(bar(&fb), 0, "first frame: a plain black bar");
        assert!(!fb.is_black(0, HEADER_H), "below the bar is untouched");
        banner(&mut fb, 0);
        assert!(!fb.is_black(0, TOP as u32) && !fb.is_black(0, (TOP + 7 * CELL_H - 1) as u32), "b's stem spans the letter height");
        assert!(fb.is_black(0, (TOP - 1) as u32) || TOP == 0);
        let last = *offsets.last().unwrap();
        banner(&mut fb, last - 2);
        assert_eq!(bar(&fb), 0, "gone after the last frame");
        banner(&mut fb, last);
        assert!(bar(&fb) > 0, "the last frame still shows the N");
        assert!((HEADER_H as u32..200).all(|y| !fb.is_black(5, y)));
    }
}
