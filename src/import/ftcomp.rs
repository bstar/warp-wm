//! IBM FTCOMP decompression, the codec of OS/2 PACK2 archives (the BUNDLE
//! files of a Warp 4 CD).
//!
//! Two stages. Stage 1 is a Huffman coder over a 433-symbol alphabet whose
//! tree is rebuilt per block from transmitted weights; it yields a stream of
//! length-prefixed chunks in which the byte 0x9E introduces a match token.
//! Stage 2 expands those tokens (LZ77) against the output so far, which is
//! primed with a 4986-byte preset dictionary. The dictionary is not in this
//! source: `preset_dictionary` recovers it from the CD's own UNPACK2.EXE.
//!
//! A port of the reverse-engineered decoder by DJm00n (gist
//! a55fa145a5a0c6f0f6d3940e64de4c7f). The tree construction, including its
//! sort, is reproduced exactly: the order of equal weights decides the codes.
//!
//! The input is untrusted. Every index is masked or checked, so malformed
//! data gives an error or garbage, never a panic.

use super::ftcomp_tables::{DESCRIPTOR_WEIGHTS, DIGITCHAIN_WEIGHTS, EXTRASTEP_TABLE, SYMBOL_CLASS};

const NSYM: usize = 433;
/// Node ids are index*4; ids below this are leaves.
const LEAF: u32 = (NSYM as u32) * 4;
/// Size of the node arrays: a power of two above the 866 nodes a tree has.
const NN: usize = 1024;
const MASK: usize = NN - 1;

pub const DICT_LEN: usize = 4986;
/// CRC-32 (zlib) of the preset dictionary.
pub const DICT_CRC: u32 = 0xC052_6328;
/// The dictionary opens with three synthetic runs of this length (spaces,
/// 0xFF, zeros); the rest is a piece of the unpacker's own data segment.
const DICT_RUN: usize = 320;

type R<T> = Result<T, &'static str>;

