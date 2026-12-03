# vhdkit

Read-only, sans-I/O reader for VHDX virtual disk images, built from the published [MS-VHDX] specification.

The crate owns no file, socket, clock or random source and contains no `unsafe` (the manifest forbids it). It is
`no_std` with `alloc`. The caller supplies bytes through the `ByteSource` trait; the reader never writes an image, never
rewrites a header or a parent path, and replays the log only in memory, on request.

`publish = false`: the name `vhdkit` was found free on crates.io, PyPI and npm on 2026-12-03 (`ROADMAP.md`, D1), but
publishing is the owner's decision and has not been made. There are no dependencies.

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
  `vhdkit-cli` front end over it (`vhdx.cli`, see `vhdkit-cli/README.md`).

Not done (`[open]`):

- `vhdx.guid`: the GUID byte order is an assumption (see the caveat below).
- `vhdx.hostile.alloc`: no field sizes an allocation, and the crafted-image table gives an error for each case, but
  without `unsafe` there is no counting allocator, so "no allocation before a check" is argued from the code, not
  measured.
- `vhdx.consumer`: no consumer (`winhive`, `authroots`) has read a hive through this crate from a real image.
- `vhd.footer`, `vhd.dynamic`, `vhd.diff`: legacy VHD is not built and is blocked on the specification, which is not in
  the corpus (owner decision D2).

Open owner decisions (D2 to D9 in `ROADMAP.md`) include which region table copy wins when only one is valid (D8; the
first valid copy is used) and the default caps (D6).

## Caveat: every test image is derived

The specification has no structure example (its section 3 is "None"). Every image in the tests, and in the examples
below, is hand-built by the test builder in `tests/common/mod.rs` from layouts recovered from the specification
(`docs/sources.md`, "M0 recovery"). **No image written by Windows or another real implementation has been read by this
crate.**

In particular, [MS-VHDX] does not state the byte order of its GUIDs (`docs/sources.md` R7, `ROADMAP.md` `vhdx.guid` and
D9). The crate holds a GUID as the 16 bytes in the file and prints it as `Data1-Data2-Data3-Data4`, with the first
three fields little-endian, which is the packet representation of [MS-DTYP] 2.3.4.2. That is an assumption. The region
GUIDs the reader compares against, and the text form of `virtual_disk_id`, `data_write_guid`, `file_write_guid` and the
parent linkage values, all depend on it. If it is wrong, a real image will fail to open or the identities will print
with three fields byte-swapped. It closes only against one real image written by Windows, which the owner is asked to
supply.

## Hostile-input stance

An image is untrusted. No length, count or offset read from the file sizes an allocation or a loop before it has been
checked against the file and a cap; arithmetic is checked, never wrapping; every table has a bound that the
specification states or that is a named, lowerable limit (`OpenOptions`, `Limits`, `ReplayLimits`). A read of the
virtual disk is a lazy plan of extents, so a 64 TB zero range is one extent, never a buffer. The log overlay, the parent
chain depth and the file length have caps. Truncating a valid image at every structure boundary and flipping the bytes
of its small structures never panics (`vhdx.hostile.truncate`), and the lint test greps `src/` for I/O, clocks and
randomness. The sweep is not exhaustive over the BAT or the payload, and the allocation claim is the open row above.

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
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps

Run these from this directory. Minimum supported Rust version: 1.85 (`docs/msrv.md`, mirrored in `clippy.toml`).
`PLAN.md` is the design, `ROADMAP.md` the matrix and the owner decisions, `docs/sources.md` the specification spine and
what is still unverified, `docs/layout.md` the module layout. The command-line front end is a separate crate in
`vhdkit-cli/`, so this one keeps `unsafe` forbidden and no I/O.
