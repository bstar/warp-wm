//! Resources of an OS/2 LX executable (the 32-bit DLLs of Warp).
//!
//! The resource table names, for each resource, an object and an offset in
//! it; an object is a run of pages, each stored raw, as "iterated data"
//! (EXEPACK, page flag 1) or LZ-compressed (EXEPACK:2, page flag 5).
//!
//! The file is untrusted: all offsets are checked and sizes capped.

use std::collections::HashMap;

pub const RT_POINTER: u16 = 1;
pub const RT_BITMAP: u16 = 2;

pub struct Resource {
    pub rtype: u16,
    pub id: u16,
    pub data: Vec<u8>,
}

/// No object of a resource DLL comes near this.
const MAX_OBJECT: usize = 64 << 20;
const MAX_TOTAL: usize = 256 << 20;

fn u16le(d: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(off..off.checked_add(2)?)?.try_into().ok()?))
}

fn u32le(d: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(off..off.checked_add(4)?)?.try_into().ok()?))
}

/// EXEPACK: records of a count, a length and that many bytes, to be repeated
/// count times; a zero count ends the page.
pub fn unpack1(src: &[u8], page_size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(page_size);
    let mut p = 0;
    while out.len() < page_size {
        let (Some(cnt), Some(len)) = (u16le(src, p), u16le(src, p + 2)) else { break };
        if cnt == 0 {
            break;
        }
        p += 4;
        let end = (p + len as usize).min(src.len());
        for _ in 0..cnt {
            if out.len() >= page_size {
                break;
            }
            out.extend_from_slice(&src[p..end]);
        }
        p += len as usize;
        if p > src.len() {
            break;
        }
    }
    out.truncate(page_size);
    out
}

/// EXEPACK:2. Byte-oriented LZ; the low two bits of a control byte select
/// one of four forms.
pub fn unpack2(src: &[u8], page_size: usize) -> Result<Vec<u8>, &'static str> {
    const BAD: &str = "corrupt EXEPACK:2 page";
    let mut out: Vec<u8> = Vec::with_capacity(page_size);
    let n = src.len();
    let at = |i: usize| src.get(i).copied().unwrap_or(0) as usize;
    fn literals(out: &mut Vec<u8>, src: &[u8], p: usize, len: usize) {
        let end = (p + len).min(src.len());
        if p < end {
            out.extend_from_slice(&src[p..end]);
        }
    }
    fn copy(out: &mut Vec<u8>, off: usize, len: usize) -> Result<(), &'static str> {
        if off == 0 && len == 0 {
            return Ok(());
        }
        let mut s = out.len().checked_sub(off).ok_or(BAD)?;
        // The source may overlap what is being written.
        for _ in 0..len {
            let b = *out.get(s).ok_or(BAD)?;
            out.push(b);
            s += 1;
        }
        Ok(())
    }
    let mut p = 0;
    while p < n && out.len() < page_size {
        let b0 = at(p);
        match b0 & 3 {
            0 => {
                if b0 == 0 {
                    if at(p + 1) == 0 {
                        // 00 00: the end.
                        break;
                    }
                    // 00 nn vv: a run.
                    out.resize(out.len() + at(p + 1), at(p + 2) as u8);
                    p += 3;
                } else {
                    let len = b0 >> 2;
                    literals(&mut out, src, p + 1, len);
                    p += 1 + len;
                }
            }
            1 => {
                let w = b0 | at(p + 1) << 8;
                let lit = (b0 >> 2) & 3;
                p += 2;
                literals(&mut out, src, p, lit);
                p += lit;
                copy(&mut out, w >> 7, ((b0 >> 4) & 7) + 3)?;
            }
            2 => {
                let w = b0 | at(p + 1) << 8;
                p += 2;
                copy(&mut out, w >> 4, ((b0 >> 2) & 3) + 3)?;
            }
            _ => {
                let w = b0 | at(p + 1) << 8;
                let lit = (b0 >> 2) & 15;
                let off = (at(p + 1) | at(p + 2) << 8) >> 4;
                p += 3;
                literals(&mut out, src, p, lit);
                p += lit;
                copy(&mut out, off, (w >> 6) & 63)?;
            }
        }
    }
    out.truncate(page_size);
    Ok(out)
}