const BAD: &str = "corrupt FTCOMP data";

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Recover the preset dictionary from the image of an unpacker (UNPACK2.EXE):
/// it sits there uncompressed, starting at the C runtime's message table.
pub fn preset_dictionary(exe: &[u8]) -> Option<Vec<u8>> {
    const NEEDLE: &[u8] = b"<<NMSG>>";
    let tail = DICT_LEN - 3 * DICT_RUN;
    let mut from = 0;
    while let Some(i) = find(exe, NEEDLE, from) {
        if let Some(body) = exe.get(i..i + tail) {
            let mut dict = Vec::with_capacity(DICT_LEN);
            dict.resize(DICT_RUN, 0x20);
            dict.resize(2 * DICT_RUN, 0xFF);
            dict.resize(3 * DICT_RUN, 0);
            dict.extend_from_slice(body);
            if crc32(&dict) == DICT_CRC {
                return Some(dict);
            }
        }
        from = i + 1;
    }
    None
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() || needle.is_empty() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

#[inline]
fn ix(i: i32) -> usize {
    (i as usize) & MASK
}

#[inline]
fn nd(id: u32) -> usize {
    (id >> 2) as usize & MASK
}

#[derive(Clone)]
struct Tree {
    w: Vec<u32>,
    c0: Vec<u32>,
    c1: Vec<u32>,
    /// 9-bit lookup: node reached; doubles as the sort array during a build.
    nxt: Vec<u32>,
    /// 9-bit lookup: bits used.
    bits: Vec<u8>,
}

impl Tree {
    fn new() -> Tree {
        Tree { w: vec![0; NN], c0: vec![0; NN], c1: vec![0; NN], nxt: vec![0; NN], bits: vec![0; 512] }
    }

    fn clear_nodes(&mut self) {
        self.w.iter_mut().for_each(|v| *v = 0);
        self.c0.iter_mut().for_each(|v| *v = 0);
        self.c1.iter_mut().for_each(|v| *v = 0);
    }
}

#[inline]
fn wt(a: &[u32], w: &[u32], i: i32) -> u32 {
    w[nd(a[ix(i)])]
}

/// Sort a[first..=stack_base] (node ids) ascending by weight. Quicksort with
/// a Hoare partition, insertion sort for spans under 17, and its stack kept
/// in `a` after `stack_base`.
fn sort_range(a: &mut [u32], w: &[u32], stack_base: i32, first: i32) {
    a[ix(stack_base + 1)] = first as u32;
    a[ix(stack_base + 2)] = stack_base as u32;
    let mut sp = stack_base + 3;
    let mut guard = 0u32;
    loop {
        let mut hi = a[ix(sp - 1)] as i32;
        sp -= 2;
        let mut lo = a[ix(sp)] as i32;
        loop {
            guard += 1;
            if guard > 100_000 {
                return;
            }
            let next_lo;
            let mut next_hi = hi;
            if hi - lo < 0x11 {
                let mut ins_end = lo + 1;
                next_lo = hi;
                while ins_end <= hi {
                    let key = a[ix(ins_end)];
                    let kw = w[nd(key)];
                    let mut sf = lo;
                    if wt(a, w, lo) < kw {
                        loop {
                            if ins_end <= sf {
                                break;
                            }
                            sf += 1;
                            if wt(a, w, sf) >= kw {
                                break;
                            }
                        }
                    }
                    let mut k = ins_end;
                    while k > sf {
                        a[ix(k)] = a[ix(k - 1)];
                        k -= 1;
                    }
                    a[ix(sf)] = key;
                    ins_end += 1;
                }
            } else {
                let pw = wt(a, w, (hi + lo) >> 1);
                let (mut left, mut right) = (lo, hi);
                loop {
                    while left < NN as i32 && wt(a, w, left) < pw {
                        left += 1;
                    }
                    while right > 0 && pw < wt(a, w, right) {
                        right -= 1;
                    }
                    if left <= right {
                        a.swap(ix(left), ix(right));
                        left += 1;
                        right -= 1;
                    }
                    if left > right {
                        break;
                    }
                }
                if right - lo < hi - left {
                    next_lo = lo;
                    next_hi = right;
                    if left < hi {
                        a[ix(sp)] = left as u32;
                        a[ix(sp + 1)] = hi as u32;
                        sp += 2;
                    }
                } else {
                    next_lo = left;
                    if lo < right {
                        a[ix(sp)] = lo as u32;
                        a[ix(sp + 1)] = right as u32;
                        sp += 2;
                    }
                }
            }
            lo = next_lo;
            hi = next_hi;
            if next_lo >= next_hi {
                break;
            }
        }
        if stack_base + 1 == sp {
            return;
        }
    }
}

/// Build the Huffman tree from the leaf weights w[0..433] and fill the 9-bit
/// lookup. A 1 bit selects child 0.
fn build_tree(t: &mut Tree) -> R<()> {
    let Tree { w, c0, c1, nxt: a, bits } = t;
    let mut num: i32 = 0;
    let mut unit: i32 = 0;
    let mut chain: i32 = 0;
    let mut last_non_unit: u32 = 0;
    for i in 0..NSYM {
        let wo = (i * 4) as u32;
        let mut carry = wo;
        let wi = w[i];
        if wi != 0 {
            if wi == 1 {
                carry = last_non_unit;
                a[ix(num)] = a[ix(chain)];
                num += 1;
                a[ix(chain)] = wo;
                unit += 1;
                chain += 1;
            } else {
                a[ix(num)] = wo;
                num += 1;
            }
        }
        last_non_unit = carry;
    }
    if num == 0 {
        return Err(BAD);
    }
    if num == 1 {
        a[1] = a[ix(unit)];
        num = 2;
        a[ix(unit)] = last_non_unit;
        unit += 1;
        w[nd(last_non_unit)] = 1;
    }
    sort_range(a, w, num - 1, unit);

    let mut nxt_node = LEAF;
    let mut front: i32 = 0;
    if num != 2 {
        let mut remaining = num;
        loop {
            remaining -= 1;
            let na = a[ix(front)];
            let nb = a[ix(front + 1)];
            let mut slo = front + 2;
            front += 1;
            let mut mid = (num + slo) >> 1;
            let mw = w[nd(nb)] + w[nd(na)];
            let mut shi = num;
            let mut ins = mid;
            if slo < num {
                loop {
                    if wt(a, w, mid) < mw {
                        slo = mid + 1;
                        mid = shi;
                    }
                    ins = (slo + mid) >> 1;
                    let cont = slo < mid;
                    shi = mid;
                    mid = ins;
                    if !cont {
                        break;
                    }
                }
            }
            let cnt = (ins - 1) - front;
            for k in 0..cnt.max(0) {
                a[ix(front + k)] = a[ix(front + k + 1)];
            }
            a[ix(ins - 1)] = nxt_node;
            let n = nd(nxt_node);
            w[n] = mw & 0xFFFF;
            c0[n] = na;
            c1[n] = nb;
            nxt_node += 4;
            if remaining <= 2 {
                break;
            }
        }
    }
    let na = a[ix(front)];
    let nb = a[ix(front + 1)];
    let n = nd(nxt_node);
    w[n] = (w[nd(nb)] + w[nd(na)]) & 0xFFFF;
    c0[n] = na;
    c1[n] = nb;
    let root = nxt_node;
    for i in 0..512u32 {
        let mut used = 0u8;
        let mut node = root;
        let mut pref = i << 7;
        loop {
            node = if pref & 0x8000 != 0 { c0[nd(node)] } else { c1[nd(node)] };
            pref <<= 1;
            used += 1;
            if node < LEAF || used >= 9 {
                break;
            }
        }
        a[i as usize] = node;
        bits[i as usize] = used;
    }
    Ok(())
}

/// MSB-first bit reader with a 16-bit accumulator. Reads past the end give
/// zeros and, well past it, set `bad`.
struct BitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    acc: u32,
    cnt: i32,
    bad: bool,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn byte(&mut self) -> u32 {
        let b = match self.buf.get(self.pos) {
            Some(&b) => b as u32,
            None => {
                if self.pos > self.buf.len() + 64 {
                    self.bad = true;
                }
                0
            }
        };
        self.pos += 1;
        b
    }

    fn refill9(&mut self) {
        while self.cnt < 9 {
            let b = self.byte();
            self.acc |= b << (8 - self.cnt);
            self.cnt += 8;
        }
    }

    /// The next symbol (0..433).
    fn read_sym(&mut self, tree: &Tree) -> usize {
        self.refill9();
        let idx = ((self.acc >> 7) & 0x1FF) as usize;
        let bits = tree.bits[idx] as i32;
        self.acc = (self.acc << bits) & 0xFFFF;
        let mut node = tree.nxt[idx];
        self.cnt -= bits;
        let mut steps = 0;
        while node >= LEAF {
            if self.cnt <= 0 {
                self.acc = self.byte() << 8;
                self.cnt = 8;
            }
            self.cnt -= 1;
            node = if self.acc & 0x8000 != 0 { tree.c0[nd(node)] } else { tree.c1[nd(node)] };
            self.acc = (self.acc << 1) & 0xFFFF;
            steps += 1;
            if steps > 900 {
                self.bad = true;
                return 0;
            }
        }
        (node >> 2) as usize
    }
}

