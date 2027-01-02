//! A store that records what is done to it and can be cut: any part of the unflushed operations
//! survives, in any order, writes torn at logical sector boundaries (`docs/writer-plan.md`).
//!
//! The crate's own unit tests include this file too, so it names nothing outside `core`, `alloc`
//! and what the including module imports.
#![allow(clippy::cast_possible_truncation)]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{ByteSource, ByteStore, Error};

const PAGE: u64 = 4096;

#[derive(Clone)]
pub enum Op {
    Write(u64, Vec<u8>),
    SetLen(u64),
    Flush,
}

/// A sparse in-memory store that records every operation and can fail one of them.
#[derive(Clone, Default)]
pub struct Disk {
    pub len: u64,
    pub pages: BTreeMap<u64, Box<[u8; PAGE as usize]>>,
    pub ops: Vec<Op>,
    /// Fail the operation with this index (and record nothing for it).
    pub fail_at: Option<usize>,
}

impl Disk {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut disk = Self {
            len: bytes.len() as u64,
            ..Self::default()
        };
        for (i, chunk) in bytes.chunks(PAGE as usize).enumerate() {
            if chunk.iter().any(|&b| b != 0) {
                disk.put(i as u64 * PAGE, chunk);
            }
        }
        disk
    }

    /// The same contents with nothing recorded and nothing failing.
    pub fn fresh(&self) -> Self {
        Self {
            len: self.len,
            pages: self.pages.clone(),
            ops: Vec::new(),
            fail_at: None,
        }
    }

    fn resize(&mut self, len: u64) {
        if len < self.len {
            self.pages.retain(|&p, _| p * PAGE < len);
            if len % PAGE != 0 {
                if let Some(page) = self.pages.get_mut(&(len / PAGE)) {
                    page[(len % PAGE) as usize..].fill(0);
                }
            }
        }
        self.len = len;
    }

    /// Store bytes, growing the file when they end past it (what a lost `set_len` leaves a real
    /// file to do).
    pub fn put(&mut self, offset: u64, buf: &[u8]) {
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let within = (at % PAGE) as usize;
            let n = (PAGE as usize - within).min(buf.len() - done);
            let page = self
                .pages
                .entry(at / PAGE)
                .or_insert_with(|| Box::new([0; PAGE as usize]));
            page[within..within + n].copy_from_slice(&buf[done..done + n]);
            done += n;
        }
        self.len = self.len.max(offset + buf.len() as u64);
    }

    pub fn bytes(&self, offset: u64, len: usize) -> Vec<u8> {
        let mut out = alloc::vec![0; len];
        self.read_at(offset, &mut out).unwrap();
        out
    }

    fn check_fail(&self) -> Result<(), Error> {
        if self.fail_at == Some(self.ops.len()) {
            Err(Error::Source)
        } else {
            Ok(())
        }
    }
}

impl ByteSource for Disk {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if offset
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.len)
        {
            return Err(Error::Truncated);
        }
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let within = (at % PAGE) as usize;
            let n = (PAGE as usize - within).min(buf.len() - done);
            match self.pages.get(&(at / PAGE)) {
                Some(page) => buf[done..done + n].copy_from_slice(&page[within..within + n]),
                None => buf[done..done + n].fill(0),
            }
            done += n;
        }
        Ok(())
    }
}

impl ByteStore for Disk {
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        self.check_fail()?;
        // The trait's contract: the writer sets the length first and never writes past it.
        assert!(offset + buf.len() as u64 <= self.len, "write past the end");
        self.put(offset, buf);
        self.ops.push(Op::Write(offset, buf.to_vec()));
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> Result<(), Error> {
        self.check_fail()?;
        self.resize(len);
        self.ops.push(Op::SetLen(len));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.check_fail()?;
        self.ops.push(Op::Flush);
        Ok(())
    }
}

/// A [`Disk`] that stays with the test when the session that holds it is gone.
#[derive(Clone, Default)]
pub struct Shared(pub Rc<RefCell<Disk>>);

impl Shared {
    pub fn new(disk: Disk) -> Self {
        Self(Rc::new(RefCell::new(disk)))
    }

    pub fn disk(&self) -> Disk {
        self.0.borrow().clone()
    }
}

impl ByteSource for Shared {
    fn len(&self) -> u64 {
        self.0.borrow().len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.0.borrow().read_at(offset, buf)
    }
}

