//! A deterministic, seeded mutation fuzzer (hostile-input stance of `PLAN.md`; `vhdx.hostile.*`).
//!
//! Each case starts from an image built by `tests/common/mod.rs` (fixed-like, dynamic, differencing
//! with a locator, dynamic with a log), applies one to three structure-aware mutations (a header,
//! region table, metadata table, item, BAT, locator or log field overwritten with a boundary value;
//! a byte flipped; a region-table, metadata-table or BAT entry duplicated over another; the file
//! truncated), usually re-seals the CRC-32C of the headers, region tables and the log entry so the
//! damage reaches the code behind the checksum, and drives every entry point: `inspect` with small
//! limits, `Image::open` (with and without log replay), `plan_read`, `read_at` and `validate_bat`,
//! and `Image::open_chain` with an opener that hands back the same file, a pristine parent or a
//! mutated one.
//!
//! What a case must satisfy, whatever the image:
//!
//! - no panic and no abort: every outcome is `Ok` or an `Error`;
//! - `inspect` reads at most its own `max_bytes_read` through the counting source, and agrees with
//!   its report;
//! - the bytes requested through the counting source over the whole case stay under
//!   `BYTES_PER_CASE_FLAT` plus the image lengths (8 MiB; the peak seen is under 3 MiB);
//! - a range inside the virtual disk plans, a range past it does not, and a plan that completes
//!   tiles its range exactly;
//! - a case finishes within `CASE_DEADLINE` of wall clock (5 s, generous: a case takes milliseconds,
//!   so a hit means a loop or a product sized by a field of the file);
//! - an opened chain is no deeper than the cap and asks the opener at most `cap` times.
//!
//! The only randomness is the xorshift generator below, seeded with a fixed constant per test, so a
//! failure reproduces from the seed and iteration number printed by the panic hook. The
//! `fuzz_exact_maxima_*` tests use no randomness: they place the largest aligned offsets.
#![allow(
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::large_stack_arrays,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::unused_self,
    clippy::too_many_arguments
)]

mod common;

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, Instant};

use common::{
    ImageBuilder, MB, STATE_ZERO, WIN_SEQ, braced, locator, windows_locator, windows_log,
};
use vhdkit::crc32c::checksum;
use vhdkit::disk::{DEFAULT_MAX_CHAIN_DEPTH, Extent, Image, OpenOptions, ParentOpener};
use vhdkit::header::Header;
use vhdkit::inspect::{Limits, inspect};
use vhdkit::log::ReplayLimits;
use vhdkit::parent::Candidate;
use vhdkit::region::RegionTable;
use vhdkit::{ByteSource, Error};

/// Wall-clock allowance for one case.
const CASE_DEADLINE: Duration = Duration::from_secs(5);

/// The bytes one case may request through the counting source, in addition to once the image
/// length: `inspect` is capped at 256 KiB, and each of the opens (replay on or off) and the chain
/// reads headers, tables and metadata of at most about 1.3 MiB each plus a replayed log, bounded by
/// the file, so a handful of file-length reads and the 1 MiB range buffers are the most a correct
/// reader asks for. A buffer sized from a field of the file would blow through it.
const BYTES_PER_CASE_FLAT: u64 = 8 * MB;
const BYTES_PER_CASE_PER_FILE_BYTE: u64 = 1;

/// The caps of the small `inspect` run.
const SMALL: Limits = Limits {
    max_bytes_read: 256 * 1024,
    max_entries_scanned: 64,
};

/// Most extents followed in one plan.
const MAX_EXTENTS: usize = 1 << 14;

/// `VHDKIT_FUZZ_ITERS`: a multiplier on every iteration count (default 1).
fn iters_multiplier() -> usize {
    std::env::var("VHDKIT_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&m| m >= 1)
        .unwrap_or(1)
}

/// `VHDKIT_FUZZ_SEED`: an offset mixed into every seed (default 0, which leaves the seed alone).
fn seed_offset() -> u64 {
    std::env::var("VHDKIT_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// The seed to use for a base seed and an offset; offset 0 is the identity.
fn offset_seed(base: u64, offset: u64) -> u64 {
    base ^ offset.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(17)
}

/// The extra mutation kinds run when the campaign is on (`VHDKIT_FUZZ_ITERS` or `VHDKIT_FUZZ_SEED`
/// set) and in the fixed `fuzz_extended_*` tests; the default cases never use them.
fn extended() -> bool {
    iters_multiplier() > 1 || seed_offset() != 0
}

/// xorshift64*: tiny, fixed, no operating system randomness.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
}

/// A source that counts every byte requested, whether or not the read succeeds.
#[derive(Clone, Copy)]
struct Count<'a> {
    bytes: &'a [u8],
    total: &'a Cell<u64>,
}

impl ByteSource for Count<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.total.set(self.total.get() + buf.len() as u64);
        self.bytes.read_at(offset, buf)
    }
}

/// Hands back one fixed byte string as the parent and counts how often it is asked.
struct FixedOpener<'a> {
    bytes: &'a [u8],
    total: &'a Cell<u64>,
    calls: usize,
}

