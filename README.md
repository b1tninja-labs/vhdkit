# vhdkit

Sans-I/O reader for VHDX virtual disk images, with an optional writer, built from the published [MS-VHDX] specification.

The crate owns no file, socket, clock or random source and contains no `unsafe` (the manifest forbids it). It is
`no_std` with `alloc`. The caller supplies bytes through the `ByteSource` trait; the reader never writes an image, never
rewrites a header or a parent path, and replays the log only in memory, on request.

## Creating and writing images (feature `write`, since 0.2.0)

The off-by-default `write` feature adds `vhdkit::write`, which creates a new image in an empty `ByteStore` (the
caller's `write_at`, `set_len` and `flush` on top of `ByteSource`): an empty dynamic or fixed image (`create`), a raw
disk converted to VHDX (`import`) and an empty differencing child of a parent (`create_child`). The caller supplies
every GUID and the parent paths. `vhdkit-cli import` and `vhdkit-cli child` use these.

`write::Session` opens an existing image writably (headers, replay of a pending log into the file, a child's parent
paths) and writes disk data into it: `virtual_size`, `read_at`, `write_at` and `flush`, over fixed, dynamic and
differencing images. Writes are whole logical sectors, new blocks are appended, and a write is durable only after
`flush` or `close`. Nothing is trimmed, compacted or merged. Crash behaviour is tested with a model store that loses,
tears and reorders unflushed operations, not on real hardware. On 2027-01-01 Windows (build 26300) read a written
child, fixed image and 4096-byte-sector image correctly, and replayed one pending log this writer left
(`docs/sources.md`).

Creation has been checked against this crate's own reader, including cuts between flushes; and on 2027-01-01 Windows (build 26300) attached one
imported dynamic image and an empty child of it and read back the source bytes (`docs/sources.md`). Other sizes and shapes
have been tried with this crate's reader only. A child records its parent's
`DataWriteGuid`: writing to the parent afterwards breaks the child, so keep parents read-only.

Published on crates.io as `vhdkit`. The library has no dependencies.

The command-line front end, `vhdkit-cli` (`inspect`, `blocks`, `read`, `import`, `child`), is this package's binary
behind the `cli` feature: `cargo install vhdkit --features cli`, from the first release after 0.2.0 (from a checkout,
`cargo install --path . --features cli`). Its contract is in [`docs/cli.md`](docs/cli.md). The separate package
`vhdkit-cli` 0.1.0, 0.1.1 and 0.2.0 stays on crates.io and gets no further releases.

## What is built

`ROADMAP.md` is the obligation matrix and the authority; this is a summary of it. A row is `[ok]` only when the tests it
names exist, passed, and were each shown to fail when the behaviour was broken once.

Built (`[ok]`):

- the file type identifier, the two headers and the choice of the current one, CRC-32C, version and log fields
  (`vhdx.id`, `vhdx.crc`, `vhdx.hdr.*`);
- the region table and the metadata table with their bounds, the known metadata items and their ranges
  (`vhdx.region.*`, `vhdx.meta.*`);
- the BAT: geometry equations, entry layout, offsets and payload states (`vhdx.bat.*`);
- virtual reads as extents (`Zero`, `File`, `Parent`) and as bytes, for fixed, dynamic and differencing images; an
  unallocated, undefined or unmapped block reads as zeros, by this crate's policy (`vhdx.read.*`, `vhdx.diff.*`);
- the log: detection, entry and descriptor parsing, active-sequence search and an in-memory replay overlay
  (`vhdx.log.*`);
- the parent locator, the candidate paths in the order the specification gives, the linkage check and a parent chain
  walked iteratively with a depth cap and a loop guard (`vhdx.parent.*`);
- a bounded inspection of one image for a caller that walks the chain itself (`vhdx.inspect`), and the separate
  `vhdkit-cli` front end over it, whose `inspect` command is this and whose `blocks` (allocation map) and `read`
  (extract virtual disk bytes) commands sit on the reader (`vhdx.cli`, `vhdx.cli.blocks`, `vhdx.cli.read`, see
  `docs/cli.md`). Its `import` and `child` commands make new images (`vhdx.write.cli`).

Closed on 2026-12-03: `vhdx.guid` (byte order confirmed on seven real images, `docs/sources.md`) and
`vhdx.hostile.alloc` (counting-allocator proof in the separate `vhdkit-allocprobe` crate).

Not done (`[open]`):

- `vhdx.consumer`: no test exists in a consumer's repository (`winhive`, `authroots`). A `SYSTEM` hive was read once by
  hand, on 2026-12-16, from a real Windows Server 2025 image through this crate, `diskkit`, `ntfskit` and `winhive`
  (`docs/sources.md`, "End-to-end read of a registry hive from a real image"); the row stays `[open]` until a test does.
- `vhd.footer`, `vhd.dynamic`, `vhd.diff`: legacy VHD is out of scope (owner decision D2, 2026-12-04). The rows stay
  in the matrix as markers; a VHD parent is refused.

Decided or closed owner decisions: the name (D1), legacy VHD out (D2), the GUID byte order (D9). Still open in
`ROADMAP.md` are D3 to D8, among them which region table copy wins when only one is valid (D8; the first valid copy is
used) and the default caps (D6).

## Caveat: every test image is derived

The specification has no structure example (its section 3 is "None"). Every image stored in the tests, and in the
examples below, is hand-built by the test builder in `tests/common/mod.rs` from layouts recovered from the
specification (`docs/sources.md`, "M0 recovery"). No disk image is kept in the repository. The reader has also been
run against images written by Windows (Hyper-V `New-VHD`, including differencing chains, a Windows Server 2025
evaluation image of 11.7 GB and a differencing child of it read through the chain) through tests that are skipped unless
environment variables name the files (`tests/real_images.rs`, `docs/sources.md`, "Windows-written images"), so CI does
not run them. Not covered by any real file: allocated blocks of a differencing image, a partially present block and a
sector bitmap entry (`docs/sources.md`, "Not covered").

[MS-VHDX] does not state the byte order of its GUIDs (`docs/sources.md` R7, `ROADMAP.md` `vhdx.guid`). The crate holds a
GUID as the 16 bytes in the file and prints it as `Data1-Data2-Data3-Data4`, with the first three fields little-endian,
the packet representation of [MS-DTYP] 2.3.4.2. That order is confirmed by observation, not by the specification: the
two region GUIDs the reader compares against matched in all seven real files, and every later real image opened.

## Hostile-input stance

An image is untrusted. No length, count or offset read from the file sizes an allocation or a loop before it has been
checked against the file and a cap; arithmetic is checked, never wrapping; every table has a bound that the
specification states or that is a named, lowerable limit (`OpenOptions`, `Limits`, `ReplayLimits`). A read of the
virtual disk is a lazy plan of extents, so a 64 TB zero range is one extent, never a buffer. The log overlay, the parent
chain depth and the file length have caps. Truncating a valid image at every structure boundary and flipping the bytes
of its small structures never panics (`vhdx.hostile.truncate`), and the lint test greps `src/` for I/O, clocks and
randomness. The sweep is not exhaustive over the BAT or the payload, and the allocation claim is measured by `vhdkit-allocprobe` (`vhdx.hostile.alloc`).

## Using it

The core does no I/O. Implement `ByteSource` for whatever holds the image (a slice, a memory map, positioned reads on a
file), then open it. `&[u8]` already implements it. This sketch was compiled against the crate (a scratch program, not a
doc test) and run on a derived image; it is not part of the crate's documentation.

```text
use vhdkit::disk::{Extent, Image, OpenOptions};
use vhdkit::inspect::{Limits, inspect};
use vhdkit::{ByteSource, Error};

struct Mem(Vec<u8>);

impl ByteSource for Mem {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    // Exact: fill `buf` or fail. Truncated past the end, Source if the bytes cannot be delivered.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset.checked_add(buf.len() as u64).ok_or(Error::Truncated)?;
        if end > self.len() {
            return Err(Error::Truncated);
        }
        buf.copy_from_slice(&self.0[offset as usize..end as usize]);
        Ok(())
    }
}

fn demo(bytes: Vec<u8>) -> Result<(), Error> {
    // A bounded look at one image: geometry, identities, parent locator. Never follows a parent.
    let report = inspect(&Mem(bytes.clone()), Limits::default())?;
    println!("{:?}, {} bytes, {} read", report.disk_type, report.virtual_size, report.bytes_read);

    // Open for reads. A pending log is refused unless OpenOptions::with_log_replay(true).
    let image = Image::open(Mem(bytes), &OpenOptions::new())?;

    // Where do the first 4096 virtual bytes come from? A lazy iterator of extents that tile the range.
    for extent in image.plan_read(0, 4096)? {
        match extent? {
            Extent::Zero { len } => println!("zeros {len}"),
            Extent::File { offset, len } => println!("file {offset} {len}"),
            Extent::Parent { len } => println!("parent {len}"),
        }
    }

    // Or read bytes directly; Parent extents need a chain opened with Image::open_chain.
    let mut buf = [0u8; 512];
    image.read_at(0, &mut buf)?;
    Ok(())
}
```

Differencing images are opened with `Image::open_chain` and a caller-implemented `ParentOpener`, whose
`open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<S>, Error>` receives the candidate paths in
specification order. The library never opens a path itself (`src/disk.rs`, `src/parent.rs`; `tests/parent.rs` shows it
end to end).

`Limits::default()` caps an inspection at 8 MiB read and 4096 BAT entries scanned. Both are fields of `Limits`.

## Develop

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo clippy --all-targets --features write -- -D warnings
    cargo test --features write
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test --features cli
    cargo test --features cli,stable-tests
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features

Run these from this directory. Minimum supported Rust version: 1.85 (`docs/msrv.md`, mirrored in `clippy.toml`).
`PLAN.md` is the design, `ROADMAP.md` the matrix and the owner decisions, `docs/sources.md` the specification spine and
what is still unverified, `docs/layout.md` the module layout. The command-line front end is a separate binary target in
`src/bin/vhdkit-cli/`, so the library keeps `unsafe` forbidden and no I/O.
