//! A model-based randomized test of `Image::read_at` and `Image::plan_read` (MS-VHDX 2.4, 2.5.1.1,
//! 2.5.1.2; vhdx.read.*, vhdx.diff.*).
//!
//! The reference model below is written from the specification text and shares no code with the
//! library: a virtual disk is an array of sectors; each payload block has one of the six states;
//! a differencing image also has one bit per sector (2.4: bit 0 of byte 0 is the first virtual
//! sector, 1 means "this file", 0 means "the parent"). The model resolves one sector at a time:
//!
//! - not present: the parent when the file is differencing, zeros otherwise (2.5.1.1);
//! - undefined, zero, unmapped: zeros (zero MUST be zeros; for the other two the specification
//!   allows zeros, and `docs/sources.md` records the zeros policy);
//! - fully present: the file's bytes, the bitmap is not inspected (2.5.1.1);
//! - partially present: the file's bytes when the sector's bit is 1, else the parent.
//!
//! The images come from `tests/common/mod.rs`, whose layouts are the figures recovered in
//! `docs/sources.md`. The builder and the model therefore share one reading of those figures
//! (BAT interleaving, entry bit positions, bitmap bit order); this test checks the reader's logic
//! against that reading, not the reading against Windows. All randomness is a fixed-seed xorshift.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::unreadable_literal,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::doc_markdown,
    clippy::needless_range_loop
)]

mod common;

use common::{
    ImageBuilder, MB, PathOpener, STATE_FULLY_PRESENT, STATE_PARTIALLY_PRESENT, braced, guid,
    locator, windows_locator,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use vhdkit::disk::{Extent, Image, OpenOptions};

const POOL: usize = 2 << 20;
const SECTORS_PER_BITMAP: u64 = 1 << 23;
const NAMES: [&str; 2] = ["f1.vhdx", "f2.vhdx"];
const CASES: u64 = 45;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next() % den < num
    }
}

struct Block {
    state: u64,
    mb: u64,
    pool: usize,
    rot: usize,
}

struct FileM {
    lss: u64,
    bs: u64,
    has_parent: bool,
    blocks: HashMap<u64, Block>,
    bitmaps: HashMap<u64, Vec<u8>>,
}

enum Src {
    Zero,
    File {
        offset: u64,
        pool: usize,
        index: usize,
    },
    Parent,
}

impl FileM {
    fn state(&self, v: u64) -> u64 {
        self.blocks.get(&(v / self.bs)).map_or(0, |b| b.state)
    }

    /// Where the sector holding virtual byte `v` comes from, for this file alone.
    fn src(&self, v: u64) -> Src {
        let block = v / self.bs;
        let Some(b) = self.blocks.get(&block) else {
            return if self.has_parent {
                Src::Parent
            } else {
                Src::Zero
            };
        };
        let within = v % self.bs;
        let file = Src::File {
            offset: b.mb * MB + within,
            pool: b.pool,
            index: (within as usize + b.rot) % POOL,
        };
        match b.state {
            0 if self.has_parent => Src::Parent,
            0..=3 => Src::Zero,
            6 => file,
            7 => {
                let sector = v / self.lss;
                let chunk = sector / SECTORS_PER_BITMAP;
                let bit = sector % SECTORS_PER_BITMAP;
                let bytes = self.bitmaps.get(&chunk).expect("generator gives a bitmap");
                if bytes
                    .get((bit / 8) as usize)
                    .is_some_and(|x| (x >> (bit % 8)) & 1 == 1)
                {
                    file
                } else {
                    Src::Parent
                }
            }
            s => panic!("model has no state {s}"),
        }
    }
}

#[derive(Default)]
struct Cov {
    /// [how the upper file delegated (0: not present, 7: partial bit 0)][state at the parent]
    pairs: [[u64; 8]; 8],
    terminal: BTreeMap<&'static str, u64>,
    chunk1_partial: u64,
    chunk_crossing_reads: u64,
    depth: [u64; 4],
    bs: BTreeMap<u64, u64>,
    lss: BTreeMap<u64, u64>,
}