struct MruRing {
    buf: [u32; 32],
    idx: usize,
}

impl MruRing {
    fn new() -> MruRing {
        MruRing { buf: [0; 32], idx: 32 }
    }

    fn peek(&self, n: usize) -> u32 {
        self.buf[(self.idx + n) & 31]
    }

    fn push(&mut self, v: u32) {
        self.idx = self.idx.wrapping_sub(1) & 31;
        self.buf[self.idx] = v;
    }

    fn promote(&mut self, n: usize, v: u32) {
        for i in (0..n).rev() {
            self.buf[(self.idx + i + 1) & 31] = self.buf[(self.idx + i) & 31];
        }
        // Before the first push there is no head slot.
        if self.idx < 32 {
            self.buf[self.idx] = v;
        }
    }
}

struct MruRank {
    mru: u32,
    mru2: u32,
    ft21: bool,
}

impl MruRank {
    fn new(ft21: bool) -> MruRank {
        MruRank { mru: 0, mru2: 1, ft21 }
    }

    fn unrank(&mut self, dv: u32) -> u32 {
        let out = if dv == 0x100 {
            self.mru
        } else if !self.ft21 {
            dv
        } else if dv == 0x101 {
            self.mru2
        } else {
            let mut v = dv;
            let lo = self.mru.min(self.mru2);
            let hi = self.mru.max(self.mru2);
            if lo <= v {
                v += 1;
            }
            if hi <= v {
                v += 1;
            }
            v
        };
        if self.ft21 && dv != 0x100 {
            self.mru2 = self.mru;
        }
        self.mru = out;
        out
    }
}

