# vhdkit: a read-only reader for VHDX virtual disks (legacy VHD decided out), built from the specification

Status: **scaffolded 2026-12-03 at the owner's request; M0 to M4 built, M5 open, unsequenced; published on crates.io as
`vhdkit` and `vhdkit-cli` 0.1.0 (2026-12-05), 0.1.1 (2026-12-14) and 0.2.0 (2027-01-02).** The plan was written
2026-12-02 as plan-only (`D:\code\AGENTS.md` says a plan directory is a document, and `PORTFOLIO.md` section 7 names
scaffolding ahead of its wave as the failure mode); the owner's request of 2026-12-03 overrides that, as it did for
`rdpkit`. The crate (`Cargo.toml`, `src/`, `tests/`) now holds the whole reader: GUID, CRC-32C, file type identifier,
headers, region and metadata tables, BAT, the `Image` reader and extent planner, log detection and in-memory replay,
differencing reads, the parent locator and chain, bounded `inspect`, and the hostile-input sweeps; the
`vhdkit-cli` binary (a separate package up to 0.2.0, now behind the `cli` feature) adds `inspect`, `blocks` and `read` commands over it. In `ROADMAP.md` every
row of M0 to M4 is `[ok]`. `vhdx.guid` closed on 2026-12-03 against seven real images (the specification is silent on
the GUID byte order). `vhdx.hostile.alloc` closed the same day with a counting allocator in the separate
`vhdkit-allocprobe` crate, since `unsafe` is forbidden in the library. M5 is `[open]`:
`vhdx.consumer` was done once by hand on 2026-12-16 (a `SYSTEM` hive from a real Windows Server 2025 image,
`docs/sources.md`) but needs an integration test in the consumer's repository, and the legacy `vhd.*` rows are out of
scope (D2, decided OUT on 2026-12-04; the specification is not in the corpus either). Real Windows-written images,
including differencing chains and one large image, have been read since 2026-12-04. Below, "No code exists" and the "reads: not yet" sentences
describe the plan as written, not the repository. `ROADMAP.md` holds the obligation matrix and the owner decisions;
`docs/sources.md` says exactly which sections were read. The project is not registered anywhere; the coordinator does
that.

## The idea

A Rust library that opens a virtual disk image and exposes it as a **random-access byte stream**: give it a byte range of
the virtual disk and it says where those bytes are (in this file, in a parent, or zero) or returns them. Fixed, dynamic
and differencing images are in scope; a differencing image resolves its parent chain through an **opener the caller
supplies**, so the library never decides what a path means or touches a file system.

The first consumers are offline readers that today stop at "the input is a file already in hand": `winhive` (a registry
hive copied out of a VM image) and `authroots` (certificate stores), whose plans say they do not parse [MS-VHDX]
(`PORTFOLIO.md` rows for `winhive`, and the 2026-11-17 log entry). A partition-table and file-system layer that would
find `C:\Windows\System32\config\SYSTEM` inside the stream is a **later, separate** project and out of scope here.

## Specification spine

Detail and per-section read state: `docs/sources.md`.

| Layer | Document | State in the corpus |
|---|---|---|
| VHDX | [MS-VHDX], Virtual Hard Disk v2 (VHDX) File Format | present (`D:\reference\msos\extracted\ms-vhdx.json`, 38 pages, `pdftotext`); **read in full, with gaps**: figures and equations did not extract (see `docs/sources.md`) |
| Legacy VHD | Microsoft's *Virtual Hard Disk Image Format Specification* (footer, dynamic disk header, BAT, differencing) | **not found** under `D:\reference` (name search); nothing about it is claimed here |
| CRC | CRC-32C (Castagnoli polynomial 0x1EDC6F41), named in [MS-VHDX] section 2 | implemented from the polynomial named there; checked against the RFC 7143 Appendix A.4 vectors (2026-12-03, `docs/sources.md`) |

## Hostile-input stance

An image is data from a machine the caller may not control. A hive or certificate store read out of it inherits that
distrust. The core is built so that no field of the file decides how much memory is allocated or how far the reader
walks.

- **Check before allocating.** Every length, count and offset is validated against the file length, the region it
  belongs to and a stated cap before a `Vec` is sized or a loop starts. Arithmetic is checked (`checked_add`,
  `checked_mul`), never wrapping.