impl<'a> ParentOpener<Count<'a>> for FixedOpener<'a> {
    fn open_parent(&mut self, _: &[Candidate<'_>]) -> Result<Option<Count<'a>>, Error> {
        self.calls += 1;
        Ok(Some(Count {
            bytes: self.bytes,
            total: self.total,
        }))
    }
}

/// An image, the (offset, width) of the fields worth overwriting, and where its log entry sits.
struct Seed {
    name: &'static str,
    img: Vec<u8>,
    fields: Vec<(usize, usize)>,
    /// Region-table entries, metadata-table entries and BAT entries (offset of each, length).
    entries: Vec<(usize, usize)>,
    log_off: Option<usize>,
    hot: Vec<(usize, usize)>,
    bat: usize,
    bitmap: usize,
    metadata: usize,
    locator: Option<usize>,
    /// The Windows layout (`ImageBuilder::windows_layout`): enables the layout-specific kinds.
    win: bool,
    /// Offset of the stale copy of the last metadata-table entry, and the table's entry count.
    stale: usize,
    items: usize,
}

fn seed_of(name: &'static str, b: &ImageBuilder, has_locator: bool, log_off: Option<u64>) -> Seed {
    let mut fields: Vec<(usize, usize)> = Vec::new();
    let mut entries: Vec<(usize, usize)> = Vec::new();
    let mut hot: Vec<(usize, usize)> = vec![(0, 8)];
    for h in [65536usize, 131072] {
        for (at, w) in [(4, 4), (8, 8), (64, 2), (66, 2), (68, 4), (72, 8), (0, 4)] {
            fields.push((h + at, w));
        }
        hot.push((h, 80));
    }
    for t in [196608usize, 262144] {
        for (at, w) in [(4, 4), (8, 4), (12, 4), (0, 4)] {
            fields.push((t + at, w));
        }
        for i in 0..3 {
            let e = t + 16 + 32 * i;
            for (at, w) in [(16, 8), (24, 4), (28, 4)] {
                fields.push((e + at, w));
            }
            entries.push((e, 32));
        }
        hot.push((t, 128));
    }
    let m = usize::try_from(b.metadata_offset()).unwrap();
    for (at, w) in [(0, 8), (8, 2), (10, 2)] {
        fields.push((m + at, w));
    }
    hot.push((m, 32 + 32 * 6));
    let items = if has_locator { 6 } else { 5 };
    for i in 0..items {
        let e = m + 32 + 32 * i;
        for (at, w) in [(16, 4), (20, 4), (24, 4)] {
            fields.push((e + at, w));
        }
        entries.push((e, 32));
    }
    // File parameters, disk size, logical and physical sector size.
    let item = |i: usize| m + 65536 + 4096 * i;
    for (at, w) in [
        (item(0), 4),
        (item(0) + 4, 4),
        (item(1), 8),
        (item(3), 4),
        (item(4), 4),
    ] {
        fields.push((at, w));
    }
    hot.push((item(0), 8));
    hot.push((item(1), 8));
    if has_locator {
        let l = item(5);
        for (at, w) in [(16, 2), (18, 2)] {
            fields.push((l + at, w));
        }
        for i in 0..3 {
            let e = l + 20 + 12 * i;
            for (at, w) in [(0, 4), (4, 4), (8, 2), (10, 2)] {
                fields.push((e + at, w));
            }
        }
        hot.push((l, 200));
    }
    let bat = usize::try_from(b.bat_offset()).unwrap();
    let bitmap = b.bitmap_index(0);
    for i in (0..12).chain([bitmap]) {
        fields.push((bat + 8 * i, 8));
        entries.push((bat + 8 * i, 8));
    }
    hot.push((bat, 128));
    let log_off = log_off.map(|o| usize::try_from(o).unwrap());
    if let Some(l) = log_off {
        for (at, w) in [
            (0, 4),
            (4, 4),
            (8, 4),
            (12, 4),
            (16, 8),
            (24, 4),
            (28, 4),
            (48, 8),
            (56, 8),
            (64, 4),
            (68, 4),
            (72, 8),
            (80, 8),
            (88, 8),
            (4096, 4),
            (4100, 4),
            (8188, 4),
        ] {
            fields.push((l + at, w));
        }
        hot.push((l, 128));
        hot.push((l + 4096, 32));
    }
    Seed {
        name,
        img: b.build(),
        fields,
        entries,
        log_off,
        hot,
        bat,
        bitmap,
        metadata: m,
        locator: has_locator.then(|| item(5)),
        win: false,
        stale: 0,
        items,
    }
}

fn fixed_like() -> Seed {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.leave_allocated = true;
    for blk in 0..4 {
        b.present_block(blk, |i| (i as u8) ^ (blk as u8));
    }
    seed_of("fixed", &b, false, None)
}

fn dynamic() -> Seed {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.present_block(0, |i| i as u8);
    b.set_payload(1, STATE_ZERO, 0);
    b.present_block(2, |i| (i >> 3) as u8);
    seed_of("dynamic", &b, false, None)
}

fn child_builder() -> ImageBuilder {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("parent_linkage", &braced(common::guid(7))),
        ("relative_path", "p.vhdx"),
    ]));
    let m = b.present_block(1, |i| i as u8);
    b.set_payload(1, common::STATE_PARTIALLY_PRESENT, m);
    b.set_bitmap(0, &[0xF0, 0x0F]);
    b.present_block(3, |i| (i >> 2) as u8);
    b
}

fn differencing() -> Seed {
    seed_of("differencing", &child_builder(), true, None)
}

fn parent_seed() -> Seed {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    b.data_write = common::guid(7);
    b.disk_id = common::guid(0xE1);
    b.file_write = b.disk_id;
    b.present_block(0, |_| 0x55);
    b.present_block(1, |_| 0x66);
    b.present_block(2, |_| 0x77);
    seed_of("parent", &b, false, None)
}

fn logged() -> Seed {
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512);
    let m0 = b.present_block(0, |i| i as u8);
    b.present_block(2, |i| (i >> 3) as u8);
    let mut sector = [0xEEu8; 4096];
    sector[0] = 1;
    sector[4095] = 2;
    let entry = common::log_entry_overwrite(common::guid(0x1C), 1, m0 * MB, &sector);
    let at = b.set_log(&entry);
    seed_of("logged", &b, false, Some(at))
}

/// A Windows-layout seed: the generic fields (headers, tables, BAT, log) from `seed_of`, with the
/// metadata items re-pointed at their packed offsets, the stale table entry and the packed locator.
fn win_seed(name: &'static str, b: &ImageBuilder, has_locator: bool) -> Seed {
    let mut s = seed_of(name, b, has_locator, Some(MB));
    let m = s.metadata;
    let junk = m + 65536..m + 65536 + 4096 * 6;
    s.fields.retain(|f| !junk.contains(&f.0));
    s.hot.retain(|f| !junk.contains(&f.0));
    // Packed items: 8, 8, 4, 4, 16 bytes from 0x10000, the locator at 0x10028.
    for (at, w) in [(0, 4), (4, 4), (8, 8), (16, 4), (20, 4), (24, 8)] {
        s.fields.push((m + 0x10000 + at, w));
    }
    s.hot.push((m + 0x10000, 0x28));
    let stale = m + 32 + 32 * s.items;
    for (at, w) in [(0, 8), (8, 8), (16, 4), (20, 4), (24, 4)] {
        s.fields.push((stale + at, w));
    }
    s.entries.push((stale, 32));
    s.stale = stale;
    if has_locator {
        let l = m + 0x10028;
        for (at, w) in [(16, 2), (18, 2)] {
            s.fields.push((l + at, w));
        }
        for i in 0..5 {
            let e = l + 20 + 12 * i;
            for (at, w) in [(0, 4), (4, 4), (8, 2), (10, 2)] {
                s.fields.push((e + at, w));
            }
        }
        s.hot.push((l, 0x100));
        s.locator = Some(l);
    }
    // The second log entry (header, descriptors at +4096) and its data sector at +8192.
    let l = usize::try_from(MB).unwrap();
    for (at, w) in [
        (4096, 4),
        (4100, 4),
        (4104, 4),
        (4108, 4),
        (4112, 8),
        (4120, 4),
        (4128, 8),
        (4144, 8),
        (4152, 8),
        (4160, 4),
        (4168, 8),
        (4176, 8),
        (4184, 8),
        (4192, 4),
        (4200, 8),
        (4208, 8),
        (8192, 4),
        (8196, 4),
        (12284, 4),
    ] {
        s.fields.push((l + at, w));
    }
    s.hot.push((l + 4096, 64 + 32 * 16));
    s.hot.push((l + 8192, 32));
    s.win = true;
    s
}

fn win_builder() -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512).windows_layout()
}

/// A Windows dynamic image with present blocks and the reserved foreign log (zero `LogGuid`).
fn win_dynamic() -> Seed {
    let mut b = win_builder();
    b.present_block(0, |i| (i % 251) as u8);
    b.set_payload(1, STATE_ZERO, 0);
    b.present_block(2, |i| (i >> 3) as u8);
    win_seed("win-dynamic", &b, false)
}

/// A Windows image whose header names the log's GUID, so replay runs.
fn win_logged() -> Seed {
    let g = common::guid(0x5E);
    let sector = [0xCDu8; 4096];
    let mut probe = win_builder();
    let m0 = probe.present_block(0, |_| 0x55);
    let mut b = win_builder().with_windows_log(windows_log(g, WIN_SEQ, m0 * MB, &sector));
    assert_eq!(b.present_block(0, |_| 0x55), m0);
    b.present_block(2, |i| (i >> 3) as u8);
    b.log_guid = g;
    win_seed("win-logged", &b, false)
}

