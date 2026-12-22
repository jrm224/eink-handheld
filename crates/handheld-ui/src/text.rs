//! Unicode text rendering for Cyrillic + Polish with Russian stress marks.
//!
//! u8g2 fonts come in per-script subsets, so every [`Face`] pairs a Cyrillic
//! font with a Latin-Extended one and picks per character. A combining acute
//! (U+0301) after a vowel is drawn as a small accent above that glyph, which
//! bitmap fonts cannot do themselves.

use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle};
use u8g2_fonts::types::{FontColor, VerticalPosition};
use u8g2_fonts::{fonts, FontRenderer};

use alloc::string::String;
use alloc::vec::Vec;

use crate::display::DisplayBuffer;

pub const ACUTE: char = '\u{301}';

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Face {
    /// ~24 px headword (Inconsolata).
    Huge,
    /// 10x20.
    Large,
    /// 9x15.
    Medium,
    /// 7x13: example sentences.
    Body,
    /// 6x13: notes, labels.
    Small,
}

struct Pair {
    primary: FontRenderer,
    fallback: FontRenderer,
    /// Distance from the top of a line to its baseline (incl. accent room).
    ascent: i32,
    line_h: i32,
}

fn pair(face: Face) -> Pair {
    match face {
        Face::Huge => Pair {
            primary: FontRenderer::new::<fonts::u8g2_font_inr24_t_cyrillic>(),
            // Latin-Extended (Polish ĄĆĘŁŃÓŚŹŻ, German umlauts, Italian accents).
            fallback: FontRenderer::new::<fonts::u8g2_font_t0_30b_te>(),
            ascent: 28,
            line_h: 34,
        },
        Face::Large => Pair {
            primary: FontRenderer::new::<fonts::u8g2_font_10x20_t_cyrillic>(),
            fallback: FontRenderer::new::<fonts::u8g2_font_10x20_te>(),
            ascent: 18,
            line_h: 23,
        },
        Face::Medium => Pair {
            primary: FontRenderer::new::<fonts::u8g2_font_9x15_t_cyrillic>(),
            fallback: FontRenderer::new::<fonts::u8g2_font_9x15_te>(),
            ascent: 14,
            line_h: 17,
        },
        Face::Body => Pair {
            primary: FontRenderer::new::<fonts::u8g2_font_7x13_t_cyrillic>(),
            fallback: FontRenderer::new::<fonts::u8g2_font_7x13_te>(),
            ascent: 12,
            line_h: 15,
        },
        Face::Small => Pair {
            primary: FontRenderer::new::<fonts::u8g2_font_6x13_t_cyrillic>(),
            fallback: FontRenderer::new::<fonts::u8g2_font_6x13_te>(),
            ascent: 11,
            line_h: 13,
        },
    }
}

/// Like [`pair`], but for the big headline font draws the whole string in the
/// fallback font when the primary lacks any of its glyphs (the two Huge fonts
/// have different designs; mixing them within a word looks broken).
fn pair_for(face: Face, text: &str) -> Pair {
    let mut p = pair(face);
    if face == Face::Huge {
        let missing = text.chars().filter(|&c| c != ACUTE).any(|c| {
            p.primary.get_rendered_dimensions(normalize(c), Point::zero(), VerticalPosition::Baseline).is_err()
        });
        if missing {
            p.primary = FontRenderer::new::<fonts::u8g2_font_t0_30b_te>();
        }
    }
    p
}

pub fn line_height(face: Face) -> i32 {
    pair(face).line_h
}

/// Substitutes characters missing from every font subset.
fn normalize(ch: char) -> char {
    match ch {
        '„' | '”' | '“' | '«' | '»' => '"',
        '‘' | '’' => '\'',
        '–' | '—' => '-',
        '≠' => '#',
        _ => ch,
    }
}

impl Pair {
    fn advance(&self, ch: char) -> i32 {
        let ch = normalize(ch);
        for f in [&self.primary, &self.fallback] {
            if let Ok(d) = f.get_rendered_dimensions(ch, Point::zero(), VerticalPosition::Baseline) {
                return d.advance.x;
            }
        }
        0
    }

    /// Draws `ch` with its baseline at `p`; returns (advance, glyph top y).
    fn draw(&self, ch: char, p: Point, color: BinaryColor, fb: &mut DisplayBuffer) -> (i32, i32) {
        let ch = normalize(ch);
        for f in [&self.primary, &self.fallback] {
            if let Ok(d) = f.render(ch, p, VerticalPosition::Baseline, FontColor::Transparent(color), fb) {
                let top = d.bounding_box.map_or(p.y - self.ascent / 2, |b| b.top_left.y);
                return (d.advance.x, top);
            }
        }
        (0, p.y)
    }
}