- **Bounded tables.** Region table entries (at most 2,047 by section 2.2.3.1), metadata entries (at most 2,047, user
  entries at most 1,024, section 2.6.1), BAT entries (derived from virtual disk size, block size and sector size), log
  descriptors (limited by the entry length) and parent-locator entries (a 16-bit count) each have a cap that the
  specification states or that `ROADMAP.md` states as an owner-tunable limit.
- **Reads are extents, not copies.** A virtual read yields a list of extents (zero, from file N at offset, from
  parent); a 64 TB zero region is one extent, never a buffer. Callers choose the buffer size.
- **Parent chains.** The chain is walked iteratively with a depth cap and a seen-set keyed on the identifiers the
  specification gives; a loop or an over-deep chain is an error, not a hang. The opener's answer is checked
  (parent linkage against the parent's DataWriteGuid, equal logical sector size) before the parent is used.
- **The log is replayed only in memory, and only on request.** The image is never written. A non-empty log with replay
  not requested is reported, not silently ignored and not silently applied. The replayed overlay is bounded and
  represents zero descriptors as ranges.
- **No `unsafe`** (`unsafe_code = "forbid"` in the manifest). **No I/O in the core**: no `std::fs`,
  no sockets, no clock, no randomness. The core is a codec plus a planner over buffers the caller fetched.
- **No panics on input.** Indexing and slicing go through checked helpers; fuzz-style truncation and bit-flip tests run
  over every structure (rows `vhdx.hostile.*`).

## Shape of the API (a sketch, not a promise)

Written before the crate. The built API is not a `Need`-based state machine: the caller implements `ByteSource`
(positioned reads) and `ParentOpener`, and `disk::Image` plans and performs reads over them (`README.md`, "Using it").

- A sans-I/O `Image` state machine: the caller feeds it bytes it asked for (`Need { file, offset, len }` in, buffers
  out) until it reports the disk geometry; then `plan_read(offset, len)` returns extents.
- A `ParentOpener` trait the caller implements: it receives the parent-locator candidates in the order section
  2.6.2.6.3 gives and returns a handle or "not found". The library never opens a path.
- A small `std` adapter (feature-gated, owner decision D5) may wrap `Read + Seek` or positioned reads; it is a caller
  convenience, outside the sans-I/O core, and adds no dependency.

## Non-goals

- **Writing, as first planned.** The reader is read-only, including the header updates the specification requires of a
  writer (section 2.2.2.1). Since 2027-01-01 a separate writer is planned behind the `write` feature (`ROADMAP.md`
  D10, `docs/writer-plan.md`); merging and compacting remain out.
- **BitLocker or any encryption** inside the disk, and any decryption of the payload.
- **VHD Set (`.vhds`)** and shared-disk protocols: the corpus holds [MS-RSVD], a remote protocol, and mentions of the
  term elsewhere, but **no file-format text for `.vhds` was read**, so it is out until one is.
- **Hyper-V WMI**, checkpoints as a management concept, and anything that talks to a running host.
- **Partition tables and file systems.** The stream is bytes; layers above (`iso9660` and `udfvol` precedents)
  read a stream.
- Interpreting the hive or the certificate store (`winhive`, `authroots`).

## Dependencies

`no_std` with `alloc`, no dependencies (the rdpkit precedent); `tests/` and the CLI use `std`. CRC-32C is implemented in the
crate (a table-driven function is a few lines and is the only checksum the format uses). No third-party VHDX or VHD
crate is wrapped or copied from, matching the rdpkit rule that the specification is the source of truth.

**Name:** `vhdkit` is the owner's choice, checked on 2026-12-03: free on crates.io, PyPI and npm, and no GitHub
repository of that name (the existing crates `vhdx` and `vhd` are different names). See D1.

## Ladder

| Rung | Ends with |
|---|---|
| 0 (M0) | The spec read through the figures: header, region table, metadata and BAT offsets confirmed from the PDF figures; BAT-size equations recovered; a vector plan (hand-built images, one real image from the owner) |
| 1 (M1) | Container: file type identifier, current header, region table, metadata table and known items parse; geometry reported |
| 2 (M2) | Fixed and dynamic read: BAT, payload states, random-access extents; every hostile-input row green |
| 3 (M3) | In-memory log replay |
| 4 (M4) | Differencing: sector bitmap, parent locator, opener, chain checks |
| 5 (M5) | The first consumer reads a hive out of a real VM image (done by hand 2026-12-16, test pending); legacy VHD only if D2 says in (it says out) |

Each rung ends in something that runs, and the next starts only when it does.
