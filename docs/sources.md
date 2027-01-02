# vhdkit sources: the specification spine

Updated 2026-12-03 (M0 recovery added at the end; first written 2026-12-02) and with dated sections through 2026-12-16; a dated section describes the state of that day, and a later one says where it was superseded. **Read** means the text was read from the corpus for this project; **not found** means a name search
of `D:\reference` found nothing; **unread** means present but not read. Nothing here quotes a specification, and every
claim in `PLAN.md` and `ROADMAP.md` comes from the text listed below, not from memory.

## How the corpus was reached

- `D:\reference\openspecs` (`sections.sqlite`, 70 documents, opened read-only with `mode=ro`) **does not hold
  [MS-VHDX]**. Its `catalog.json` lists the document's title and learn.microsoft.com URL, but the sqlite has zero
  sections for it and there is no `pages\MS-VHDX`.
- The document is in the separate Open Specifications import `D:\reference\msos\extracted\ms-vhdx.json`: 38 pages,
  extracted with `pdftotext 4.00`, segmented by the PDF bookmarks into 53 sections (sha256
  `8d32c55b3e54d41b2509d39419eee3d4fb1380fc80366e193103f819d0f0801f`). The `primarysource` tools offered in this session
  do not include an `openspecs` collection, so this file was read directly, with Python in isolated mode (`-I`), the
  text dumped to `C:\scratch-r22\vhdx.txt` (scratch, outside the repository) and read in full.
- Name search of `D:\reference` (file names and a `msos` index grep) for `vhd`, `virtual hard`, `virtual disk`:
  only `ms-vhdx.json`, plus [MS-RSVD] (`ms-rsvd.json`, a remote shared virtual disk protocol; not read for file-format
  content).

## Documents

| Document | Used for | State |
|---|---|---|
| [MS-VHDX] Virtual Hard Disk v2 (VHDX) File Format | Everything in `ROADMAP.md` rows `vhdx.*` | **Read in full as text:** sections 1 to 1.7, 2, 2.1, 2.2, 2.2.1, 2.2.2, 2.2.2.1, 2.2.3 to 2.2.3.2, 2.3 to 2.3.3, 2.4, 2.5, 2.5.1 to 2.5.1.2, 2.6 to 2.6.2.6.3, 3 ("None"), 4 (empty; 4.2 "None"), 5 (Appendix A product behaviour, notes 1 to 12), 6, 7. Sections 1 and 2 are the normative ones (section 1 text says so) |
| Microsoft *Virtual Hard Disk Image Format Specification* (legacy VHD: footer, dynamic disk header, BAT, differencing) | the `vhd.*` rows if D2 says in | **Not found** under `D:\reference`. Nothing about the VHD layout is stated in this project; the only VHD facts are that [MS-VHDX] 2.6.2.6.1 gives VHD as an example parent-locator type and 2.6.2.6.3 describes only the VHDX locator type |
| CRC-32C (Castagnoli93) | the checksum in [MS-VHDX] section 2 | Named as the CRC for every structure; polynomial 0x1EDC6F41 stated in 2. The paper is not in the corpus and was not read; the algorithm and the vectors are RFC 7143 13.1 and A.4 (see "M0 recovery", CRC-32C) |
| [MS-RSVD] | VHD Set and shared virtual disks | present in `msos`; matches a search for "VHD Set"; **not read** for this project. The `.vhds` file format is therefore a non-goal |
| [MS-WDSOSD] 2.2.6 | none; `PORTFOLIO.md` cites it to separate `DEP_IMAGE_VHD` from `DEP_IMAGE_WIM` | not read here |

## What the extraction lost (read this before coding)

**Resolved on 2026-12-03 by "M0 recovery" below, except the GUID byte order, which the specification does not state.**
When this section was written, the extracted text (`ms-vhdx.json`) had no figures and no typeset equations, so the
following were **unread**, not "absent":

