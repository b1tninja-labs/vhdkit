# vhdkit roadmap: the obligation matrix and the open decisions

Written 2026-12-02, updated 2026-12-03. `vhdkit` is a Rust library crate: a read-only, sans-I/O reader for VHDX images
(scaffolded on 2026-12-03 at the owner's request, which overrides the plan-only rule written the day before).
`PLAN.md` holds the design. Rows are `Status | Obligation | Anchor | Test`, the grammar `projecthub sync` reads for
Rust projects; the row id leads the Obligation cell and the milestone closes it.

Status:

- `[ok]` the named tests exist and passed on 2026-12-03, and each was shown to fail when the behaviour it checks was
  broken once (mutation run, then reverted).
- `[open]` not built, or built with an unconfirmed assumption; every named test is an `#[ignore]` stub under `tests/`
  (never deleted, filled in when the row is built), except where the Test cell says a test exists.

Anchors cite [MS-VHDX] sections as read (`docs/sources.md`). The figures and equations the extraction lost were read from
the PDF on 2026-12-03 (`docs/sources.md`, "M0 recovery", facts R1 to R12); the one thing they did not give is the GUID
byte order (R7).

## Milestones

| Milestone | Ends with | Rows |
|---|---|---|
| M0 | The unread parts of [MS-VHDX] read (figures, BAT equations); vector plan; owner decisions D1 to D3 answered | `vhdx.spec.*` |
| M1 | Container opens: identifier, headers, region table, metadata, geometry | `vhdx.id`, `vhdx.hdr.*`, `vhdx.region.*`, `vhdx.meta.*`, `vhdx.crc`, `vhdx.guid` |
| M2 | Fixed and dynamic images read as a byte stream; hostile-input suite green | `vhdx.bat.*`, `vhdx.read.*`, `vhdx.hostile.*` |
| M3 | Log found and replayed in memory | `vhdx.log.*` |
| M4 | Differencing images and the parent chain | `vhdx.diff.*`, `vhdx.parent.*` |
| M5 | A consumer reads a hive from a real image; VHD per D2 | `vhdx.consumer`, `vhd.*` |

M0 is done except the owner decisions (D1 to D3) and the vector plan: there is no specification vector, so every
image in the tests is hand-built from the recovered layouts, and one real image from the owner is still wanted (it would
close `vhdx.guid`).

## Obligations

| Status | Obligation | Anchor | Test |
|---|---|---|---|
| [ok] | `vhdx.spec.figures`: recover every field offset and the BAT/chunk equations that the extraction lost (header, region table header and entry, log entry header, descriptors, metadata table, parent locator); record them in `docs/sources.md` with the page read (M0) | MS-VHDX 2.2.1, 2.2.2, 2.2.3.1, 2.2.3.2, 2.3.1.1 to 2.3.1.4, 2.4, 2.5 (equations), 2.5.1, 2.6.1.1, 2.6.1.2, 2.6.2.1 to 2.6.2.6.2; `docs/sources.md` R1 to R12 | review of `docs/sources.md`, "M0 recovery"; no code. Facts R1 to R6 are exercised by `bat::equations_by_hand`, `header::fields_are_read_from_the_figure_offsets` |
| [open] | `vhdx.guid`: a GUID is held as the 16 bytes in the file and printed as `Data1-Data2-Data3-Data4`; the first three fields are stored little-endian per the [MS-DTYP] packet representation. **The specification does not state this byte order**; the row closes only against a real image (M1) | MS-VHDX 2.2.3.2 ("binary form"); MS-DTYP 2.3.4.2; `docs/sources.md` R7, R8 | `guid::spec_constants_print_as_the_spec_text`, `guid::first_three_fields_are_little_endian_in_the_file` and `guid::zero_guid_is_zero` exist and pass but encode the assumption; a real-image test (owner-supplied) is still to be written |
| [ok] | `vhdx.crc`: CRC-32C with the Castagnoli polynomial; each checksummed structure zeroes its own Checksum field while computing (M1) | MS-VHDX 2, 2.2.2, 2.2.3.1, 2.3.1.1; RFC 7143 13.1 and A.4 (RFC 3720 12.1 and B.4, obsolete) | `crc::checksum_field_is_zeroed_during_computation`; `crc::rfc7143_a4_vectors` (five published vectors); `crc::incremental_equals_one_shot` |
| [ok] | `vhdx.id`: file type identifier at offset 0: 8-byte signature must be "vhdxfile"; creator string is diagnostic only and never influences behaviour (M1) | MS-VHDX 2.2.1 | `id::wrong_signature_is_rejected`; `id::creator_does_not_change_behaviour`; `id::signature_is_the_ascii_text_vhdxfile` |
| [ok] | `vhdx.hdr.pick`: two 4 KB headers at 64 KB and 128 KB; a header is valid if signature "head" and checksum are right; the current header is the only valid one or the valid one with the greater SequenceNumber; use only the current header; none valid is corrupt; two valid headers with equal numbers have no current one and are corrupt (this crate's reading) (M1) | MS-VHDX 2.2.2 | `header::higher_sequence_number_wins`; `header::both_invalid_is_corrupt`; `header::single_valid_header_is_current`; `header::bad_signature_or_checksum_makes_a_header_invalid`; `header::fields_are_read_from_the_figure_offsets` |
| [ok] | `vhdx.hdr.version`: Version must be 1; LogVersion must be 0 unless LogGuid is zero (no log to replay); LogLength and LogOffset multiples of 1 MB, a non-empty log after the header section (M1) | MS-VHDX 1.6, 2.2.2 | `header::version_other_than_one_is_refused`; `header::log_version_nonzero_refused_unless_no_log`; `header::log_extent_must_be_aligned_and_after_the_header_section` |
| [ok] | `vhdx.region.table`: region tables at 192 KB and 256 KB, 64 KB with CRC; signature "regi"; EntryCount at most 2,047; entry offsets and lengths multiples of 1 MB, offset at least 1 MB; entry GUIDs unique; which copy is used when one is bad is **not stated in the sections read** and needs an owner or spec answer (D8). Layout confirmed (R6); built in `src/region.rs`; first valid copy is used, D8 still open (M1) | MS-VHDX 2.2.3, 2.2.3.1, 2.2.3.2 | `region::entry_count_over_2047_rejected`; `region::unaligned_or_low_offset_rejected`; `region::duplicate_guid_rejected` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.region.required`: BAT and metadata regions are found by their GUIDs (values in 2.2.3.2, recovered as R8); an unknown region with Required = 1 refuses the open; unknown optional regions are skipped; regions must not overlap each other, the log or the header section (M1) | MS-VHDX 2.2, 2.2.3.2 | `region::unknown_required_region_refuses_open`; `region::overlapping_regions_rejected` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.meta.table`: metadata table (64 KB) signature "metadata", EntryCount at most 2,047; items at offset at least 64 KB, wholly inside the region, non-overlapping, Length at most 1 MB; Length 0 implies Offset 0 and an empty item; (ItemId, IsUser) unique; at most 1,024 user entries. Layout confirmed (R6); built in `src/meta.rs` (M1) | MS-VHDX 2.6, 2.6.1.1, 2.6.1.2 | `meta::item_outside_region_rejected`; `meta::too_many_user_entries_rejected`; `meta::zero_length_item_is_empty` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.meta.required`: an unknown item with IsRequired set refuses the open; the five known items other than the Parent Locator (File Parameters, Virtual Disk Size, Virtual Disk ID, Logical Sector Size, Physical Sector Size) must exist, each of its exact size; the Parent Locator is required when HasParent is set (`vhdx.parent.locator`) (M1) | MS-VHDX 2.6.1.2, 2.6.2 | `meta::unknown_required_item_refuses_open`; `meta::missing_known_item_is_an_error` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.meta.params`: BlockSize a power of two from 1 MB to 256 MB; HasParent and LeaveBlockAllocated bits (the latter ignored with a parent); VirtualDiskSize at most 64 TB (read as 2^40-byte units, R9), a multiple of the logical sector size, zero refused; logical and physical sector size each 512 or 4096 (M1) | MS-VHDX 2.6.2.1 to 2.6.2.5 | `params::block_size_bounds_and_power_of_two`; `params::disk_size_over_64tb_rejected`; `params::sector_size_other_than_512_or_4096_rejected`; `params::file_parameters_flags` |
| [ok] | `vhdx.bat.layout`: the BAT is a region of 64-bit entries; payload and sector-bitmap entries are interleaved, the bitmap entry following the payload entries of its chunk; an entry is a 3-bit state, 17 reserved bits (zero) and a 44-bit FileOffsetMB; the region must hold at least the number of entries the geometry needs (chunk ratio, block counts and total entries: R1 to R5) (M2) | MS-VHDX 2.4, 2.5, 2.5.1 | `bat::interleave_with_chunk_ratio_four` (Figure 6's ratio 4 is below the legal minimum of 16, so the test checks the same pattern at ratio 16); `bat::too_small_region_rejected`; `bat::equations_by_hand`; `bat::entry_bit_layout`; `bat::geometry_refuses_out_of_range_parameters` |
| [ok] | `vhdx.bat.offsets`: a non-zero FileOffsetMB points after the header section, inside the file, to a block-sized (payload) or 1 MB (bitmap) range that does not overlap any other structure, and is unique across entries (M2) | MS-VHDX 2.5.1 | `bat::offset_past_end_of_file_rejected`; `bat::duplicate_offset_rejected`; `bat::offset_inside_header_section_rejected` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.bat.payload-states`: states 0 not present, 1 undefined, 2 zero, 3 unmapped, 6 fully present, 7 partially present; 4 and 5 reserved and refused; 7 is invalid in fixed and dynamic images; read behaviour per state (next row) (M2) | MS-VHDX 2.5.1.1 | `bat::reserved_states_refused`; `bat::partially_present_in_dynamic_rejected` (filled in, each shown to fail under a mutation) |
| [open] | `vhdx.read.states`: read of a zero block returns zeros (MUST); not present in fixed or dynamic, undefined and unmapped have several permitted behaviours, so the reader picks **zeros** and says so, to avoid leaking stale host data; fully present reads from FileOffsetMB; not present in a differencing image defers to the parent (M2) | MS-VHDX 2.5.1.1 and Appendix A note 11 | `read::zero_state_returns_zeros`; `read::undefined_and_unmapped_return_zeros_by_policy` (stubs) |
| [open] | `vhdx.read.extents`: a read at (offset, len) over the virtual disk returns extents that tile it exactly: split at block boundaries, clamped to VirtualDiskSize, no allocation proportional to len; reading past the end is an error. `disk::Extent` exists, the planner does not (M2) | MS-VHDX 2.4, 2.6.2.2 | `read::extents_tile_the_range`; `read::range_past_end_is_an_error`; `read::huge_zero_range_is_one_extent` (stubs) |
| [open] | `vhdx.read.fixed`: a fixed image (all blocks fully present) reads end to end against a hand-built image (M2) | MS-VHDX 1.3, 2.5.1.1 | `read::fixed_image_round_trips_a_pattern` (stub) |
| [open] | `vhdx.read.dynamic`: a dynamic image with a mix of present, zero and not-present blocks reads per state; sector bitmap blocks are not allocated and are never consulted (M2) | MS-VHDX 1.3, 2.5, 2.5.1.2 | `read::dynamic_image_mixed_states`; `read::sector_bitmap_never_inspected_for_dynamic` (stubs) |
| [open] | `vhdx.hostile.alloc`: no field sizes an allocation before it is checked against the file and a cap; a table of crafted images (counts at 0xFFFFFFFF, lengths past the file, offsets that wrap) fails with an error, not an abort. So far no input-controlled allocation exists: every read is a fixed-size array, and the geometry arithmetic is checked (M2) | MS-VHDX 2.2.3.1, 2.3.1.1, 2.6.1.1, 2.6.2.6.1 | `hostile::crafted_counts_and_lengths_error_without_allocating`; a counting allocator test (stub) |
| [open] | `vhdx.hostile.truncate`: truncating a valid image at every structure boundary and flipping each byte of each structure never panics (M2) | MS-VHDX 2 | `hostile::truncation_and_bitflip_sweep_never_panics` (stub) |
| [ok] | `vhdx.hostile.noio`: the core has no `std::fs`, `std::net`, clock or randomness, and no `unsafe`; enforced by the lint table (`unsafe_code = "forbid"`, `#![no_std]`) and a grep test (M2) | PLAN.md | `lint::core_has_no_io_and_no_unsafe` |
| [ok] | `vhdx.log.detect`: a non-zero LogGuid with a non-empty log means replay is needed; a zero LogGuid means no log and MUST NOT be replayed; the caller chooses replay or refuse; the image is never written (M3) | MS-VHDX 2.2.2, 2.3.3, Appendix A note 5 | `log::zero_guid_is_not_replayed`; `log::needed_is_reported_when_not_requested` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.log.entry`: entry header "loge" at 4 KB alignment: checksum over the whole entry, EntryLength a multiple of 4 KB, Tail a multiple of 4 KB, SequenceNumber above zero, Reserved zero, LogGuid equal to the header's, FlushedFileOffset and LastFileOffset multiples of 1 MB; a descriptor count that does not fit the entry length is invalid. Layout confirmed (R6) (M3) | MS-VHDX 2.3.1, 2.3.1.1 | `log::entry_with_bad_checksum_rejected`; `log::guid_mismatch_entry_invalid`; `log::descriptor_count_beyond_entry_rejected` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.log.descriptors`: zero descriptor ("zero", ZeroLength and FileOffset multiples of 4 KB) and data descriptor ("desc", with the 8 leading and 4 trailing bytes restored around the data sector); descriptor sequence number equals the entry's; data sector signature "data" with the sequence number split high/low (M3) | MS-VHDX 2.3.1.2, 2.3.1.3, 2.3.1.4 | `log::data_sector_reassembled_with_leading_and_trailing_bytes`; `log::descriptor_sequence_mismatch_invalid` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.log.sequence`: find the active sequence by the 2.3.3 procedure (newest valid, complete sequence; each non-tail entry one sequence number above the last, LogGuid matching); an empty candidate means corrupt; a file shorter than the head's FlushedFileOffset is truncated and refused; the scan is bounded by the log size (M3) | MS-VHDX 2.3.2, 2.3.3 | `log::active_sequence_selected_from_ring`; `log::no_valid_sequence_is_corrupt`; `log::scan_terminates_on_adversarial_ring` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.log.overlay`: replay produces an in-memory overlay (never a write); zero descriptors are ranges, data descriptors 4 KB sectors; descriptor offsets past the file end extend the virtual file; the file is treated as at least LastFileOffset long; the overlay is capped (M3) | MS-VHDX 2.3.3, Appendix A note 5 | `log::overlay_changes_read_not_file`; `log::offsets_past_eof_extend_virtual_file`; `log::overlay_cap_enforced` (filled in, each shown to fail under a mutation) |
| [open] | `vhdx.diff.bitmap`: in a differencing image, a sector bitmap block holds one bit per logical sector, bit 0 of byte 0 first; 1 reads from this file, 0 from the parent; fully present blocks do not consult the bitmap; a partially present block needs an allocated bitmap block, else corrupt (M4) | MS-VHDX 2.4, 2.5.1.1, 2.5.1.2 | `diff::bitmap_bit_order`; `diff::partially_present_without_bitmap_is_corrupt`; `diff::fully_present_ignores_bitmap` (stubs) |
| [open] | `vhdx.diff.reads`: not-present blocks and clear bitmap bits yield `Parent` extents; extents are split at sector granularity inside a partially present block; the parent must have the same logical sector size (M4) | MS-VHDX 1.3, 2.5.1.1, 2.6.2.4 | `diff::mixed_block_splits_into_file_and_parent_extents`; `diff::sector_size_mismatch_rejected` (stubs) |
| [ok] | `vhdx.parent.locator`: when HasParent is set a parent locator MUST exist; header (LocatorType GUID, reserved zero, KeyValueCount) and 12-byte-wide entries (offsets and lengths greater than zero, inside the item); UTF-16LE keys and values; keys unique and case sensitive; an unknown LocatorType is refused. Layout confirmed (R6) (M4) | MS-VHDX 2.6.2.6, 2.6.2.6.1, 2.6.2.6.2 | `parent::missing_locator_with_has_parent_rejected`; `parent::entry_outside_item_rejected`; `parent::duplicate_keys_rejected`; `parent::unknown_locator_type_refused` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.parent.vhdx-type`: the VHDX locator type GUID; `parent_linkage` required, `parent_linkage2` optional (the PDF text says "can't be present", R10, unverified); at least one of `relative_path`, `volume_path`, `absolute_win32_path`; candidates handed to the opener in that order; paths are never opened by the library (M4) | MS-VHDX 2.6.2.6.3 | `parent::candidates_are_offered_in_spec_order`; `parent::no_path_entry_is_an_error` (filled in, each shown to fail under a mutation) |
| [ok] | `vhdx.parent.linkage`: the opened parent's DataWriteGuid must match `parent_linkage` or `parent_linkage2` (lowercase braced GUID text), else the chain is refused; stale paths are not rewritten (the reader writes nothing) (M4) | MS-VHDX 2.6.2.6.3, Appendix A note 12 | `parent::linkage_mismatch_refused`; `parent::linkage2_accepted` (filled in, each shown to fail under a mutation) |
| [open] | `vhdx.parent.chain`: the chain is walked iteratively with a depth cap and a seen-set; a loop or over-deep chain is an error; a parent may be another type (VHDX parent of any type is allowed; a VHD parent is the D2 question) (M4) | MS-VHDX 1.3, 2.6.2.6; PLAN.md | `parent::self_referencing_chain_rejected`; `parent::depth_cap_enforced`; `parent::cycle_through_two_files_rejected` (stubs) |
| [open] | `vhdx.consumer`: `winhive` or `authroots` reads a registry hive from a real VM image through a stream adapter; the partition and file-system step is supplied outside this crate (M5) | `D:\code\winhive\PLAN.md`; PORTFOLIO.md | an integration test in the consumer's repository against an owner-supplied image; `consumer::consumer_reads_a_hive_from_a_real_image` (stub here) |
| [open] | `vhd.footer`, `vhd.dynamic`, `vhd.diff`: legacy VHD footer, dynamic disk header, BAT and differencing, **only if D2 says in**; the specification is not in the corpus, so each row is blocked until it is supplied and read (M5) | Microsoft VHD Image Format Specification; not found | `vhd::footer`; `vhd::dynamic_header`; `vhd::differencing` (stubs, blocked) |

A section number appears in an Anchor only after it was read; "unread" or "not found" is said where it applies.

## Owner decisions

- **D1, the name. Decided 2026-12-03: `vhdkit`.** The owner asked for it and had the name checked: the public
  registry endpoints for `vhdkit` returned 404 on crates.io, PyPI and npm, and a GitHub repository search for the name
  found nothing. Neighbours: `vhdx` and `vhd` are existing crates (`vhd` is also on PyPI), `vdisk` is on both; `vhdwire`,
  `vhdxwire`, `vhdxkit`, `vhdlib` and `vhdxlib` returned 404 as well. Not checked: trademarks, and search results beyond
  the registries' own name lookups. `publish = false` stays (the manifest says so in a comment) until the owner decides
  to publish.
- **D2, legacy VHD in or out.** Recommendation: **VHDX first, VHD as a second milestone of the same crate** once the VHD
  specification is supplied and read. Reason: [MS-VHDX] 2.6.2.6 says a parent locator can name a VHD, many VM images
  on disk are still VHD, and the BAT-and-block model is shared enough that the extent planner is reusable. Blocked on
  the document, which is not in `D:\reference`; do not write VHD rows from memory.
- **D3, Python bindings.** Recommendation: **not now.** The consumers (`winhive`, `authroots`) are Python, so a binding
  is plausible later; the rdpkit precedent leaves bindings to a later question. A binding must be a separate crate so
  this one keeps `unsafe` forbidden.
- **D4, where the Windows-hive consumer lives.** Recommendation: **a thin adapter in `winhive` (or in the later
  filesystem project), not in `vhdkit`.** `vhdkit` stops at "a byte stream plus parent resolution"; the partition table
  and NTFS layer is a different project, and `winhive` keeps its rule that it parses no container. The adapter takes a
  stream and returns hive bytes.
- **D5, the `std` adapter.** Recommendation: **a feature-gated `ReadAt` adapter in the crate, off by default**, so the
  common case is three lines for a caller and the core stays free of I/O. Alternative: no adapter, examples only. The
  core's `ByteSource` trait is implemented for byte slices only.
- **D6, caps.** Recommendation: set the parent-chain depth cap, overlay size cap and the maximum accepted image size as
  named constants with generous defaults and a builder to lower them; the owner picks the defaults. The specification
  fixes some bounds (2,047 entries, 64 TB, 1 MB to 256 MB blocks) and gives no cap for the others.
- **D7, patents.** Each Microsoft Open Specifications document carries a patent notice; whether [MS-VHDX] is covered by
  a promise has not been checked (same open question as rdpkit D5).
- **D8, which region table copy.** The sections read give two copies and do not say which wins when only one is valid;
  the figures were read on 2026-12-03 and do not say either. Decide the behaviour (recommendation: use the first valid,
  and report the second as a warning) before `vhdx.region.table` is built.
- **D9, GUID byte order.** [MS-VHDX] does not state it (R7); the crate assumes the [MS-DTYP] packet representation.
  Recommendation: the owner supplies one real VHDX written by Windows (its header's FileWriteGuid and the BAT region GUID
  in the region table are enough), and `vhdx.guid` is closed against it.
