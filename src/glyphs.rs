//! Glyphs for what the system fonts of OS/2 lack: other scripts, symbols and emoji,
//! drawn from the system's fonts as fontconfig finds them. Outlines are
//! rendered unantialiased to sit with the bitmap text; emoji keep their
//! colours, scaled down from the font's pictures.

use crate::bdf::Glyph;
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use ttf_parser::{Face, OutlineBuilder, RasterImageFormat};

/// The em of the outlines and the height of the emoji, in pixels.
const EM: f32 = 12.0;
const EMOJI: i32 = 14;

#[derive(Default)]
struct Cache {
    glyphs: HashMap<char, Option<&'static Glyph>>,
    faces: HashMap<(String, u32), Option<&'static Face<'static>>>,
}

/// The glyph for `c` from a system font, if one has it.
pub fn glyph(c: char) -> Option<&'static Glyph> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    if let Some(g) = cache.glyphs.get(&c) {
        return *g;
    }
    let g = find(&mut cache, c).map(|g| &*Box::leak(Box::new(g)));
    cache.glyphs.insert(c, g);
    g
}

fn find(cache: &mut Cache, c: char) -> Option<Glyph> {
    let out = Command::new("fc-match").arg("--format=%{file}\n%{index}").arg(format!(":charset={:x}", c as u32)).output().ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let (file, index) = out.split_once('\n')?;
    let index = index.trim().parse::<u32>().unwrap_or(0) & 0xFFFF;
    let face = *cache.faces.entry((file.to_string(), index)).or_insert_with(|| {
        let data: &'static [u8] = Box::leak(std::fs::read(file).ok()?.into_boxed_slice());
        Some(&*Box::leak(Box::new(Face::parse(data, index).ok()?)))
    });
    let face = face?;
    let id = face.glyph_index(c)?;
    if let Some(picture) = face.glyph_raster_image(id, u16::MAX).filter(|p| p.format == RasterImageFormat::PNG) {
        return emoji(picture.data);
    }
    draw(face, id, EM, false)
}