/// Multi-character substitutions for glyphs missing from the fonts.
fn expand(text: &str) -> alloc::borrow::Cow<'_, str> {
    if text.contains(['…', '→', '≈', 'α', 'Α', 'β', 'Β', 'η', 'Η', 'ι', 'Ι', 'ξ', 'Ξ', 'ρ', 'Ρ', 'τ', 'Τ']) {
        alloc::borrow::Cow::Owned(
            text.replace('…', "...")
                .replace('→', "->")
                .replace('≈', "~")
                .replace(['α', 'Α'], "alfa")
                .replace(['β', 'Β'], "beta")
                .replace(['η', 'Η'], "eta")
                .replace(['ι', 'Ι'], "jota")
                .replace(['ξ', 'Ξ'], "ksi")
                .replace(['ρ', 'Ρ'], "ro")
                .replace(['τ', 'Τ'], "tau"),
        )
    } else {
        alloc::borrow::Cow::Borrowed(text)
    }
}

/// Width in pixels of `text` (stress marks take no space).
pub fn width(face: Face, text: &str) -> i32 {
    let text = &expand(text);
    let p = pair_for(face, text);
    text.chars().filter(|&c| c != ACUTE).map(|c| p.advance(c)).sum()
}

/// Draws one line of text with its top-left at `top_left`. Returns the width.
pub fn draw_line(fb: &mut DisplayBuffer, face: Face, text: &str, top_left: Point) -> i32 {
    draw_line_color(fb, face, text, top_left, BinaryColor::On)
}

/// Like [`draw_line`] in a given colour (`Off` = white text on black).
pub fn draw_line_color(fb: &mut DisplayBuffer, face: Face, text: &str, top_left: Point, color: BinaryColor) -> i32 {
    let text = &expand(text);
    let p = pair_for(face, text);
    let mut x = top_left.x;
    let base = top_left.y + p.ascent;
    let thick = matches!(face, Face::Huge | Face::Large);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ACUTE {
            continue;
        }
        let (adv, top) = p.draw(ch, Point::new(x, base), color, fb);
        if chars.peek() == Some(&ACUTE) {
            draw_accent(fb, x + adv / 2, top, thick, color);
        }
        x += adv;
    }
    x - top_left.x
}

fn draw_accent(fb: &mut DisplayBuffer, cx: i32, glyph_top: i32, thick: bool, color: BinaryColor) {
    let (len, w) = if thick { (4, 2) } else { (2, 1) };
    let y0 = glyph_top - 2;
    let _ = Line::new(Point::new(cx - 1, y0), Point::new(cx - 1 + len, y0 - len))
        .into_styled(PrimitiveStyle::with_stroke(color, w))
        .draw(fb);
}

/// Draws `text` centred horizontally in `[0, width_px)`.
pub fn draw_centered(fb: &mut DisplayBuffer, face: Face, text: &str, y_top: i32, width_px: i32) {
    let w = width(face, text);
    draw_line(fb, face, text, Point::new(((width_px - w) / 2).max(0), y_top));
}

/// Greedy word wrap of `text` into lines of at most `max_w` pixels: slices
/// from the first to the last word of each line. Newlines start a new line;
/// trailing blank lines are dropped. All wrapping (drawing, counting,
/// paging) uses this, so they agree.
pub fn lines(face: Face, text: &str, max_w: i32) -> Vec<&str> {
    let space = pair(face).advance(' ');
    let text = text.trim_end();
    let mut out = Vec::new();
    if text.is_empty() {
        return out;
    }
    for para in text.split('\n') {
        // (start, end, width) of the line being built.
        let mut line: Option<(usize, usize, i32)> = None;
        let mut pos = 0;
        for word in para.split(' ') {
            let (start, end) = (pos, pos + word.len());
            pos = end + 1;
            if word.is_empty() {
                continue;
            }
            let ww = width(face, word);
            line = Some(match line {
                Some((s, _, w)) if w + space + ww <= max_w => (s, end, w + space + ww),
                Some((s, e, _)) => {
                    out.push(&para[s..e]);
                    (start, end, ww)
                }
                None => (start, end, ww),
            });
        }
        out.push(line.map_or("", |(s, e, _)| &para[s..e]));
    }
    out
}