const WIN_ABSOLUTE: &str = r"D:\vms\parent.vhdx";
const WIN_RELATIVE: &str = r".\parent.vhdx";
const WIN_VOLUME: &str = r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}\vms\parent.vhdx";

fn win_parent_builder() -> ImageBuilder {
    let mut p = win_builder();
    p.present_block(0, |_| 0x55);
    p.present_block(1, |_| 0x66);
    p.present_block(2, |_| 0x77);
    p
}

fn win_parent() -> Seed {
    win_seed("win-parent", &win_parent_builder(), false)
}

/// A Windows differencing child of `win_parent`: the same Virtual Disk ID and `DataWriteGuid`, a
/// different `FileWriteGuid`, a packed Windows locator.
fn win_child() -> Seed {
    let p = win_parent_builder();
    let mut c = win_builder().differencing(windows_locator(
        p.data_write,
        WIN_ABSOLUTE,
        WIN_RELATIVE,
        WIN_VOLUME,
    ));
    c.disk_id = p.disk_id;
    c.data_write = p.data_write;
    c.file_write = common::guid(0xC3);
    let m = c.present_block(1, |i| i as u8);
    c.set_payload(1, common::STATE_PARTIALLY_PRESENT, m);
    c.set_bitmap(0, &[0xF0, 0x0F]);
    c.present_block(3, |i| (i >> 2) as u8);
    win_seed("win-child", &c, true)
}

fn put(img: &mut [u8], at: usize, width: usize, v: u64) {
    if at.checked_add(width).is_some_and(|e| e <= img.len()) {
        img[at..at + width].copy_from_slice(&v.to_le_bytes()[..width]);
    }
}

fn reseal(img: &mut [u8], at: usize, len: usize) {
    if at.checked_add(len).is_some_and(|e| e <= img.len()) {
        img[at + 4..at + 8].fill(0);
        let crc = checksum(&img[at..at + len]);
        img[at + 4..at + 8].copy_from_slice(&crc.to_le_bytes());
    }
}

/// Re-compute every CRC-32C the reader checks before it looks behind it.
fn reseal_all(img: &mut [u8], log_off: Option<usize>) {
    for at in [65536, 131072] {
        reseal(img, at, 4096);
    }
    for at in [196608, 262144] {
        reseal(img, at, 65536);
    }
    let claimed = img
        .get(65536 + 72..65536 + 80)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        .and_then(|o| usize::try_from(o).ok());
    for off in [log_off, claimed].into_iter().flatten() {
        let Some(len) = off.checked_add(12).and_then(|e| img.get(off + 8..e)) else {
            continue;
        };
        let len = u32::from_le_bytes(len.try_into().unwrap()) as usize;
        if len >= 64 && len % 4096 == 0 && len <= 1 << 20 {
            reseal(img, off, len);
        }
    }
}

/// Re-seal the log entry at `off` when its length field is plausible.
fn reseal_entry(img: &mut [u8], off: usize) {
    let Some(len) = off.checked_add(12).and_then(|e| img.get(off + 8..e)) else {
        return;
    };
    let len = u32::from_le_bytes(len.try_into().unwrap()) as usize;
    if len >= 64 && len % 4096 == 0 && len <= 1 << 20 {
        reseal(img, off, len);
    }
}

/// A boundary value for a field `width` bytes wide, in a file of `size` bytes.
fn boundary(rng: &mut Rng, width: usize, size: u64) -> u64 {
    let max = if width == 8 {
        u64::MAX
    } else {
        (1u64 << (8 * width)) - 1
    };
    let v = match rng.below(14) {
        0 => 0,
        1 => 1,
        2 => max,
        3 => max - 1,
        4 => 2047,
        5 => 2048,
        6 => size.wrapping_sub(1),
        7 => size,
        8 => size + 1,
        9 => 1 << 20,
        10 => (1 << 20) - 1,
        11 => (size / 2) & !0xFFFFF,
        12 => rng.next() & 0xFFFF_FFFF,
        _ => rng.next(),
    };
    v & max
}

/// Apply the mutations; the notes say what was done, for the failure message.
fn mutate(rng: &mut Rng, seed: &Seed, notes: &mut Vec<String>) -> Vec<u8> {
    mutate_with(rng, seed, notes, false)
}

fn rd64(img: &[u8], at: usize) -> Option<u64> {
    img.get(at..at.checked_add(8)?)
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
}

/// The extra kinds: swapped copies, BAT entries into the header section or the log, bitmap entries
/// at payload blocks, locator offsets into the locator, log descriptors past the file.
fn mutate_extra(rng: &mut Rng, seed: &Seed, img: &mut Vec<u8>, notes: &mut Vec<String>) -> bool {
    let size = img.len() as u64;
    let swap = |img: &mut Vec<u8>, a: usize, b: usize, n: usize| {
        if b + n <= img.len() {
            for i in 0..n {
                img.swap(a + i, b + i);
            }
        }
    };
    let mut reseal_now = false;
    match rng.below(8) {
        0 => {
            notes.push("swap headers".into());
            swap(img, 65536, 131072, 4096);
        }
        1 => {
            notes.push("swap region tables".into());
            swap(img, 196608, 262144, 65536);
        }
        2 => {
            notes.push("swap one header with one region table".into());
            swap(img, 65536 + 4096 * rng.below(2) * 16, 196608, 4096);
        }
        3 => {
            let i = rng.below(13);
            let i = if i == 12 { seed.bitmap } else { i };
            let at = seed.bat + 8 * i;
            let target = match rng.below(4) {
                0 => 0,
                1 => 1 + rng.below(3) as u64,
                2 => seed.log_off.map_or(1, |l| (l >> 20) as u64),
                _ => rng.below(2) as u64,
            };
            let state = [6u64, 7, 1, 2, 3, 0][rng.below(6)];
            notes.push(format!("bat[{i}] state {state} -> mb {target}"));
            put(img, at, 8, state | (target << 20));
        }
        4 => {
            // The sector-bitmap entry (or a payload entry) pointing at a payload block.
            let src = rd64(img, seed.bat + 8 * rng.below(4)).unwrap_or(0) & !0xFFFFF;
            let dst = if rng.chance(1, 2) {
                seed.bitmap
            } else {
                rng.below(12)
            };
            let state = [6u64, 7][rng.below(2)];
            notes.push(format!("bat[{dst}] state {state} -> payload {src:#x}"));
            put(img, seed.bat + 8 * dst, 8, state | src);
        }
        5 => {
            let Some(l) = seed.locator else {
                return false;
            };
            let e = l + 20 + 12 * rng.below(3);
            let small = [0u64, 4, 16, 20, 32, 56, 60][rng.below(7)];
            let k = rng.below(4);
            notes.push(format!("locator entry @{e:#x} field {k} = {small}"));
            match k {
                0 => put(img, e, 4, small),
                1 => put(img, e + 4, 4, small),
                2 => put(img, e + 8, 2, 1 + small),
                _ => put(img, e + 10, 2, 1 + small),
            }
        }
        6 => {
            let Some(l) = seed.log_off else {
                return false;
            };
            let v = [size, size - 4096, size + 4096, 1 << 40, 0, 65536, !4095u64][rng.below(7)];
            notes.push(format!("log descriptor file offset {v:#x}"));
            put(img, l + 80, 8, v);
            reseal_now = true;
        }
        _ => {
            // A log entry whose sequence and CRC agree but whose count or length is not what fits.
            let Some(l) = seed.log_off else {
                return false;
            };
            let v = [0u64, 1, 2, 255, 1 << 20, 0xFFFF_FFFF][rng.below(6)];
            let at = [(l + 24, 4), (l + 28, 4), (l + 12, 4), (l + 8, 4)][rng.below(4)];
            notes.push(format!("log entry field @{:#x} = {v:#x}", at.0));
            put(img, at.0, at.1, v);
            reseal_now = true;
        }
    }
    let _ = seed.metadata;
    reseal_now
}

