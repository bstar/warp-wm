//! Where the CD's files come from: an ISO 9660 image read directly, or a
//! directory holding the CD's tree (mounted or extracted).
//!
//! Only what the importer needs: a flat list of files, and reads at an
//! offset. Paths are compared upper-cased with `/` separators and without
//! the ISO version suffix, so `OS2IMAGE/DISK_9/BUNDLE` names the same file
//! in an image (`BUNDLE.;1`) and in a tree extracted to lower case.
//!
//! The image is untrusted: extents are checked against its size, and the
//! walk is bounded in depth and in the number of entries.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SECTOR: u64 = 2048;
const MAX_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 16;
const MAX_DIR_BYTES: u64 = 16 << 20;

enum Place {
    /// Byte offset in the image.
    Image(u64),
    File(PathBuf),
}

pub struct Entry {
    /// Upper case, `/` between components.
    pub path: String,
    pub size: u64,
    place: Place,
}

impl Entry {
    /// The last component of the path.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or("")
    }
}

pub struct Source {
    image: Option<File>,
    /// Sorted by path.
    pub entries: Vec<Entry>,
}

/// An ISO 9660 file identifier as a comparable name: no `;version`, no
/// trailing dot, upper case.
pub fn clean_name(raw: &[u8]) -> String {
    let raw = raw.split(|&b| b == b';').next().unwrap_or(raw);
    let mut s: String = raw.iter().map(|&b| (b as char).to_ascii_uppercase()).collect();
    while s.ends_with('.') {
        s.pop();
    }
    s
}

#[cfg(test)]
/// Whether a path from a source names `wanted` (any case, `/` or `\`).
pub fn same_path(path: &str, wanted: &str) -> bool {
    let norm = |s: &str| {
        s.split(|c| c == '/' || c == '\\')
            .filter(|p| !p.is_empty())
            .map(|p| clean_name(p.as_bytes()))
            .collect::<Vec<_>>()
            .join("/")
    };
    norm(path) == norm(wanted)
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn read_exact_at(mut f: &File, off: u64, len: usize) -> io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

impl Source {
    pub fn open(path: &Path) -> io::Result<Source> {
        let mut src = if path.is_dir() {
            let mut entries = Vec::new();
            walk_dir(path, String::new(), 0, &mut entries)?;
            Source { image: None, entries }
        } else {
            let f = File::open(path)?;
            let entries = walk_iso(&f)?;
            Source { image: Some(f), entries }
        };
        src.entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(src)
    }

    /// Up to `len` bytes of entry `idx` from `off`; fewer at the end of the
    /// file.
    pub fn read_at(&self, idx: usize, off: u64, len: usize) -> io::Result<Vec<u8>> {
        let e = self.entries.get(idx).ok_or_else(|| invalid("no such entry"))?;
        if off >= e.size {
            return Ok(Vec::new());
        }
        let len = (len as u64).min(e.size - off) as usize;
        match (&e.place, &self.image) {
            (Place::Image(start), Some(f)) => read_exact_at(f, start + off, len),
            (Place::File(p), _) => {
                let mut f = File::open(p)?;
                f.seek(SeekFrom::Start(off))?;
                let mut buf = Vec::with_capacity(len);
                f.take(len as u64).read_to_end(&mut buf)?;
                Ok(buf)
            }
            _ => Err(invalid("no image")),
        }
    }
}

fn walk_dir(dir: &Path, prefix: String, depth: usize, out: &mut Vec<Entry>) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    for item in std::fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        // Symbolic links are not followed.
        let Ok(kind) = item.file_type() else { continue };
        let name = clean_name(item.file_name().to_string_lossy().as_bytes());
        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if kind.is_dir() {
            // An unreadable directory is skipped, not fatal.
            let _ = walk_dir(&item.path(), path, depth + 1, out);
        } else if kind.is_file() {
            let Ok(meta) = item.metadata() else { continue };
            out.push(Entry { path, size: meta.len(), place: Place::File(item.path()) });
        }
        if out.len() >= MAX_ENTRIES {
            break;
        }
    }
    Ok(())
}

/// One directory record: (name, is a directory, first block, byte length).
/// None for the `.` and `..` records and for malformed ones.
fn parse_record(rec: &[u8]) -> Option<(String, bool, u64, u64)> {
    if rec.len() < 34 {
        return None;
    }
    let name_len = rec[32] as usize;
    let name = rec.get(33..33 + name_len)?;
    if name_len == 0 || name == [0] || name == [1] {
        return None;
    }
    let block = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]) as u64 + rec[1] as u64;
    let length = u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]) as u64;
    Some((clean_name(name), rec[25] & 2 != 0, block, length))
}

