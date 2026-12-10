//! Bitmap fonts, so text is unantialiased, as on an OS/2 display.
//!
//! Two sources: the original WarpSans screen fonts, when `warpwm import` has
//! written them out as BDF, and otherwise the Adobe Helvetica 75dpi BDF
//! bitmaps built in (see fonts/COPYING).

use std::collections::HashMap;

pub struct Glyph {
    pub w: i32,
    pub h: i32,
    pub xoff: i32,
    pub yoff: i32,
    pub advance: i32,
    /// One entry per row, leftmost pixel in bit 31.
    pub rows: Vec<u32>,
    /// Instead of rows, for an emoji: its pixels, ARGB.
    pub colour: Option<Vec<u32>>,
}

pub struct Font {
    glyphs: HashMap<u32, Glyph>,
    /// Pixels above and below the baseline.
    pub ascent: i32,
    pub descent: i32,
}

impl Font {
    /// The original OS/2 font `face` at `size` points, if `warpwm import`
    /// has written it out; otherwise the built-in `fallback` (BDF source).
    pub fn load(face: &str, size: i32, fallback: &str) -> Font {
        let path = crate::config::data_dir().join("fonts").join(format!("{face}-{size}.bdf"));
        match std::fs::read_to_string(path) {
            Ok(src) if src.contains("STARTCHAR") => Font::parse(&src),
            _ => Font::parse(fallback),
        }
    }

    pub fn parse(src: &str) -> Font {
        let mut glyphs = HashMap::new();
        let mut enc: i64 = -1;
        let mut adv = 0;
        let mut bbx = (0, 0, 0, 0);
        let mut rows: Vec<u32> = Vec::new();
        let mut in_bitmap = false;
        let (mut ascent, mut descent) = (0, 0);
        for line in src.lines() {
            let mut it = line.split_ascii_whitespace();
            let Some(key) = it.next() else { continue };
            let mut num = || it.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) as i32;
            match key {
                "ENCODING" => enc = num() as i64,
                "FONT_ASCENT" => ascent = num(),
                "FONT_DESCENT" => descent = num(),
                "DWIDTH" => adv = num(),
                "BBX" => bbx = (num(), num(), num(), num()),
                "BITMAP" => {
                    in_bitmap = true;
                    rows.clear();
                }
                "ENDCHAR" => {
                    in_bitmap = false;
                    if enc >= 0 {
                        glyphs.insert(
                            enc as u32,
                            Glyph {
                                w: bbx.0,
                                h: bbx.1,
                                xoff: bbx.2,
                                yoff: bbx.3,
                                advance: adv,
                                rows: std::mem::take(&mut rows),
                                colour: None,
                            },
                        );
                    }
                }
                hex if in_bitmap => {
                    let mut v = u32::from_str_radix(hex, 16).unwrap_or(0);
                    v <<= 32 - (hex.len() as u32 * 4).min(32);
                    rows.push(v);
                }
                _ => {}
            }
        }
        if ascent == 0 {
            // No metrics given: take them from the glyphs.
            ascent = glyphs.values().map(|g| g.yoff + g.h).max().unwrap_or(10);
            descent = glyphs.values().map(|g| -g.yoff).max().unwrap_or(3).max(0);
        }
        Font { glyphs, ascent, descent }
    }

    /// Height of a line of text.
    pub fn height(&self) -> i32 {
        self.ascent + self.descent
    }

    pub fn glyph(&self, c: char) -> &Glyph {
        self.glyphs
            .get(&(c as u32))
            .or_else(|| if (c as u32) < 0x100 { None } else { crate::glyphs::glyph(c) })
            .or_else(|| self.glyphs.get(&('?' as u32)))
            .or_else(|| self.glyphs.get(&(' ' as u32)))
            .expect("font has no fallback glyph")
    }

    pub fn width(&self, s: &str) -> i32 {
        s.chars().map(|c| self.glyph(c).advance).sum()
    }

    /// Shorten `s` to fit `max` pixels, ending in "...".
    pub fn fit(&self, s: &str, max: i32) -> String {
        if self.width(s) <= max {
            return s.to_string();
        }
        let dots = self.width("...");
        let mut out = String::new();
        let mut w = 0;
        for c in s.chars() {
            let a = self.glyph(c).advance;
            if w + a + dots > max {
                break;
            }
            w += a;
            out.push(c);
        }
        out.push_str("...");
        out
    }
}