const FT19: u8 = 1;
const FT21: u8 = 2;

/// Decoder state for one archive member; it persists across the blocks.
struct FtComp {
    live: Box<Tree>,
    backup: Box<Tree>,
    desc: Box<Tree>,
    digit: [Option<Box<Tree>>; 2],
    raw: [u32; NSYM],
    symclass: [u8; NSYM],
    extrastep: [u8; 129],
    mode: u8,
    virtual_position: usize,
    /// The preset dictionary, then everything decoded so far.
    out: Vec<u8>,
}

impl FtComp {
    fn new(dict: &[u8]) -> R<FtComp> {
        let mut live = Box::new(Tree::new());
        for (i, &w) in DESCRIPTOR_WEIGHTS.iter().enumerate() {
            live.w[i] = w as u32;
        }
        build_tree(&mut live)?;
        let desc = live.clone();
        let mut c = FtComp {
            backup: live.clone(),
            live,
            desc,
            digit: [None, None],
            raw: [0; NSYM],
            symclass: SYMBOL_CLASS,
            extrastep: EXTRASTEP_TABLE,
            mode: 0,
            virtual_position: dict.len(),
            out: dict.to_vec(),
        };
        c.set_mode(FT19)?;
        Ok(c)
    }

    fn set_mode(&mut self, mode: u8) -> R<()> {
        if self.mode == mode {
            return Ok(());
        }
        self.mode = mode;
        let ft21 = mode >= FT21;
        self.symclass[320] = ft21 as u8;
        self.extrastep[64] = if ft21 { 2 } else { 0 };
        let slot = (mode - 1) as usize & 1;
        if self.digit[slot].is_none() {
            let t = &mut self.live;
            t.clear_nodes();
            for (i, &w) in DIGITCHAIN_WEIGHTS.iter().enumerate() {
                t.w[i] = w as u32;
            }
            if ft21 {
                t.w[252] = 4;
                t.w[253] = 4;
                t.w[254] = 0;
                t.w[255] = 0;
                t.w[257] = 0x78;
            }
            build_tree(t)?;
            self.digit[slot] = Some(t.clone());
        }
        Ok(())
    }

    fn scaled(&mut self, mult0: u32, mult1: u32) {
        let t = &mut self.live;
        t.clear_nodes();
        let mut maxw = 0;
        for i in 0..NSYM {
            let r = self.raw[i];
            if r != 0 {
                let v = (r * if self.symclass[i] == 0 { mult0 } else { mult1 }) & 0xFFFF;
                t.w[i] = v;
                maxw = maxw.max(v);
            }
        }
        if maxw >= 0x100 {
            let scale = 0xFFFF / maxw;
            for i in 0..NSYM {
                let w = t.w[i];
                let mut v = (w * scale) >> 8;
                if w != 0 && v == 0 {
                    v = 1;
                }
                t.w[i] = v;
            }
        }
    }

