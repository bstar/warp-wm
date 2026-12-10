//! OS/2 icons, pointers and bitmaps, as files or as RT_POINTER / RT_BITMAP
//! resources, decoded to RGBA.
//!
//! A resource is one image or a bitmap array ("BA") of variants for
//! different displays. An image starts with a 14-byte file header tagged BM
//! (bitmap), IC / PT (monochrome icon / pointer) or CI / CP (colour icon /
//! pointer), then an info header of 12 bytes (OS/2 1.x, 3-byte palette
//! entries) or more (OS/2 2.x, 4-byte entries). Pixel rows run bottom-up.
//! Icons carry a 1-bit bitmap of double height: in file order an XOR mask,
//! then an AND mask. Colour icons follow that with the colour bitmap.
//!
//! The data is untrusted: sizes are capped and every read is checked.

/// What a pixel that inverts the screen (AND and XOR both set) becomes.
pub const INVERT: [u8; 4] = [0, 0, 0, 128];

const MAX_SIDE: usize = 16384;
const MAX_PIXELS: usize = 40 << 20;

type R<T> = Result<T, &'static str>;

pub struct Image {
    /// BM, IC, PT, CI or CP.
    pub kind: [u8; 2],
    pub w: usize,
    pub h: usize,
    pub bpp: u32,
    /// The display the variant was drawn for; (0, 0) for any.
    #[allow(dead_code)]
    pub display: (u16, u16),
    /// Straight alpha, rows top-down.
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn is_bitmap(&self) -> bool {
        &self.kind == b"BM"
    }

    /// The pixels without their alpha.
    pub fn rgb(&self) -> Vec<u8> {
        self.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect()
    }
}

fn u16le(d: &[u8], off: usize) -> R<usize> {
    d.get(off..off + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).ok_or("truncated image")
}

fn u32le(d: &[u8], off: usize) -> R<usize> {
    d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).ok_or("truncated image")
}

/// One file header, info header and palette; the pixels are at `offbits`
/// from the start of the resource.
struct Dib<'a> {
    data: &'a [u8],
    offbits: usize,
    w: usize,
    h: usize,
    bpp: usize,
    compression: usize,
    palette: Vec<[u8; 3]>,
    /// Where the next header, if any, starts.
    end: usize,
}