/// The kinds specific to the Windows layout: the stale trailing metadata-table entry corrupted, bits
/// flipped in the reserved log's entries (foreign under a zero `LogGuid`), and the BAT-first region
/// table order swapped. Returns whether the headers, tables and log must be re-sealed.
fn mutate_windows(rng: &mut Rng, seed: &Seed, img: &mut [u8], notes: &mut Vec<String>) -> bool {
    match rng.below(3) {
        0 => {
            let at = seed.stale;
            match rng.below(5) {
                0 => {
                    let (i, bit) = (rng.below(32), 1u8 << rng.below(8));
                    notes.push(format!("stale entry flip @{:#x} ^ {bit:#x}", at + i));
                    if let Some(b) = img.get_mut(at + i) {
                        *b ^= bit;
                    }
                }
                1 => {
                    let (k, w) = [(16, 4), (20, 4), (24, 4), (0, 8), (8, 8)][rng.below(5)];
                    let v = boundary(rng, w, img.len() as u64);
                    notes.push(format!("stale entry put{} @{:#x} = {v:#x}", w * 8, at + k));
                    put(img, at + k, w, v);
                }
                2 => {
                    // The stale entry becomes live: EntryCount covers it (a duplicate item).
                    let n = seed.items as u64 + 1 + rng.below(2) as u64;
                    notes.push(format!("metadata entry count {n} over the stale entry"));
                    put(img, seed.metadata + 10, 2, n);
                }
                3 => {
                    notes.push("zero the stale entry".into());
                    if let Some(e) = img.get_mut(at..at + 32) {
                        e.fill(0);
                    }
                }
                _ => {
                    let from = seed.metadata + 32 + 32 * rng.below(seed.items);
                    notes.push(format!("copy entry @{from:#x} over the stale entry"));
                    if from + 32 <= img.len() && at + 32 <= img.len() {
                        img.copy_within(from..from + 32, at);
                    }
                }
            }
            false
        }
        1 => {
            let l = seed.log_off.unwrap_or(1 << 20);
            for _ in 0..=rng.below(3) {
                // The two entries sit in the first 12 KiB; the rest of the region is zeros.
                let at = l + if rng.chance(9, 10) {
                    rng.below(12288)
                } else {
                    rng.below(1 << 20)
                };
                let bit = 1u8 << rng.below(8);
                notes.push(format!("log flip @{at:#x} ^ {bit:#x}"));
                if let Some(b) = img.get_mut(at) {
                    *b ^= bit;
                }
            }
            rng.chance(1, 2)
        }
        _ => {
            let which = rng.below(3);
            notes.push(format!("swap region-table entries (tables {which})"));
            for (k, t) in [196608usize, 262144].into_iter().enumerate() {
                if which == 2 || which == k {
                    for i in 0..32 {
                        img.swap(t + 16 + i, t + 48 + i);
                    }
                }
            }
            true
        }
    }
}

fn mutate_with(rng: &mut Rng, seed: &Seed, notes: &mut Vec<String>, ext: bool) -> Vec<u8> {
    mutate_core(rng, seed, notes, ext)
}

/// The shared body. The Windows-layout kinds run only for a `win` seed, after the extra kinds and
/// before the reseal, and draw nothing from the generator otherwise, so the stream of every other
/// seed is what it was before they existed.
fn mutate_core(rng: &mut Rng, seed: &Seed, notes: &mut Vec<String>, ext: bool) -> Vec<u8> {
    let mut img = seed.img.clone();
    let size = img.len() as u64;
    let mut truncate = None;
    for _ in 0..=rng.below(3) {
        match rng.below(11) {
            0..=5 | 9 => {
                let (at, w) = seed.fields[rng.below(seed.fields.len())];
                let v = boundary(rng, w, size);
                notes.push(format!("put{} @{at:#x} = {v:#x}", w * 8));
                put(&mut img, at, w, v);
            }
            6 | 7 => {
                let (at, len) = seed.hot[rng.below(seed.hot.len())];
                let at = at + rng.below(len);
                let bit = 1u8 << rng.below(8);
                notes.push(format!("flip @{at:#x} ^ {bit:#x}"));
                if let Some(b) = img.get_mut(at) {
                    *b ^= bit;
                }
            }
            8 => {
                if seed.entries.is_empty() {
                    continue;
                }
                let (a, len) = seed.entries[rng.below(seed.entries.len())];
                let (b, len2) = seed.entries[rng.below(seed.entries.len())];
                let n = len.min(len2);
                notes.push(format!("copy {n} bytes @{a:#x} -> @{b:#x}"));
                if a + n <= img.len() && b + n <= img.len() {
                    img.copy_within(a..a + n, b);
                }
            }
            _ => {
                let at = match rng.below(4) {
                    0 => rng.below(img.len()),
                    1 => seed.fields[rng.below(seed.fields.len())].0,
                    2 => img.len() - 1,
                    _ => rng.below(512 * 1024),
                };
                notes.push(format!("truncate to {at:#x}"));
                truncate = Some(truncate.map_or(at, |t: usize| t.min(at)));
            }
        }
    }
    let mut force = false;
    if ext {
        for _ in 0..=rng.below(2) {
            force |= mutate_extra(rng, seed, &mut img, notes);
        }
    }
    if seed.win {
        for _ in 0..rng.below(3) {
            force |= mutate_windows(rng, seed, &mut img, notes);
        }
    }
    if rng.chance(7, 10) || force {
        notes.push("reseal".into());
        reseal_all(&mut img, seed.log_off);
        if seed.win {
            // The second Windows log entry (the one with the descriptors) sits at +4096.
            if let Some(l) = seed.log_off {
                reseal_entry(&mut img, l + 4096);
            }
        }
    }
    if let Some(t) = truncate {
        img.truncate(t);
    }
    img
}