/// Draws [`lines`] of `text`, at most `max_lines` of them (0 = no limit);
/// the last line gets an ellipsis if text was cut. Returns the y below it.
pub fn draw_wrapped(fb: &mut DisplayBuffer, face: Face, text: &str, top_left: Point, max_w: i32, max_lines: usize) -> i32 {
    let lines = lines(face, text, max_w);
    let limit = if max_lines == 0 { usize::MAX } else { max_lines };
    let mut y = top_left.y;
    for (i, line) in lines.iter().enumerate().take(limit) {
        if i + 1 == limit && lines.len() > limit {
            draw_line(fb, face, &(String::from(*line) + "…"), Point::new(top_left.x, y));
        } else {
            draw_line(fb, face, line, Point::new(top_left.x, y));
        }
        y += line_height(face);
    }
    y
}

/// [`lines`] as owned strings (for paging long texts).
pub fn wrap(face: Face, text: &str, max_w: i32) -> Vec<String> {
    lines(face, text, max_w).into_iter().map(String::from).collect()
}

/// Number of lines [`draw_wrapped`] needs for `text` (without a line limit).
/// Medium if `text` fits in `max_lines` Medium lines of `max_w`, else Body.
pub fn face_for(text: &str, max_w: i32, max_lines: usize) -> Face {
    if wrapped_line_count(Face::Medium, text, max_w) <= max_lines {
        Face::Medium
    } else {
        Face::Body
    }
}

pub fn wrapped_line_count(face: Face, text: &str, max_w: i32) -> usize {
    lines(face, text, max_w).len()
}

/// `s` cut to at most `max` bytes (on a char boundary).
pub fn cut(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].into()
}

/// `s` shortened with "…" to fit `max_w` pixels.
pub fn fit(face: Face, s: &str, max_w: i32) -> String {
    if width(face, s) <= max_w {
        return s.into();
    }
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if width(face, &out) + width(face, "…") > max_w {
            out.pop();
            break;
        }
    }
    String::from(out.trim_end()) + "…"
}

/// `s` without Russian stress marks (for speech and the phone).
pub fn strip_stress(s: &str) -> String {
    s.replace(ACUTE, "")
}

/// Characters in `text` that no font in `face` can render (for tests).
pub fn missing_glyphs(face: Face, text: &str) -> Vec<char> {
    let text = &expand(text);
    let p = pair(face);
    text.chars()
        .filter(|&c| c != ACUTE && c != ' ')
        .filter(|&c| p.advance(c) == 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::{LANGUAGES, SCRABBLE_COURSES};

    #[test]
    fn every_deck_string_is_renderable() {
        let mut bad = alloc::vec::Vec::new();
        for c in LANGUAGES.iter().chain(SCRABBLE_COURSES.iter()).flat_map(|l| l.deck.iter()) {
            for (face, s) in [
                (Face::Huge, c.headword),
                (Face::Large, c.headword),
                (Face::Medium, c.pl),
                (Face::Body, c.ru),
                (Face::Body, c.pl_ex),
                (Face::Small, c.note),
                (Face::Small, c.pos),
            ] {
                let m = missing_glyphs(face, s);
                if !m.is_empty() {
                    bad.push(alloc::format!("#{} {:?} in {:?}", c.rank, m, s));
                }
            }
        }
        assert!(bad.is_empty(), "missing glyphs:\n{}", bad.join("\n"));
    }

    #[test]
    fn stress_mark_adds_pixels_but_no_width() {
        assert_eq!(width(Face::Large, "говори\u{301}ть"), width(Face::Large, "говорить"));
        let mut a = DisplayBuffer::new();
        let mut b = DisplayBuffer::new();
        draw_line(&mut a, Face::Large, "говорить", Point::new(0, 0));
        draw_line(&mut b, Face::Large, "говори\u{301}ть", Point::new(0, 0));
        assert_ne!(a.as_bytes()[..], b.as_bytes()[..]);
    }

    #[test]
    fn wrap_respects_line_limit() {
        let mut fb = DisplayBuffer::new();
        let y = draw_wrapped(&mut fb, Face::Body, "раз два три четыре пять шесть семь восемь девять десять", Point::new(0, 0), 60, 2);
        assert_eq!(y, 2 * line_height(Face::Body));
    }

    #[test]
    fn lines_break_on_width_and_newlines() {
        assert!(lines(Face::Body, "", 100).is_empty());
        assert!(lines(Face::Body, "  \n ", 100).is_empty());
        assert_eq!(lines(Face::Body, "ab cd", 1000), ["ab cd"]);
        assert_eq!(lines(Face::Body, "ab cd", width(Face::Body, "ab")), ["ab", "cd"]);
        assert_eq!(lines(Face::Body, "a\n\nb\n\n", 1000), ["a", "", "b"]);
        let text = "Ćwiczenie z długimi słowami, które się zawijają na kilka linii";
        assert_eq!(wrapped_line_count(Face::Body, text, 80), wrap(Face::Body, text, 80).len());
    }
}