impl<'a> Dib<'a> {
    fn parse(data: &'a [u8], pos: usize) -> R<Dib<'a>> {
        let is_bm = data.get(pos..pos + 2) == Some(b"BM");
        let offbits = u32le(data, pos + 10)?;
        let p = pos + 14;
        let cbfix = u32le(data, p)?;
        let (w, h, planes, mut bpp, compression, clr_used, entry);
        if cbfix == 12 {
            w = u16le(data, p + 4)?;
            h = u16le(data, p + 6)?;
            planes = u16le(data, p + 8)?;
            bpp = u16le(data, p + 10)?;
            compression = 0;
            clr_used = 0;
            entry = 3;
        } else if (16..=64).contains(&cbfix) {
            // Fields past the end of a short header are zero.
            let mut hdr = [0u8; 64];
            let have = data.get(p..p + cbfix).ok_or("truncated image")?;
            hdr[..cbfix].copy_from_slice(have);
            w = u32le(&hdr, 4)?;
            h = u32le(&hdr, 8)?;
            planes = u16le(&hdr, 12)?;
            bpp = u16le(&hdr, 14)?;
            compression = u32le(&hdr, 16)?;
            clr_used = u32le(&hdr, 32)?;
            entry = 4;
        } else {
            return Err("unknown bitmap header");
        }
        if planes > 1 {
            bpp *= planes;
        }
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || w * h > MAX_PIXELS {
            return Err("implausible bitmap size");
        }
        if !matches!(bpp, 1 | 4 | 8 | 24) {
            return Err("unsupported bitmap depth");
        }
        let ncol = if bpp <= 8 {
            if clr_used != 0 {
                clr_used.min(256)
            } else {
                1 << bpp
            }
        } else {
            0
        };
        let q = p + cbfix;
        let mut palette = Vec::with_capacity(ncol);
        for i in 0..ncol {
            let at = q + i * entry;
            // A palette may be cut short by the pixels or the end of the data.
            if is_bm && offbits != 0 && at >= offbits {
                break;
            }
            let Some(e) = data.get(at..at + 3) else { break };
            palette.push([e[2], e[1], e[0]]);
        }
        Ok(Dib { data, offbits, w, h, bpp, compression, palette, end: q + ncol * entry })
    }

    /// Rows top-down: palette indices, or 0xRRGGBB at 24 bits.
    fn pixels(&self) -> R<Vec<u32>> {
        let (w, h, bpp) = (self.w, self.h, self.bpp);
        let src = self.data.get(self.offbits..).unwrap_or(&[]);
        let mut bottom_up = vec![0u32; w * h];
        match self.compression {
            0 => {
                let stride = (w * bpp + 31) / 32 * 4;
                for y in 0..h {
                    let row = src.get(y * stride..).unwrap_or(&[]);
                    let b = |i: usize| row.get(i).copied().unwrap_or(0) as u32;
                    let out = &mut bottom_up[y * w..(y + 1) * w];
                    for (x, px) in out.iter_mut().enumerate() {
                        *px = match bpp {
                            1 => (b(x >> 3) >> (7 - (x & 7))) & 1,
                            4 => (b(x >> 1) >> if x & 1 != 0 { 0 } else { 4 }) & 15,
                            8 => b(x),
                            _ => b(x * 3 + 2) << 16 | b(x * 3 + 1) << 8 | b(x * 3),
                        };
                    }
                }
            }
            1 if bpp == 8 => rle(src, w, h, 8, &mut bottom_up),
            2 if bpp == 4 => rle(src, w, h, 4, &mut bottom_up),
            4 if bpp == 24 => rle(src, w, h, 24, &mut bottom_up),
            _ => return Err("unsupported bitmap compression"),
        }
        let mut rows = Vec::with_capacity(w * h);
        for y in (0..h).rev() {
            rows.extend_from_slice(&bottom_up[y * w..(y + 1) * w]);
        }
        Ok(rows)
    }

    fn colour(&self, v: u32) -> [u8; 3] {
        if self.bpp == 24 {
            [(v >> 16) as u8, (v >> 8) as u8, v as u8]
        } else {
            self.palette.get(v as usize).copied().unwrap_or([0, 0, 0])
        }
    }
}

/// Run-length decoding of 4-, 8- and 24-bit bitmaps (RLE4, RLE8, RLE24) into
/// bottom-up rows. None of the Warp 4 CD's bitmaps are compressed, so this
/// follows the format's description and is not tested against real files.
fn rle(src: &[u8], w: usize, h: usize, bpp: usize, out: &mut [u32]) {
    let b = |i: usize| src.get(i).copied().unwrap_or(0) as u32;
    let unit = if bpp == 24 { 3 } else { 1 };
    let value = |at: usize, k: usize| match bpp {
        4 => (b(at + k / 2) >> if k & 1 != 0 { 0 } else { 4 }) & 15,
        8 => b(at + k),
        _ => b(at + k * 3 + 2) << 16 | b(at + k * 3 + 1) << 8 | b(at + k * 3),
    };
    let (mut x, mut y, mut p) = (0usize, 0usize, 0usize);
    while p + 1 < src.len() && y < h {
        let count = b(p) as usize;
        if count != 0 {
            // A run: the value follows (at 4 bits, two alternating nibbles).
            for k in 0..count {
                if x < w {
                    out[y * w + x] = if bpp == 4 { value(p + 1, k & 1) } else { value(p + 1, 0) };
                }
                x += 1;
            }
            p += 1 + unit;
            continue;
        }
        let v = b(p + 1) as usize;
        p += 2;
        match v {
            0 => {
                x = 0;
                y += 1;
            }
            1 => break,
            2 => {
                x += b(p) as usize;
                y += b(p + 1) as usize;
                p += 2;
            }
            _ => {
                // Literal pixels, padded to a 16-bit boundary.
                for k in 0..v {
                    if x < w && y < h {
                        out[y * w + x] = value(p, k);
                    }
                    x += 1;
                }
                let bytes = if bpp == 4 { (v + 1) / 2 } else { v * unit };
                p += bytes + (bytes & 1);
            }
        }
    }
}

fn decode_at(data: &[u8], pos: usize, display: (u16, u16)) -> R<Image> {
    let kind: [u8; 2] = data.get(pos..pos + 2).ok_or("truncated image")?.try_into().unwrap_or([0, 0]);
    let d1 = Dib::parse(data, pos)?;
    match &kind {
        b"BM" => {
            let mut rgba = Vec::with_capacity(d1.w * d1.h * 4);
            for v in d1.pixels()? {
                rgba.extend_from_slice(&d1.colour(v));
                rgba.push(255);
            }
            Ok(Image { kind, w: d1.w, h: d1.h, bpp: d1.bpp as u32, display, rgba })
        }
        b"IC" | b"PT" => {
            // Bottom-up storage puts the AND mask on top once flipped.
            if d1.bpp != 1 || d1.h < 2 {
                return Err("bad icon mask");
            }
            let (w, h) = (d1.w, d1.h / 2);
            let px = d1.pixels()?;
            let mut pal = d1.palette.clone();
            pal.extend_from_slice(&[[0, 0, 0], [255, 255, 255]]);
            let mut rgba = Vec::with_capacity(w * h * 4);
            for i in 0..w * h {
                let (and, xor) = (px[i], px[h * w + i]);
                if and != 0 {
                    rgba.extend_from_slice(if xor != 0 { &INVERT } else { &[0, 0, 0, 0] });
                } else {
                    rgba.extend_from_slice(&pal[xor as usize]);
                    rgba.push(255);
                }
            }
            Ok(Image { kind, w, h, bpp: 1, display, rgba })
        }
        b"CI" | b"CP" => {
            let d2 = Dib::parse(data, d1.end)?;
            if d1.bpp != 1 || d1.h < 2 {
                return Err("bad icon mask");
            }
            let (w, h) = (d2.w, d2.h);
            let (mw, mh) = (d1.w, d1.h / 2);
            let mask = d1.pixels()?;
            let colour = d2.pixels()?;
            let mut rgba = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                // The mask is normally the size of the colour bitmap.
                let my = if mh != h { y * mh / h } else { y };
                for x in 0..w {
                    let mx = if mw != w { x * mw / w } else { x };
                    let (and, xor) = (mask[my * mw + mx], mask[(mh + my) * mw + mx]);
                    if and != 0 {
                        rgba.extend_from_slice(if xor != 0 { &INVERT } else { &[0, 0, 0, 0] });
                    } else {
                        rgba.extend_from_slice(&d2.colour(colour[y * w + x]));
                        rgba.push(255);
                    }
                }
            }
            Ok(Image { kind, w, h, bpp: d2.bpp as u32, display, rgba })
        }
        _ => Err("not an OS/2 image"),
    }
}

