# Plan: a VHDX writer (ROADMAP D10)

Written 2027-01-01 at the owner's request ("Plan the writer"). The owner gave the go for phases 0 and 1 the same day
("Build phases 0 and 1"); later phases wait for another. The go for phase 2 followed ("Start phase 2"). Section numbers are [MS-VHDX] and were
read from the extracted text on this date.
Built since: the library part of phases 0 and 1 (`src/write.rs`; choices in `docs/sources.md`, "Writer, phases 0 and 1");
the `vhdkit-cli` commands `import` and `child` (`vhdkit-cli/README.md`).
Phase 2 is built too: the writable session, the log writer and the replay into the file, then block allocation, sector
bitmaps and `Session::write_at` (`src/session.rs`, `src/logwrite.rs`). Windows has been tried on a few such images (`docs/sources.md`).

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
- **A store error poisons the session (ours).** No further write, no read and no clean close: memory may no longer
  match the file, and recovery is reopening, which replays the log. Dropping a session without closing it is the same
  case. A retried flush is not trusted.
- **Nothing is written until the open is known to succeed (ours).** The image is read with its log replayed in memory,
  checked in full, and the GUIDs, the parent chain and any locator change are checked; only then is the first header
  written. Also refused: a region or log that ends past the file, and a header sequence number within 16 of overflow.
- **A writable open runs `Image::validate_bat` in full (ours)** and refuses an image that fails, since an overlapping
  or shared block offset would turn an in-place write into damage elsewhere. Allocation starts at the file length,
  rounded up to 1 MB, and never below the end of a region or the log.

### The log

- **Pending log.** Order, ours: header update keeping LogGuid and LogOffset; extend the file to at least
  LastFileOffset, rounded to 1 MB; replay into it; flush; only then leave the old log, by a header update with LogGuid
  zero (2.3.3). Only the last write to each byte is made, so the work is bounded by the file and repeating it after a
  cut gives the same bytes. A log whose descriptors reach below 192 KiB (the identifier and the headers) or into the
  log region is refused: applying it would destroy what a second replay needs. So is one whose replay would take the
  file past the caller's size cap, before anything is written.