struct Lx<'a> {
    d: &'a [u8],
    page_size: usize,
    page_shift: u32,
    objtab: usize,
    nobj: usize,
    pagetab: usize,
    datapages: usize,
    objects: HashMap<usize, Option<Vec<u8>>>,
    total: usize,
}

impl<'a> Lx<'a> {
    /// Logical page `n`, counted from 1, expanded and padded to a page.
    fn page(&self, n: usize) -> Option<Vec<u8>> {
        let e = self.pagetab.checked_add(n.checked_sub(1)?.checked_mul(8)?)?;
        let off = u32le(self.d, e)? as u64;
        let size = u16le(self.d, e + 4)? as usize;
        let flags = u16le(self.d, e + 6)?;
        let pos = usize::try_from(self.datapages as u64 + (off << self.page_shift)).ok()?;
        let raw = if pos < self.d.len() { &self.d[pos..pos.saturating_add(size).min(self.d.len())] } else { &[][..] };
        let mut out = match flags {
            0 => raw.to_vec(),
            1 => unpack1(raw, self.page_size),
            5 => unpack2(raw, self.page_size).ok()?,
            2 | 3 => Vec::new(),
            _ => return None,
        };
        out.resize(self.page_size, 0);
        Some(out)
    }

    /// Object `i`, counted from 1, expanded whole.
    fn object(&mut self, i: usize) -> Option<&[u8]> {
        if !self.objects.contains_key(&i) {
            let built = self.build_object(i);
            if let Some(b) = &built {
                self.total += b.len();
            }
            self.objects.insert(i, built);
        }
        self.objects.get(&i)?.as_deref()
    }

    fn build_object(&self, i: usize) -> Option<Vec<u8>> {
        if i == 0 || i > self.nobj {
            return None;
        }
        let e = self.objtab.checked_add((i - 1) * 24)?;
        let vsize = u32le(self.d, e)? as usize;
        let first = u32le(self.d, e + 12)? as usize;
        let npages = u32le(self.d, e + 16)? as usize;
        if vsize > MAX_OBJECT || npages > MAX_OBJECT / self.page_size || self.total + vsize > MAX_TOTAL {
            return None;
        }
        let mut buf = Vec::with_capacity(npages * self.page_size);
        for k in 0..npages {
            buf.extend_from_slice(&self.page(first.checked_add(k)?)?);
        }
        buf.resize(vsize, 0);
        Some(buf)
    }
}

