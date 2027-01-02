# Plan: a VHDX writer (ROADMAP D10)

Written 2027-01-01 at the owner's request ("Plan the writer"). The owner gave the go for phases 0 and 1 the same day
("Build phases 0 and 1"); later phases wait for another. The go for phase 2 followed ("Start phase 2"). Section numbers are [MS-VHDX] and were
read from the extracted text on this date.
Built since: the library part of phases 0 and 1 (`src/write.rs`; choices in `docs/sources.md`, "Writer, phases 0 and 1");
the `vhdkit-cli` commands `import` and `child` (`vhdkit-cli/README.md`).

## Why

A host (a hypervisor project is the first) wants an untouched base image, a writable child holding the changes, and
checkpoints. VHDX differencing images are that, and Windows can open them. A raw image cannot be the parent: the only
locator type the specification defines verifies the parent header's DataWriteGuid (2.6.2.6.3). So a raw base is
converted to VHDX once.

## Shape

- Feature `write`, off by default, in this crate. Reading stays as it is; without the feature the API does not change.
- Sans-I/O stays. The caller implements `ByteStore: ByteSource` with `write_at`, `set_len` and `flush`. `flush` means
  every earlier `write_at` and `set_len` is stable; nothing else about order is assumed. Growth by `set_len` reads as zeros.
- No randomness in the core: the caller passes the new GUIDs (FileWriteGuid, DataWriteGuid, LogGuid, disk ID) in.
  The writer refuses a zero one, one equal to the value it replaces, and a child FileWriteGuid equal to an ancestor's.
  For a child the caller also passes the parent locator paths.
- Only the leaf of a chain is a `ByteStore`; parents stay `ByteSource`, so the types forbid writing them.
- `tests/lint.rs` reads only the top level of `src/`; if the writer is a subdirectory, the lint must recurse first.

## Rules the writer follows

Where the specification leaves a choice, the choice made here is marked "ours".

### Headers and session

- **Every header change** (open, new DataWriteGuid, log start or switch, close) is written twice, each write followed
  by a flush, so that neither slot is ever stale and one slot is always whole (2.2.2.1). A sequence number that would
  overflow is refused.
- **Headers first.** A writable open updates the headers before anything else, with a new FileWriteGuid (2.2.2,
  2.2.2.1). A new DataWriteGuid is published and flushed before the first change a reader could see (2.2.2).
- **A store error poisons the session (ours).** No further write and no clean close: recovery is reopening, which
  replays the log. Dropping a session without closing it is the same case. A retried flush is not trusted.
- **A writable open runs `Image::validate_bat` in full (ours)** and refuses an image that fails, since an overlapping
  or shared block offset would turn an in-place write into damage elsewhere. Allocation starts at the file length,
  rounded up to 1 MB, and never below the end of a region or the log.

### The log

- **Pending log.** Order, ours: header update keeping LogGuid and LogOffset; replay into the file; extend the file to
  at least LastFileOffset, rounded to 1 MB; flush; only then leave the old log (2.3.3). This needs `log::Overlay` to
  expose its writes, which it does not today.
- **Starting a log without a crash window (ours).** A non-zero LogGuid with no valid entry is corrupt (2.3.3), so a
  LogGuid is never published ahead of its first entry: write an empty entry, flush, then publish LogGuid, LogOffset and
  LogVersion 0 in the header update. Creation preallocates a 1 MB log with LogGuid zero; it is reused when both headers
  hold LogGuid zero, and otherwise a fresh region is used, so no live log space is overwritten (2.2.2).
- **Every change to anything but the header and payload blocks goes through the log** (2.3): BAT and sector bitmap
  sectors, metadata. Write entry, flush, apply, flush.
- **Placement (ours).** Entry N+1 starts where entry N ends, wrapping, with Tail pointing to itself and sequence N+1.
  Entry N stays intact until N+1 is flushed, so the two must fit the log together: an entry is at most half the log,
  and a larger change is split into several, each leaving a valid image.
- **Data before metadata (ours).** Payload, and a newly allocated sector bitmap block (zeroed), are written and flushed
  before the entry that publishes them. A bitmap change and its BAT change go in one entry.
- **A range the log has written is changed again only through the log** while that LogGuid is live, since replay may
  apply the old entry again.
- **File size fields (2.3.1.1).** FlushedFileOffset is the flushed file size and LastFileOffset the size needed, both
  multiples of 1 MB; the file is kept a multiple of 1 MB.