/// Every variant of an icon, pointer or bitmap that can be decoded.
pub fn decode_all(data: &[u8]) -> Vec<Image> {
    let mut out = Vec::new();
    if data.get(..2) == Some(b"BA") {
        let mut pos = 0;
        for _ in 0..64 {
            let (Ok(next), Ok(cx), Ok(cy)) = (u32le(data, pos + 6), u16le(data, pos + 10), u16le(data, pos + 12))
            else {
                break;
            };
            if let Ok(img) = decode_at(data, pos + 14, (cx as u16, cy as u16)) {
                out.push(img);
            }
            if next == 0 || next <= pos || next >= data.len() {
                break;
            }
            pos = next;
        }
    } else if let Ok(img) = decode_at(data, 0, (0, 0)) {
        out.push(img);
    }
    out
}

/// The deepest variant of exactly this size.
pub fn pick(images: &[Image], w: usize, h: usize) -> Option<&Image> {
    let mut best: Option<&Image> = None;
    for i in images.iter().filter(|i| i.w == w && i.h == h) {
        if best.map_or(true, |b| i.bpp > b.bpp) {
            best = Some(i);
        }
    }
    best
}

/// The largest variant, and of those the deepest.
pub fn pick_largest(images: &[Image]) -> Option<&Image> {
    let mut best: Option<&Image> = None;
    for i in images {
        if best.map_or(true, |b| (i.w * i.h, i.bpp) > (b.w * b.h, b.bpp)) {
            best = Some(i);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_header(kind: &[u8; 2], offbits: u32) -> Vec<u8> {
        let mut v = kind.to_vec();
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&offbits.to_le_bytes());
        v
    }

    fn info12(w: u16, h: u16, bpp: u16) -> Vec<u8> {
        let mut v = 12u32.to_le_bytes().to_vec();
        for f in [w, h, 1, bpp] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v
    }

    /// A 2x2 4-bit bitmap: red, green on top; blue, white below.
    fn bitmap(old_header: bool) -> Vec<u8> {
        let entry = if old_header { 3 } else { 4 };
        let hdr = if old_header { 12 } else { 40 };
        let offbits = 14 + hdr + 16 * entry;
        let mut v = file_header(b"BM", offbits as u32);
        if old_header {
            v.extend_from_slice(&info12(2, 2, 4));
        } else {
            v.extend_from_slice(&40u32.to_le_bytes());
            v.extend_from_slice(&2u32.to_le_bytes());
            v.extend_from_slice(&2u32.to_le_bytes());
            v.extend_from_slice(&1u16.to_le_bytes());
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&[0; 24]);
        }
        let colours: [[u8; 3]; 4] = [[0, 0, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255]];
        for i in 0..16 {
            // Stored blue, green, red.
            v.extend_from_slice(&colours[i % 4]);
            if !old_header {
                v.push(0);
            }
        }
        assert_eq!(v.len(), offbits);
        // Bottom row first; each row padded to four bytes.
        v.extend_from_slice(&[0x23, 0, 0, 0]);
        v.extend_from_slice(&[0x01, 0, 0, 0]);
        v
    }

    #[test]
    fn bitmap_headers_of_both_kinds() {
        for old in [true, false] {
            let imgs = decode_all(&bitmap(old));
            assert_eq!(imgs.len(), 1);
            let i = &imgs[0];
            assert_eq!((i.w, i.h, i.bpp), (2, 2, 4));
            assert!(i.is_bitmap());
            #[rustfmt::skip]
            assert_eq!(i.rgba, [255, 0, 0, 255,  0, 255, 0, 255,
                                0, 0, 255, 255,  255, 255, 255, 255]);
            assert_eq!(i.rgb().len(), 12);
        }
    }

    #[test]
    fn mono_pointer_masks() {
        // 8x1 pointer: a 1-bit bitmap 8x2. File order: XOR row, then AND row.
        let offbits = 14 + 12 + 6;
        let mut v = file_header(b"PT", offbits);
        v.extend_from_slice(&info12(8, 2, 1));
        v.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        v.extend_from_slice(&[0b0101_0000, 0, 0, 0]); // XOR
        v.extend_from_slice(&[0b0011_0000, 0, 0, 0]); // AND
        let imgs = decode_all(&v);
        assert_eq!(imgs.len(), 1);
        let px: Vec<&[u8]> = imgs[0].rgba.chunks(4).collect();
        assert_eq!((imgs[0].w, imgs[0].h), (8, 1));
        assert_eq!(px[0], [0, 0, 0, 255]); // black
        assert_eq!(px[1], [255, 255, 255, 255]); // white
        assert_eq!(px[2], [0, 0, 0, 0]); // transparent
        assert_eq!(px[3], INVERT); // inverts the screen
    }

    #[test]
    fn arrays_and_variant_choice() {
        let one = bitmap(true);
        let mut v = Vec::new();
        for (k, display) in [(0u16, 0u16), (1024, 768)].iter().enumerate() {
            let start = v.len();
            let next = if k == 0 { 14 + one.len() } else { 0 };
            v.extend_from_slice(b"BA");
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&(next as u32).to_le_bytes());
            v.extend_from_slice(&display.0.to_le_bytes());
            v.extend_from_slice(&display.1.to_le_bytes());
            let mut img = one.clone();
            // Pixel offsets count from the start of the array.
            let off = u32::from_le_bytes(img[10..14].try_into().unwrap()) + (start + 14) as u32;
            img[10..14].copy_from_slice(&off.to_le_bytes());
            v.extend_from_slice(&img);
        }
        let imgs = decode_all(&v);
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[1].display, (1024, 768));
        assert!(pick(&imgs, 2, 2).is_some());
        assert!(pick(&imgs, 40, 40).is_none());
        assert_eq!(pick_largest(&imgs).map(|i| i.w), Some(2));
    }

    #[test]
    fn rle8_runs_and_literals() {
        let mut out = vec![0u32; 8];
        // Row 0: three 7s, end of line. Row 1: literals 1 2 3 (padded), end.
        rle(&[3, 7, 0, 0, 0, 3, 1, 2, 3, 0, 0, 1], 4, 2, 8, &mut out);
        assert_eq!(out, [7, 7, 7, 0, 1, 2, 3, 0]);
    }

    #[test]
    fn malformed_images_are_skipped() {
        assert!(decode_all(b"").is_empty());
        assert!(decode_all(b"BM").is_empty());
        assert!(decode_all(b"BA\0\0\0\0\xff\xff\xff\xff\0\0\0\0").is_empty());
        let mut huge = file_header(b"BM", 26);
        huge.extend_from_slice(&info12(65535, 65535, 24));
        assert!(decode_all(&huge).is_empty());
        // Pixels missing altogether: decoded as zeros, not a panic.
        let mut cut = bitmap(true);
        cut.truncate(40);
        let _ = decode_all(&cut);
    }
}