    fn scale_frequencies(&mut self, m: [u32; 4]) -> R<()> {
        self.scaled(m[0], m[1]);
        build_tree(&mut self.live)?;
        self.backup = self.live.clone();
        if m[2] != m[1] || m[0] != m[3] {
            if m[2] != 0 || m[3] != 0 {
                self.scaled(m[3], m[2]);
            }
            build_tree(&mut self.live)?;
        }
        Ok(())
    }

    /// Stage 1: `buf[pos..]` starts right after a block's tag. Returns the
    /// token stream and the position after the block.
    fn stage1(&mut self, buf: &[u8], pos: usize) -> R<(Vec<u8>, usize)> {
        let at = |i: usize| buf.get(i).copied().ok_or(BAD);
        let len_field = at(pos)? as usize | (at(pos + 1)? as usize) << 8;
        if len_field == 0xFFFF {
            // A stored block.
            let n = at(pos + 2)? as usize | (at(pos + 3)? as usize) << 8;
            let body = buf.get(pos + 4..pos + 4 + n).ok_or(BAD)?;
            return Ok((body.to_vec(), pos + 4 + n));
        }
        let m = [at(pos + 2)? as u32, at(pos + 3)? as u32, at(pos + 4)? as u32, at(pos + 5)? as u32];
        let mut br = BitReader { buf, pos: pos + 6, acc: 0, cnt: 0, bad: false };
        let mut sym = 0;
        while sym < NSYM {
            let val = br.read_sym(&self.desc);
            if val == 0x100 {
                // A run of 16 zero weights.
                let n = 16.min(NSYM - sym);
                self.raw[sym..sym + n].iter_mut().for_each(|v| *v = 0);
                sym += n;
            } else {
                self.raw[sym] = (val & 0xFF) as u32;
                sym += 1;
            }
            if br.bad {
                return Err(BAD);
            }
        }
        self.scale_frequencies(m)?;

        let ft21 = self.mode >= FT21;
        let live = &*self.live;
        let backup = &*self.backup;
        let digit = self.digit[(self.mode - 1) as usize & 1].as_deref().ok_or(BAD)?;
        let symclass = &self.symclass;
        let extrastep = &self.extrastep;
        let es = |v: u8| extrastep.get(v as usize).copied().unwrap_or(3);

        let mut out = vec![0u8; len_field + 8];
        macro_rules! rd {
            ($i:expr) => {
                *out.get($i as usize).ok_or(BAD)?
            };
        }
        macro_rules! wr {
            ($i:expr, $v:expr) => {
                *out.get_mut($i as usize).ok_or(BAD)? = $v as u8
            };
        }
        let mut ring_len = MruRing::new();
        let mut ring_dist = MruRing::new();
        let mut gate = self.virtual_position as i64;
        let gate_on = ft21;
        let mut mtf_single = MruRank::new(ft21);
        let mut mtf0 = MruRank::new(ft21);
        let mut mtf1 = MruRank::new(ft21);
        let mut mtf2 = MruRank::new(ft21);
        let mut mtf_chain = MruRank::new(ft21);
        let mut mtf_alt = MruRank::new(ft21);
        let mut last_form = 0;
        let mut alt = false;
        let mut table_sel = 0u8;
        let mut state = 0u8;
        let mut op = 0usize;
        while op < len_field {
            if br.bad {
                return Err(BAD);
            }
            if state == 0 {
                let sym = br.read_sym(if table_sel != 0 { live } else { backup });
                table_sel = symclass[sym.min(NSYM - 1)];
                if sym < 0x100 {
                    // A literal.
                    gate += 1;
                    wr!(op, sym);
                    op += 1;
                    if sym == 0x9E && ft21 {
                        wr!(op, 0xFF);
                        op += 1;
                    }
                } else if sym < 385 {
                    // A match length class.
                    let lco = (sym - 0x100) as u8;
                    wr!(op, 0x9E);
                    wr!(op + 1, lco);
                    state = es(lco);
                    if state != 0 {
                        if state <= 2 {
                            gate += (lco as i64 & 0x3F) + 3;
                        }
                        alt = lco == 0x40 && ft21;
                        ring_len.push(op as u32 + 1);
                    }
                    op += 2;
                } else if sym < 401 {
                    // Repeat a recent two-byte value from the stream.
                    let q = (op as isize + 383 - sym as isize) as usize;
                    let lo = rd!(q);
                    let hi = rd!(q.wrapping_add(1));
                    wr!(op, lo);
                    wr!(op + 1, hi);
                    gate += if lo == 0x9E { 1 } else { 2 };
                    ring_dist.push(lo as u32 | (hi as u32) << 8);
                    op += 2;
                } else if sym > 416 {
                    // Replay a whole recent match token.
                    wr!(op, 0x9E);
                    let dst = op + 1;
                    let n = sym - 417;
                    let src = ring_len.peek(n) as usize;
                    let s0 = rd!(src);
                    let s1 = rd!(src + 1);
                    wr!(dst, s0);
                    wr!(dst + 1, s1);
                    let mut adv = op + 3;
                    if s0 == 0x80 {
                        let (s2, s3) = (rd!(src + 2), rd!(src + 3));
                        wr!(dst + 2, s2);
                        wr!(dst + 3, s3);
                        adv = op + 5;
                    } else if s0 & 0x40 != 0 {
                        let s2 = rd!(src + 2);
                        wr!(dst + 2, s2);
                        adv = op + 4;
                    }
                    let s0 = rd!(src);
                    gate += if es(s0) < 3 { (s0 as i64 & 0x3F) + 3 } else { rd!(src + 1) as i64 + 0x43 };
                    ring_len.promote(n, op as u32 + 1);
                    op = adv;
                } else {
                    // 401..=416: replay a recent distance word.
                    let n = sym - 401;
                    let wv = ring_dist.peek(n);
                    wr!(op, wv & 0xFF);
                    wr!(op + 1, wv >> 8);
                    gate += if wv & 0xFF == 0x9E { 1 } else { 2 };
                    ring_dist.promote(n, wv);
                    op += 2;
                }
            } else if state > 2 {
                // A long match: a chain of three digits.
                let mut d = br.read_sym(digit) as u32;
                state += 1;
                if state == 6 {
                    state = 0;
                    d = mtf_chain.unrank(d);
                } else if ft21 {
                    d = if d < 0x100 { d + 2 } else { d - 0x100 };
                    if state == 4 {
                        gate += d as i64 + 0x43;
                    }
                } else if d == 0x100 {
                    d = 0;
                } else {
                    d += 1;
                }
                wr!(op, d & 0xFF);
                op += 1;
            } else {
                let mut imm = 0;
                let mut form = 0;
                if state == 2 {
                    br.refill9();
                    let acc = br.acc;
                    let hi8 = (acc >> 8) & 0xFF;
                    let nb;
                    if alt {
                        imm = (acc >> 14) & 3;
                        nb = 2;
                        form = last_form;
                    } else if acc & 0x8000 == 0 {
                        imm = (hi8 & 0x78) >> 3;
                        nb = 5;
                        form = 0;
                    } else if gate_on && gate < 20736 {
                        imm = (hi8 & 0x7E) >> 1;
                        nb = 7;
                        form = 1;
                    } else if acc & 0x4000 != 0 {
                        if gate_on && gate < 37120 {
                            imm = hi8 & 0x3F;
                            nb = 8;
                        } else {
                            imm = (acc & 0x3F80) >> 7;
                            nb = 9;
                        }
                        form = 2;
                    } else {
                        imm = hi8 & 0x3F;
                        nb = 8;
                        form = 1;
                    }
                    br.acc = (acc << nb) & 0xFFFF;
                    br.cnt -= nb;
                    last_form = form;
                }
                let d = br.read_sym(digit) as u32;
                if state == 1 {
                    wr!(op, mtf_single.unrank(d) & 0xFF);
                    op += 1;
                } else {
                    let (sh, v) = if alt {
                        (2, mtf_alt.unrank(d) + 0x40)
                    } else if form == 0 {
                        (4, mtf0.unrank(d) + 0x10)
                    } else if form == 1 {
                        (6, mtf1.unrank(d) + 0x44)
                    } else {
                        let u = mtf2.unrank(d);
                        if gate_on && gate < 37120 {
                            (6, u + 0x144)
                        } else {
                            (7, u + 0xA2)
                        }
                    };
                    let v = (v << sh) + imm;
                    wr!(op, v & 0xFF);
                    wr!(op + 1, (v >> 8) & 0xFF);
                    op += 2;
                }
                state = 0;
            }
        }
        out.truncate(op);
        let consumed = (br.cnt.max(0) >> 3) as usize;
        Ok((out, br.pos.saturating_sub(consumed)))
    }

