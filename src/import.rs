//! `warpwm import`: take the original icons, title bar buttons, fonts and
//! desktop backgrounds from an OS/2 Warp 4 installation CD.
//!
//! Nothing of OS/2 is built into this program. The CD keeps the system's
//! files in PACK2 archives (the files named BUNDLE, and others) compressed
//! with IBM's FTCOMP; the resource DLLs in them are LX executables whose
//! pages are compressed again. This module reads the CD image itself, finds
//! the few archive members it needs by name, and writes PNG and BDF files
//! to the destination directory:
//!
//! - `icons/NAME.png` and `icons/NAME-mini.png`: Workplace Shell icons under
//!   friendly names, and every icon of the shell's DLLs as `DLL-ID.png`;
//! - `icons/button-*.png`: the title bar buttons;
//! - `icons/scenter-ID.png`, `icons/warpcenter*.png`: WarpCenter's pictures;
//! - `fonts/WarpSans-9.bdf`, `fonts/WarpSans-Bold-9.bdf`;
//! - `backgrounds/NAME.png`: the desktop bitmaps of \OS2\BITMAP.
//!
//! Everything read from the CD is treated as untrusted: a malformed item is
//! skipped and named in `Summary::skipped`.

#[path = "import/ftcomp.rs"]
mod ftcomp;
#[path = "import/ftcomp_tables.rs"]
mod ftcomp_tables;
#[path = "import/iso.rs"]
mod iso;
#[path = "import/lx.rs"]
mod lx;
#[path = "import/os2font.rs"]
mod os2font;
#[path = "import/os2img.rs"]
mod os2img;

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::io::BufWriter;
use std::path::Path;

use os2img::Image;

#[derive(Debug, Default)]
pub struct Summary {
    /// PNG files written from icon and pointer resources (minis included).
    pub icons: usize,
    /// PNG files written from bitmap resources: buttons, WarpCenter.
    pub bitmaps: usize,
    /// BDF files written.
    pub fonts: usize,
    /// Desktop backgrounds written.
    pub backgrounds: usize,
    /// What was wanted and could not be had, one line each.
    pub skipped: Vec<String>,
}

/// The DLLs whose icons are all written out, as `icons/<name>-<id>.png`.
const ICON_DLLS: [&str; 6] = ["PMWP", "WPCONFIG", "WPPRTMRI", "SCENTER", "PMMRGRES", "DSPRES"];

/// (DLL, pointer resource, file name): Workplace Shell objects by what
/// their icons show.
#[rustfmt::skip]
const FRIENDLY: &[(&str, u16, &str)] = &[
    ("PMWP", 3, "Program"), ("PMWP", 6, "Folder"), ("PMWP", 8, "Startup"), ("PMWP", 9, "Network"),
    ("PMWP", 10, "Templates"), ("PMWP", 13, "Drive"), ("PMWP", 15, "SystemSetup"), ("PMWP", 19, "CDROM"),
    ("PMWP", 24, "DataFile"), ("PMWP", 28, "Shredder"), ("PMWP", 32, "Diskette"), ("PMWP", 35, "System"),
    ("PMWP", 61, "Drives"), ("PMWP", 37, "CommandPrompts"), ("PMWP", 2, "OS2Window"),
    ("PMWP", 4, "OS2FullScreen"), ("PMWP", 46, "DOSWindow"), ("PMWP", 1, "DOSFullScreen"),
    ("PMWP", 49, "WinOS2"), ("PMWP", 53, "MinimizedViewer"), ("PMWP", 56, "Desktop"), ("PMWP", 58, "Scheme"),
    ("PMWP", 60, "Information"), ("PMWP", 65, "Printer"), ("PMWP", 77, "WindowList"), ("PMWP", 78, "Lock"),
    ("PMWP", 79, "Find"), ("PMWP", 80, "Lockup"), ("PMWP", 81, "Bitmap"), ("PMWP", 82, "Assistance"),
    ("PMWP", 87, "Connections"), ("PMWP", 88, "Games"), ("PMWP", 90, "Multimedia"), ("PMWP", 93, "Printers"),
    ("WPCONFIG", 1, "Mouse"), ("WPCONFIG", 2, "Keyboard"), ("WPCONFIG", 3, "Country"), ("WPCONFIG", 4, "Clock"),
    ("WPCONFIG", 5, "FontPalette"), ("WPCONFIG", 6, "ColorPalette"), ("WPCONFIG", 7, "SchemePalette"),
    ("WPCONFIG", 8, "SystemObject"), ("WPCONFIG", 10, "Sound"), ("WPCONFIG", 11, "Screen"),
    ("WPCONFIG", 14, "Power"),
    ("PMMRGRES", 10, "Application"),
    ("SCENTER", 20482, "WarpCenter"),
];