/// Every resource of an LX executable, in table order. Resources whose pages
/// cannot be read are left out.
pub fn resources(d: &[u8]) -> Result<Vec<Resource>, String> {
    if d.get(..2) != Some(b"MZ") {
        return Err("not an executable".into());
    }
    let short = || "truncated LX header".to_string();
    let base = u32le(d, 0x3C).ok_or_else(short)? as usize;
    if d.get(base..base.saturating_add(2)) != Some(b"LX") {
        return Err("not an LX executable".into());
    }
    let h = |off: usize| u32le(d, base.checked_add(off)?);
    let page_size = h(0x28).ok_or_else(short)? as usize;
    let page_shift = h(0x2C).ok_or_else(short)?;
    if !(512..=65536).contains(&page_size) || page_shift > 16 {
        return Err("implausible LX page size".into());
    }
    let nobj = h(0x44).ok_or_else(short)? as usize;
    let nrsrc = h(0x54).ok_or_else(short)? as usize;
    if nobj > 8192 || nrsrc > 65535 {
        return Err("implausible LX table size".into());
    }
    let rsrctab = base.saturating_add(h(0x50).ok_or_else(short)? as usize);
    let mut lx = Lx {
        d,
        page_size,
        page_shift,
        objtab: base.saturating_add(h(0x40).ok_or_else(short)? as usize),
        nobj,
        pagetab: base.saturating_add(h(0x48).ok_or_else(short)? as usize),
        datapages: h(0x80).ok_or_else(short)? as usize,
        objects: HashMap::new(),
        total: 0,
    };
    let mut out = Vec::new();
    for i in 0..nrsrc {
        let e = rsrctab.saturating_add(i * 14);
        let (Some(rtype), Some(id), Some(size), Some(obj), Some(off)) =
            (u16le(d, e), u16le(d, e + 2), u32le(d, e + 4), u16le(d, e + 8), u32le(d, e + 10))
        else {
            break;
        };
        let Some(bytes) = lx.object(obj as usize) else { continue };
        let off = off as usize;
        if off > bytes.len() {
            continue;
        }
        let end = off.saturating_add(size as usize).min(bytes.len());
        out.push(Resource { rtype, id, data: bytes[off..end].to_vec() });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exepack1_repeats() {
        // "ab" three times, then one "c", then the end.
        let src = [3, 0, 2, 0, b'a', b'b', 1, 0, 1, 0, b'c', 0, 0, 0, 0];
        assert_eq!(unpack1(&src, 4096), b"abababc");
        assert_eq!(unpack1(&src, 4), b"abab");
        assert_eq!(unpack1(&[9, 0, 200], 4096), b"");
    }

    #[test]
    fn exepack2_all_forms() {
        let mut src = Vec::new();
        // Form 0, literals: four bytes.
        src.extend_from_slice(&[4 << 2, b'a', b'b', b'c', b'd']);
        // Form 0, run: five 'x'.
        src.extend_from_slice(&[0, 5, b'x']);
        // Form 2: length 3, offset 9 ("abc" again).
        let w: u16 = 2 | (9 << 4);
        src.extend_from_slice(&w.to_le_bytes());
        // Form 1: one literal 'Z', then length 4 at offset 1 (overlapping: "ZZZZ").
        let w: u16 = 1 | (1 << 2) | (1 << 4) | (1 << 7);
        src.extend_from_slice(&w.to_le_bytes());
        src.push(b'Z');
        // Form 3: two literals "pq", then length 5 at offset 2 ("pqpqp").
        let w: u16 = 3 | (2 << 2) | (5 << 6);
        let off: u16 = 2 << 4;
        src.extend_from_slice(&[w as u8, (w >> 8) as u8 | off as u8, (off >> 8) as u8]);
        src.extend_from_slice(b"pq");
        // The end.
        src.extend_from_slice(&[0, 0]);
        assert_eq!(unpack2(&src, 4096).unwrap(), b"abcdxxxxxabcZZZZZpqpqpqp");
    }

    #[test]
    fn exepack2_rejects_bad_offsets() {
        let w: u16 = 2 | (9 << 4);
        assert!(unpack2(&w.to_le_bytes(), 4096).is_err());
        assert_eq!(unpack2(&[], 4096).unwrap(), b"");
        // A literal run cut short is clamped.
        assert_eq!(unpack2(&[40 << 2, b'a'], 4096).unwrap(), b"a");
    }

    #[test]
    fn garbage_is_not_an_executable() {
        assert!(resources(b"").is_err());
        assert!(resources(b"MZ").is_err());
        let mut d = vec![0u8; 0x200];
        d[0] = b'M';
        d[1] = b'Z';
        d[0x3C] = 0x80;
        d[0x80] = b'L';
        d[0x81] = b'X';
        assert!(resources(&d).is_err());
        d[0x80 + 0x29] = 0x10; // 4096-byte pages, and nothing else
        d[0x80 + 0x54] = 3; // three resources in a table of zeros
        assert_eq!(resources(&d).unwrap().len(), 0);
    }
}