    fn copy(&mut self, dist: usize, length: usize) {
        // Before the dictionary there is nothing: zeros.
        let mut from = self.out.len() as isize - 1 - dist as isize;
        for _ in 0..length {
            let b = if from >= 0 { self.out[from as usize] } else { 0 };
            self.out.push(b);
            from += 1;
        }
    }

    /// Stage 2: expand the token stream onto `self.out`, which may not grow
    /// past `limit` bytes.
    fn stage2(&mut self, s1: &[u8], limit: usize) -> R<()> {
        let lit_esc = if self.mode >= FT21 { 0xFF } else { 0x40 };
        let at = |i: usize| s1.get(i).copied().ok_or(BAD);
        let mut p = 0;
        while p < s1.len() {
            let clen = at(p)? as usize | (at(p + 1)? as usize) << 8;
            p += 2;
            let end = (p + clen).min(s1.len());
            if at(p)? == 0 {
                // A stored chunk.
                if end > p + 1 {
                    self.out.extend_from_slice(&s1[p + 1..end]);
                }
                if self.out.len() > limit {
                    return Err("FTCOMP member larger than declared");
                }
                p = end;
                continue;
            }
            let mut s = p + 1;
            while s < end {
                let e = match s1[s..end].iter().position(|&b| b == 0x9E) {
                    Some(k) => s + k,
                    None => {
                        self.out.extend_from_slice(&s1[s..end]);
                        break;
                    }
                };
                self.out.extend_from_slice(&s1[s..e]);
                let flag = at(e + 1)?;
                if flag == lit_esc {
                    self.out.push(0x9E);
                    s = e + 2;
                } else if flag == 0x80 {
                    self.copy(at(e + 3)? as usize | (at(e + 4)? as usize) << 8, at(e + 2)? as usize + 0x43);
                    s = e + 5;
                } else if flag & 0x40 == 0 {
                    self.copy(at(e + 2)? as usize, flag as usize + 3);
                    s = e + 3;
                } else {
                    self.copy(at(e + 2)? as usize | (at(e + 3)? as usize) << 8, (flag as usize & 0x3F) + 3);
                    s = e + 4;
                }
                if self.out.len() > limit {
                    return Err("FTCOMP member larger than declared");
                }
            }
            if self.out.len() > limit {
                return Err("FTCOMP member larger than declared");
            }
            p = end;
        }
        Ok(())
    }

