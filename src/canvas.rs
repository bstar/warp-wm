//! Tiny software canvas. Everything the WM shows is rendered here and pushed
//! to the X server with PutImage, so the output is pixel-exact and does not
//! depend on server-side fonts or rendering extensions.

use crate::bdf::Font;

pub const WHITE: u32 = 0xFFFF_FFFF;
/// Warp 4's pale grey: dialogs, menus, buttons, window borders.
pub const GREY: u32 = 0xFFCC_CCCC;
/// The dark grey of shadows and of the selection.
pub const SHADOW: u32 = 0xFF80_8080;
pub const BLACK: u32 = 0xFF00_0000;

/// ARGB, premultiplied alpha, row-major.
#[derive(Clone)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Image {
    pub fn new(w: i32, h: i32, color: u32) -> Image {
        let (w, h) = (w.max(1), h.max(1));
        Image { w, h, px: vec![color; (w * h) as usize] }
    }

    pub fn set(&mut self, x: i32, y: i32, c: u32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            self.px[(y * self.w + x) as usize] = c;
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y0..y1 {
            let row = (yy * self.w) as usize;
            for xx in x0..x1 {
                self.px[row + xx as usize] = c;
            }
        }
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, c: u32) {
        self.fill(x, y, w, 1, c);
    }

    pub fn vline(&mut self, x: i32, y: i32, h: i32, c: u32) {
        self.fill(x, y, 1, h, c);
    }

    /// One-pixel bevel just inside the rectangle: `tl` on the top and left
    /// edges, `br` on the bottom and right.
    pub fn bevel(&mut self, x: i32, y: i32, w: i32, h: i32, tl: u32, br: u32) {
        self.hline(x, y + h - 1, w, br);
        self.vline(x + w - 1, y, h, br);
        self.hline(x, y, w - 1, tl);
        self.vline(x, y, h - 1, tl);
    }

    /// Source-over composite of a premultiplied image.
    pub fn blit(&mut self, src: &Image, dx: i32, dy: i32) {
        for sy in 0..src.h {
            let y = dy + sy;
            if y < 0 || y >= self.h {
                continue;
            }
            for sx in 0..src.w {
                let x = dx + sx;
                if x < 0 || x >= self.w {
                    continue;
                }
                let s = src.px[(sy * src.w + sx) as usize];
                let a = s >> 24;
                if a == 0 {
                    continue;
                }
                let i = (y * self.w + x) as usize;
                if a == 255 {
                    self.px[i] = s;
                    continue;
                }
                let d = self.px[i];
                let inv = 255 - a;
                let ch = |sh: u32| {
                    let sc = (s >> sh) & 0xFF;
                    let dc = (d >> sh) & 0xFF;
                    (sc + (dc * inv + 127) / 255).min(255) << sh
                };
                self.px[i] = 0xFF00_0000 | ch(16) | ch(8) | ch(0);
            }
        }
    }

    /// Draw text with its baseline at `y`. Returns the advance.
    pub fn text(&mut self, font: &Font, x: i32, y: i32, s: &str, c: u32) -> i32 {
        let mut pen = x;
        for ch in s.chars() {
            let g = font.glyph(ch);
            if let Some(colour) = &g.colour {
                for (i, &p) in colour.iter().enumerate() {
                    let (xx, yy) = (pen + g.xoff + i as i32 % g.w, y - g.yoff - g.h + i as i32 / g.w);
                    let a = p >> 24;
                    if a == 0 || xx < 0 || yy < 0 || xx >= self.w || yy >= self.h {
                        continue;
                    }
                    let under = &mut self.px[(yy * self.w + xx) as usize];
                    let mix = |s: u32| (((p >> s) & 255) * a + ((*under >> s) & 255) * (255 - a)) / 255;
                    *under = 0xFF00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0);
                }
            }
            if let Some(cover) = &g.cover {
                for (i, &a) in cover.iter().enumerate() {
                    let (xx, yy) = (pen + g.xoff + i as i32 % g.w, y - g.yoff - g.h + i as i32 / g.w);
                    if a == 0 || xx < 0 || yy < 0 || xx >= self.w || yy >= self.h {
                        continue;
                    }
                    let a = u32::from(a);
                    let under = &mut self.px[(yy * self.w + xx) as usize];
                    let mix = |s: u32| (((c >> s) & 255) * a + ((*under >> s) & 255) * (255 - a)) / 255;
                    *under = 0xFF00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0);
                }
            }
            for (row, bits) in g.rows.iter().enumerate() {
                let yy = y - g.yoff - g.h + row as i32;
                for col in 0..g.w {
                    if bits & (1u32 << (31 - col)) != 0 {
                        self.set(pen + g.xoff + col, yy, c);
                    }
                }
            }
            pen += g.advance;
        }
        pen - x
    }

    /// Nearest-neighbour/box scale, used for client-supplied icons only.
    pub fn scaled(&self, w: i32, h: i32) -> Image {
        let mut out = Image::new(w, h, 0);
        for y in 0..h {
            let y0 = y * self.h / h;
            let y1 = (((y + 1) * self.h + h - 1) / h).max(y0 + 1).min(self.h);
            for x in 0..w {
                let x0 = x * self.w / w;
                let x1 = (((x + 1) * self.w + w - 1) / w).max(x0 + 1).min(self.w);
                let mut acc = [0u32; 4];
                let mut n = 0;
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let p = self.px[(sy * self.w + sx) as usize];
                        for (k, a) in acc.iter_mut().enumerate() {
                            *a += (p >> (k * 8)) & 0xFF;
                        }
                        n += 1;
                    }
                }
                let mut p = 0u32;
                for (k, a) in acc.iter().enumerate() {
                    p |= (a / n) << (k * 8);
                }
                out.px[(y * w + x) as usize] = p;
            }
        }
        out
    }

    /// Bytes in server order for a 32 bpp, LSB-first ZPixmap.
    pub fn bgrx(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            v.extend_from_slice(&p.to_le_bytes());
        }
        v
    }
}