/// The expected bytes at virtual `start` of the image at `level` of the chain, one sector at a time.
fn model_fill(
    files: &[FileM],
    pools: &[Vec<u8>],
    level: usize,
    start: u64,
    out: &mut [u8],
    cov: &mut Cov,
) {
    let lss = files[0].lss;
    let mut pos = start;
    let mut done = 0;
    while done < out.len() {
        let seg = (lss - pos % lss).min((out.len() - done) as u64) as usize;
        let mut l = level;
        loop {
            let f = &files[l];
            match f.src(pos) {
                Src::Zero => {
                    out[done..done + seg].fill(0);
                    let label = match f.state(pos) {
                        0 => "zero_not_present_base",
                        1 => "zero_undefined",
                        2 => "zero_zero",
                        _ => "zero_unmapped",
                    };
                    *cov.terminal.entry(label).or_default() += 1;
                    break;
                }
                Src::File { pool, index, .. } => {
                    for k in 0..seg {
                        out[done + k] = pools[pool][(index + k) % POOL];
                    }
                    let label = if f.state(pos) == 6 {
                        "file_full"
                    } else {
                        "file_partial_bit1"
                    };
                    if f.state(pos) == 7 && pos / (lss * SECTORS_PER_BITMAP) > 0 {
                        cov.chunk1_partial += 1;
                    }
                    *cov.terminal.entry(label).or_default() += 1;
                    break;
                }
                Src::Parent => {
                    let how = f.state(pos);
                    assert!(how == 0 || how == 7);
                    let up = files[l + 1].state(pos);
                    cov.pairs[how as usize][up as usize] += 1;
                    l += 1;
                }
            }
        }
        pos += seg as u64;
        done += seg;
    }
}

struct Case {
    files: Vec<FileM>,
    imgs: Vec<Vec<u8>>,
    disk: u64,
    pivots: Vec<u64>,
    windows: Vec<(u64, u64)>,
}

fn pick_state(rng: &mut Rng, differencing: bool) -> u64 {
    let r = rng.range(0, 99);
    if differencing {
        match r {
            0..=17 => 0,
            18..=27 => 1,
            28..=37 => 2,
            38..=47 => 3,
            48..=74 => STATE_FULLY_PRESENT,
            _ => STATE_PARTIALLY_PRESENT,
        }
    } else {
        match r {
            0..=24 => 0,
            25..=34 => 1,
            35..=49 => 2,
            50..=59 => 3,
            _ => STATE_FULLY_PRESENT,
        }
    }
}

