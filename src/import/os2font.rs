//! OS/2 bitmap font resources ("OS/2 FONT"), and their conversion to BDF.
//!
//! A resource is a chain of blocks, each opening with a 32-bit identifier
//! and size: the signature (0xFFFFFFFE), the metrics (1, FOCAMETRICS), the
//! font definition (2), then optional kerning and PANOSE blocks. The font
//! definition header is followed by one record per glyph (offset and width,
//! or offset and A/B/C widths) and the glyph images. An image is stored as
//! columns eight pixels wide, each column running top to bottom, one byte
//! per row.
//!
//! The system fonts hold the 1106 glyphs of the Universal Glyph List, whose
//! first 256 are laid out as code page 850.
//!
//! The data is untrusted: every read is checked.

use std::fmt::Write;

type R<T> = Result<T, &'static str>;

const SHORT: &str = "truncated font";

/// Code page 850, codes 0x80 to 0xFF, as Unicode.
#[rustfmt::skip]
const CP850_HIGH: [u16; 128] = [
    199, 252, 233, 226, 228, 224, 229, 231, 234, 235, 232, 239, 238, 236, 196, 197, 201, 230, 198, 244,
    246, 242, 251, 249, 255, 214, 220, 248, 163, 216, 215, 402, 225, 237, 243, 250, 241, 209, 170, 186,
    191, 174, 172, 189, 188, 161, 171, 187, 9617, 9618, 9619, 9474, 9508, 193, 194, 192, 169, 9571, 9553, 9559,
    9565, 162, 165, 9488, 9492, 9524, 9516, 9500, 9472, 9532, 227, 195, 9562, 9556, 9577, 9574, 9568, 9552, 9580, 164,
    240, 208, 202, 203, 200, 305, 205, 206, 207, 9496, 9484, 9608, 9604, 166, 204, 9600, 211, 223, 212, 210,
    245, 213, 181, 254, 222, 218, 219, 217, 253, 221, 175, 180, 173, 177, 8215, 190, 182, 167, 247, 184,
    176, 168, 183, 185, 179, 178, 9632, 160,
];

/// The Unicode code point of a code page 850 character.
pub fn cp850_to_unicode(code: u8) -> u32 {
    match code {
        0x7F => 0x2302,
        0..=0x7E => code as u32,
        _ => CP850_HIGH[(code - 0x80) as usize] as u32,
    }
}

pub struct Glyph {
    /// Space before the image, its width, and the space after (A, B, C).
    pub a: i32,
    pub w: usize,
    pub c: i32,
    /// One entry per row of the cell; bit `w - 1` is the leftmost pixel.
    pub rows: Vec<u64>,
}

pub struct Font<'a> {
    data: &'a [u8],
    pub family: String,
    #[allow(dead_code)]
    pub face: String,
    /// In tenths of a point.
    pub point_size: i32,
    pub xres: i32,
    pub yres: i32,
    pub weight: i32,
    pub ave_width: i32,
    pub first: u32,
    pub count: u32,
    /// Height of the character cell, and the rows of it above the baseline.
    pub height: usize,
    pub baseline: i32,
    cell_size: usize,
    chardefs: usize,
}

fn u16le(d: &[u8], off: usize) -> R<u16> {
    d.get(off..off + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or(SHORT)
}

fn u32le(d: &[u8], off: usize) -> R<u32> {
    d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).ok_or(SHORT)
}

fn name(d: &[u8], off: usize) -> R<String> {
    let raw = d.get(off..off + 32).ok_or(SHORT)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(32);
    Ok(raw[..end].iter().filter_map(|&b| char::from_u32(cp850_to_unicode(b))).collect())
}

pub fn is_font(data: &[u8]) -> bool {
    data.len() > 17 && data[..4] == [0xFE, 0xFF, 0xFF, 0xFF] && &data[8..17] == b"OS/2 FONT"
}