fn walk_iso(f: &File) -> io::Result<Vec<Entry>> {
    let image_size = f.metadata()?.len();
    // The volume descriptors start at sector 16; the primary one is type 1.
    let mut root = None;
    for sector in 16..48 {
        let Ok(d) = read_exact_at(f, sector * SECTOR, SECTOR as usize) else { break };
        if &d[1..6] != b"CD001" || d[0] == 255 {
            break;
        }
        if d[0] == 1 {
            let block_size = u16::from_le_bytes([d[128], d[129]]) as u64;
            if !(512..=8192).contains(&block_size) {
                return Err(invalid("implausible ISO 9660 block size"));
            }
            let rec = &d[156..190];
            let block = u32::from_le_bytes([rec[2], rec[3], rec[4], rec[5]]) as u64;
            let length = u32::from_le_bytes([rec[10], rec[11], rec[12], rec[13]]) as u64;
            root = Some((block_size, block, length));
            break;
        }
    }
    let (block_size, root_block, root_len) = root.ok_or_else(|| invalid("not an ISO 9660 image"))?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = vec![(String::new(), root_block, root_len, 0usize)];
    while let Some((prefix, block, length, depth)) = todo.pop() {
        let start = block * block_size;
        if depth > MAX_DEPTH || length > MAX_DIR_BYTES || start + length > image_size || !seen.insert(block) {
            continue;
        }
        let Ok(dir) = read_exact_at(f, start, length as usize) else { continue };
        let mut p = 0;
        while p < dir.len() {
            let rec_len = dir[p] as usize;
            if rec_len == 0 {
                // Records do not span blocks: on to the next one.
                p = (p / block_size as usize + 1) * block_size as usize;
                continue;
            }
            let Some(rec) = dir.get(p..p + rec_len) else { break };
            p += rec_len;
            let Some((name, is_dir, block, length)) = parse_record(rec) else { continue };
            let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if is_dir {
                todo.push((path, block, length, depth + 1));
            } else if block * block_size + length <= image_size {
                out.push(Entry { path, size: length, place: Place::Image(block * block_size) });
            }
            if out.len() >= MAX_ENTRIES {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_names() {
        assert_eq!(clean_name(b"BUNDLE.;1"), "BUNDLE");
        assert_eq!(clean_name(b"UNPACK2.EXE;1"), "UNPACK2.EXE");
        assert_eq!(clean_name(b"unpack2.exe"), "UNPACK2.EXE");
        assert_eq!(clean_name(b"DISK_9"), "DISK_9");
        assert_eq!(clean_name(b"A.B.C;12"), "A.B.C");
        assert_eq!(clean_name(b""), "");
    }

    #[test]
    fn path_matching() {
        assert!(same_path("OS2IMAGE/DISK_9/BUNDLE", "os2image/disk_9/bundle"));
        assert!(same_path("OS2IMAGE/DISK_9/BUNDLE.;1", "/os2image/disk_9/BUNDLE"));
        assert!(same_path("\\OS2\\DLL\\PMWP.DLL", "os2/dll/pmwp.dll"));
        assert!(!same_path("OS2IMAGE/DISK_9/BUNDLE", "OS2IMAGE/DISK_8/BUNDLE"));
        assert!(!same_path("OS2IMAGE/BUNDLE", "BUNDLE"));
    }

    fn record(name: &[u8], dir: bool, block: u32, length: u32) -> Vec<u8> {
        let mut r = vec![0u8; 33];
        r[2..6].copy_from_slice(&block.to_le_bytes());
        r[10..14].copy_from_slice(&length.to_le_bytes());
        r[25] = if dir { 2 } else { 0 };
        r[32] = name.len() as u8;
        r.extend_from_slice(name);
        if r.len() % 2 == 1 {
            r.push(0);
        }
        r[0] = r.len() as u8;
        r
    }

    #[test]
    fn directory_records() {
        let r = record(b"PMWP.DLL;1", false, 100, 5000);
        assert_eq!(parse_record(&r), Some(("PMWP.DLL".to_string(), false, 100, 5000)));
        let r = record(b"OS2IMAGE", true, 30, 2048);
        assert_eq!(parse_record(&r), Some(("OS2IMAGE".to_string(), true, 30, 2048)));
        assert_eq!(parse_record(&record(&[0], true, 30, 2048)), None);
        assert_eq!(parse_record(&record(&[1], true, 30, 2048)), None);
        assert_eq!(parse_record(&[34, 0, 0]), None);
    }

    /// A whole image in a temporary file: a root with one file and one
    /// directory holding a second file.
    #[test]
    fn reads_a_small_image() {
        let mut img = vec![0u8; 24 * 2048];
        let put = |img: &mut Vec<u8>, at: usize, data: &[u8]| img[at..at + data.len()].copy_from_slice(data);
        let mut pvd = vec![0u8; 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
        let root = record(&[0], true, 18, 2048);
        pvd[156..156 + 34].copy_from_slice(&root[..34]);
        put(&mut img, 16 * 2048, &pvd);
        let mut end = vec![0u8; 2048];
        end[0] = 255;
        end[1..6].copy_from_slice(b"CD001");
        put(&mut img, 17 * 2048, &end);
        let mut dir = record(&[0], true, 18, 2048);
        dir.extend(record(&[1], true, 18, 2048));
        dir.extend(record(b"README.;1", false, 20, 5));
        dir.extend(record(b"SUB", true, 19, 2048));
        put(&mut img, 18 * 2048, &dir);
        let mut sub = record(&[0], true, 19, 2048);
        sub.extend(record(&[1], true, 18, 2048));
        sub.extend(record(b"DATA.BIN;1", false, 21, 3));
        // A file whose extent lies outside the image is left out.
        sub.extend(record(b"BROKEN.BIN;1", false, 5000, 3));
        put(&mut img, 19 * 2048, &sub);
        put(&mut img, 20 * 2048, b"hello");
        put(&mut img, 21 * 2048, b"abc");
        let path = std::env::temp_dir().join(format!("warpwm-iso-test-{}.iso", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        let src = Source::open(&path);
        let _ = std::fs::remove_file(&path);
        let src = src.unwrap();
        let paths: Vec<&str> = src.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["README", "SUB/DATA.BIN"]);
        assert_eq!(src.entries[1].name(), "DATA.BIN");
        assert_eq!(src.read_at(0, 0, 100).unwrap(), b"hello");
        assert_eq!(src.read_at(0, 1, 3).unwrap(), b"ell");
        assert_eq!(src.read_at(1, 0, 2).unwrap(), b"ab");
        assert_eq!(src.read_at(1, 9, 2).unwrap(), b"");
        assert!(src.read_at(7, 0, 1).is_err());
    }
}