    /// The run-length pass that follows stage 2 in an fT21 block. No fT21
    /// data was at hand to test this against.
    fn rle21(&mut self, data: &[u8]) -> R<Vec<u8>> {
        let total = data.len();
        let marker = *data.first().ok_or(BAD)?;
        if marker == 0xFF {
            return Ok(data[1..].to_vec());
        }
        if total < 3 {
            return Err(BAD);
        }
        let cnt = data[1] as usize | (data[2] as usize) << 8;
        let tail = total.wrapping_sub(cnt) & 0xFFFF;
        if tail > total {
            return Err(BAD);
        }
        let t = &mut self.live;
        for i in 0..256 {
            t.nxt[i] = (i * 4) as u32;
            t.w[i] = 0;
        }
        for &b in &data[..tail] {
            t.w[b as usize] += 1;
        }
        sort_range(&mut t.nxt, &t.w, 0xFF, 0);
        for i in 0..256 {
            let n = nd(t.nxt[i]);
            t.w[n] = 0xFF - i as u32;
        }
        let mut out = Vec::new();
        let mut tp = tail;
        let mut sp = 3;
        while sp < tail {
            let b = data[sp];
            if b == marker {
                let rank = t.w[*data.get(tp).ok_or(BAD)? as usize];
                tp += 1;
                if rank == 0xFF {
                    out.push(marker);
                } else {
                    let v = *data.get(sp + 1).ok_or(BAD)?;
                    out.resize(out.len() + rank as usize + 4, v);
                    sp += 1;
                }
            } else {
                out.push(b);
            }
            sp += 1;
        }
        Ok(out)
    }
}