/// Title bar buttons: bitmap resources of PMMRGRES.DLL (the SBMP_ system
/// bitmaps), raised and pressed.
const BUTTONS: &[(u16, &str)] = &[
    (25, "button-sysmenu"),
    (26, "button-min"),
    (27, "button-max"),
    (28, "button-restore"),
    (50, "button-hide"),
    (52, "button-close"),
    (30, "button-sysmenu-down"),
    (31, "button-min-down"),
    (32, "button-max-down"),
    (33, "button-restore-down"),
    (51, "button-hide-down"),
    (53, "button-close-down"),
];

/// WarpCenter's bar pictures (SCENTER.DLL, the 20-pixel set) under names,
/// from what they show.
const WARPCENTER: &[(u16, &str)] = &[
    (105, "warpcenter"),
    (102, "warpcenter-windows"),
    (113, "warpcenter-lockup"),
    (111, "warpcenter-find"),
    (114, "warpcenter-shutdown"),
    (112, "warpcenter-info"),
];

/// Custom resource type under which DSPRES.DLL and PMMRGRES.DLL keep fonts.
const RT_SYSFONT: u16 = 1000;

const MAX_MEMBER: usize = 64 << 20;
const MAX_MEMBERS: usize = 100_000;
const PACK2_MAGIC: [u8; 4] = [0xA5, 0x96, 0xFD, 0xFF];

type Res<T> = Result<T, Box<dyn Error>>;

/// One file in a PACK2 archive.
struct Member {
    entry: usize,
    /// Upper case with backslashes, as in `\OS2\DLL\PMWP.DLL`.
    name: String,
    /// The compressed data: offset in the archive, and length.
    cpos: u64,
    clen: u64,
    orig_len: usize,
}

struct Cd {
    src: iso::Source,
    dict: Vec<u8>,
    members: Vec<Member>,
}

/// Parse the member header at the start of `h` (which begins at `pos` in an
/// archive of `size` bytes): the member, and the offset of the next header.
fn parse_member(h: &[u8], entry: usize, pos: u64, size: u64) -> Option<(Member, u64)> {
    if h.len() < 41 || h[..4] != PACK2_MAGIC || &h[24..31] != b"FTCOMP\0" {
        return None;
    }
    let u32at = |o: usize| u32::from_le_bytes([h[o], h[o + 1], h[o + 2], h[o + 3]]) as u64;
    let ea_pos = u32at(12);
    let orig_len = u32at(16) as usize;
    let next = u32at(20);
    let name_len = u16::from_le_bytes([h[39], h[40]]) as usize;
    let raw = h.get(41..41 + name_len)?;
    let raw = raw.split(|&b| b == 0).next().unwrap_or(raw);
    let name: String =
        raw.iter().map(|&b| if b == b'/' { '\\' } else { (b as char).to_ascii_uppercase() }).collect();
    let cpos = pos + 41 + name_len as u64;
    let end = if next != 0 { next } else { size };
    let cend = if ea_pos != 0 { ea_pos } else { end };
    if cpos > cend || cend > size {
        return None;
    }
    Some((Member { entry, name, cpos, clen: cend - cpos, orig_len }, next))
}

impl Cd {
    fn open(source: &Path) -> Res<Cd> {
        let src = iso::Source::open(source)?;
        if src.entries.is_empty() {
            return Err("no files found in the source".into());
        }
        // The preset dictionary of the compression is not built in: it is
        // taken from the unpacker that the CD itself carries.
        let mut dict = None;
        for (i, e) in src.entries.iter().enumerate() {
            if matches!(e.name(), "UNPACK2.EXE" | "PACK2.EXE") && e.size <= 8 << 20 {
                if let Ok(exe) = src.read_at(i, 0, e.size as usize) {
                    dict = ftcomp::preset_dictionary(&exe);
                    if dict.is_some() {
                        break;
                    }
                }
            }
        }
        let dict = dict.ok_or("no usable UNPACK2.EXE on the CD (it holds the archives' preset dictionary)")?;

        let mut members = Vec::new();
        for (i, e) in src.entries.iter().enumerate() {
            if e.size < 48 {
                continue;
            }
            let mut pos = 0u64;
            loop {
                // A header is 41 bytes and a name; one read covers both.
                let Ok(h) = src.read_at(i, pos, 41 + 260) else { break };
                let Some((m, next)) = parse_member(&h, i, pos, e.size) else { break };
                members.push(m);
                if next <= pos || next >= e.size || members.len() >= MAX_MEMBERS {
                    break;
                }
                pos = next;
            }
        }
        if members.is_empty() {
            return Err("no PACK2 archives found: not an OS/2 Warp installation CD?".into());
        }
        Ok(Cd { src, dict, members })
    }

