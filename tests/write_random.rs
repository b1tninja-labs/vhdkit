//! Randomized differential test of [`Session`] (`vhdx.write.crash`, `.alloc`, `.bitmap`, `.log`):
//! random writes, flushes, reopens and cuts on dynamic, fixed and differencing images against a
//! model of the disk.
//!
//! Two readers judge every recovered image. One is this crate's. The other is the oracle below,
//! written from [MS-VHDX] 2.2.2, 2.3 and 2.5 alone, with the replay following the steps of 2.3.3 to
//! the letter; it shares no code with the crate, the CRC-32C included. It also checks the layout
//! rules the reader does not have to: present blocks clear of every structure and of each other, a
//! sector bitmap block under every partially present one.
//!
//! The fault model: a cut makes one store operation and all after it fail. What survives is every
//! flushed operation and any subset of the unflushed ones, in any order, each write torn at any set
//! of 512-byte sectors.
//!
//! `VHDKIT_RANDOM_TRIALS` sets the trials of each shape (default 2); `VHDKIT_RANDOM_SEED` the
//! first seed.
#![cfg(feature = "write")]
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::unreadable_literal
)]

extern crate alloc;

mod common;
#[path = "common/fault.rs"]
mod fault;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use common::guid;
use fault::Disk;
use vhdkit::disk::{Image, OpenOptions};
use vhdkit::write::{
    ChildIdentity, ChildOptions, CreateOptions, NewIdentity, ParentPaths, Session, SessionIdentity,
    SessionOptions, create, create_child,
};
use vhdkit::{ByteSource, ByteStore, Error};

const KB: u64 = 1024;
const MB: u64 = 1 << 20;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// ---------------------------------------------------------------------------------------------
// The store.

enum Op {
    Write(u64, Vec<u8>),
    SetLen(u64),
}

#[derive(Default)]
struct State {
    stable: Disk,
    current: Disk,
    pending: Vec<Op>,
    /// Operations left before the cut.
    fuse: Option<u64>,
    /// The logical sector size: what a torn payload write keeps whole.
    sector: usize,
}