/// Plan and read a few ranges of the virtual disk, checking what a plan must satisfy.
fn exercise(image: &Image<Count<'_>>, bytes: &[u8]) {
    let vs = image.virtual_size();
    let ranges = [
        (0, vs.min(65536)),
        (vs / 2, (vs - vs / 2).min(100_000)),
        (vs.saturating_sub(4096), vs.min(4096)),
        (1, vs.saturating_sub(1).min(1 << 20)),
        (vs, 0),
        (vs, 1),
        (vs.saturating_sub(1), 2),
        (u64::MAX, 2),
        (u64::MAX - 1, 2),
    ];
    for (offset, len) in ranges {
        let inside = offset.checked_add(len).is_some_and(|e| e <= vs);
        let plan = image.plan_read(offset, len);
        assert_eq!(plan.is_ok(), inside, "plan_read({offset}, {len}) of {vs}");
        let Ok(plan) = plan else { continue };
        let mut sum = 0u64;
        let mut clean = true;
        let mut n = 0;
        for extent in plan {
            n += 1;
            if n > MAX_EXTENTS {
                clean = false;
                break;
            }
            if let Ok(e) = extent {
                assert!(!e.is_empty() || len == 0, "empty extent");
                sum += e.len();
            } else {
                clean = false;
                break;
            }
        }
        if clean {
            assert_eq!(sum, len, "plan tiles ({offset}, {len})");
        }
        if len <= 1 << 20 {
            let mut buf = vec![0u8; usize::try_from(len).unwrap()];
            let whole = image.read_at(offset, &mut buf);
            differential(image, bytes, offset, len, &buf, whole.is_ok());
        }
    }
    let _ = image.validate_bat(1 << 12, 1 << 10);
}

/// `Image::read_at` against the planned extents on the same bytes: re-materialise the plan by hand
/// (zero runs as zeros, file runs from the file bytes, parent runs from the parent), and the range
/// read in two halves; all must equal the one-shot read, and a file run must lie inside the file.
fn differential(
    image: &Image<Count<'_>>,
    bytes: &[u8],
    offset: u64,
    len: u64,
    got: &[u8],
    ok: bool,
) {
    let Ok(plan) = image.plan_read(offset, len) else {
        return;
    };
    // A replayed log overlays the file and may extend it, so the raw bytes are not the answer
    // then: only the split-read agreement below applies.
    if !image.log_replayed() {
        let mut want = Vec::with_capacity(got.len());
        let mut planned_ok = true;
        for extent in plan {
            match extent {
                Ok(Extent::Zero { len }) => want.resize(want.len() + len as usize, 0),
                Ok(Extent::File { offset: at, len }) => {
                    let end = at.checked_add(len);
                    if let Some(b) =
                        end.and_then(|e| bytes.get(at as usize..usize::try_from(e).ok()?))
                    {
                        want.extend_from_slice(b);
                    } else {
                        planned_ok = false;
                        break;
                    }
                }
                Ok(Extent::Parent { len }) => {
                    let pos = offset + want.len() as u64;
                    let mut b = vec![0u8; len as usize];
                    if let Some(Ok(())) = image.parent().map(|p| p.read_at(pos, &mut b)) {
                        want.extend_from_slice(&b);
                    } else {
                        planned_ok = false;
                        break;
                    }
                }
                Err(_) => {
                    planned_ok = false;
                    break;
                }
            }
        }
        assert_eq!(
            ok, planned_ok,
            "read_at ok={ok} but the plan materialises ok={planned_ok} at ({offset}, {len})"
        );
        if ok {
            assert!(want == got, "plan and read_at differ at ({offset}, {len})");
        }
    }
    if !ok {
        return;
    }
    if len >= 2 {
        let half = len / 2;
        let mut a = vec![0u8; half as usize];
        let mut b = vec![0u8; (len - half) as usize];
        let ra = image.read_at(offset, &mut a);
        let rb = image.read_at(offset + half, &mut b);
        assert!(
            ra.is_ok() && rb.is_ok(),
            "halves of ({offset}, {len}) fail but the whole succeeds"
        );
        a.extend_from_slice(&b);
        assert!(
            a == got,
            "split read differs from whole at ({offset}, {len})"
        );
    }
}

fn options(iter: usize) -> OpenOptions {
    OpenOptions::new()
        .with_log_replay(iter % 2 == 0)
        .with_replay_limits(ReplayLimits::new().with_overlay_cap(1 << 20))
}

thread_local! {}

fn check_bound(total: &Cell<u64>, files: &[usize]) {
    let bound = BYTES_PER_CASE_FLAT
        + BYTES_PER_CASE_PER_FILE_BYTE * files.iter().map(|&l| l as u64).sum::<u64>();
    assert!(
        total.get() <= bound,
        "requested {} bytes, bound {bound}",
        total.get()
    );
}

/// What the cases did: the most bytes requested in one case, and how many opened.
#[derive(Default)]
struct Stats {
    peak: Cell<u64>,
    opened: Cell<usize>,
}

/// Every entry point on one image.
fn drive(img: &[u8], iter: usize, peak: &Stats) {
    let total = Cell::new(0);
    let src = Count {
        bytes: img,
        total: &total,
    };
    let r = inspect(&src, SMALL);
    assert!(
        total.get() <= SMALL.max_bytes_read,
        "inspect requested {} bytes",
        total.get()
    );
    if let Ok(i) = r {
        assert!(i.bytes_read <= SMALL.max_bytes_read);
        assert!(i.entries_scanned <= SMALL.max_entries_scanned);
    }
    if let Ok(image) = Image::open(src, &options(iter)) {
        peak.opened.set(peak.opened.get() + 1);
        exercise(&image, img);
    }
    check_bound(&total, &[img.len()]);
    peak.peak.set(peak.peak.get().max(total.get()));
}

/// Run `body` and, on a panic, say which seed and iteration reproduce it.
fn guarded(test: &str, seed: u64, iter: usize, notes: &[String], body: impl FnOnce()) {
    let start = Instant::now();
    if let Err(p) = catch_unwind(AssertUnwindSafe(body)) {
        eprintln!("{test}: seed {seed:#x} iteration {iter} panicked after: {notes:?}");
        resume_unwind(p);
    }
    assert!(
        start.elapsed() < CASE_DEADLINE,
        "{test}: seed {seed:#x} iteration {iter} took {:?} after {notes:?}",
        start.elapsed()
    );
}

/// `VHDKIT_FUZZ_ONLY`: drive only this iteration (all are generated, so the stream is unchanged).
fn only_iteration() -> Option<usize> {
    std::env::var("VHDKIT_FUZZ_ONLY")
        .ok()
        .and_then(|v| v.parse().ok())
}

fn run_single(seed: &Seed, base_seed: u64, iterations: usize, force_ext: bool) {
    let rng_seed = offset_seed(base_seed, seed_offset());
    let iterations = iterations * iters_multiplier();
    let ext = force_ext || extended();
    let mut rng = Rng::new(rng_seed);
    let peak = Stats::default();
    // The pristine seed must be a good image: the fuzzer starts from something that opens.
    let total = Cell::new(0);
    let src = Count {
        bytes: &seed.img,
        total: &total,
    };
    assert!(inspect(&src, Limits::default()).is_ok(), "{}", seed.name);
    let opts = OpenOptions::new().with_log_replay(true);
    assert!(Image::open(src, &opts).is_ok(), "{} opens", seed.name);
    for iter in 0..iterations {
        let mut notes = Vec::new();
        let img = mutate_with(&mut rng, seed, &mut notes, ext);
        if only_iteration().is_some_and(|o| o != iter) {
            continue;
        }
        guarded(seed.name, rng_seed, iter, &notes, || {
            drive(&img, iter, &peak);
        });
    }
    eprintln!(
        "{}: {iterations} iterations, {} opened, peak {} bytes requested in one case",
        seed.name,
        peak.opened.get(),
        peak.peak.get()
    );
}