- **Closing.** Flush, then zero LogGuid (ours). A log region left behind by a switch is not reclaimed in this version.

### Blocks

Allocation appends to the file. No trim, reuse, compaction, resize or merge in the first version. What a write does
depends on the block's state (2.4, 2.5.1.1, 2.5.1.2):

| State before | Fixed or dynamic | Child |
|---|---|---|
| FULLY_PRESENT | in place | in place; the bitmap is not consulted and not changed |
| PARTIALLY_PRESENT | does not occur | data, flush, then set the bits written |
| NOT_PRESENT | new block, zero around the write, FULLY_PRESENT | new block, PARTIALLY_PRESENT; the same entry sets the block's whole bit range, ones where written and zeros elsewhere, over any stale bits |
| ZERO, UNMAPPED, UNDEFINED | new block, zero around the write, FULLY_PRESENT | new block, zero around the write, FULLY_PRESENT. Never PARTIALLY_PRESENT: its clear bits would bring the parent's data back |

### Creation and chains

- **Creation** needs an empty store (ours: `len() == 0`), so a crash cannot leave an older image's headers over new
  contents. No log entry is needed: write the body, flush, then the file type identifier and two headers with
  different sequence numbers, and flush.
- A child copies every IsVirtualDisk item from its parent (2.6.1.2), keeps the parent's logical sector size (2.6.2.4)
  and records the parent's DataWriteGuid as `parent_linkage` (2.6.2.6.3). A parent with a pending log is refused (ours).
- **Stale locator paths.** 2.6.2.6.3 says they have to be updated after a chain is opened. A writable open does it,
  through the log, with paths from the caller; without them they are left, which is a recorded deviation.
- **A parent opened writable later breaks its children.** Types protect parents only within one handle; the writer
  cannot know an image has children. Hosts must keep a checkpoint's parent read-only, and the docs say so.

## Phases

| Phase | Ends with | Rows |
|---|---|---|
| 0 | Owner's go; invariant 3, `PLAN.md` non-goals and the descriptions changed; `ByteStore`, a recording fault store in `tests/` | `vhdx.write.store` |
| 1 | Create (with its preallocated log): empty dynamic image, import from a raw byte stream, empty differencing child; `vhdkit-cli` commands for the last two | `vhdx.write.create`, `.import`, `.child`, `.cli` |
| 2 | Write into an image: session headers, log, replay to file, allocation, sector bitmaps | `vhdx.write.session`, `.log`, `.replay`, `.alloc`, `.bitmap` |
| 3 | Crash safety and Windows acceptance; release as 0.2.0 | `vhdx.write.crash`, `.windows` |
| 4 | Checkpoint and revert: close the leaf cleanly and create a child of it; drop a leaf and create another. Merge is a later decision | none beyond `.child` |

The host's disk adapter belongs to the host: sector number times 512 onto `read_at` and `write_at`, `flush` to `flush`,
with 512-byte logical sectors required.

## How it is verified

1. Everything written is read back by the reader and compared with a model of the disk held in memory.
2. The fault store records writes, length changes and flushes. For each cut point it keeps **any subset** of the
   unflushed operations, in any order, with writes torn at logical-sector boundaries. The image must open with
   `with_log_replay(true)`, every sector must hold its old or its new value, and flushed writes must never be lost.
   Cuts are also made during replay and during the session that follows a crash.
3. Windows opens a created child and a written child, and replays a log this writer left after a cut, and reads the
   same bytes. This needs elevation, so the owner runs it. Nothing is released before it passes.

A reader and writer from one hand can share a misreading, so 3 is not optional. Two things have never been observed on
a Windows-written file here: allocated partially present blocks with their bitmaps, and a log in use. Fixtures for both
(a child with scattered writes; a copy of an image taken while attached and being written) would be worth having
before phase 2.

## Owner decisions

Each has a default, used unless the owner says otherwise.

| # | Question | Default |
|---|---|---|
| W1 | `absolute_win32_path`: the text requires a `\\?\` prefix; Windows-written files omit it | follow the text, confirm Windows accepts it |
| W2 | `parent_linkage2`: the text says it cannot be present; Windows writes an all-zero one | omit it |
| W3 | Block size of a new child | 2 MiB, caller can choose |
| W4 | A child's DataWriteGuid: Windows copies the parent's | a new one |

D7 (patent notice) is still open and matters as much for a writer.