/// Decode one FTCOMP stream: four marker bytes, then blocks tagged "fT19"
/// (or "fT21"). `expect` is the length the archive declares; decoding stops
/// with an error rather than produce much more than that.
pub fn decode(data: &[u8], dict: &[u8], expect: usize) -> R<Vec<u8>> {
    if data.len() < 4 {
        return Err(BAD);
    }
    let tag_at = |pos: usize| match data.get(pos..pos + 4) {
        Some(b"fT19") => FT19,
        Some(b"fT21") => FT21,
        _ => 0,
    };
    if tag_at(4) == 0 {
        // Tiny files are stored: the marker, then the bytes.
        return Ok(data[4..].to_vec());
    }
    let mut c = FtComp::new(dict)?;
    let limit = dict.len() + expect + 0x1_0000;
    let mut result = Vec::with_capacity(expect.min(1 << 26));
    let mut pos = 4;
    while pos + 4 <= data.len() {
        let mode = tag_at(pos);
        if mode == 0 {
            break;
        }
        c.set_mode(mode)?;
        let (s1, next) = c.stage1(data, pos + 4)?;
        if next <= pos {
            return Err(BAD);
        }
        pos = next;
        let start = c.out.len();
        c.stage2(&s1, limit)?;
        c.virtual_position += c.out.len() - start;
        if mode == FT21 {
            let raw = c.out[start..].to_vec();
            result.extend_from_slice(&c.rle21(&raw)?);
        } else {
            result.extend_from_slice(&c.out[start..]);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn stored_member_and_garbage() {
        let dict = vec![0u8; DICT_LEN];
        assert_eq!(decode(&[0x80, 0x60, 0, 0, b'a', b'b', b'c'], &dict, 3).unwrap(), b"abc");
        assert!(decode(&[1, 2], &dict, 0).is_err());
        // Random bytes behind a block tag must not panic, whatever they give.
        let mut junk = b"\x80\x60\0\0fT19".to_vec();
        let mut x = 12345u32;
        for _ in 0..4000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            junk.push((x >> 16) as u8);
        }
        for cut in [8, 9, 14, 15, 100, 4008] {
            let _ = decode(&junk[..cut], &dict, 1 << 16);
        }
    }

    #[test]
    fn dictionary_is_not_found_in_other_data() {
        assert!(preset_dictionary(b"nothing here <<NMSG>> either").is_none());
        assert!(preset_dictionary(&vec![b'<'; 9000]).is_none());
    }

    #[test]
    fn a_tree_decodes_its_own_codes() {
        // Two symbols of equal weight: one bit each.
        let mut t = Tree::new();
        t.w[65] = 10;
        t.w[66] = 10;
        build_tree(&mut t).unwrap();
        let data = [0b1010_0000u8, 0, 0];
        let mut br = BitReader { buf: &data, pos: 0, acc: 0, cnt: 0, bad: false };
        let a = br.read_sym(&t);
        let b = br.read_sym(&t);
        assert_ne!(a, b);
        assert!(a == 65 || a == 66);
        assert_eq!(br.read_sym(&t), a);
        let mut empty = Tree::new();
        assert!(build_tree(&mut empty).is_err());
    }
}