fn fill_runs(rng: &mut Rng, bits: &mut [u8], first: u64, count: u64) {
    let mut i = 0;
    while i < count {
        let run = match rng.range(0, 3) {
            0 => rng.range(1, 3),
            1 => rng.range(1, 40),
            2 => rng.range(1, 300),
            _ => rng.range(1, count),
        };
        if rng.chance(1, 2) {
            for k in i..(i + run).min(count) {
                let bit = first + k;
                bits[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        }
        i += run;
    }
}

fn make_case(rng: &mut Rng, pools: &[Vec<u8>], cov: &mut Cov, win: bool) -> Case {
    let lss: u64 = if rng.chance(1, 2) { 512 } else { 4096 };
    let chunk = SECTORS_PER_BITMAP * lss;
    let depth = rng.range(1, 3) as usize;
    let disk = if rng.chance(1, 2) {
        chunk + rng.range(1, 3) * MB - rng.range(0, 2) * lss
    } else {
        rng.range(1, 5) * MB + rng.range(0, 3) * lss
    };
    let mut windows = vec![(0, disk.min(2 * MB))];
    if disk > chunk {
        windows.push((chunk - 2 * MB, disk.min(chunk + 2 * MB)));
    }
    windows.push((disk.saturating_sub(2 * MB), disk));
    cov.depth[depth] += 1;
    *cov.lss.entry(lss).or_default() += 1;

    let mut files = Vec::new();
    let mut imgs = Vec::new();
    let mut pivots = BTreeSet::from([0, disk, chunk.min(disk)]);
    for i in 0..depth {
        let bs: u64 = if rng.chance(1, 2) { MB } else { 2 * MB };
        *cov.bs.entry(bs).or_default() += 1;
        let diff = i + 1 < depth;
        let mut b = ImageBuilder::new(disk, bs as u32, lss as u32);
        if win {
            b = b.windows_layout();
        }
        if diff && win {
            // Windows: every child carries its parent's Virtual Disk ID and DataWriteGuid, so the
            // linkage names the one DataWriteGuid of the chain; only FileWriteGuid differs.
            let absolute = format!(r"D:\vms\{}", NAMES[i]);
            let volume = format!(
                r"\\?\Volume{{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}}\vms\{}",
                NAMES[i]
            );
            b = b.differencing(windows_locator(guid(0x20), &absolute, NAMES[i], &volume));
        } else if diff {
            b = b.differencing(locator(&[
                ("parent_linkage", &braced(guid(0x20 + i as u8 + 1))),
                ("relative_path", NAMES[i]),
            ]));
        }
        if win {
            b.data_write = guid(0x20);
            b.disk_id = guid(0x40);
            b.file_write = guid(0x50 + i as u8);
        } else {
            b.data_write = guid(0x20 + i as u8);
            b.disk_id = guid(0x40 + i as u8);
            b.file_write = b.disk_id;
        }
        let decoy = b.alloc(&vec![0xAA; bs as usize]);
        let mut hot = BTreeSet::new();
        for &(a, e) in &windows {
            if e > a {
                hot.extend(a / bs..=(e - 1) / bs);
                let mut p = a.div_ceil(bs) * bs;
                while p <= e {
                    pivots.insert(p);
                    p += bs;
                }
            }
        }
        let mut blocks = HashMap::new();
        for &blk in &hot {
            let state = pick_state(rng, diff);
            let pool = rng.range(0, pools.len() as u64 - 1) as usize;
            let rot = rng.range(0, POOL as u64 - 1) as usize;
            let mut mb = 0;
            match state {
                6 | 7 => {
                    let mut bytes = Vec::with_capacity(bs as usize);
                    let end = (rot + bs as usize).min(POOL);
                    bytes.extend_from_slice(&pools[pool][rot..end]);
                    bytes.extend_from_slice(&pools[pool][..bs as usize - bytes.len()]);
                    mb = b.alloc(&bytes);
                    b.set_payload(blk, state, mb);
                }
                0 => {
                    // Reserved offset (2.5.1.1): zero or a decoy; the reader must not follow it.
                    let off = if rng.chance(1, 2) { 0 } else { decoy };
                    if off != 0 {
                        b.set_payload(blk, 0, off);
                    }
                }
                _ => {
                    // Undefined, zero, unmapped: a stale or reserved offset, never read.
                    let off = if rng.chance(1, 2) { 0 } else { decoy };
                    b.set_payload(blk, state, off);
                }
            }
            blocks.insert(
                blk,
                Block {
                    state,
                    mb,
                    pool,
                    rot,
                },
            );
        }
        let mut bitmaps = HashMap::new();
        if diff {
            let spb = bs / lss;
            let mut per_chunk: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
            for &blk in &hot {
                per_chunk
                    .entry(blk * spb / SECTORS_PER_BITMAP)
                    .or_default()
                    .push(blk);
            }
            for (c, list) in per_chunk {
                let needed = list
                    .iter()
                    .any(|k| blocks[k].state == STATE_PARTIALLY_PRESENT);
                if !needed && rng.chance(1, 2) {
                    continue;
                }
                let base = c * SECTORS_PER_BITMAP;
                let last = list.iter().map(|k| k * spb + spb).max().unwrap() - base;
                let mut bits = vec![0u8; last.div_ceil(8) as usize];
                for &k in &list {
                    fill_runs(rng, &mut bits, k * spb - base, spb);
                }
                b.set_bitmap(c, &bits);
                bitmaps.insert(c, bits);
            }
        }
        imgs.push(b.build());
        files.push(FileM {
            lss,
            bs,
            has_parent: diff,
            blocks,
            bitmaps,
        });
    }
    Case {
        files,
        imgs,
        disk,
        pivots: pivots.into_iter().collect(),
        windows,
    }
}

fn pick_read(rng: &mut Rng, case: &Case, lss: u64) -> (u64, u64) {
    let disk = case.disk;
    let chunk = SECTORS_PER_BITMAP * lss;
    let start = match rng.range(0, 3) {
        0 | 1 => {
            let p = case.pivots[rng.range(0, case.pivots.len() as u64 - 1) as usize];
            let j = 2 * lss + 3;
            (p as i64 + rng.range(0, 2 * j) as i64 - j as i64).clamp(0, disk as i64) as u64
        }
        2 => {
            let (a, e) = case.windows[rng.range(0, case.windows.len() as u64 - 1) as usize];
            rng.range(a, e)
        }
        _ if disk > chunk => chunk - rng.range(1, 2 * lss).min(chunk),
        _ => rng.range(0, disk),
    };
    let want = match rng.range(0, 3) {
        0 => rng.range(1, 64),
        1 => rng.range(1, 3 * lss + 7),
        2 => rng.range(1, 3 * MB / 2),
        _ => rng.range(2, 4 * lss),
    };
    (start, want.min(disk - start))
}

fn at_level<'a>(top: &'a Image<&'a [u8]>, level: usize) -> &'a Image<&'a [u8]> {
    let mut im = top;
    for _ in 0..level {
        im = im.parent().expect("chain is as deep as generated");
    }
    im
}

/// The extents must tile the range and each must agree with the model's source for every sector.
fn check_plan(case: &Case, image: &Image<&[u8]>, level: usize, off: u64, len: u64, tag: &str) {
    let f = &case.files[level];
    let extents: Vec<Extent> = image
        .plan_read(off, len)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        extents.iter().map(Extent::len).sum::<u64>(),
        len,
        "{tag}: tiling"
    );
    let mut pos = off;
    let mut prev: Option<Extent> = None;
    for e in &extents {
        assert!(!e.is_empty(), "{tag}: empty extent");
        if let Some(p) = prev {
            assert!(
                !matches!(
                    (p, *e),
                    (Extent::Zero { .. }, Extent::Zero { .. })
                        | (Extent::Parent { .. }, Extent::Parent { .. })
                ),
                "{tag}: adjacent runs of one kind were not merged"
            );
        }
        let end = pos + e.len();
        let mut p = pos;
        while p < end {
            match (f.src(p), e) {
                (Src::Zero, Extent::Zero { .. }) | (Src::Parent, Extent::Parent { .. }) => {}
                (Src::File { offset, .. }, Extent::File { offset: eo, .. }) => {
                    assert_eq!(offset, eo + (p - pos), "{tag}: file offset at {p}");
                }
                _ => panic!("{tag}: extent {e:?} disagrees with the model at {p}"),
            }
            p = (p / f.lss + 1) * f.lss;
        }
        pos = end;
        prev = Some(*e);
    }
}