impl State {
    fn tick(&mut self) -> Result<(), Error> {
        match &mut self.fuse {
            Some(0) => Err(Error::Source),
            Some(n) => {
                *n -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

#[derive(Clone, Default)]
struct Store(Rc<RefCell<State>>);

impl Store {
    fn new(disk: &Disk) -> Self {
        Self(Rc::new(RefCell::new(State {
            stable: disk.fresh(),
            current: disk.fresh(),
            pending: Vec::new(),
            fuse: None,
            sector: 512,
        })))
    }

    fn arm(&self, ops: u64) {
        self.0.borrow_mut().fuse = Some(ops);
    }

    fn disarm(&self) {
        self.0.borrow_mut().fuse = None;
    }

    /// Cut the power: what is on the medium now.
    fn cut(&self, rng: &mut Rng) {
        let mut s = self.0.borrow_mut();
        let mut disk = s.stable.fresh();
        let mut order: Vec<usize> = (0..s.pending.len()).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, rng.below(i as u64 + 1) as usize);
        }
        // One cut loses little, another much.
        let keep = rng.below(9);
        for i in order {
            let whole = rng.below(8) < keep;
            let torn = !whole && rng.below(3) == 0;
            if !whole && !torn {
                continue;
            }
            match &s.pending[i] {
                Op::SetLen(len) => {
                    if *len > disk.len {
                        disk.len = *len;
                    }
                }
                Op::Write(at, bytes) => {
                    if whole {
                        disk.put(*at, bytes);
                    } else {
                        // The log and the headers have to stand tearing at 512 bytes; disk
                        // data is promised per logical sector.
                        let log = [&b"loge"[..], b"data", b"desc", b"head"]
                            .iter()
                            .any(|&sig| bytes.starts_with(sig));
                        let unit = if log { 512 } else { s.sector };
                        for (j, piece) in bytes.chunks(unit).enumerate() {
                            if rng.below(2) == 0 {
                                disk.put(at + (j * unit) as u64, piece);
                            }
                        }
                    }
                }
            }
        }
        s.stable = disk.fresh();
        s.current = disk;
        s.pending.clear();
        s.fuse = None;
    }

    fn disk(&self) -> Disk {
        self.0.borrow().current.fresh()
    }
}

impl ByteSource for Store {
    fn len(&self) -> u64 {
        self.0.borrow().current.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.0.borrow().current.read_at(offset, buf)
    }
}

impl ByteStore for Store {
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        let mut s = self.0.borrow_mut();
        s.tick()?;
        assert!(offset + buf.len() as u64 <= s.current.len, "write past end");
        s.current.put(offset, buf);
        s.pending.push(Op::Write(offset, buf.to_vec()));
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> Result<(), Error> {
        let mut s = self.0.borrow_mut();
        s.tick()?;
        assert!(len >= s.current.len, "the writer shrank the file");
        s.current.len = len;
        s.pending.push(Op::SetLen(len));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        let mut s = self.0.borrow_mut();
        s.tick()?;
        let s = &mut *s;
        for op in s.pending.drain(..) {
            match op {
                Op::SetLen(len) => s.stable.len = s.stable.len.max(len),
                Op::Write(at, bytes) => s.stable.put(at, &bytes),
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// The oracle.

fn crc32c(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    !data
        .iter()
        .fold(!0u32, |c, &b| (c >> 8) ^ table[usize::from((c as u8) ^ b)])
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn checksummed(b: &[u8]) -> bool {
    let mut zeroed = b.to_vec();
    zeroed[4..8].fill(0);
    crc32c(&zeroed) == u32_at(b, 4)
}

struct Entry {
    start: u64,
    length: u64,
    tail: u64,
    sequence: u64,
    flushed: u64,
    last: u64,
    /// File offset and the bytes, `None` for a zero descriptor with its length.
    writes: Vec<(u64, u64, Option<Vec<u8>>)>,
}

/// 2.3.1: the entry at `pos` of the ring, if every rule of 2.3.1.1 to 2.3.1.4 holds.
fn entry(ring: &[u8], pos: u64, guid: &[u8]) -> Option<Entry> {
    let size = ring.len() as u64;
    let sector = |i: u64| {
        let at = ((pos + i * 4096) % size) as usize;
        &ring[at..at + 4096]
    };
    let head = sector(0);
    if &head[..4] != b"loge" {
        return None;
    }
    let length = u64::from(u32_at(head, 8));
    let tail = u64::from(u32_at(head, 12));
    let sequence = u64_at(head, 16);
    let count = u64::from(u32_at(head, 24));
    if length == 0
        || length % 4096 != 0
        || length > size
        || tail % 4096 != 0
        || sequence == 0
        || u32_at(head, 28) != 0
        || &head[32..48] != guid
        || u64_at(head, 48) % MB != 0
        || u64_at(head, 56) % MB != 0
    {
        return None;
    }
    let all: Vec<u8> = (0..length / 4096)
        .flat_map(|i| sector(i).to_vec())
        .collect();
    if !checksummed(&all) {
        return None;
    }
    let descriptor_sectors = (64 + count * 32).div_ceil(4096);
    let mut data = descriptor_sectors * 4096;
    let mut writes = Vec::new();
    for i in 0..count {
        let d = all.get((64 + i * 32) as usize..(96 + i * 32) as usize)?;
        let offset = u64_at(d, 16);
        if u64_at(d, 24) != sequence || offset % 4096 != 0 {
            return None;
        }
        if &d[..4] == b"zero" {
            if u32_at(d, 4) != 0 || u64_at(d, 8) % 4096 != 0 {
                return None;
            }
            writes.push((offset, u64_at(d, 8), None));
        } else if &d[..4] == b"desc" {
            let s = all.get(data as usize..data as usize + 4096)?;
            data += 4096;
            let seq = (u64::from(u32_at(s, 4)) << 32) | u64::from(u32_at(s, 4092));
            if &s[..4] != b"data" || seq != sequence {
                return None;
            }
            let mut bytes = d[8..16].to_vec();
            bytes.extend_from_slice(&s[8..4092]);
            bytes.extend_from_slice(&d[4..8]);
            writes.push((offset, 4096, Some(bytes)));
        } else {
            return None;
        }
    }
    (data == length).then_some(Entry {
        start: pos,
        length,
        tail,
        sequence,
        flushed: u64_at(head, 48),
        last: u64_at(head, 56),
        writes,
    })
}

/// 2.3.3, steps 1 to 7.
fn active_sequence(ring: &[u8], guid: &[u8]) -> Vec<Entry> {
    let size = ring.len() as u64;
    let mut candidate: Vec<Entry> = Vec::new();
    let (mut current_tail, mut old_tail) = (0u64, 0u64);
    for _ in 0..2 * size / 4096 {
        let mut current: Vec<Entry> = Vec::new();
        let mut head = current_tail;
        let mut total = 0;
        while let Some(e) = entry(ring, head, guid) {
            if current.last().is_some_and(|p| p.sequence + 1 != e.sequence)
                || total + e.length > size
            {
                break;
            }
            total += e.length;
            head = (head + e.length) % size;
            current.push(e);
        }
        let valid = current
            .last()
            .is_some_and(|h| current.iter().any(|e| e.start == h.tail));
        let next = if valid {
            head
        } else {
            (current_tail + 4096) % size
        };
        if valid
            && candidate
                .last()
                .is_none_or(|c| current.last().is_some_and(|h| h.sequence > c.sequence))
        {
            candidate = current;
        }
        current_tail = next;
        // Step 7 says "less than". Entries that fill the ring exactly leave the tail where it was,
        // which by that wording repeats for ever, so equal stops too, as the crate has it
        // (`src/log.rs`). An append-only ring reaches that layout in the ordinary course of use.
        if current_tail <= old_tail {
            let tail = candidate.last().map_or(0, |h| h.tail);
            let from = candidate.iter().position(|e| e.start == tail).unwrap_or(0);
            return candidate.split_off(from);
        }
        old_tail = current_tail;
    }
    panic!("the replay procedure of 2.3.3 did not stop");
}

/// A VHDX file as a reader that follows the text sees it.
struct Oracle {
    disk: Disk,
    overlay: BTreeMap<u64, Vec<u8>>,
    len: u64,
    block_size: u64,
    sector: u64,
    size: u64,
    has_parent: bool,
    bat: (u64, u64),
    extents: Vec<(u64, u64)>,
}

impl Oracle {
    fn bytes(&self, at: u64, len: usize) -> Vec<u8> {
        assert!(at + len as u64 <= self.len, "oracle: read past the end");
        let mut out = vec![0; len];
        let mut done = 0;
        while done < len {
            let pos = at + done as u64;
            let page = pos - pos % 4096;
            let within = (pos - page) as usize;
            let n = (4096 - within).min(len - done);
            if let Some(bytes) = self.overlay.get(&page) {
                out[done..done + n].copy_from_slice(&bytes[within..within + n]);
            } else if pos < self.disk.len {
                let have = (self.disk.len - pos).min(n as u64) as usize;
                self.disk.read_at(pos, &mut out[done..done + have]).unwrap();
            }
            done += n;
        }
        out
    }

    fn open(disk: Disk) -> Self {
        // 2.2.2: the valid header with the greater SequenceNumber.
        let header = [64 * KB, 128 * KB]
            .iter()
            .filter_map(|&at| {
                let mut h = vec![0; 4096];
                disk.read_at(at, &mut h).ok()?;
                (&h[..4] == b"head" && checksummed(&h)).then_some(h)
            })
            .max_by_key(|h| u64_at(h, 8))
            .expect("oracle: no current header");
        let len = disk.len;
        let mut this = Self {
            disk,
            overlay: BTreeMap::new(),
            len,
            block_size: 0,
            sector: 0,
            size: 0,
            has_parent: false,
            bat: (0, 0),
            extents: Vec::new(),
        };
        let log_guid = header[48..64].to_vec();
        let log_length = u64::from(u32_at(&header, 68));
        let log_offset = u64_at(&header, 72);
        if log_guid != [0; 16] {
            let ring = this.bytes(log_offset, log_length as usize);
            let sequence = active_sequence(&ring, &log_guid);
            let head = sequence.last().expect("oracle: no valid log sequence");
            assert!(this.len >= head.flushed, "oracle: file truncated");
            let last = head.last;
            for e in &sequence {
                for (at, n, bytes) in &e.writes {
                    this.len = this.len.max(at + n);
                    for i in 0..n / 4096 {
                        let page = bytes.clone().unwrap_or_else(|| vec![0; 4096]);
                        this.overlay.insert(at + i * 4096, page);
                    }
                }
            }
            this.len = this.len.max(last);
        }
        // 2.2.3: the region table.
        let table = [192 * KB, 256 * KB]
            .iter()
            .map(|&at| this.bytes(at, 64 * KB as usize))
            .find(|t| &t[..4] == b"regi" && checksummed(t))
            .expect("oracle: no region table");
        let mut metadata = (0, 0);
        if log_length != 0 {
            this.extents.push((log_offset, log_length));
        }
        for i in 0..u32_at(&table, 8) as usize {
            let e = &table[16 + 32 * i..48 + 32 * i];
            let region = (u64_at(e, 16), u64::from(u32_at(e, 24)));
            this.extents.push(region);
            // The BAT region GUID begins 2DC27766, the metadata region's 8B7CA206.
            match u32_at(e, 0) {
                0x2DC2_7766 => this.bat = region,
                0x8B7C_A206 => metadata = region,
                _ => {}
            }
        }
        // 2.6.1, 2.6.2.
        let md = this.bytes(metadata.0, 64 * KB as usize);
        for i in 0..usize::from(u16_at(&md, 10)) {
            let e = &md[32 + 32 * i..64 + 32 * i];
            let at = metadata.0 + u64::from(u32_at(e, 16));
            let item = this.bytes(at, u32_at(e, 20) as usize);
            match u32_at(e, 0) {
                0xCAA1_6737 => {
                    this.block_size = u64::from(u32_at(&item, 0));
                    this.has_parent = u32_at(&item, 4) & 2 != 0;
                }
                0x2FA5_4224 => this.size = u64_at(&item, 0),
                0x8141_BF1D => this.sector = u64::from(u32_at(&item, 0)),
                _ => {}
            }
        }
        this
    }

    fn chunk_ratio(&self) -> u64 {
        (1 << 23) * self.sector / self.block_size
    }

    /// State and file offset of BAT entry `index` (2.5.1).
    fn bat_entry(&self, index: u64) -> (u64, u64) {
        assert!(8 * index + 8 <= self.bat.1, "oracle: BAT index");
        let raw = u64_at(&self.bytes(self.bat.0 + 8 * index, 8), 0);
        assert_eq!((raw >> 3) & 0x1FFFF, 0, "oracle: reserved BAT bits");
        (raw & 7, (raw >> 20) * MB)
    }

    /// The layout rules of 2.2.3.2, 2.5.1 and 2.5.1.2.
    fn check_layout(&self) {
        let ratio = self.chunk_ratio();
        let blocks = self.size.div_ceil(self.block_size);
        let mut all = self.extents.clone();
        let mut present = |offset: u64, len: u64| {
            assert!(offset >= MB && offset + len <= self.len, "oracle: {offset}");
            all.push((offset, len));
        };
        for block in 0..blocks {
            let (state, offset) = self.bat_entry(block + block / ratio);
            assert!(state != 4 && state != 5, "oracle: reserved state");
            if state == 6 || state == 7 {
                present(offset, self.block_size);
            }
            if state == 7 {
                assert!(self.has_parent);
                let chunk = block / ratio;
                assert_eq!(self.bat_entry(chunk * (ratio + 1) + ratio).0, 6);
            }
        }
        if self.has_parent {
            for chunk in 0..blocks.div_ceil(ratio) {
                let (state, offset) = self.bat_entry(chunk * (ratio + 1) + ratio);
                assert!(state == 0 || state == 6, "oracle: bitmap state");
                if state == 6 {
                    present(offset, MB);
                }
            }
        }
        all.retain(|&(_, len)| len != 0);
        all.sort_unstable();
        for w in all.windows(2) {
            assert!(w[0].0 + w[0].1 <= w[1].0, "oracle: overlap {w:?}");
        }
    }

    /// One logical sector of the virtual disk (2.4, 2.5.1.1); `parents` nearest first.
    fn read(&self, sector: u64, parents: &[Oracle]) -> Vec<u8> {
        let n = self.sector as usize;
        let up = || match parents.split_first() {
            Some((p, rest)) if sector * self.sector < p.size => p.read(sector, rest),
            _ => vec![0; n],
        };
        let pos = sector * self.sector;
        let block = pos / self.block_size;
        let ratio = self.chunk_ratio();
        let (state, offset) = self.bat_entry(block + block / ratio);
        match state {
            0 if self.has_parent => up(),
            6 => self.bytes(offset + pos % self.block_size, n),
            7 => {
                let chunk = block / ratio;
                let (_, bitmap) = self.bat_entry(chunk * (ratio + 1) + ratio);
                let bit = sector % (1 << 23);
                if (self.bytes(bitmap + bit / 8, 1)[0] >> (bit % 8)) & 1 == 1 {
                    self.bytes(offset + pos % self.block_size, n)
                } else {
                    up()
                }
            }
            _ => vec![0; n],
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The driver.

#[derive(Clone, Copy)]
struct Shape {
    name: &'static str,
    size: u64,
    block: u64,
    sector: u64,
    fixed: bool,
    /// Differencing files above the base: 0 for a fixed or dynamic image.
    depth: u32,
    /// Blocks writes go to; the rest are left alone.
    hot: &'static [u64],
    steps: u32,
    /// Writes of one sector over many blocks with no flush between, now and then.
    burst: u64,
    /// The leaf starts with `LogLength` zero.
    no_log: bool,
    /// How many times rarer than usual a session ends, so that its log goes round the ring.
    calm: u64,
}

fn fill(sector_size: u64, sector: u64, tag: u32) -> Vec<u8> {
    let mut out = vec![0; sector_size as usize];
    if tag != 0 {
        for piece in out.chunks_exact_mut(8) {
            piece[..4].copy_from_slice(&tag.to_le_bytes());
            piece[4..].copy_from_slice(&(sector as u32).to_le_bytes());
        }
    }
    out
}

/// What each tracked sector may hold: the value at the last flush, then every later one.
#[derive(Default)]
struct Model {
    base: BTreeMap<u64, u32>,
    /// Blocks of the leaf whose state hides the parent: they start as zeros.
    zeroed: BTreeSet<u64>,
    per_block: u64,
    sectors: BTreeMap<u64, Vec<u32>>,
    dirty: BTreeSet<u64>,
    next_tag: u32,
}

impl Model {
    fn track(&mut self, sector: u64) -> &mut Vec<u32> {
        let initial = if self.zeroed.contains(&(sector / self.per_block)) {
            0
        } else {
            self.base.get(&sector).copied().unwrap_or(0)
        };
        self.sectors.entry(sector).or_insert_with(|| vec![initial])
    }

    fn latest(&mut self, sector: u64) -> u32 {
        *self.track(sector).last().unwrap()
    }

    fn flushed(&mut self) {
        for sector in std::mem::take(&mut self.dirty) {
            let list = self.sectors.get_mut(&sector).unwrap();
            let value = *list.last().unwrap();
            *list = vec![value];
        }
    }
}

fn parent_paths() -> ParentPaths<'static> {
    ParentPaths {
        relative: Some(r".\base.vhdx"),
        ..ParentPaths::default()
    }
}

struct Run {
    shape: Shape,
    seed: u64,
    rng: Rng,
    store: Store,
    parents: Vec<Disk>,
    oracles: Vec<Oracle>,
    model: Model,
    opens: u32,
    cuts: u32,
}

/// A session with or without a parent.
enum Open<'a> {
    Plain(Session<Store>),
    Child(Session<Store, &'a Disk>),
}

impl Open<'_> {
    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<(), Error> {
        match self {
            Self::Plain(s) => s.write_at(offset, data),
            Self::Child(s) => s.write_at(offset, data),
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        match self {
            Self::Plain(s) => s.read_at(offset, buf),
            Self::Child(s) => s.read_at(offset, buf),
        }
    }

    fn flush(&mut self) -> Result<(), Error> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Child(s) => s.flush(),
        }
    }

    fn close(self) -> Result<(), Error> {
        match self {
            Self::Plain(s) => s.close().map(drop),
            Self::Child(s) => s.close().map(drop),
        }
    }
}

struct Chain<'a>(std::slice::Iter<'a, Disk>);

impl<'a> vhdkit::disk::ParentOpener<&'a Disk> for Chain<'a> {
    fn open_parent(
        &mut self,
        _: &[vhdkit::parent::Candidate<'_>],
    ) -> Result<Option<&'a Disk>, Error> {
        Ok(self.0.next())
    }
}

/// The image over `parents`, nearest first.
fn chain<'a>(disk: &'a Disk, parents: &'a [Disk], options: &OpenOptions) -> Image<&'a Disk> {
    Image::open_chain(disk, options, &mut Chain(parents.iter())).unwrap()
}

fn open_session<'a>(
    store: &Store,
    parents: &'a [Disk],
    identity: &SessionIdentity,
    paths: Option<&ParentPaths<'_>>,
) -> Result<Open<'a>, Error> {
    let options = SessionOptions::new();
    match parents.split_first() {
        None => Session::open(store.clone(), identity, &options).map(Open::Plain),
        Some((first, rest)) => {
            let parent = chain(first, rest, &OpenOptions::new());
            Session::open_child(store.clone(), parent, identity, paths, &options).map(Open::Child)
        }
    }
}

impl Run {
    fn identity(&mut self) -> SessionIdentity {
        self.opens += 1;
        // LogGuids come from two values, so entries of earlier sessions share the current one.
        let mut log = guid(0xA0 + (self.rng.below(2) as u8));
        if log_guid_of(&self.store.disk()) == *log.as_bytes() {
            log = guid(0xA2);
        }
        let mut a = [0u8; 16];
        a[..4].copy_from_slice(&self.opens.to_le_bytes());
        a[15] = 1;
        let mut b = a;
        b[15] = 2;
        SessionIdentity {
            file_write_guid: vhdkit::Guid::from_bytes(a),
            data_write_guid: vhdkit::Guid::from_bytes(b),
            log_guid: log,
        }
    }

    fn total_sectors(&self) -> u64 {
        self.shape.size / self.shape.sector
    }

    fn per_block(&self) -> u64 {
        self.shape.block / self.shape.sector
    }

    /// A range to write: short, and often at the edges of blocks.
    fn range(&mut self) -> (u64, u64) {
        let hot = self.shape.hot;
        let block = hot[self.rng.below(hot.len() as u64) as usize];
        let per = self.per_block();
        let start = block * per;
        let within = match self.rng.below(6) {
            0 => 0,
            1 => per - 1 - self.rng.below(4),
            2 => self.rng.below(per / 8) * 8,
            _ => self.rng.below(per),
        };
        let len = match self.rng.below(20) {
            0 => per.min(2048),
            1 => 9 + self.rng.below(100),
            _ => 1 + self.rng.below(8),
        };
        let first = (start + within).min(self.total_sectors() - 1);
        (first, len.min(self.total_sectors() - first))
    }

    fn write(&mut self, session: &mut Open<'_>, first: u64, len: u64) -> Result<(), Error> {
        let size = self.shape.sector;
        self.model.next_tag += 1;
        let tag = self.model.next_tag;
        // Neighbours that the write must leave alone.
        for near in [
            first.saturating_sub(1),
            first + len,
            first / self.per_block() * self.per_block() + self.rng.below(self.per_block()),
        ] {
            if near < self.total_sectors() {
                self.model.track(near);
            }
        }
        let mut data = Vec::with_capacity((len * size) as usize);
        for sector in first..first + len {
            self.model.track(sector).push(tag);
            self.model.dirty.insert(sector);
            data.extend(fill(size, sector, tag));
        }
        session.write_at(first * size, &data)
    }

    fn check_session(&mut self, session: &Open<'_>, sector: u64) {
        let size = self.shape.sector;
        let from = sector.saturating_sub(self.rng.below(4));
        let n = (1 + self.rng.below(12)).min(self.total_sectors() - from);
        let mut got = vec![0xEE; (n * size) as usize];
        session.read_at(from * size, &mut got).unwrap();
        for i in 0..n {
            let tag = self.model.latest(from + i);
            assert!(
                got[(i * size) as usize..((i + 1) * size) as usize]
                    == fill(size, from + i, tag)[..],
                "{} seed {}: session read of sector {} is not tag {tag}",
                self.shape.name,
                self.seed,
                from + i
            );
        }
    }

    /// Both readers over what is on the medium, against the model; the model then holds what was
    /// observed.
    fn verify(&mut self, after: &str) {
        let disk = self.store.disk();
        let oracle = Oracle::open(disk.fresh());
        oracle.check_layout();
        let options = OpenOptions::new().with_log_replay(true);
        let image = chain(&disk, &self.parents, &options);
        image.validate_bat(1 << 27, 1 << 22).unwrap();
        let size = self.shape.sector;
        let mut got = vec![0; size as usize];
        for (&sector, allowed) in &mut self.model.sectors {
            image.read_at(sector * size, &mut got).unwrap();
            let independent = oracle.read(sector, &self.oracles);
            let context = || {
                format!(
                    "{} seed {} after {after}: sector {sector}, allowed {allowed:?}, got {:?}",
                    self.shape.name,
                    self.seed,
                    &got[..8]
                )
            };
            assert!(got == independent, "readers disagree: {}", context());
            let seen = allowed
                .iter()
                .rev()
                .copied()
                .find(|&tag| got == fill(size, sector, tag));
            let Some(seen) = seen else {
                panic!("{}", context())
            };
            *allowed = vec![seen];
        }
        self.model.dirty.clear();
    }

    fn run(&mut self) {
        let mut steps = 0;
        while steps < self.shape.steps {
            // A session; sometimes cut during the open or the replay it does.
            if self.rng.below(5) == 0 {
                self.store.arm(self.rng.below(14));
            }
            let identity = self.identity();
            let parents: Vec<Disk> = self.parents.iter().map(Disk::fresh).collect();
            // Now and then the parent has moved: the locator is rewritten through the log, and a
            // longer one takes another place in the metadata region.
            let relative = format!(r".\{}.vhdx", "p".repeat(1 + self.rng.below(3000) as usize));
            let paths = ParentPaths {
                relative: Some(&relative),
                ..ParentPaths::default()
            };
            let paths = (self.rng.below(4) == 0).then_some(&paths);
            let mut session = match open_session(&self.store, &parents, &identity, paths) {
                Ok(s) => s,
                Err(Error::Source) => {
                    self.cut("a cut during an open");
                    continue;
                }
                Err(e) => panic!("{} seed {}: open: {e}", self.shape.name, self.seed),
            };
            self.store.disarm();
            let end = loop {
                steps += 1;
                if steps >= self.shape.steps || self.rng.below(120 * self.shape.calm) == 0 {
                    break End::Close;
                }
                if self.rng.below(250 * self.shape.calm) == 0 {
                    break End::Drop;
                }
                if self.rng.below(40 * self.shape.calm) == 0 {
                    self.store.arm(self.rng.below(12));
                }
                let result = if self.shape.burst > 0 && self.rng.below(60) == 0 {
                    self.burst(&mut session)
                } else if self.rng.below(3) == 0 {
                    session.flush().map(|()| self.model.flushed())
                } else {
                    let (first, len) = self.range();
                    let r = self.write(&mut session, first, len);
                    if r.is_ok() {
                        self.check_session(&session, first);
                    }
                    r
                };
                match result {
                    Ok(()) => {}
                    Err(Error::Source) => break End::Cut,
                    Err(e) => panic!("{} seed {}: {e}", self.shape.name, self.seed),
                }
            };
            match end {
                End::Close => match session.close() {
                    Ok(()) => {
                        self.model.flushed();
                        self.store.disarm();
                        self.verify("a close");
                    }
                    Err(Error::Source) => self.cut("a cut during a close"),
                    Err(e) => panic!("{} seed {}: close: {e}", self.shape.name, self.seed),
                },
                // A drop is not a close: what is unflushed can still go.
                End::Drop => {
                    drop(session);
                    self.cut("a cut after a drop");
                }
                End::Cut => {
                    drop(session);
                    self.cut("a cut");
                }
            }
        }
    }

    fn burst(&mut self, session: &mut Open<'_>) -> Result<(), Error> {
        let blocks = self.total_sectors() / self.per_block();
        for _ in 0..=self.rng.below(self.shape.burst) {
            let block = self.rng.below(blocks);
            let first = block * self.per_block() + self.rng.below(self.per_block());
            self.write(session, first, 1)?;
            self.check_session(session, first);
        }
        Ok(())
    }

    fn cut(&mut self, what: &str) {
        self.cuts += 1;
        self.store.cut(&mut self.rng);
        self.verify(what);
    }
}

enum End {
    Close,
    Drop,
    Cut,
}

/// The `LogGuid` of the current header.
fn log_guid_of(disk: &Disk) -> [u8; 16] {
    [64 * KB, 128 * KB]
        .iter()
        .map(|&at| disk.bytes(at, 4096))
        .filter(|h| &h[..4] == b"head" && checksummed(h))
        .max_by_key(|h| u64_at(h, 8))
        .map(|h| h[48..64].try_into().unwrap())
        .unwrap()
}

/// Change the current header and the other one alike.
fn edit_headers(disk: &mut Disk, edit: impl Fn(&mut [u8])) {
    for at in [64 * KB, 128 * KB] {
        let mut h = disk.bytes(at, 4096);
        edit(&mut h);
        h[4..8].fill(0);
        let crc = crc32c(&h);
        h[4..8].copy_from_slice(&crc.to_le_bytes());
        disk.put(at, &h);
    }
}

/// Give some of the leaf's hot blocks a state without contents (2.5.1.1), with an offset field that
/// means nothing; they then read as zeros, whatever the parent holds.
fn preset_states(disk: &mut Disk, shape: &Shape, model: &mut Model, rng: &mut Rng) {
    let oracle = Oracle::open(disk.fresh());
    let ratio = oracle.chunk_ratio();
    for &block in shape.hot {
        let state = rng.below(6);
        if (1..=3).contains(&state) {
            let offset = if state == 2 { 0 } else { 900 * MB };
            let at = oracle.bat.0 + 8 * (block + block / ratio);
            disk.put(at, &(state | offset).to_le_bytes());
            model.zeroed.insert(block);
        }
    }
    // Now and then the first chunk has its sector bitmap block already, every bit set and none of
    // them meaning anything: no block of it is partially present.
    if shape.depth > 0 && rng.below(2) == 0 {
        let at = disk.len.next_multiple_of(MB);
        disk.put(at, &vec![0xFF; MB as usize]);
        disk.put(oracle.bat.0 + 8 * ratio, &(6 | at).to_le_bytes());
    }
}

fn setup(shape: Shape, seed: u64) -> Run {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let options = CreateOptions::new()
        .with_block_size(shape.block as u32)
        .with_logical_sector_size(shape.sector as u32)
        .with_fixed(shape.fixed);
    let mut leaf = Disk::default();
    let ids = NewIdentity {
        file_write_guid: guid(0x11),
        data_write_guid: guid(0x12),
        virtual_disk_id: guid(0x13),
    };
    create(&mut leaf, shape.size, &ids, &options).unwrap();
    let mut model = Model {
        per_block: shape.block / shape.sector,
        ..Model::default()
    };
    let mut parents: Vec<Disk> = Vec::new();
    for level in 0..shape.depth {
        // Fill the file that is about to be a parent.
        let store = Store::new(&leaf);
        let mut run = Run {
            shape,
            seed,
            rng: Rng(rng.next() | 1),
            store: store.clone(),
            parents: parents.iter().map(Disk::fresh).collect(),
            oracles: Vec::new(),
            model,
            opens: 100 * (level + 1),
            cuts: 0,
        };
        let identity = run.identity();
        let below: Vec<Disk> = parents.iter().map(Disk::fresh).collect();
        let mut session = open_session(&store, &below, &identity, None).unwrap();
        for _ in 0..60 {
            let (first, len) = run.range();
            run.write(&mut session, first, len).unwrap();
        }
        session.close().unwrap();
        model = run.model;
        model.flushed();
        for (&sector, list) in &model.sectors {
            let tag = *list.last().unwrap();
            model.base.insert(sector, tag);
        }
        model.sectors.clear();
        model.zeroed.clear();
        parents.insert(0, store.disk());

        let below: Vec<Disk> = parents[1..].iter().map(Disk::fresh).collect();
        let mut child = Disk::default();
        let identity = ChildIdentity {
            file_write_guid: guid(0x21 + 2 * level as u8),
            data_write_guid: guid(0x22 + 2 * level as u8),
        };
        let parent = chain(&parents[0], &below, &OpenOptions::new());
        let child_options = ChildOptions::new().with_block_size(shape.block as u32);
        create_child(
            &mut child,
            &parent,
            &identity,
            &parent_paths(),
            &child_options,
        )
        .unwrap();
        leaf = child.fresh();
    }
    preset_states(&mut leaf, &shape, &mut model, &mut rng);
    if shape.no_log {
        // No log at all: a zero LogLength, and an offset that names nothing, inside the blocks.
        let at = (leaf.len / MB + 2) * MB;
        edit_headers(&mut leaf, |h| {
            h[68..72].fill(0);
            h[72..80].copy_from_slice(&at.to_le_bytes());
        });
    }
    let oracles = (0..parents.len())
        .map(|i| Oracle::open(parents[i].fresh()))
        .collect();
    Run {
        shape,
        seed,
        rng,
        store: {
            let store = Store::new(&leaf);
            store.0.borrow_mut().sector = shape.sector as usize;
            store
        },
        parents,
        oracles,
        model,
        opens: 1000,
        cuts: 0,
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn trials(shape: Shape) {
    let first = env("VHDKIT_RANDOM_SEED", 1);
    let mut cuts = 0;
    for seed in first..first + env("VHDKIT_RANDOM_TRIALS", 2) {
        let mut run = setup(shape, seed);
        run.run();
        cuts += run.cuts;
    }
    println!("{}: {cuts} cuts", shape.name);
}

const DYNAMIC: Shape = Shape {
    name: "dynamic",
    size: 96 * MB + 8192,
    block: MB,
    sector: 512,
    fixed: false,
    depth: 0,
    hot: &[0, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 96],
    steps: 900,
    burst: 0,
    no_log: false,
    calm: 1,
};

#[test]
fn dynamic_images_keep_flushed_writes() {
    trials(DYNAMIC);
}

#[test]
fn fixed_images_keep_flushed_writes() {
    trials(Shape {
        name: "fixed",
        size: 4 * MB,
        fixed: true,
        hot: &[0, 1, 2, 3],
        ..DYNAMIC
    });
}

#[test]
fn a_child_keeps_flushed_writes_and_its_parent_elsewhere() {
    trials(Shape {
        name: "child",
        depth: 1,
        burst: 12,
        ..DYNAMIC
    });
}

#[test]
fn a_child_of_a_child_with_4096_byte_sectors() {
    trials(Shape {
        name: "grandchild-4096",
        size: 24 * MB + 8192,
        sector: 4096,
        depth: 2,
        hot: &[0, 1, 2, 3, 5, 23, 24],
        ..DYNAMIC
    });
}

#[test]
fn a_child_across_chunks_keeps_flushed_writes() {
    // 4,096 blocks of 1 MB to a chunk; the bursts fill more than one log entry.
    trials(Shape {
        name: "chunks",
        size: 9 * 1024 * MB,
        depth: 1,
        hot: &[0, 4094, 4095, 4096, 4097, 8191, 8192, 9215],
        steps: 500,
        burst: 500,
        ..DYNAMIC
    });
}

#[test]
fn large_blocks_fill_log_entries() {
    // A 256 MB block of 512-byte sectors has 16 sectors of bitmap: nine new ones pass one entry.
    trials(Shape {
        name: "large-blocks",
        size: 8 * 1024 * MB,
        block: 256 * MB,
        depth: 1,
        hot: &[0, 1, 15, 16, 31],
        steps: 400,
        burst: 40,
        ..DYNAMIC
    });
}

#[test]
fn a_log_that_goes_round_its_ring_keeps_flushed_writes() {
    // A flush that publishes bits takes two sectors or more of the 256: long sessions go round.
    trials(Shape {
        name: "ring",
        depth: 1,
        steps: 3000,
        burst: 20,
        calm: 25,
        ..DYNAMIC
    });
}

#[test]
fn an_image_without_a_log_keeps_flushed_writes() {
    trials(Shape {
        name: "no-log",
        block: 8 * MB,
        hot: &[0, 1, 2, 3, 11, 12],
        no_log: true,
        ..DYNAMIC
    });
}