- **Starting a log without a crash window (ours).** A non-zero LogGuid with no valid entry is corrupt (2.3.3), so a
  LogGuid is never published ahead of its first entry: write an empty entry, flush, then publish LogGuid, LogOffset and
  LogVersion 0 in the header update. Creation preallocates a 1 MB log with LogGuid zero. A writable open leaves both
  headers with LogGuid zero (after any replay), so the region is then reused and no live log space is overwritten; an
  image with no log (LogLength 0) gets a 1 MB one appended. The log starts at the first metadata change, not at open.
  This writes into the region before the new LogGuid is published, which the letter of 2.2.2 ("update this field ...
  before overwriting existing space within the log region") does not allow; the field is zero then, so the region
  holds nothing valid.
- **Sequence numbers (ours).** A session's first entry is numbered the header's sequence number times 2^32. Header
  sequence numbers only grow, so entries an earlier session left in the region are always older, even if a caller
  reuses a LogGuid.
- **Every change to anything but the header and payload blocks goes through the log** (2.3): BAT and sector bitmap
  sectors, metadata. Write entry, flush, apply, flush.
- **Placement (ours).** Entry N+1 starts where entry N ends, wrapping, with Tail pointing to itself and sequence N+1.
  Entry N stays intact until N+1 is flushed, so the two must fit the log together: an entry is at most half the log,
  and a larger change is split into several, each leaving a valid image. An entry is also at most 4 MB. A 1 MB log
  takes 126 changed sectors in one entry. The writer does not split a set itself: it refuses it, since only the caller
  knows which parts leave a valid image.
- **Data before metadata (ours).** Payload, and a newly allocated sector bitmap block (zeroed), are written and flushed
  before the entry that publishes them. A bitmap change and its BAT change go in one entry.
- **A range the log has written is changed again only through the log** while that LogGuid is live, since replay may
  apply the old entry again.
- **File size fields (2.3.1.1).** FlushedFileOffset is the flushed file size and LastFileOffset the size needed, both
  multiples of 1 MB; the file is kept a multiple of 1 MB (a file that is not one is extended and flushed before the
  first entry).
- **Step 7 of 2.3.3 read to the letter does not stop on this log.** Entries are appended without gaps, so after the
  ring has wrapped the intact ones can fill it exactly; the tail then stays where it was, and "less than" repeats for
  ever. The reader stops on equal too (`src/log.rs`). Any writer that appends contiguously reaches that layout; what
  Windows does with it here is unobserved (`vhdx.write.windows`).
- **A `LogLength` of zero is no log (2.2.2).** Whatever `LogOffset` then says, no write is refused on its account.
- **Closing.** Flush, then zero LogGuid (ours). A log region left behind by a switch is not reclaimed in this version.

### Writes

All ours.

- **Alignment.** `Session::write_at` takes whole logical sectors: an offset and a length that are multiples of the
  logical sector size. Anything else is refused and nothing changes. The crash guarantee is per logical sector, so the
  writer does no read-modify-write of one. A host that needs 512-byte writes needs an image with 512-byte sectors.
- **Deferred publication.** BAT and bitmap changes are not committed as they are made. They collect in memory as whole
  4 KB sectors, which the session's reads see over the file, and are committed in one entry on `flush`, on `close`, and
  when the next block's changes would not fit the entry. One block's changes (its BAT entry, its bitmap bits, a new
  bitmap block's entry) are added together, so each commit leaves a valid image. The commit flushes first, so payload is
  stable before the entry that publishes it. At most one entry's sectors are held (126 for a 1 MB log).
- **Durability.** A write is durable only after `flush` or `close`. Before that a crash, or dropping the session, may
  lose it; each logical sector then holds its old or a new value. This is what a disk with a write cache does.
- **In place.** A write into sectors this file already holds is one store write: no flush, no log entry.
- **Cost.** A flush with something to publish is three store flushes (payload, entry, applied sectors), however many
  blocks were allocated since the last one. A session adds, once, two for DataWriteGuid and three to start the log.

### Blocks

Allocation appends to the file. No trim, reuse, compaction, resize or merge in the first version. What a write does
depends on the block's state (2.4, 2.5.1.1, 2.5.1.2):

| State before | Fixed or dynamic | Child |
|---|---|---|
| FULLY_PRESENT | in place | in place; the bitmap is not consulted and not changed |
| PARTIALLY_PRESENT | does not occur | data, flush, then set the bits written |
| NOT_PRESENT | new block, zero around the write, FULLY_PRESENT | new block, PARTIALLY_PRESENT; the same entry sets the block's whole bit range, ones where written and zeros elsewhere, over any stale bits. A write that fills the block (up to the end of the disk) makes it FULLY_PRESENT instead and touches no bitmap |
| ZERO, UNMAPPED, UNDEFINED | new block, zero around the write, FULLY_PRESENT | new block, zero around the write, FULLY_PRESENT. Never PARTIALLY_PRESENT: its clear bits would bring the parent's data back |

### Creation and chains

- **Creation** needs an empty store (ours: `len() == 0`), so a crash cannot leave an older image's headers over new
  contents. No log entry is needed: write the body, flush, then the file type identifier and two headers with
  different sequence numbers, and flush.
- A child copies every IsVirtualDisk item from its parent (2.6.1.2), keeps the parent's logical sector size (2.6.2.4)
  and records the parent's DataWriteGuid as `parent_linkage` (2.6.2.6.3). A parent with a pending log is refused (ours).
- **Stale locator paths.** 2.6.2.6.3 says they have to be updated after a chain is opened. A writable open does it,
  through the log, with paths from the caller; without them they are left, which is a recorded deviation. The other
  entries are kept as they are; a locator that outgrows its place moves to free space in the metadata region. It is one
  log entry, and does not change DataWriteGuid: a reader of the disk sees no difference (2.2.2).
- **A writable child needs its parents, opened by the caller (ours).** The linkage, the sector size and the chain are
  checked; a parent with a pending log is refused.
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

What the tests of item 2 do: at every cut point (inside a long run of unflushed writes, every sixteenth), all
combinations of lost, whole and torn writes while they are few, and fixed pseudo-random samples with torn sectors and
shuffled order. It is a sample, not an exhaustive search.

Limits known and not closed:

- The caps of the writable open (`SessionOptions::with_bat_limits`, by default 2^22 allocated blocks) are not applied
  while a session allocates: a session can leave an image that the same options then refuse to open writably. The data
  is intact and the reader opens it; raise the cap.
- A session numbers its first log entry with the header's sequence number times 2^32, and with the plain header
  sequence number once that product overflows (a header number of 2^32 or more, which no session of this crate
  reaches from a created image). In that case a caller that also reused a `LogGuid` could leave older entries with
  higher numbers. The contract asks for a fresh `LogGuid`.
- A torn write inside one logical sector is outside the guarantee: a 4096-byte sector on a host that tears at 512
  bytes can come back mixed.

`tests/write_random.rs` adds a randomized differential test: random writes, flushes, reopens and cuts on dynamic,
fixed and differencing images (and a chain of three), judged by the crate's reader and by a second reader written in
the test from 2.2.2, 2.3 and 2.5, which replays by the steps of 2.3.3. Its cuts tear disk data at logical sectors and
the log and headers at 512 bytes. It is a sample: it does not notice a missing flush after a log entry or after its
application, which `src/session_tests.rs` does.

## Owner decisions

Each has a default, used unless the owner says otherwise.

| # | Question | Default |
|---|---|---|
| W1 | `absolute_win32_path`: the text requires a `\\?\` prefix; Windows-written files omit it | follow the text, confirm Windows accepts it |
| W2 | `parent_linkage2`: the text says it cannot be present; Windows writes an all-zero one | omit it |
| W3 | Block size of a new child | 2 MiB, caller can choose |
| W4 | A child's DataWriteGuid: Windows copies the parent's | a new one |

D7 (patent notice) is still open and matters as much for a writer.