    /// The member called `name` (`PMWP.DLL`), by preference the one
    /// installed in \OS2\DLL.
    fn find_dll(&self, name: &str) -> Option<&Member> {
        let exact = format!("\\OS2\\DLL\\{name}");
        let suffix = format!("\\{name}");
        self.members
            .iter()
            .find(|m| m.name == exact)
            .or_else(|| self.members.iter().find(|m| m.name.ends_with(&suffix) || m.name == name))
    }

    fn unpack(&self, m: &Member) -> Result<Vec<u8>, String> {
        if m.orig_len > MAX_MEMBER || m.clen > MAX_MEMBER as u64 {
            return Err("implausibly large".into());
        }
        let comp = self.src.read_at(m.entry, m.cpos, m.clen as usize).map_err(|e| e.to_string())?;
        let out = ftcomp::decode(&comp, &self.dict, m.orig_len)?;
        if out.len() != m.orig_len {
            return Err(format!("unpacked to {} bytes, not the {} declared", out.len(), m.orig_len));
        }
        Ok(out)
    }

    fn resources(&self, dll: &str) -> Result<Vec<lx::Resource>, String> {
        let m = self.find_dll(&format!("{dll}.DLL")).ok_or("not on the CD")?;
        lx::resources(&self.unpack(m)?)
    }
}

/// Unpack one archive member of the CD by name, for example `PMWP.DLL` or
/// `\OS2\BITMAP\WARP04.BMP`. For inspection and tests; `run` does not need
/// it.
#[allow(dead_code)]
pub fn extract(source: &Path, member: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let cd = Cd::open(source)?;
    let wanted = member.replace('/', "\\").to_ascii_uppercase();
    let m = if wanted.contains('\\') {
        cd.members.iter().find(|m| m.name == wanted)
    } else {
        cd.find_dll(&wanted)
    };
    let m = m.ok_or_else(|| format!("{member}: not on the CD"))?;
    Ok(cd.unpack(m)?)
}

fn save_png(path: &Path, w: usize, h: usize, data: &[u8], colour: png::ColorType) -> Res<()> {
    let file = fs::File::create(path)?;
    let mut enc = png::Encoder::new(BufWriter::new(file), w as u32, h as u32);
    enc.set_color(colour);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(data)?;
    writer.finish()?;
    Ok(())
}

fn save_rgba(dir: &Path, name: &str, img: &Image) -> Res<()> {
    save_png(&dir.join(format!("{name}.png")), img.w, img.h, &img.rgba, png::ColorType::Rgba)
}

/// The variant for a desktop icon: 40x40 as drawn for a 1024x768 display,
/// else 32x32, else whatever is largest.
fn normal_icon(imgs: &[Image]) -> Option<&Image> {
    os2img::pick(imgs, 40, 40).or_else(|| os2img::pick(imgs, 32, 32)).or_else(|| os2img::pick_largest(imgs))
}

/// The variant for a title bar or a list: 20x20, else 16x16.
fn mini_icon(imgs: &[Image]) -> Option<&Image> {
    os2img::pick(imgs, 20, 20).or_else(|| os2img::pick(imgs, 16, 16))
}

/// Write NAME.png and, if the icon has one, NAME-mini.png. Returns the
/// number of files written.
fn save_icon(dir: &Path, name: &str, imgs: &[Image]) -> Res<usize> {
    let Some(normal) = normal_icon(imgs) else { return Ok(0) };
    save_rgba(dir, name, normal)?;
    match mini_icon(imgs) {
        Some(mini) => {
            save_rgba(dir, &format!("{name}-mini"), mini)?;
            Ok(2)
        }
        None => Ok(1),
    }
}