/// Glyph `id` of `face` at an em of `em` pixels: antialiased when `smooth`,
/// else as a bitmap.
pub fn draw(face: &Face, id: ttf_parser::GlyphId, em: f32, smooth: bool) -> Option<Glyph> {
    let scale = em / face.units_per_em() as f32;
    let advance = (face.glyph_hor_advance(id)? as f32 * scale).round() as i32;
    let mut pen = Pen { scale, at: (0.0, 0.0), start: (0.0, 0.0), lines: Vec::new() };
    let Some(bounds) = face.outline_glyph(id, &mut pen) else {
        // A space of some kind.
        return Some(Glyph { w: 0, h: 0, xoff: 0, yoff: 0, advance, rows: Vec::new(), colour: None, cover: None });
    };
    let x0 = (bounds.x_min as f32 * scale).floor() as i32;
    let y0 = (bounds.y_min as f32 * scale).floor() as i32;
    let most = if smooth { 96 } else { 32 };
    let w = ((bounds.x_max as f32 * scale).ceil() as i32 - x0).clamp(1, most);
    let h = ((bounds.y_max as f32 * scale).ceil() as i32 - y0).clamp(1, most);
    // Sixteen samples to a pixel, on where enough of them are inside.
    let mut cover = vec![0u8; (w * h) as usize];
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for sy in 0..h * 4 {
        let y = y0 as f32 + (sy as f32 + 0.5) / 4.0;
        crossings.clear();
        for &((ax, ay), (bx, by)) in &pen.lines {
            if (ay <= y) != (by <= y) {
                crossings.push((ax + (y - ay) * (bx - ax) / (by - ay), if by > ay { 1 } else { -1 }));
            }
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut winding = 0;
        for pair in crossings.windows(2) {
            winding += pair[0].1;
            if winding == 0 {
                continue;
            }
            let from = (((pair[0].0 - x0 as f32) * 4.0 - 0.5).ceil() as i32).max(0);
            let to = (((pair[1].0 - x0 as f32) * 4.0 - 0.5).ceil() as i32).min(w * 4);
            for sx in from..to {
                cover[((h - 1 - sy / 4) * w + sx / 4) as usize] += 1;
            }
        }
    }
    if smooth {
        let cover = cover.iter().map(|&n| (u32::from(n) * 255 / 16) as u8).collect();
        return Some(Glyph { w, h, xoff: x0, yoff: y0, advance, rows: Vec::new(), colour: None, cover: Some(cover) });
    }
    let rows = cover.chunks(w as usize).map(|row| row.iter().enumerate().fold(0u32, |bits, (x, &n)| bits | u32::from(n >= 6) << (31 - x))).collect();
    Some(Glyph { w, h, xoff: x0, yoff: y0, advance: advance.max(w + x0), rows, colour: None, cover: None })
}

/// The outline as straight lines, in pixels, y upwards.
struct Pen {
    scale: f32,
    at: (f32, f32),
    start: (f32, f32),
    lines: Vec<((f32, f32), (f32, f32))>,
}

impl Pen {
    fn to(&mut self, p: (f32, f32)) {
        self.lines.push((self.at, p));
        self.at = p;
    }
    fn curve(&mut self, c1: (f32, f32), c2: (f32, f32), p: (f32, f32)) {
        let a = self.at;
        for i in 1..=6 {
            let t = i as f32 / 6.0;
            let u = 1.0 - t;
            let f = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
            self.to((f(a.0, c1.0, c2.0, p.0), f(a.1, c1.1, c2.1, p.1)));
        }
    }
}

impl OutlineBuilder for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = (x * self.scale, y * self.scale);
        self.start = self.at;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.to((x * self.scale, y * self.scale));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (a, c, p) = (self.at, (x1 * self.scale, y1 * self.scale), (x * self.scale, y * self.scale));
        let third = |a: f32, c: f32| a + (c - a) * 2.0 / 3.0;
        self.curve((third(a.0, c.0), third(a.1, c.1)), (third(p.0, c.0), third(p.1, c.1)), p);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let s = self.scale;
        self.curve((x1 * s, y1 * s), (x2 * s, y2 * s), (x * s, y * s));
    }
    fn close(&mut self) {
        self.to(self.start);
    }
}

/// An emoji's picture, scaled down to the height of a line of text.
fn emoji(data: &[u8]) -> Option<Glyph> {
    let mut decoder = png::Decoder::new(data);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let n = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };
    let (sw, sh) = (info.width as i32, info.height as i32);
    let at = |x: i32, y: i32| {
        let p = &buf[y as usize * info.line_size + x as usize * n..];
        match n {
            4 => [p[0], p[1], p[2], p[3]],
            3 => [p[0], p[1], p[2], 255],
            2 => [p[0], p[0], p[0], p[1]],
            _ => [p[0], p[0], p[0], 255],
        }
    };
    let (w, h) = ((sw * EMOJI / sh.max(1)).clamp(1, 32), EMOJI);
    let mut colour = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            // The mean of the pixels this one covers, weighted by how
            // opaque each is.
            let (mut sum, mut alpha, mut count) = ([0u32; 3], 0u32, 0u32);
            for yy in y * sh / h..((y + 1) * sh / h).max(y * sh / h + 1).min(sh) {
                for xx in x * sw / w..((x + 1) * sw / w).max(x * sw / w + 1).min(sw) {
                    let p = at(xx, yy);
                    for k in 0..3 {
                        sum[k] += p[k] as u32 * p[3] as u32;
                    }
                    alpha += p[3] as u32;
                    count += 1;
                }
            }
            let c = |k: usize| if alpha == 0 { 0 } else { sum[k] / alpha };
            colour.push((alpha / count.max(1)) << 24 | c(0) << 16 | c(1) << 8 | c(2));
        }
    }
    Some(Glyph { w, h, xoff: 1, yoff: -3, advance: w + 2, rows: Vec::new(), colour: Some(colour), cover: None })
}