const ITERATIONS: usize = 1500;

#[test]
fn fuzz_fixed_like_image() {
    run_single(&fixed_like(), 0x9E37_79B9_7F4A_7C15, ITERATIONS, false);
}

#[test]
fn fuzz_dynamic_image() {
    run_single(&dynamic(), 0xD1B5_4A32_D192_ED03, ITERATIONS, false);
}

#[test]
fn fuzz_differencing_image_alone() {
    run_single(&differencing(), 0xA24B_AED4_963E_E407, ITERATIONS, false);
}

#[test]
fn fuzz_image_with_a_log() {
    run_single(&logged(), 0x8CB9_2BA7_2F3D_8DD7, ITERATIONS * 2, false);
}

const EXT_ITERATIONS: usize = 250;

#[test]
fn fuzz_extended_kinds_on_every_seed() {
    run_single(&fixed_like(), 0x1111_2222_3333_4445, EXT_ITERATIONS, true);
    run_single(&dynamic(), 0x2222_3333_4444_5557, EXT_ITERATIONS, true);
    run_single(&differencing(), 0x3333_4444_5555_6669, EXT_ITERATIONS, true);
    run_single(&logged(), 0x4444_5555_6666_777B, EXT_ITERATIONS, true);
}

/// Open a chain: the mutated child with the same file, a pristine parent or a mutated parent.
fn drive_chain(child: &[u8], parent: &[u8], iter: usize, peak: &Stats) {
    let total = Cell::new(0);
    let src = Count {
        bytes: child,
        total: &total,
    };
    let mut opener = FixedOpener {
        bytes: parent,
        total: &total,
        calls: 0,
    };
    let r = Image::open_chain(src, &options(iter), &mut opener);
    assert!(
        opener.calls <= DEFAULT_MAX_CHAIN_DEPTH,
        "opener asked too often"
    );
    if let Ok(image) = r {
        peak.opened.set(peak.opened.get() + 1);
        let mut depth = 1;
        let mut at = &image;
        while let Some(p) = at.parent() {
            depth += 1;
            at = p;
        }
        assert!(depth <= DEFAULT_MAX_CHAIN_DEPTH, "chain depth {depth}");
        exercise(&image, child);
    }
    check_bound(&total, &[child.len(), parent.len()]);
    peak.peak.set(peak.peak.get().max(total.get()));
}

#[test]
fn fuzz_chain_with_the_same_a_pristine_or_a_mutated_parent() {
    let child = differencing();
    let parent = parent_seed();
    // The pristine pair is a good chain, and its first block reads from the parent.
    {
        let total = Cell::new(0);
        let mut opener = FixedOpener {
            bytes: &parent.img,
            total: &total,
            calls: 0,
        };
        let src = Count {
            bytes: &child.img,
            total: &total,
        };
        let image = Image::open_chain(src, &OpenOptions::new(), &mut opener).expect("chain");
        let mut buf = [0u8; 4];
        image.read_at(0, &mut buf).unwrap();
        assert_eq!(buf, [0x55; 4]);
    }
    let rng_seed = offset_seed(0xC2B2_AE3D_27D4_EB4F, seed_offset());
    let mut rng = Rng::new(rng_seed);
    let peak = Stats::default();
    let iterations = ITERATIONS * iters_multiplier();
    let ext = extended();
    for iter in 0..iterations {
        let mut notes = Vec::new();
        let c = mutate_with(&mut rng, &child, &mut notes, ext);
        let mode = rng.below(4);
        let p = if mode == 2 {
            notes.push("parent mutated".into());
            mutate_with(&mut rng, &parent, &mut notes, ext)
        } else {
            Vec::new()
        };
        if only_iteration().is_some_and(|o| o != iter) {
            continue;
        }
        guarded("chain", rng_seed, iter, &notes, || match mode {
            0 | 3 => drive_chain(&c, &parent.img, iter, &peak),
            1 => drive_chain(&c, &c, iter, &peak),
            _ => drive_chain(&c, &p, iter, &peak),
        });
    }
    eprintln!(
        "chain: {iterations} iterations, {} opened, peak {} bytes requested in one case",
        peak.opened.get(),
        peak.peak.get()
    );
}

const WIN_ITERATIONS: usize = 250;

#[test]
fn fuzz_windows_layout_images() {
    for (seed, base) in [
        (win_dynamic(), 0x5851_F42D_4C95_7F2D),
        (win_logged(), 0x1405_7B7E_F767_814F),
        (win_child(), 0x2545_F491_4F6C_DD1D),
    ] {
        // Every default and extra kind, plus the three Windows kinds.
        run_single(&seed, base, WIN_ITERATIONS, true);
    }
}

#[test]
fn fuzz_windows_layout_chain() {
    let child = win_child();
    let parent = win_parent();
    {
        let total = Cell::new(0);
        let mut opener = FixedOpener {
            bytes: &parent.img,
            total: &total,
            calls: 0,
        };
        let src = Count {
            bytes: &child.img,
            total: &total,
        };
        let image = Image::open_chain(src, &OpenOptions::new(), &mut opener).expect("chain");
        let mut buf = [0u8; 4];
        image.read_at(0, &mut buf).unwrap();
        assert_eq!(buf, [0x55; 4]);
        assert_ne!(
            image.file_write_guid(),
            image.parent().unwrap().file_write_guid()
        );
    }
    let rng_seed = offset_seed(0x3C6E_F372_FE94_F82B, seed_offset());
    let mut rng = Rng::new(rng_seed);
    let peak = Stats::default();
    let iterations = WIN_ITERATIONS * iters_multiplier();
    for iter in 0..iterations {
        let mut notes = Vec::new();
        let c = mutate_with(&mut rng, &child, &mut notes, true);
        let mode = rng.below(4);
        let p = if mode == 2 {
            notes.push("parent mutated".into());
            mutate_with(&mut rng, &parent, &mut notes, true)
        } else {
            Vec::new()
        };
        if only_iteration().is_some_and(|o| o != iter) {
            continue;
        }
        guarded("win-chain", rng_seed, iter, &notes, || match mode {
            0 | 3 => drive_chain(&c, &parent.img, iter, &peak),
            1 => drive_chain(&c, &c, iter, &peak),
            _ => drive_chain(&c, &p, iter, &peak),
        });
    }
    eprintln!(
        "win-chain: {iterations} iterations, {} opened, peak {} bytes requested in one case",
        peak.opened.get(),
        peak.peak.get()
    );
}

#[test]
fn fuzz_windows_generator_is_deterministic_and_reaches_its_kinds() {
    let seed = win_logged();
    let run = |s| {
        let mut rng = Rng::new(s);
        let mut notes = Vec::new();
        let img = mutate_with(&mut rng, &seed, &mut notes, true);
        (img, notes)
    };
    assert_eq!(run(9), run(9));
    let mut rng = Rng::new(77);
    let mut hit = [false; 3];
    for _ in 0..400 {
        let mut notes = Vec::new();
        mutate_with(&mut rng, &seed, &mut notes, true);
        for n in &notes {
            hit[0] |= n.contains("stale entry");
            hit[1] |= n.starts_with("log flip");
            hit[2] |= n.starts_with("swap region-table");
        }
    }
    assert_eq!(hit, [true; 3]);
    // The pristine seeds are what the builder wrote: the stale entry is where the seed thinks.
    for s in [win_dynamic(), win_logged(), win_child()] {
        assert_eq!(s.stale, s.metadata + 32 + 32 * s.items);
        assert_eq!(
            &s.img[s.stale..s.stale + 32],
            &s.img[s.stale - 32..s.stale],
            "{}",
            s.name
        );
    }
}