#[test]
fn reads_and_plans_match_the_spec_model() {
    run_model(false);
}

/// The same 45 cases over images shaped like Windows writes them (`ImageBuilder::windows_layout`):
/// log at 1 MiB, metadata at 2 MiB, BAT at 3 MiB, packed items and locator, and every file of the
/// chain sharing one Virtual Disk ID and `DataWriteGuid` with a distinct `FileWriteGuid`.
#[test]
fn reads_and_plans_match_the_spec_model_over_windows_layout_chains() {
    run_model(true);
}

fn run_model(windows: bool) {
    let mut prng = Rng(0x9E37_79B9_7F4A_7C15);
    let pools: Vec<Vec<u8>> = (0..6)
        .map(|_| {
            (0..POOL / 8)
                .flat_map(|_| prng.next().to_le_bytes())
                .collect()
        })
        .collect();
    let mut cov = Cov::default();
    for case_no in 0..CASES {
        let mut rng =
            Rng(0xD1B5_4A32_D192_ED03 ^ (case_no + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        rng.next();
        let case = make_case(&mut rng, &pools, &mut cov, windows);
        let mut files: Vec<(&'static str, &[u8])> = Vec::new();
        for (i, img) in case.imgs.iter().enumerate().skip(1) {
            files.push((NAMES[i - 1], img.as_slice()));
        }
        let mut opener = PathOpener::new(files);
        let top =
            Image::open_chain(case.imgs[0].as_slice(), &OpenOptions::new(), &mut opener).unwrap();
        assert_eq!(top.virtual_size(), case.disk);
        let lss = case.files[0].lss;
        let chunk = SECTORS_PER_BITMAP * lss;
        for level in 0..case.files.len() {
            let image = at_level(&top, level);
            for n in 0..14 {
                let (off, len) = pick_read(&mut rng, &case, lss);
                let tag = format!("case {case_no} level {level} read {n} off {off} len {len}");
                let mut want = vec![0u8; len as usize];
                model_fill(&case.files, &pools, level, off, &mut want, &mut cov);
                let mut got = vec![0xEEu8; len as usize];
                image
                    .read_at(off, &mut got)
                    .unwrap_or_else(|e| panic!("{tag}: {e:?}"));
                if let Some(i) = (0..want.len()).find(|&i| want[i] != got[i]) {
                    panic!(
                        "{tag}: first difference at byte {i} (virtual {}): want {:#x} got {:#x}",
                        off + i as u64,
                        want[i],
                        got[i]
                    );
                }
                check_plan(&case, image, level, off, len, &tag);
                if off < chunk && off + len > chunk {
                    cov.chunk_crossing_reads += 1;
                }
            }
            // The end of the disk: a one-byte read at the end is refused, an empty one is not.
            let mut one = [0u8; 1];
            assert!(image.read_at(case.disk, &mut one).is_err());
            assert!(image.plan_read(case.disk, 1).is_err());
            image.read_at(case.disk, &mut []).unwrap();
        }
    }
    eprintln!("terminal: {:?}", cov.terminal);
    eprintln!("depth {:?} bs {:?} lss {:?}", cov.depth, cov.bs, cov.lss);
    eprintln!(
        "chunk1 partial sectors {} chunk-crossing reads {}",
        cov.chunk1_partial, cov.chunk_crossing_reads
    );
    for how in [0, 7] {
        eprintln!("delegated from state {how}: {:?}", cov.pairs[how]);
        for up in [0, 1, 2, 3, 6, 7] {
            assert!(
                cov.pairs[how][up] > 0,
                "no sector delegated from state {how} to a parent in state {up}"
            );
        }
    }
    for label in [
        "zero_not_present_base",
        "zero_undefined",
        "zero_zero",
        "zero_unmapped",
        "file_full",
        "file_partial_bit1",
    ] {
        assert!(cov.terminal.get(label).copied().unwrap_or(0) > 0, "{label}");
    }
    assert!(cov.depth[1..].iter().all(|&n| n > 0));
    assert_eq!(cov.bs.len(), 2);
    assert_eq!(cov.lss.len(), 2);
    assert!(cov.chunk1_partial > 0 && cov.chunk_crossing_reads > 0);
}