impl ByteStore for Shared {
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        self.0.borrow_mut().write_at(offset, buf)
    }

    fn set_len(&mut self, len: u64) -> Result<(), Error> {
        self.0.borrow_mut().set_len(len)
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.0.borrow_mut().flush()
    }
}

/// How much of one unflushed operation survives a cut.
#[derive(Clone, Copy)]
enum Kept {
    No,
    All,
    FirstSector,
    AllButFirstSector,
    /// The sectors whose bit is set, modulo 64.
    Some(u64),
}

fn apply(disk: &mut Disk, op: &Op, kept: Kept, sector: usize) {
    match (op, kept) {
        (_, Kept::No) | (Op::Flush, _) => {}
        // The writer never shrinks, so a late length change cuts nothing off.
        (Op::SetLen(len), _) => disk.resize(disk.len.max(*len)),
        (Op::Write(at, bytes), Kept::All) => disk.put(*at, bytes),
        (Op::Write(at, bytes), Kept::FirstSector) => {
            disk.put(*at, &bytes[..sector.min(bytes.len())]);
        }
        (Op::Write(at, bytes), Kept::AllButFirstSector) => {
            if bytes.len() > sector {
                disk.put(at + sector as u64, &bytes[sector..]);
            }
        }
        (Op::Write(at, bytes), Kept::Some(mask)) => {
            for (i, piece) in bytes.chunks(sector).enumerate() {
                if (mask >> (i % 64)) & 1 == 1 {
                    disk.put(at + (i * sector) as u64, piece);
                }
            }
        }
    }
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Every cut point of `ops`, which were made to `base`: after each, the flushed operations are
/// there and any part of each unflushed one. All combinations of the four plain outcomes while
/// there are at most `cap` of them, and then, or else, pseudo-random states with torn writes and
/// the operations in a shuffled order. `judge` also gets the number of operations issued.
/// Returns how many states were judged true and how many false.
pub fn cut_everywhere(
    base: &Disk,
    ops: &[Op],
    sector: usize,
    cap: u64,
    judge: &mut dyn FnMut(&Disk, usize) -> bool,
) -> (u32, u32) {
    const ALL: [Kept; 4] = [
        Kept::No,
        Kept::All,
        Kept::FirstSector,
        Kept::AllButFirstSector,
    ];
    let (mut yes, mut no) = (0, 0);
    let mut random = 0x9E37_79B9_7F4A_7C15u64;
    let mut stable = base.fresh();
    let mut flushed = 0;
    for cut in 0..=ops.len() {
        if cut > 0 && matches!(ops[cut - 1], Op::Flush) {
            for op in &ops[flushed..cut] {
                apply(&mut stable, op, Kept::All, sector);
            }
            flushed = cut;
        }
        let pending = &ops[flushed..cut];
        // In a long run of unflushed operations, a later cut with operations dropped is every
        // earlier one, so most cuts inside it are skipped.
        let closes = cut == ops.len() || matches!(ops[cut], Op::Flush);
        if pending.len() > 6 && !closes && cut % 16 != 0 {
            continue;
        }
        let choices: Vec<u64> = pending
            .iter()
            .map(|op| match op {
                Op::Write(_, b) if b.len() > sector => 4,
                _ => 2,
            })
            .collect();
        let total = choices
            .iter()
            .try_fold(1u64, |n, &c| n.checked_mul(c).filter(|&n| n <= cap));
        let exhaustive = total.unwrap_or(0);
        let sampled = if pending.is_empty() {
            0
        } else if total.is_some() {
            cap.min(24)
        } else {
            cap.min(512)
        };
        for state in 0..(exhaustive.max(1) + sampled) {
            let mut disk = stable.clone();
            if state < exhaustive {
                let mut rest = state;
                for (op, &n) in pending.iter().zip(&choices) {
                    apply(&mut disk, op, ALL[(rest % n) as usize], sector);
                    rest /= n;
                }
            } else {
                let mut order: Vec<usize> = (0..pending.len()).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, (next(&mut random) % (i as u64 + 1)) as usize);
                }
                for i in order {
                    let pick = next(&mut random);
                    let kept = match pick % 8 {
                        // Mostly kept, so that states close to complete come up.
                        0..=3 => Kept::All,
                        4 => Kept::No,
                        5 => Kept::FirstSector,
                        6 => Kept::AllButFirstSector,
                        _ => Kept::Some(next(&mut random)),
                    };
                    apply(&mut disk, &pending[i], kept, sector);
                }
            }
            if judge(&disk, cut) {
                yes += 1;
            } else {
                no += 1;
            }
        }
    }
    (yes, no)
}