#[test]
fn fuzz_the_same_file_as_its_own_parent_is_a_loop_error() {
    let child = differencing();
    let total = Cell::new(0);
    let mut opener = FixedOpener {
        bytes: &child.img,
        total: &total,
        calls: 0,
    };
    let src = Count {
        bytes: &child.img,
        total: &total,
    };
    assert!(Image::open_chain(src, &OpenOptions::new(), &mut opener).is_err());
}

#[test]
fn fuzz_generator_is_deterministic() {
    let seed = dynamic();
    let run = |s| {
        let mut rng = Rng::new(s);
        let mut notes = Vec::new();
        let img = mutate(&mut rng, &seed, &mut notes);
        (img, notes)
    };
    assert_eq!(run(5), run(5));
    assert_ne!(run(5).1, run(6).1);
    assert_eq!(offset_seed(0xABCD, 0), 0xABCD);
    assert_ne!(offset_seed(0xABCD, 1), offset_seed(0xABCD, 2));
    // Pin today's default stream: a digest of 200 cases, so the default cases cannot drift.
    let mut rng = Rng::new(0x1234_5678_9ABC_DEF1);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let (lg, df) = (logged(), differencing());
    for _ in 0..200 {
        for s in [&seed, &lg, &df] {
            let mut notes = Vec::new();
            for b in mutate(&mut rng, s, &mut notes) {
                h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    assert_eq!(h, 0xcab8_8a05_c8c5_7cea);
}

/// The largest offsets that are still aligned as their field requires, so that they pass every
/// earlier check and only a checked sum refuses them. `boundary` draws `u64::MAX` and its
/// neighbour, which the alignment or reserved-bit checks stop first.
const MAX_MB_OFFSET: u64 = u64::MAX - (MB - 1);
const MAX_SECTOR_OFFSET: u64 = u64::MAX - 4095;

/// A BAT entry locating a block at `FileOffsetMB` 2^44-1 (byte offset `MAX_MB_OFFSET`, where a
/// 1 MB block ends exactly at 2^64), in each present state, over each entry that locates contents.
#[test]
fn fuzz_exact_maxima_in_bat_entries() {
    let past = Error::Invalid("BAT offset past the end of the file");
    for (seed, differencing) in [
        (fixed_like(), false),
        (dynamic(), false),
        (differencing(), true),
    ] {
        // (BAT index, a virtual offset whose plan reads that entry). 1 MB blocks, so payload
        // index = block; block 1 of the differencing seed is partially present and reads the
        // sector bitmap entry of chunk 0.
        let mut targets: Vec<(usize, u64)> = (0..4).map(|b| (b, b as u64 * MB)).collect();
        if differencing {
            targets.push((seed.bitmap, MB));
        }
        for (index, at) in targets {
            // 7 is refused before the offset is looked at outside a differencing image, and is
            // not a sector bitmap state.
            let states: &[u64] = if differencing && index != seed.bitmap {
                &[6, 7]
            } else {
                &[6]
            };
            for &state in states {
                let case = format!("{} bat[{index}] state {state}", seed.name);
                let mut img = seed.img.clone();
                put(&mut img, seed.bat + 8 * index, 8, state | MAX_MB_OFFSET);
                let image = Image::open(&img[..], &OpenOptions::new()).expect("the BAT is lazy");
                let first = image.plan_read(at, 4096).unwrap().next().unwrap();
                assert_eq!(first, Err(past), "{case}: plan");
                let mut buf = [0u8; 4096];
                assert_eq!(image.read_at(at, &mut buf), Err(past), "{case}: read");
                assert_eq!(
                    image.validate_bat(1 << 16, 1 << 10),
                    Err(past),
                    "{case}: validate"
                );
                drive(&img, 0, &Stats::default());
            }
        }
    }
}

/// The same for the other offsets that are summed with a length: both region-table offsets, the
/// header's log offset and a log descriptor's file offset.
#[test]
fn fuzz_exact_maxima_in_region_and_log_offsets() {
    // Each region entry, in both copies of the table.
    for i in 0..2 {
        let mut img = dynamic().img;
        for t in [196608usize, 262144] {
            put(&mut img, t + 16 + 32 * i + 16, 8, MAX_MB_OFFSET);
            put(&mut img, t + 16 + 32 * i + 24, 4, MB);
        }
        reseal_all(&mut img, None);
        let table: &[u8; 65536] = img[196608..262144].try_into().unwrap();
        assert_eq!(
            RegionTable::parse(table),
            Err(Error::Invalid("region extent")),
            "region entry {i}"
        );
        drive(&img, 0, &Stats::default());
    }
    // The header's LogOffset, with a 1 MB log.
    let seed = logged();
    let mut img = seed.img.clone();
    for h in [65536usize, 131072] {
        put(&mut img, h + 68, 4, MB);
        put(&mut img, h + 72, 8, MAX_MB_OFFSET);
    }
    reseal_all(&mut img, seed.log_off);
    let header: &[u8; 4096] = img[65536..65536 + 4096].try_into().unwrap();
    assert_eq!(
        Header::parse(header).unwrap().check_supported(),
        Err(Error::Invalid("log extent"))
    );
    drive(&img, 0, &Stats::default());
    // The file offset of the log's data descriptor: the 4 KB it writes ends exactly at 2^64.
    let mut img = seed.img.clone();
    let log = seed.log_off.unwrap();
    put(&mut img, log + 80, 8, MAX_SECTOR_OFFSET);
    reseal_entry(&mut img, log);
    let replay = OpenOptions::new().with_log_replay(true);
    assert_eq!(
        Image::open(&img[..], &replay).err(),
        Some(Error::Invalid("log descriptor extent"))
    );
    drive(&img, 0, &Stats::default());
}

/// Region offsets and lengths as the first region table lists them.
fn table_regions(img: &[u8]) -> Vec<(u64, u64)> {
    (0..3)
        .filter_map(|i| {
            let e = 196608 + 16 + 32 * i;
            Some((rd64(img, e + 16)?, u64::from(rd64(img, e + 24)? as u32)))
        })
        .collect()
}

/// A log region of 1 MiB holding several valid entries: two consecutive sequences, a stale older
/// one, and a wrapped entry at the end of the ring, with `Tail` fields drawn at random.
fn write_ring(rng: &mut Rng, seed: &Seed, img: &mut [u8], notes: &mut Vec<String>) -> bool {
    let Some(l) = seed.log_off else {
        return false;
    };
    let Some(target) = rd64(img, seed.bat).map(|v| v & !0xFFFFF) else {
        return false;
    };
    if l + (1 << 20) > img.len() {
        return false;
    }
    img[l..l + (1 << 20)].fill(0);
    let base = 1 + rng.below(1 << 20) as u64;
    let slots = (1usize << 20) / 8192;
    let mut desc = Vec::new();
    for k in 0..rng.below(4) + 2 {
        let slot = match rng.below(4) {
            0 => 0,
            1 => slots - 1,
            _ => rng.below(slots),
        };
        let seq = match rng.below(4) {
            0 => base,
            1 => base + k as u64,
            2 => base.wrapping_sub(k as u64),
            _ => base + 1,
        };
        let sector = [(k as u8).wrapping_mul(37) | 1; 4096];
        let e = common::log_entry_overwrite(common::guid(0x1C), seq, target, &sector);
        let at = l + slot * 8192;
        img[at..at + 8192].copy_from_slice(&e);
        let tail = match rng.below(4) {
            0 => 0,
            1 => (slot * 8192) as u64,
            2 => (rng.below(slots) * 8192) as u64,
            _ => rng.below(1 << 20) as u64,
        };
        put(img, at + 12, 4, tail);
        reseal_entry(img, at);
        desc.push((slot, seq, tail));
    }
    notes.push(format!("log ring {desc:?}"));
    true
}

/// Structure-aware kinds the base fuzzer lacks: BAT entries over regions, bitmap entries and
/// bitmap contents, region-table copies that disagree, and log rings with several valid sequences.
fn mutate_structural(rng: &mut Rng, seed: &Seed, notes: &mut Vec<String>) -> Vec<u8> {
    let mut img = seed.img.clone();
    let size = img.len() as u64;
    let regions = table_regions(&img);
    let entries = (seed.bitmap + 1).max(13);
    for _ in 0..=rng.below(3) {
        match rng.below(5) {
            0 => {
                let i = rng.below(entries.min(14));
                let i = if i == 13 { seed.bitmap } else { i };
                let (ro, rl) = regions[rng.below(regions.len())];
                let off = [
                    ro,
                    ro + (1 << 20),
                    ro + rl,
                    ro.wrapping_sub(1 << 20),
                    0,
                    size,
                    size - (1 << 20),
                ][rng.below(7)]
                    & !0xFFFFF;
                let state = rng.below(8) as u64;
                let reserved = if rng.chance(1, 4) {
                    rng.next() & 0x7_FFF8
                } else {
                    0
                };
                notes.push(format!(
                    "bat[{i}] state {state} off {off:#x} rsv {reserved:#x}"
                ));
                put(&mut img, seed.bat + 8 * i, 8, state | reserved | off);
            }
            1 => {
                // The sector bitmap entry: a state and a target, and the bitmap's own bytes.
                let state = [0u64, 1, 2, 3, 6, 7][rng.below(6)];
                let src = rd64(&img, seed.bat + 8 * rng.below(4)).unwrap_or(0) & !0xFFFFF;
                let at = rd64(&img, seed.bat + 8 * seed.bitmap).unwrap_or(0) & !0xFFFFF;
                let to = [src, at, 0, size][rng.below(4)];
                notes.push(format!("bitmap entry state {state} -> {to:#x}"));
                put(&mut img, seed.bat + 8 * seed.bitmap, 8, state | to);
                let fill = [0u8, 0xFF, 0xAA, 0x0F][rng.below(4)];
                if let Some(b) = img.get_mut(at as usize..(at as usize + 4096).min(size as usize)) {
                    notes.push(format!("bitmap bytes = {fill:#x}"));
                    b.fill(fill);
                }
            }
            2 => {
                // A region-table copy that disagrees with the other, re-sealed on its own.
                let t = [196608usize, 262144][rng.below(2)];
                let e = t + 16 + 32 * rng.below(3);
                let (ro, rl) = regions[rng.below(regions.len())];
                match rng.below(5) {
                    0 => put(&mut img, e + 16, 8, ro + (1 << 20) * rng.below(3) as u64),
                    1 => put(
                        &mut img,
                        e + 24,
                        4,
                        [rl + (1 << 20), rl / 2, 1 << 20, 0][rng.below(4)],
                    ),
                    2 => put(&mut img, e + 28, 4, rng.below(2) as u64),
                    3 => put(&mut img, t + 8, 4, rng.below(4) as u64),
                    _ => {
                        let other = t + 16 + 32 * rng.below(3);
                        img.copy_within(other..other + 16, e);
                    }
                }
                notes.push(format!("region table {t:#x} entry {e:#x} diverges"));
                reseal(&mut img, t, 65536);
            }
            3 => {
                write_ring(rng, seed, &mut img, notes);
            }
            _ => {
                let h = [65536usize, 131072][rng.below(2)];
                let seq = [0u64, 1, 2, u64::MAX, 1 << 63][rng.below(5)];
                notes.push(format!("header {h:#x} sequence {seq:#x}"));
                put(&mut img, h + 8, 8, seq);
                reseal(&mut img, h, 4096);
            }
        }
    }
    img
}

const STRUCT_ITERATIONS: usize = 100;

#[test]
fn fuzz_structural_kinds() {
    for (seed, base) in [
        (dynamic(), 0x0123_4567_89AB_CDEF),
        (differencing(), 0x1357_9BDF_0246_8ACE),
        (logged(), 0xFEDC_BA98_7654_3211),
    ] {
        let rng_seed = offset_seed(base, seed_offset());
        let mut rng = Rng::new(rng_seed);
        let peak = Stats::default();
        let parent = parent_seed();
        for iter in 0..STRUCT_ITERATIONS * iters_multiplier() {
            let mut notes = Vec::new();
            let img = mutate_structural(&mut rng, &seed, &mut notes);
            if only_iteration().is_some_and(|o| o != iter) {
                continue;
            }
            guarded(seed.name, rng_seed, iter, &notes, || {
                drive(&img, iter, &peak);
                if seed.name == "differencing" {
                    drive_chain(&img, &parent.img, iter, &peak);
                }
            });
        }
    }
}

#[test]
fn fuzz_structural_generator_is_deterministic() {
    let seed = logged();
    let run = |s| {
        let mut rng = Rng::new(s);
        let mut notes = Vec::new();
        (mutate_structural(&mut rng, &seed, &mut notes), notes)
    };
    assert_eq!(run(5), run(5));
    assert_ne!(run(5).0, run(6).0);
}

/// Parents whose sector size, block size or disk size differ from the child's: every pairing must
/// open or be refused, never panic, and a pair that opens must read consistently.
#[test]
fn fuzz_chain_with_mismatched_parent_geometry() {
    let make_parent = |lss: u32, block: u32, disk: u64| {
        let mut b = ImageBuilder::new(disk, block, lss);
        b.data_write = common::guid(7);
        b.disk_id = common::guid(0xE1);
        b.file_write = b.disk_id;
        b.present_block(0, |_| 0x55);
        b.build()
    };
    let child = differencing();
    let mut opened = 0;
    for lss in [512u32, 4096] {
        for block in [1u32 << 20, 2 << 20, 4 << 20] {
            for disk in [2 * MB, 4 * MB, 8 * MB] {
                let parent = make_parent(lss, block, disk);
                let peak = Stats::default();
                guarded("geometry", 0, 0, &[format!("{lss} {block} {disk}")], || {
                    drive_chain(&child.img, &parent, 1, &peak);
                });
                opened += peak.opened.get();
            }
        }
    }
    assert!(opened >= 1, "the matching geometry must open");
}