impl<'a> Font<'a> {
    pub fn parse(data: &'a [u8]) -> R<Font<'a>> {
        if !is_font(data) {
            return Err("not an OS/2 font");
        }
        let p = u32le(data, 4)? as usize;
        if u32le(data, p)? != 1 {
            return Err("font metrics missing");
        }
        let msize = u32le(data, p + 4)? as usize;
        // The metrics proper: 16-bit fields from offset 72 of the block.
        let m = |i: usize| u16le(data, p + 72 + i * 2);
        let d = p.checked_add(msize).ok_or(SHORT)?;
        if u32le(data, d)? != 2 {
            return Err("font definition missing");
        }
        let cell_size = u16le(data, d + 12)? as usize;
        let height = u16le(data, d + 16)? as usize;
        let baseline = u16le(data, d + 26)? as i16 as i32;
        if cell_size != 6 && cell_size != 10 {
            return Err("unsupported glyph record");
        }
        if height == 0 || height > 256 {
            return Err("implausible font height");
        }
        Ok(Font {
            data,
            family: name(data, p + 8)?,
            face: name(data, p + 40)?,
            weight: m(17)? as i32,
            ave_width: m(10)? as i16 as i32,
            xres: m(19)? as i32,
            yres: m(20)? as i32,
            first: m(21)? as u32,
            // The last character is counted from the first.
            count: m(22)? as u32 + 1,
            point_size: m(25)? as i32,
            height,
            baseline,
            cell_size,
            chardefs: d + 28,
        })
    }

    /// The glyph of a character code, or None if the font has none or its
    /// data is out of bounds.
    pub fn glyph(&self, code: u32) -> Option<Glyph> {
        let i = code.checked_sub(self.first)?;
        if i >= self.count {
            return None;
        }
        let e = self.chardefs + i as usize * self.cell_size;
        let off = u32le(self.data, e).ok()? as usize;
        let (a, w, c) = if self.cell_size == 10 {
            (
                u16le(self.data, e + 4).ok()? as i16 as i32,
                u16le(self.data, e + 6).ok()? as usize,
                u16le(self.data, e + 8).ok()? as i16 as i32,
            )
        } else {
            (0, u16le(self.data, e + 4).ok()? as usize, 0)
        };
        if w > 64 {
            return None;
        }
        let h = self.height;
        let columns = (w + 7) / 8;
        let image = self.data.get(off..off.checked_add(columns * h)?)?;
        let mut rows = vec![0u64; h];
        for col in 0..columns {
            for (y, row) in rows.iter_mut().enumerate() {
                *row = (*row << 8) | image[col * h + y] as u64;
            }
        }
        let shift = columns * 8 - w;
        rows.iter_mut().for_each(|r| *r >>= shift);
        Some(Glyph { a, w, c, rows })
    }

    /// The font as BDF, with the characters of code page 850 from 0x20 up
    /// under their Unicode code points. Each glyph keeps the full height of
    /// the cell, so its box sits `descent` below the baseline.
    pub fn to_bdf(&self) -> String {
        let ascent = self.baseline.clamp(0, self.height as i32);
        let descent = self.height as i32 - ascent;
        let points = if self.point_size > 0 { self.point_size } else { 90 };
        let yres = if self.yres > 0 { self.yres } else { 96 };
        let xres = if self.xres > 0 { self.xres } else { yres };
        let glyphs: Vec<(u32, Glyph)> = (0x20..=0xFFu8)
            .filter_map(|code| Some((cp850_to_unicode(code), self.glyph(code as u32)?)))
            .filter(|(_, g)| g.w > 0 && g.w <= 32)
            .collect();
        let widest = glyphs.iter().map(|(_, g)| g.w).max().unwrap_or(1);
        let weight = if self.weight >= 6 { "Bold" } else { "Medium" };
        let family: String = self.family.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect();
        let mut s = String::new();
        let _ = writeln!(s, "STARTFONT 2.1");
        let _ = writeln!(
            s,
            "FONT -IBM-{family}-{weight}-R-Normal--{}-{points}-{xres}-{yres}-P-{}-ISO10646-1",
            self.height,
            self.ave_width * 10
        );
        let _ = writeln!(s, "SIZE {} {xres} {yres}", (points + 5) / 10);
        let _ = writeln!(s, "FONTBOUNDINGBOX {widest} {} 0 {}", self.height, -descent);
        let _ = writeln!(s, "STARTPROPERTIES 4");
        let _ = writeln!(s, "FAMILY_NAME \"{family}\"");
        let _ = writeln!(s, "WEIGHT_NAME \"{weight}\"");
        let _ = writeln!(s, "FONT_ASCENT {ascent}");
        let _ = writeln!(s, "FONT_DESCENT {descent}");
        let _ = writeln!(s, "ENDPROPERTIES");
        let _ = writeln!(s, "CHARS {}", glyphs.len());
        for (unicode, g) in &glyphs {
            let advance = (g.a + g.w as i32 + g.c).max(0);
            // Scalable width: thousandths of the point size.
            let swidth = advance * 72000 / (points * yres / 10).max(1);
            let _ = writeln!(s, "STARTCHAR U+{unicode:04X}");
            let _ = writeln!(s, "ENCODING {unicode}");
            let _ = writeln!(s, "SWIDTH {swidth} 0");
            let _ = writeln!(s, "DWIDTH {advance} 0");
            let _ = writeln!(s, "BBX {} {} {} {}", g.w, self.height, g.a, -descent);
            let _ = writeln!(s, "BITMAP");
            let bytes = (g.w + 7) / 8;
            for row in &g.rows {
                let _ = writeln!(s, "{:0width$X}", row << (bytes * 8 - g.w), width = bytes * 2);
            }
            let _ = writeln!(s, "ENDCHAR");
        }
        let _ = writeln!(s, "ENDFONT");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp850_mapping() {
        assert_eq!(cp850_to_unicode(b'A'), 'A' as u32);
        assert_eq!(cp850_to_unicode(0x20), 0x20);
        assert_eq!(cp850_to_unicode(0x80), 'Ç' as u32);
        assert_eq!(cp850_to_unicode(0x82), 'é' as u32);
        assert_eq!(cp850_to_unicode(0x9B), 'ø' as u32);
        assert_eq!(cp850_to_unicode(0xB3), '│' as u32);
        assert_eq!(cp850_to_unicode(0xD5), 'ı' as u32);
        assert_eq!(cp850_to_unicode(0xE1), 'ß' as u32);
        assert_eq!(cp850_to_unicode(0xFF), 0xA0);
        // Every code maps to its own character.
        let mut seen: Vec<u32> = (0x20..=0xFFu8).map(cp850_to_unicode).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 0xE0);
    }

    /// A font of two glyphs, codes 65 and 66: a 3-wide and a 10-wide one, in
    /// a cell 2 rows high with the baseline after the first row.
    fn synthetic() -> Vec<u8> {
        let mut v = vec![0xFE, 0xFF, 0xFF, 0xFF];
        v.extend_from_slice(&20u32.to_le_bytes());
        v.extend_from_slice(b"OS/2 FONT\0\0\0");
        // Metrics block.
        let mut m = 1u32.to_le_bytes().to_vec();
        m.extend_from_slice(&168u32.to_le_bytes());
        let mut names = [0u8; 64];
        names[..4].copy_from_slice(b"Test");
        names[32..40].copy_from_slice(b"Test Bld");
        m.extend_from_slice(&names);
        let mut fields = [0u16; 48];
        fields[10] = 5; // average width
        fields[17] = 7; // weight class: bold
        fields[19] = 120;
        fields[20] = 120;
        fields[21] = 65; // first character
        fields[22] = 1; // last, counted from the first
        fields[25] = 90; // 9 points
        for f in fields {
            m.extend_from_slice(&f.to_le_bytes());
        }
        assert_eq!(m.len(), 168);
        v.extend_from_slice(&m);
        // Font definition header.
        let d = v.len();
        v.extend_from_slice(&2u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        for f in [0x42u16, 0x81, 6, 0, 2, 0, 0, 0, 0, 1] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        assert_eq!(v.len(), d + 28);
        let images = v.len() + 3 * 6;
        for (off, w) in [(images, 3u16), (images + 2, 10), (0, 0)] {
            v.extend_from_slice(&(off as u32).to_le_bytes());
            v.extend_from_slice(&w.to_le_bytes());
        }
        // 'A': rows 101, 010. 'B': rows 1000000001, 0111111110, in two columns.
        v.extend_from_slice(&[0b1010_0000, 0b0100_0000]);
        v.extend_from_slice(&[0b1000_0000, 0b0111_1111, 0b0100_0000, 0b1000_0000]);
        v
    }

    #[test]
    fn glyphs_and_bdf() {
        let data = synthetic();
        let f = Font::parse(&data).unwrap();
        assert_eq!((f.family.as_str(), f.face.as_str()), ("Test", "Test Bld"));
        assert_eq!((f.first, f.count, f.height, f.baseline), (65, 2, 2, 1));
        let a = f.glyph(65).unwrap();
        assert_eq!((a.w, a.rows.as_slice()), (3, &[0b101u64, 0b010][..]));
        let b = f.glyph(66).unwrap();
        assert_eq!((b.w, b.rows.as_slice()), (10, &[0b10_0000_0001u64, 0b01_1111_1110][..]));
        assert!(f.glyph(64).is_none());
        assert!(f.glyph(67).is_none());
        let bdf = f.to_bdf();
        assert!(bdf.contains("FONT_ASCENT 1\nFONT_DESCENT 1\n"));
        assert!(bdf.contains("-Bold-"));
        assert!(bdf.contains("CHARS 2\n"));
        assert!(bdf.contains("ENCODING 65\nSWIDTH 200 0\nDWIDTH 3 0\nBBX 3 2 0 -1\nBITMAP\nA0\n40\nENDCHAR\n"));
        assert!(bdf.contains("ENCODING 66\nSWIDTH 666 0\nDWIDTH 10 0\nBBX 10 2 0 -1\nBITMAP\n8040\n7F80\nENDCHAR\n"));
    }

    #[test]
    fn truncated_fonts_do_not_panic() {
        let data = synthetic();
        for cut in 0..data.len() {
            if let Ok(f) = Font::parse(&data[..cut]) {
                let _ = f.to_bdf();
            }
        }
        assert!(Font::parse(b"not a font at all").is_err());
    }
}