/// A file name for a background from the bitmap's name on the CD, if it is
/// a plain one.
fn background_name(member: &str) -> Option<String> {
    let base = member.strip_prefix("\\OS2\\BITMAP\\")?.strip_suffix(".BMP")?;
    let plain = !base.is_empty() && base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    plain.then(|| base.to_ascii_lowercase())
}

/// `source` is the CD image (an ISO 9660 file) or a directory holding the
/// CD's tree; the files are written under `dest`. Prints nothing.
pub fn run(source: &Path, dest: &Path) -> Result<Summary, Box<dyn Error>> {
    let cd = Cd::open(source)?;
    let icons = dest.join("icons");
    let fonts = dest.join("fonts");
    let backgrounds = dest.join("backgrounds");
    for dir in [&icons, &fonts, &backgrounds] {
        fs::create_dir_all(dir)?;
    }
    let mut sum = Summary::default();

    let mut dlls: HashMap<&str, Vec<lx::Resource>> = HashMap::new();
    for dll in ICON_DLLS {
        match cd.resources(dll) {
            Ok(r) => {
                dlls.insert(dll, r);
            }
            Err(e) => sum.skipped.push(format!("{dll}.DLL: {e}")),
        }
    }
    let resource = |dll: &str, rtype: u16, id: u16| {
        dlls.get(dll)?.iter().find(|r| r.rtype == rtype && r.id == id).map(|r| r.data.as_slice())
    };

    // Every icon and pointer of the shell's DLLs, by number.
    for dll in ICON_DLLS {
        let lower = dll.to_ascii_lowercase();
        for r in dlls.get(dll).map(|v| v.as_slice()).unwrap_or(&[]) {
            if r.rtype != lx::RT_POINTER {
                continue;
            }
            let name = format!("{lower}-{}", r.id);
            match save_icon(&icons, &name, &os2img::decode_all(&r.data))? {
                0 => sum.skipped.push(format!("icons/{name}.png: not a readable icon")),
                n => sum.icons += n,
            }
        }
    }
    // The same, for the objects a desktop shows, by name.
    for &(dll, id, name) in FRIENDLY {
        let imgs = resource(dll, lx::RT_POINTER, id).map(os2img::decode_all).unwrap_or_default();
        match save_icon(&icons, name, &imgs)? {
            0 => sum.skipped.push(format!("icons/{name}.png: {dll}.DLL has no icon {id}")),
            n => sum.icons += n,
        }
    }

    // Title bar buttons: the 22-pixel ones of the 1024x768 set.
    for &(id, name) in BUTTONS {
        let imgs = resource("PMMRGRES", lx::RT_BITMAP, id).map(os2img::decode_all).unwrap_or_default();
        match os2img::pick(&imgs, 22, 22).or_else(|| os2img::pick(&imgs, 18, 18)) {
            Some(img) if img.is_bitmap() => {
                save_rgba(&icons, name, img)?;
                sum.bitmaps += 1;
            }
            _ => sum.skipped.push(format!("icons/{name}.png: PMMRGRES.DLL has no bitmap {id}")),
        }
    }

    // WarpCenter's bar pictures. They are drawn on the bar's own grey and
    // carry no transparent colour, so they stay opaque.
    let mut warpcenter: HashSet<u16> = HashSet::new();
    for id in 102..=117u16 {
        let imgs = resource("SCENTER", lx::RT_BITMAP, id).map(os2img::decode_all).unwrap_or_default();
        match os2img::pick_largest(&imgs) {
            Some(img) => {
                save_rgba(&icons, &format!("scenter-{id}"), img)?;
                sum.bitmaps += 1;
                if let Some(&(_, name)) = WARPCENTER.iter().find(|(i, _)| *i == id) {
                    save_rgba(&icons, name, img)?;
                    sum.bitmaps += 1;
                    warpcenter.insert(id);
                }
            }
            None => sum.skipped.push(format!("icons/scenter-{id}.png: SCENTER.DLL has no bitmap {id}")),
        }
    }
    for &(id, name) in WARPCENTER {
        if !warpcenter.contains(&id) && dlls.contains_key("SCENTER") {
            sum.skipped.push(format!("icons/{name}.png: SCENTER.DLL has no bitmap {id}"));
        }
    }

    // WarpSans, by preference the faces made for 120 dpi displays.
    let font_sets: [(&str, &[(&str, u16)]); 2] = [
        ("WarpSans-9", &[("DSPRES", 301), ("DSPRES", 300), ("PMMRGRES", 101)]),
        ("WarpSans-Bold-9", &[("DSPRES", 303), ("DSPRES", 302)]),
    ];
    for (name, places) in font_sets {
        let bdf = places.iter().find_map(|&(dll, id)| {
            let font = os2font::Font::parse(resource(dll, RT_SYSFONT, id)?).ok()?;
            let bdf = font.to_bdf();
            bdf.contains("STARTCHAR").then_some(bdf)
        });
        match bdf {
            Some(bdf) => {
                fs::write(fonts.join(format!("{name}.bdf")), bdf)?;
                sum.fonts += 1;
            }
            None => sum.skipped.push(format!("fonts/{name}.bdf: font not found")),
        }
    }

    // The desktop bitmaps.
    let mut done: HashSet<String> = HashSet::new();
    for m in &cd.members {
        let Some(name) = background_name(&m.name) else { continue };
        if done.contains(&name) {
            continue;
        }
        let imgs = match cd.unpack(m) {
            Ok(data) => os2img::decode_all(&data),
            Err(e) => {
                sum.skipped.push(format!("backgrounds/{name}.png: {e}"));
                continue;
            }
        };
        match os2img::pick_largest(&imgs) {
            Some(img) if img.is_bitmap() => {
                let path = backgrounds.join(format!("{name}.png"));
                save_png(&path, img.w, img.h, &img.rgb(), png::ColorType::Rgb)?;
                sum.backgrounds += 1;
                done.insert(name);
            }
            _ => sum.skipped.push(format!("backgrounds/{name}.png: not a readable bitmap")),
        }
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &[u8], orig: u32, next: u32, ea: u32) -> Vec<u8> {
        let mut h = PACK2_MAGIC.to_vec();
        h.extend_from_slice(&[0; 8]);
        h.extend_from_slice(&ea.to_le_bytes());
        h.extend_from_slice(&orig.to_le_bytes());
        h.extend_from_slice(&next.to_le_bytes());
        h.extend_from_slice(b"FTCOMP\0");
        h.extend_from_slice(&[0; 8]);
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(name);
        h
    }

    #[test]
    fn member_headers() {
        let h = header(b"\\OS2\\DLL\\pmwp.dll\0", 1000, 500, 0);
        let (m, next) = parse_member(&h, 3, 0, 2000).unwrap();
        assert_eq!((m.name.as_str(), m.orig_len, m.entry), ("\\OS2\\DLL\\PMWP.DLL", 1000, 3));
        assert_eq!((m.cpos, m.clen, next), (41 + 18, 500 - 59, 500));
        // The last member runs to the end, or to its extended attributes.
        let (m, next) = parse_member(&header(b"A\0", 5, 0, 0), 0, 100, 2000).unwrap();
        assert_eq!((m.cpos, m.clen, next), (143, 2000 - 143, 0));
        let (m, _) = parse_member(&header(b"A\0", 5, 0, 300), 0, 100, 2000).unwrap();
        assert_eq!(m.clen, 300 - 143);
        // Not a header; a header pointing outside the archive.
        assert!(parse_member(&[0; 60], 0, 0, 2000).is_none());
        assert!(parse_member(&h[..40], 0, 0, 2000).is_none());
        assert!(parse_member(&h, 0, 0, 400).is_none());
        assert!(parse_member(&header(b"A\0", 5, 20, 0), 0, 100, 2000).is_none());
    }

    #[test]
    fn background_names() {
        assert_eq!(background_name("\\OS2\\BITMAP\\WARP04.BMP").as_deref(), Some("warp04"));
        assert_eq!(background_name("\\OS2\\BITMAP\\TXTR_001.BMP").as_deref(), Some("txtr_001"));
        assert_eq!(background_name("\\OS2\\BITMAP\\SUB\\X.BMP"), None);
        assert_eq!(background_name("\\OS2\\BITMAP\\..BMP"), None);
        assert_eq!(background_name("\\OS2\\DLL\\PMWP.DLL"), None);
    }

    #[test]
    fn names_are_unique() {
        let mut names: Vec<&str> = FRIENDLY.iter().map(|f| f.2).collect();
        names.extend(BUTTONS.iter().map(|b| b.1));
        names.extend(WARPCENTER.iter().map(|b| b.1));
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn a_missing_source_is_an_error() {
        assert!(run(Path::new("/nonexistent/warp.iso"), Path::new("/nonexistent/out")).is_err());
    }
}