- All bit and byte layout figures (Figures 1 to 7). Field **order** is visible in the flattened text; field **offsets**
  within the headers, region table, log entry, descriptors, metadata table, and parent locator are not stated in words
  (the text gives sizes, and the header's 4,016-byte reserved span). The header-field order in the flattened text is
  also visibly out of sequence for `LogVersion`, `Version` and `Checksum`, so do not derive offsets from it.
- The equations in 2.5 for the number of payload blocks, sector bitmap blocks and total BAT entries (the sentences
  that introduce them are present; the formulas are not). The text reads "223" for the number of sectors per sector
  bitmap block; the exponent was lost in extraction, so this is **not** taken from the page. It is derivable from the
  stated facts that a bitmap block is 1 MB and holds one bit per sector, and the derivation must be checked against
  the figure.
- GUIDs: the known region and metadata-item GUIDs are printed in the tables of 2.2.3.2 and 2.6.2. An earlier note
  here said the extraction had lost a group break in the BAT GUID; the openspecs text served by the MCP shows it
  intact (`2DC27766-F623-4200-9D64-115E9BFD4A08`), so that claim is withdrawn (check the other GUIDs against the
  served text, not against this note). The GUID byte order on disk is **not
  stated in the sections read**; settle it from the PDF before M1.
- Section 3, "Structure Examples", says "None": there is **no specification test vector** for [MS-VHDX]. All vectors
  are hand-built from the layouts or come from an owner-supplied real image, and each test must say which.
- The log section's replay procedure (2.3.3) is read as an eight-step list; the extraction preserved the steps.
- Section 4, Security, holds only "None" headings; the hostile-input stance is this project's, not the specification's.

## Spec statements that shape the design (all read, section in brackets)

- All multibyte values are little-endian; integers are unsigned unless stated [2].
- Every object in the file is 1 MB aligned (header section excepted: it is the first 1 MB) [2.1].
- The header section is 1 MB: file type identifier, two headers, two region table copies, each 64 KB [2.2]; headers at
  64 KB and 128 KB, 4 KB each [2.2.2]; region tables at 192 KB and 256 KB [2.2.3].
- Read-only access cannot read the virtual disk without replaying the log in memory [5, note 5 on 2.3.3]. This is the
  basis for the "in memory, on request, never write" rule.
- An implementation must refuse a required-but-unknown region or metadata item [2.2, 2.2.3.2, 2.6.1.2].
- A block state may leak stale host data when read back; the notes say returning previously present data "could result
  in private data being leaked" [5, note 11 on 2.5.1.1]. This is the basis for the zeros policy in `vhdx.read.states`.

## Not found

- The legacy VHD file format specification (see above).
- A published VHD Set (`.vhds`) file-format text; only the remote protocol [MS-RSVD] exists in the corpus.

## Unverified

- Names: `vhdkit` was checked on 2026-12-03 and is free (ROADMAP.md D1). Trademarks were not checked.
- Whether any Microsoft patent promise covers [MS-VHDX] (not checked).
- The GUID byte order on disk is not stated by the specification; the crate uses the [MS-DTYP] packet representation,
  confirmed by observation on real images (see "Real-image check").
- Whether "64 TB" in 2.6.2.2 means 2^40-byte terabytes (assumed, R9).
- Whether `parent_linkage2` may be present: 2.6.2.6.3 reads "parent_linkage2 can't be present" in the PDF text (R10).

## M0 recovery (2026-12-03)

Closes `ROADMAP.md` row `vhdx.spec.figures`, except R7.

### How it was read

- The PDF is `[MS-VHDX].pdf` inside `D:\reference\msos\zips\windows.zip` (38 pages, footer "[MS-VHDX] - v20240423",
  release April 23, 2024). It was unpacked with Python `zipfile` to `C:\scratch-r22\pdf\vhdx.pdf` (scratch, outside the
  repository).
- `pdftotext` here is xpdf 4.00. `-layout` keeps column positions; `-raw` keeps content-stream order, which gives each
  figure's rows in order (one row of text per 32-bit row of the figure, `...` for the continuation rows of a wide field).
  The bit ruler of every figure runs 0 to 31 from left to right, and 2 says bit 0 is the least significant bit of the
  least significant byte, so a row left to right is increasing byte address.
- The PDF holds 12 raster images (RGB, Flate). They were decoded with Python `zlib` into PNG files in
  `C:\scratch-r22\pdf\img` and viewed with the Read tool. The Read tool's own PDF rendering is unavailable here
  (`pdftoppm` is not installed), so this is the route that worked. They are Figure 1 (logical layout, p.7), Figure 2
  (file layout example, p.7), Figure 3 (header section: file type identifier 0, header 1 at 64 KB, header 2 at 128 KB,
  region table 1 at 192 KB, region table 2 at 256 KB, reserved from 320 KB to 1 MB, p.10), Figure 4 (log layout, a ring
  with tail and head, p.15), Figure 5 (log entry layout, p.16), Figure 6 (BAT layout, p.21), Figure 7 (metadata region
  layout, p.26) and five equation images on p.22.
- The bit-layout figures are vector drawings, so their text was extractable; what was lost was only their geometry. Offsets
  below are the running sum of the row sizes in figure order. Each is cross-checked against a size the prose states.

### Facts recovered

| # | Fact | Section, page | Cross-check |
|---|---|---|---|
| R1 | Chunk ratio = 2^23 * LogicalSectorSize / BlockSize. The exponent in the prose "223" is **23**, i.e. 2^23 sectors per sector bitmap block | 2.4, 2.5 (equation image, p.22); prose p.21 | 1 MB * 8 bits = 2^23 bits, one per sector (2.4); the ratio is an integer of at least 16 for every legal size pair |
| R2 | Payload blocks = Ceil(VirtualDiskSize / BlockSize) | 2.5 (equation image, p.22) | |
| R3 | Sector bitmap blocks = Ceil(payload blocks / chunk ratio) | 2.5 (equation image, p.22) | |
| R4 | Total BAT entries, fixed or dynamic = payload blocks + Fl((payload blocks - 1) / chunk ratio); differencing = sector bitmap blocks * (chunk ratio + 1) | 2.5 (equation images, p.22) | Prose: for fixed and dynamic the last entry locates the last payload block, for differencing the last sector bitmap block; both equations equal the interleave index of that block plus one (Figure 6) |
| R5 | BAT interleave: payload block n at index n + Fl(n / ratio); sector bitmap block c at index c * (ratio + 1) + ratio. Figure 6 with ratio 4 reads PB0 PB1 PB2 PB3 SB0 PB4 PB5 PB6 PB7 SB1 | 2.5, Figure 6 (p.21) | R4 |
| R6 | Offsets within each structure (bytes): **file type identifier** Signature 0 (8), Creator 8 (512); **header** Signature 0 (4), Checksum 4 (4), SequenceNumber 8 (8), FileWriteGuid 16 (16), DataWriteGuid 32 (16), LogGuid 48 (16), LogVersion 64 (2), Version 66 (2), LogLength 68 (4), LogOffset 72 (8), Reserved 80 (4016); **region table header** Signature 0, Checksum 4, EntryCount 8, Reserved 12 (4 each); **region table entry** Guid 0 (16), FileOffset 16 (8), Length 24 (4), Required 28 (4); **log entry header** Signature 0, Checksum 4, EntryLength 8, Tail 12 (4 each), SequenceNumber 16 (8), DescriptorCount 24 (4), Reserved 28 (4), LogGuid 32 (16), FlushedFileOffset 48 (8), LastFileOffset 56 (8); **zero descriptor** ZeroSignature 0, Reserved 4, ZeroLength 8 (8), FileOffset 16 (8), SequenceNumber 24 (8); **data descriptor** DataSignature 0, TrailingBytes 4, LeadingBytes 8 (8), FileOffset 16 (8), SequenceNumber 24 (8); **data sector** DataSignature 0, SequenceHigh 4, Data 8 (4084), SequenceLow 4092; **metadata table header** Signature 0 (8), Reserved 8 (2), EntryCount 10 (2), Reserved2 12 (20); **metadata table entry** ItemId 0 (16), Offset 16, Length 20, flags 24 (bit 0 IsUser, bit 1 IsVirtualDisk, bit 2 IsRequired, 29 reserved bits), Reserved2 28; **File Parameters** BlockSize 0 (4), flags 4 (bit 0 LeaveBlockAllocated, bit 1 HasParent, 30 reserved); **Virtual Disk Size** 8 bytes; **Virtual Disk ID** 16; **Logical and Physical Sector Size** 4 each; **parent locator header** LocatorType 0 (16), Reserved 16 (2), KeyValueCount 18 (2); **parent locator entry** KeyOffset 0, ValueOffset 4 (4 each), KeyLength 8 (2), ValueLength 10 (2); **BAT entry** State bits 0 to 2, Reserved bits 3 to 19, FileOffsetMB bits 20 to 63 | 2.2.1, 2.2.2, 2.2.3.1, 2.2.3.2, 2.3.1.1 to 2.3.1.4, 2.5.1, 2.6.1.1, 2.6.1.2, 2.6.2.1 to 2.6.2.6.2 (figures, pp.10 to 31) | Header 80 + 4016 = 4096 (4-KB structure); log entry header 64 ("64-byte header", 2.3.1), descriptors 32 ("32-byte descriptors"), first descriptor sector 64 + 126 * 32 = 4096 and later ones 128 * 32 = 4096 (2.3.1); data sector 4 + 4 + 4084 + 4 = 4096; region entry 32 and header 16, so 2,047 entries fit in 64 KB (2.2.3.1); metadata header 32 and entry 32, so 32 + 2,047 * 32 = 65,536 = 64 KB exactly (2.6, 2.6.1.1); parent locator header 20 and entry 12 (2.6.2.6) |
| R6a | The header field order in the flattened text is out of sequence only because the figure crosses a page break (pp.10 and 11); in content-stream order it is Signature, Checksum, SequenceNumber, FileWriteGuid, DataWriteGuid, LogGuid, LogVersion and Version on one row (LogVersion left, so lower address), LogLength, LogOffset, Reserved | 2.2.2 (p.10 to 11) | R6 sums |
| R6b | Signatures are text in byte order: `vhdxfile`, `head`, `regi`, `loge`, `zero`, `desc`, `data`, `metadata` ("UTF-8 characters are not multibyte values and are not stored in little-endian format", 2); `Required` and flag fields are little-endian words | 2, 2.2.1 to 2.6.1.1 | the hex values the text prints (for example 0x68656164 for `head`) are the characters read as a big-endian number |
| R7 | **GUID byte order is not stated; confirmed on real images 2026-12-03 (see "Real-image check").** 2.2.3.2 says only "a GUID in binary form". The crate assumes the packet representation of [MS-DTYP] 2.3.4.2 (read from `D:\reference\msos\extracted\ms-dtyp.json`, p.32): Data1, Data2 and Data3 little-endian, Data4 as eight bytes in order. Confirmed by observation, not by specification text | 2.2.3.2; [MS-DTYP] 2.3.4.2 | none |
| R8 | Known region GUIDs: BAT 2DC27766-F623-4200-9D64-115E9BFD4A08, metadata 8B7CA206-4790-4B9A-B8FE-575F050F886E, both required. Known metadata items (IsUser, IsVirtualDisk, IsRequired): File Parameters CAA16737-FA36-4D43-B3B6-33F0AA44E76B (False, False, True); Virtual Disk Size 2FA54224-CD1B-4876-B211-5DBED83BF4B8 (False, True, True); Virtual Disk ID BECA12AB-B2E6-4523-93EF-C309E000C746 (False, True, True); Logical Sector Size 8141BF1D-A96F-4709-BA47-F233A8FAAB5F (False, True, True); Physical Sector Size CDA348C7-445D-4471-9CC9-E9885251C556 (False, True, True); Parent Locator A8D35F2D-B30B-454D-ABF7-D3D84834AB0C (False, False, True). VHDX parent locator type B04AEFB7-D19E-4A81-B789-25B8E9445913 | 2.2.3.2 (p.14), 2.6.2 (p.28), 2.6.2.6.3 (p.31) | the group breaks that the extraction shifted are fixed by the `-raw` order, where each name is followed by its three GUID lines; the six GUIDs are in the table's row order |
| R9 | "At most 64 TB" is read as 64 * 2^40 bytes: the document uses binary units throughout (64-KB table, 4-KB sectors, 1-MB alignment). **Interpretation, unverified** | 2.6.2.2 | |
| R10 | 2.6.2.6.3 prints "The parent_linkage entry MUST be present, and parent_linkage2 can't be present" (sic). Appendix A note 12 says the second field exists so the parent's write GUID can be changed during a merge, which only makes sense if it can be present. `ROADMAP.md` treats it as optional. **Unverified** | 2.6.2.6.3, Appendix A <12> | |
| R11 | Metadata table flag names: A = IsUser, B = IsVirtualDisk, C = IsRequired (one bit each, in that order from bit 0) | 2.6.1.2 | |
| R12 | Sector bitmap BAT entry states: 0 SB_BLOCK_NOT_PRESENT, 6 SB_BLOCK_PRESENT, 1 to 5 and 7 reserved. Payload states: 0 not present, 1 undefined, 2 zero, 3 unmapped, 6 fully present, 7 partially present, 4 and 5 reserved | 2.5.1.1, 2.5.1.2 | |

### Choices made where the specification is silent

These are the crate's, each tested and named in `ROADMAP.md`.

- Two valid headers with equal SequenceNumber: neither is "greater", so there is no current header and the open fails as
  corrupt (2.2.2 reading). A writer never produces it, since it adds one.
- A virtual disk size of zero is refused (2.5 needs a last payload block).
- Reserved BAT entry bits (3 to 19) must be zero; a set bit is an error (2.5.1 says MUST be 0).
- A non-empty log must start at or after 1 MB, the end of the header section (2.2.2: it must not overlap other
  structures). Reserved bits of the File Parameters flags are ignored (2.6.2.1 says MUST be 0, with no "ignored").

### CRC-32C

- The polynomial is named in [MS-VHDX] 2 as 0x1EDC6F41. The algorithm and the vectors are taken from the iSCSI RFC. The
  RFC library of the `primarysource` server was empty in this session and `python -m rfclib` is not installed, so the
  text was read with line ranges from the mirror `D:\reference\rfc\mirror\rfc`: RFC 7143 section 13.1 (generator
  0x11edc6f41, the complement-divide-complement process, "same results as the following process") and Appendix A.4 (CRC
  examples, listed as digest bytes); RFC 3720 section 12.1 and Appendix B.4 give the same text and are **obsolete**
  (RFC 7143 obsoletes them).
- Vectors in `tests/crc.rs` (RFC 7143 A.4): 32 zero bytes `aa 36 91 8a`, 32 bytes of ones `43 ab a8 62`, 00..1f
  `4e 79 dd 46`, 1f..00 `5c db 3f 11`, and the 48-byte iSCSI Read (10) PDU `56 3a 96 d9`. The RFC lists the digest bytes;
  the little-endian reading of those bytes is the value the reflected algorithm returns, and the tests pass on that
  reading.
- The well-known check value of the ASCII string `123456789` is **not** used: a search of the RFC mirror for it found
  nothing, so there is no citation for it in the corpus.

### Still not read

- [MS-VHDX] has no structure example (section 3 says "None"), so no test vector comes from the specification: every
  header and BAT value in the tests is hand-built from R1 to R6, and says so in its test file. The only vectors taken from
  a published document are the CRC-32C ones above.
- No real VHDX image was available, so nothing was checked against an image written by Windows. R7 stays open until one
  is read. (Superseded the same day: seven real images closed R7, "Real-image check"; Windows-written images followed on
  2026-12-04, "Windows-written images".)

## Wave 1 build (2026-12-03): what the code reads and the choices it makes

Sections re-read from `ms-vhdx.json` while building: 2.2.3 to 2.2.3.2 (region table), 2.3.1 to 2.3.3 (log), 2.5.1 to
2.5.1.2 (BAT entries), 2.6.1.1, 2.6.1.2, 2.6.2 (metadata), 2.6.2.6 to 2.6.2.6.3 (parent locator). Every image in the
tests of these rows is **derived** (hand-built from R1 to R6, R8, R11, R12), not taken from a real image; the only
vectors taken from a published document remain the CRC-32C ones.

### Region table (2.2.3 to 2.2.3.2)

- Header `Reserved` "MUST be set to 0 and ignored": ignored. Entry offset and length are multiples of 1 MB, offset at
  least 1 MB. Objects must not overlap each other, the log, or BAT blocks (the last belongs to `vhdx.bat.offsets`).
- Decision 2026-12-03 (review finding): 2.2.3.2 says only that `Length` "MUST be a multiple of 1 MB", which 0 satisfies, so a zero
  `Length` is accepted by `RegionTable::parse` and skipped when it is an unknown optional region (an empty region overlaps
  nothing); a zero-length BAT or metadata region is refused by `resolve`, and a `Required` = 1 unknown region stays
  unsupported.
- Crate choices (spec silent): any non-zero `Required` word counts as required (only 1 is
  defined); the first valid copy is used (D8), and `TableRead` reports whether the other copy was valid and whether the
  two agree; a known region with `Required` = 0 is still accepted.

### Metadata (2.6.1.1, 2.6.1.2, 2.6.2)

- Table header Reserved and Reserved2, entry Reserved (29 bits) and Reserved2 MUST be 0: refused when not. 2.6.2 marks
  all six known items IsRequired = True, IsUser = False; IsVirtualDisk True for Virtual Disk Size, Virtual Disk ID and
  both sector sizes, False for File Parameters and Parent Locator. Entries past `EntryCount` and bytes outside items are
  ignored ("free space may contain data that can be disregarded").
- Crate choices: a known item must have exactly its R6 size (8, 8, 16, 4, 4); an entry matches a known item only when
  `IsUser` is clear; physical sector size is checked as 512 or 4,096 with no relation to the logical size; the Parent
  Locator is returned as raw bytes and is not demanded by `Metadata::read` (a non-differencing image has none).

### BAT entries (2.5.1 to 2.5.1.2)

- Partially present "MUST NOT be present" in fixed or dynamic images; it needs its sector bitmap block "already
  allocated and valid". For not present and zero the offset field is reserved; for undefined and unmapped it may be
  stale, zero or the old contents; for fully present it locates the contents. Sector bitmap entries: in fixed or dynamic
  images present is invalid; in a differencing image present is required when a payload block of the chunk is partially
  present. A non-zero FileOffsetMB must be unique across all BAT entries, after the header section, and not overlap
  another structure.
- Crate choices: offsets are checked, exposed and counted for uniqueness only for fully present, partially present and
  bitmap-present entries; a present entry with offset 0 is refused; the converse rule (bitmap present only if needed)
  is not checked. Open: whether undefined and unmapped offsets that point into valid space should count for uniqueness.
  `Bat` reads one entry on demand and never loads the table; `Bat::validate_all` takes caller caps (defaults: D6).

### Log (2.3.1 to 2.3.3)

- First descriptor sector holds the 64-byte header and 126 descriptors, later sectors 128; the data sector's Data field
  is bytes 8 to 4091 with the sequence number split high (offset 4) and low (offset 4092). `Tail` is the offset of the
  first entry of the sequence ending at that entry; replay starts at the head entry's `Tail`. Replay needs the file to be
  at least the head's FlushedFileOffset and extends it to at least its LastFileOffset.
- Crate choices: an entry may wrap past the ring end, sector by sector (spec not explicit; unconfirmed against Windows);
  the scan stops when the new tail is `<=` the old one (2.3.3 step 7 reads `<`; equality loops forever); the scan reads
  at most 16 times the log length, then `Error::Limit`; bytes past EOF that no descriptor wrote read as zeros; the
  overlay charges 4,096 per data descriptor and 32 per zero descriptor, plus 128 (`log::WRITE_OVERHEAD`) per descriptor
  of either kind for the write list and the visible-segment index (default cap 64 MiB, `with_overlay_cap` lowers
  it; `OpenOptions::with_chain_overlay_budget` caps the sum over a parent chain, off by default); the replayed file length is capped at 2^50; a descriptor end that overflows is invalid. `needed()` is a non-zero
  LogGuid with a non-zero LogLength, so it cannot tell an empty initialised log from a populated one: a populated ring
  with no valid sequence is `Corrupt`; whether that is right for a freshly created image needs a real image.
- One mutation survives by design: the `total + len > size` guard in `find_active` looks unreachable and is kept as
  defence in depth.

Region table `EntryCount` over 2,047 (2.2.3.1, "MUST be less than or equal to 2,047"): read on 2026-12-03 from the
served text. The specification makes such a table invalid, so a file whose two copies both carry one is "no valid
region table" (`Error::Corrupt`, CLI exit 2), not a resource limit (exit 3); `region::read` folds the parser's
`Limit` into that on purpose.

### Parent locator (2.6.2.6 to 2.6.2.6.3)

- The header is 20 bytes and entries 12; offsets are from the start of the item and must be greater than zero; key and
  value lengths greater than zero; strings are UTF-16LE with no NUL; keys are case sensitive and unique; 2.6.2.6.1 says
  an implementation "MUST validate that it understands that type". Path order is `relative_path`, `volume_path`,
  `absolute_win32_path`. R10 re-read: the text still says `parent_linkage2` "can't be present"; it is built optional.
  The text's step of updating stale paths after a chain open is a write and is skipped. Linkage text is lowercase with
  braces in the text and upper case in its own example, so either hex case is accepted.
- Crate choices: an odd string length, an unpaired surrogate or a NUL is `Invalid`; a locator present while HasParent is
  clear is ignored; path content is not validated (the `\?\` and "volume_path MUST NOT contain other forms" rules are
  not enforced, to stay lenient on real images); the count is checked against the item length before any Vec is sized;
  `ChainGuard` returns `Corrupt` for a repeated identity and `Limit` over the cap (`DEFAULT_MAX_DEPTH` 64, a placeholder
  for D6).

## Wave 2 build (2026-12-03): the reader

All images are **derived**, built by the test builders from R1 to R6, R8 and R12; none is from a real image.

- Fixed versus dynamic is not a field of the format. `inspect` says `Fixed` when `LeaveBlockAllocated` is set and every
  scanned payload entry is fully present, `Dynamic` when the flag is clear or a scanned block is not fully present, and
  `Undetermined` when the flag is set and the scan cap stopped early.
- Undefined and unmapped blocks read as zeros, in differencing images too (the zeros policy, 2.5.1.1 note 11).
- Sector bitmap (2.4): bit 0 of byte 0 is the first sector; 1 reads from this file, 0 from the parent. A partially
  present block splits at sector granularity and a range starting inside a sector keeps its byte alignment.
- A log that needs replay is refused with `Unsupported` unless replay is requested; replay is in memory and the source
  is never written (a test compares the image bytes before and after).
- Chain: iterative, identity fed to `ChainGuard` is each file's header FileWriteGuid (which also catches two copies of one
  file; it was the Virtual Disk ID until 2026-12-04, see "Windows-written images"); a parent not found is `Invalid`; a parent shorter than its child failed at read time with the parent's range
  error when this was written (superseded: the part beyond the parent's end reads as zeros, "Differencing child larger
  than its parent" below). `Image::open` does not run `validate_bat` (one read per entry); callers ask.
- Defaults for the owner (D6): chain depth 64, file length 2^50, `inspect` budget 8 MiB read and 4,096 entries scanned.
- Bug found by the reader and fixed in `Bat::validate_all`: the last chunk of a differencing BAT is padded with entries
  past the last payload block, and the scan read them as payload blocks, refusing every valid differencing image whose
  block count is not a multiple of the chunk ratio. Regression test `diff::whole_table_scan_accepts_the_padded_last_chunk`.
- Weaker than the rows claim when this was written: `vhdx.hostile.alloc` had no allocator count (closed the same day by
  the separate `vhdkit-allocprobe` crate, see ROADMAP); `vhdx.hostile.truncate` flips the bytes of the small
  structures, not every byte of the BAT or payload.

## The command-line crate (2026-12-03)

Historical: it is now the binary in `src/bin/vhdkit-cli/` behind the `cli` feature (`docs/cli.md`).

`vhdkit-cli` (then a separate crate in `vhdkit-cli/` (D3), now `src/bin/vhdkit-cli/` behind the `cli` feature) wraps `inspect` for a caller that runs it as a child process. Its GUID
text is the lowercase 8-4-4-4-12 form of the MS-DTYP packet byte order (unverified when this section was written;
confirmed the same day, "Real-image check"). The command-line crate now has three commands, `inspect`, `blocks` and
`read`, and is published (`docs/publishing.md`). The real-image check as planned then, needing no Hyper-V: write a VHDX with a tool that does not (`diskpart` `create vdisk` from an elevated prompt uses the
Virtual Disk Service; `qemu-img create -f vhdx` if installed; or any image the owner supplies), read the 16 bytes of the
BAT region entry in the region table at 192 KB, and compare them with the region GUID in R8. If the bytes are
`66 77 C2 2D 23 F6 00 42 9D 64 11 5E 9B FD 4A 08`, the first three fields are little-endian and R7 closes. The same file's
header gives a FileWriteGuid to compare against any tool that prints it. Neither `qemu-img` nor an elevated `diskpart`
was available in the session that wrote this, so it was not run; seven existing WSL and Docker images were used
instead.

## Differencing child larger than its parent (2026-12-03)

- Decision (a default the owner may reverse, `docs/owner-decisions.md` 19a): 2.6.2.4 requires the child and parent to
  have the same logical sector size and says nothing about equal virtual sizes. A parent run that lies beyond the
  parent's virtual size reads as zeros, and `plan_read` cuts the `Parent` extent at the parent's end and reports the
  rest as `Zero`, so a plan never promises bytes the parent cannot give. What Windows does for that range is
  **unverified**.

## Re-check against the served text (2026-12-02)

MS-VHDX, MS-DTYP, MS-RSVD and MS-ERREF are now in the openspecs collection. Re-read: MS-VHDX 2.6.2.6.3 says
`parent_linkage` MUST be present and `parent_linkage2` "can't be present"; the value is a lowercase string with
braces; the parent's DataWriteGuid must match one of the two fields; paths are evaluated relative_path, volume_path,
absolute_win32_path. This agrees with the code (which tolerates a present `parent_linkage2`, since an image may carry
one). MS-DTYP 2.3.4.2 (packet GUID) gives Data1, Data2 and Data3 little-endian, Data4 as bytes. MS-VHDX itself does
not say the file stores GUIDs in the packet form, so R7 / D9 stayed unverified until a real image was read (closed on
2026-12-03, "Real-image check").

## Real-image check (2026-12-03)

R7 is closed by observation. Seven real VHDX files already on the development machine were read, structure bytes
only (offsets 0 to 0x180000, opened read-only with share read/write/delete, nothing copied or written): six WSL
`swap.vhdx` disks and one Docker Desktop `docker_data.vhdx`. On all seven: `vhdxfile` at 0, `head` at 0x10000 and
0x20000, `regi` at 0x30000 and 0x40000 with two entries. Entry 0 (BAT, required, offset 0x300000) is
`66 77 C2 2D 23 F6 00 42 9D 64 11 5E 9B FD 4A 08`; entry 1 (metadata, required, offset 0x200000) is
`06 A2 7C 8B 90 47 9A 4B B8 FE 57 5F 05 0F 88 6E`. These are the MS-DTYP 2.3.4.2 packet form of the strings in
2.2.3.2: Data1, Data2 and Data3 little-endian, Data4 in order. The big-endian text order is contradicted.
`vhdkit-cli inspect` returned `ok` on all seven (dynamic, 1 MiB blocks, 512-byte logical and 4096-byte physical
sectors; the Docker disk reports a 1 TiB virtual size), and reported a pending log on five of the six swap disks
without failing. What this does not cover: a differencing image (none was found, so `parent_linkage` matching and
the locator path rules are still tested on derived images only), a fixed image, and images written by Hyper-V
itself. The disk-identifying GUIDs (Virtual Disk ID, write GUIDs) were not recorded.

## Windows-written images (2026-12-04)

Nine VHDX files were made with the Hyper-V cmdlet `New-VHD` on this Windows 11 machine (no elevation needed) and
read by `vhdkit-cli inspect` and by the library: dynamic (32 MiB blocks), fixed, 4096-byte logical sectors, 512
logical with 4096 physical, 1 MiB blocks, 256 MiB blocks, a 2 TiB dynamic disk, a differencing child and a
differencing grandchild. All opened; the disk types, block sizes, sector sizes and virtual sizes were as requested.
The parent locator written by Windows holds the keys `parent_linkage`, `absolute_win32_path`, `relative_path`,
`volume_path` and `parent_linkage2` (the last all zero), and `parent_linkage` equals the parent's header
`DataWriteGuid`, as 2.6.2.6.3 says.

**Defect found.** Windows gives a differencing child the same Virtual Disk ID and the same header `DataWriteGuid` as its
parent (checked in the file bytes: the GUID appears in both headers, in the Virtual Disk ID metadata item and in the
parent locator of the child). Only the header `FileWriteGuid` differs. `open_chain` fed the Virtual Disk ID to
`ChainGuard`, so every genuine Windows differencing chain failed with `Corrupt("parent chain loop")`. It now feeds the
`FileWriteGuid`; `diff::a_child_that_shares_its_parents_disk_and_data_write_ids_is_not_a_loop` fails with the old
identity. Every test image builder now sets a distinct `file_write` per file. This also means the Virtual Disk ID is
no identity of a file, only of the disk.

`tests/real_images.rs` opens every `.vhdx` in the directory named by `VHDKIT_REAL_DIR` (skipped when unset; no image
is stored in the repository, so CI does not run it) and walks the chains. Not covered: a Windows image with data
written (mounting needs elevation), and a log written by Windows.

**A large Windows-written image (2026-12-05).** `tests/real_images.rs` also has a test gated on `VHDKIT_REAL_IMAGE`
that names one file: the Windows Server 2025 Datacenter evaluation base image, build 26100.1742, en-US, 11,686,379,520
bytes, a dynamic VHDX of 64 GiB virtual size with 1 MiB blocks, 512-byte logical and 4096-byte physical sectors, no
parent, marked read-only. It lives outside every repository (Microsoft evaluation media under Microsoft's terms) and is
opened read-only through positioned reads, never loaded whole. `vhdkit-cli inspect` read 238,128 bytes of it. The test
reads the first two virtual sectors, which are allocated blocks, and checks bytes that other standards define: the
protective MBR signature `55 AA` at offset 510 of sector 0 and the ASCII `EFI PART` at offset 0 of sector 1. It passed
on 2026-12-05. It does not check the file system or any data past the first sectors; the remaining items under
"Not covered" below stay open until a test reads them from this image or from a differencing image that holds data.

**A differencing child of that image (2026-12-05).** A second gated test, `VHDKIT_REAL_CHILD`, names a freshly created,
empty Hyper-V differencing child (`New-VHD -Differencing -ParentPath`, 4 MiB, made outside the base's folder; the base
stays read-only and was never opened for writing). The chain resolves the parent by the locator's candidate paths, and
22 reads of 4 KiB spread over the 64 GiB disk through the chain equal the same reads of the base opened on its own
(7 of them are non-zero data: the partition table and file-system structures). Breaking the `Parent` read path to
zero-fill made the test fail at offset 0; restored. This is a real `Parent` extent over real Windows data, but the child
holds no data of its own, so a child block that overrides the parent, a partially present block and a sector bitmap
entry are still not covered by a real file (`docs/sources.md` "Not covered"). `prepared.vhdx` (a child of the same
base that holds a guest credential) is deliberately not used.

Audit of the nine files against the test builder and the parsers (2026-12-04, three read-only passes). No file was
rejected or mishandled. What the real files showed, and what was done about it:

- Layout: Windows reserves a 1 MiB log at 1 MiB with a zero `LogGuid` in both headers (so `log::needed` is false), then
  metadata at 2 MiB and the BAT at 3 MiB; the region table lists the BAT first. The log is not empty: it holds
  Windows-written entries (random 64-bit sequence numbers with non-zero high halves, an entry with no descriptors and
  `Tail` 0, then one with 16 descriptors). Patching a copy's `LogGuid` to the entries' GUID made `log::replay` accept
  all nine, with the replayed view equal to the file. The builder had none of this; `tests/windows_layout.rs` (a
  separate change) now builds it.
- Metadata: items packed contiguously from 0x10000 with no padding, table order FileParameters, VirtualDiskSize,
  LogicalSectorSize, PhysicalSectorSize, VirtualDiskID, ParentLocator, and a stale copy of the last table entry just
  after the table (index EntryCount). The parser reads only EntryCount entries, so it is accepted; a "table tail must be
  zero" check would reject every Windows file.
- Parent locator: five entries in the order `parent_linkage`, `absolute_win32_path`, `relative_path`, `volume_path`,
  `parent_linkage2`, strings packed with no padding or trailing NUL, linkage braced and lowercase. `absolute_win32_path`
  is a plain `D:\...` path, **not** `\?\`-prefixed as the specification says (D17, no path validation, stands).
  `volume_path` has no drive letter. `parent_linkage2` is the all-zero GUID, which `check_linkage` now treats as "no
  second linkage" (it used to match a parent whose `DataWriteGuid` is zero); `parent::an_all_zero_linkage2_names_no_parent`
  fails without that.
- `parent_linkage` equals the `DataWriteGuid` shared by a child, its parent and its grandparent, so it cannot tell them
  apart; callers pin a parent by path and `FileWriteGuid`.
- Not covered by any real file: allocated dynamic blocks, `PARTIALLY_PRESENT`, a present sector bitmap entry and its bit
  order (every dynamic BAT is all zero), user metadata, a non-zero `LogGuid` written by Windows, a log that wraps, two
  region table copies that disagree, a differencing image that holds data.

## Read amplification through a parent (2026-12-04)

The Windows-layout fuzzer found that `read_at` of 1 MiB over a partially present block with an alternating sector
bitmap requested about 68 MB through the source: about 2048 extents, half of them `Parent`, and each parent read planned
itself with a fresh 64 KiB BAT window (one refill per extent, about 128 times the data). It reproduced with the default
builder too, so it was not specific to the Windows layout. A plan now sizes its window to the entries its range can
touch (`EntryWindow::for_entries`: the blocks spanned, the interleaved bitmap entries, and slack), so a short read costs
a few dozen bytes of BAT; an entry outside the window refills, so correctness is unchanged. Test:
`diff::a_read_over_many_parent_extents_does_not_reread_the_bat_window_per_extent` (it requested 67,862,720 bytes before
the change). The fuzzer's temporary allowance for this is removed, so the Windows-layout tests run under the original
byte bound.

## End-to-end read of a registry hive from a real image (2026-12-16)

The old goal behind ROADMAP `vhdx.consumer` (a registry hive read out of a real VM image) was done once by hand, read-only,
on the Windows Server 2025 Datacenter evaluation VHDX named in "Windows-written images" (11.7 GB, 64 GiB virtual, GPT).
The chain was `vhdkit` (virtual disk), `diskkit-vhdx-cli` (GPT: three partitions, an NTFS volume of 68,375,426,560 bytes
at byte 343,998,464), `ntfskit-cli` with its `image` feature (listing of `\Windows\System32\config`, extraction of the
`SYSTEM` hive only; `SAM`, `SECURITY` and `\Users` were not touched) and `winhive` (the Python hive reader).

- The extracted file is 10,485,760 bytes, SHA-256 `e3b32ab1443cddde997ae7260870dd90f6cce3776e448e843faa8d84dcb110d9`
  (checked again from the file), and starts with `regf`.
- An independent read gave the same bytes: `vhdkit-cli read` fetched MFT records 0 and 52563, their data runs were
  parsed by a scratch script outside every repository, and the one run (LCN 1,661,084, 2,560 clusters) hashed to the
  same SHA-256 and size.
- Base block (parsed separately from `winhive`): primary, direct format, sequence numbers 70 and 70, version 1.5, root cell
  0x20, hive bins size 10,395,648, checksum valid. `winhive`'s `read_base` accepts it, and `named_value` read
  `ControlSet001\Control\ComputerName\ComputerName` (UTF-16LE `MINWINPC`) and `Select\Current`.
- `winhive` returns raw bytes only: no value type, no key or value enumeration. The volatile `ActiveComputerName` key is
  not in an offline hive.

This is evidence for the chain, not the row: `vhdx.consumer` asks for an integration test in the consumer's repository
(`winhive`), and no such test exists. The hive file is Microsoft evaluation content kept under `M:\fixtures\generated\`,
outside every repository.

## Writer, phases 0 and 1 (2027-01-01)

Sections re-read from `ms-vhdx.json` for `vhdx.write.store`, `.create`, `.import` and `.child`: 2.1, 2.2 to 2.2.3.2, 2.3 to
2.3.3, 2.5 to 2.5.1.2, 2.6 to 2.6.2.6.3. Offsets and equations are R1 to R6 and R8 above. Everything written has been
read back by this crate's reader only; **nothing has been opened by Windows**.

### Choices made where the specification or the plan is silent

- Layout: header section, 1 MB log at 1 MB, metadata region at 2 MB (larger when copied items need it), BAT region
  (the least multiple of 1 MB), blocks. Sequence numbers of the two new headers are 1 and 2. Creator text `vhdkit`.
- Defaults for a new image: 32 MiB blocks, 512-byte logical and 4096-byte physical sectors; 2 MiB blocks for a child
  (`docs/writer-plan.md`, W3).
- A child copies the items with `IsVirtualDisk` set and the four known virtual-disk items whatever the parent's flag
  says, never File Parameters or the parent locator; the copy is capped at 16 MiB.
- A differencing parent must be opened with its whole chain, and every link is checked for a pending log and for the
  new `FileWriteGuid`.
- `relative_path` is refused when it is empty, begins with `\`, or holds `/` or `:` (2.6.2.6.3 names `\` as the
  separator); `volume_path` must begin with `\\?\Volume{` and `absolute_win32_path` with `\\?\`, and neither may
  hold `/` (`\` separates them, and Windows does not normalise an extended-length path).
- A raw disk whose length is not a multiple of the logical sector size is refused, not padded.
- An all-zero block of an imported dynamic image is `PAYLOAD_BLOCK_ZERO`, not `NOT_PRESENT`: in a dynamic image the
  contents of a `NOT_PRESENT` block are undefined (2.5.1.1), and `ZERO` must read as zeros. The blocks of an empty
  created image stay `NOT_PRESENT`, as in Windows-written files.
- A fixed image has every block `PAYLOAD_BLOCK_FULLY_PRESENT` and `LeaveBlockAllocated` set; its zeros are left to the
  store's growth.

## Windows acceptance of written images (2027-01-01)

Windows 11, build 26300, elevated, `vhdkit-cli` built from `247027f`: a 64 MiB raw disk (zeros, with random bytes at
1 to 9 MiB and 40 to 41 MiB) was imported with 2 MiB blocks, and an empty child made from it. For each, `Get-VHD`
reported the type and sizes (`Dynamic`; `Differencing` with the base as parent), `Test-VHD` raised nothing,
`Mount-VHD -ReadOnly` attached it, and the SHA-256 of the attached disk's 64 MiB equalled the raw file's. This covers
the `\\?\` absolute path alongside a relative one (W1), no `parent_linkage2` (W2) and a new child `DataWriteGuid` (W4)
as far as opening goes; it does not show which path Windows used. Not tried: fixed images, 4096-byte logical sectors,
a moved chain, a grandchild. `vhdx.write.windows` stays open for written images and log replay.

## Writer, phase 2, first half: session, log and replay (2027-01-01)

Sections re-read from `ms-vhdx.json` for `vhdx.write.session`, `.log` and `.replay`: 2.1, 2.2.2, 2.2.2.1, 2.3 to 2.3.3,
2.5 to 2.5.1.2. The field positions the log writer uses are R6, as the reader has them. Windows was tried afterwards (below).

The choices are in `docs/writer-plan.md`, "Rules the writer follows". Where they meet the text:

- 2.2.2.1 says SHOULD for the second header write; every header change here is written twice.
- 2.2.2 says LogGuid must be updated to a new non-zero value before existing space in the log region is overwritten.
  The first entry is written while the field is zero and published after, so a non-zero LogGuid never stands without a
  valid entry (2.3.3 would make that file corrupt).
- 2.6.2.6.3 says stale locator paths have to be updated; they are only when the caller gives paths.
- 2.2.2: DataWriteGuid changes before the first change a virtual disk read could see; a locator path change is not one.

## Writer, phase 2, second half: disk writes (2027-01-01)

Sections re-read from `ms-vhdx.json` for `vhdx.write.alloc`, `.bitmap`, `.log` and `.crash`: 2.2.2, 2.3.1.1, 2.4, 2.5,
2.5.1, 2.5.1.1 and 2.5.1.2. Windows was tried afterwards (below). The choices are in `docs/writer-plan.md`, "Writes" and "Blocks". Where they meet the text:

- 2.5.1.1 lets an undefined or unmapped block keep an offset to old contents. The writer never reuses it: a write to
  such a block appends a new one, which reads as zeros around the data, as this reader read the old state.
- 2.5.1.1: in a child, only a not present block becomes partially present. A zero, unmapped or undefined one becomes
  fully present, since a clear bit would bring the parent's data back.
- 2.4: the bit range of a newly partial block is written whole, so bits left in the bitmap block do not count.
- Not verified: how Windows treats a child whose bitmap block was allocated by this writer.


## Windows acceptance of session writes (2027-01-01)

Windows 11, build 26300, elevated. A scratch program built on the library at `b97ad32` wrote 300 random sector-aligned
ranges (same seed each time) into: a child of an imported image (2 MiB blocks), a fixed image, and a dynamic image with
4096-byte sectors (1 MiB blocks), each then closed; and into a second child, where the store refused every write after
the first log entry with data had been flushed, leaving `log_pending`. `Mount-VHD` attached the three closed images
read-only and the pending one read-write, and each disk's SHA-256 equalled that of the expected 64 MiB. The base image
file was unchanged. So Windows accepted that log and replayed it. Not tried: a log with zero descriptors or a wrapped
ring, logs left by a cut at other points, a relocated parent path, a grandchild, block sizes above 2 MiB, real hardware.
