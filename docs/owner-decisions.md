# vhdkit owner decisions: one page

Each item says what, the options, a recommended default and the cost of being wrong, with the file and line that
shows it (line numbers are of branch `vhdkit-cli` as written on 2026-12-03 and have drifted since: search for the name
rather than the number). "Default" is what the code does today, so answering "keep" to an item needs no change. Items 1,
2, 20, 22 and 23 are closed; their headings say so. Nothing here is decided by this file; `ROADMAP.md` (D1 to D9) and `docs/sources.md` stay the
record. Answer by number, for example "1 run it, 2 keep, 3 256 MiB, rest keep".

## A. Needs something from you (not just a yes)

**1. GUID byte order: CLOSED 2026-12-03 on seven real images (R7, D9; `docs/sources.md`, "Real-image check"). Original text follows.** What: [MS-VHDX] never states how a GUID is stored; the crate assumes
the [MS-DTYP] packet form (first three fields little-endian) (`src/guid.rs:6`, `docs/sources.md:117`,
`ROADMAP.md` `vhdx.guid`). Options: (a) confirm with one real VHDX (steps below); (b) leave it unverified.
Recommended: (a), five minutes. Cost if wrong and never checked: every printed GUID (`vhdkit-cli` output, Virtual
Disk ID, FileWriteGuid) is byte-swapped, and `parent_linkage` matching (`src/parent.rs:238`) would reject every real
differencing chain, since the text GUID in the locator would not equal our printed `DataWriteGuid`. The region and
metadata item GUID constants (`src/guid.rs:19` onwards) would also fail to find the BAT and metadata on a real image,
so a real image would not open at all, which is at least loud.

Steps (any one real file written by a tool that is not this crate):

1. Make an image. Elevated PowerShell or cmd: `diskpart`, then
   `create vdisk file=C:\temp\t.vhdx maximum=64 type=expandable`, then `exit` (`maximum` is in MB; a `.vhdx` name
   makes a VHDX). Or, if `qemu-img` is installed: `qemu-img create -f vhdx C:\temp\t.vhdx 64M`. Or any image you have.
2. Dump the region table. The table starts at 0x30000 (192 KB; header 16 bytes, then 32-byte entries, GUID first):
   `python -c "d=open(r'C:\temp\t.vhdx','rb'); d.seek(0x30000); print(d.read(0x60).hex(' '))"`
   (or `xxd -s 0x30000 -l 96 t.vhdx`). The first 4 bytes must read `72 65 67 69` (`regi`). The 16 bytes at 0x30010
   are the first entry's GUID; the second entry's is at 0x30030.
3. Compare each entry GUID with these (BAT region 2DC27766-F623-4200-9D64-115E9BFD4A08, metadata region
   8B7CA206-4790-4B9A-B8FE-575F050F886E, `docs/sources.md:118`):
   - `66 77 C2 2D 23 F6 00 42 9D 64 11 5E 9B FD 4A 08` (BAT) and
     `06 A2 7C 8B 90 47 9A 4B B8 FE 57 5F 05 0F 88 6E` (metadata): the packet form is right. R7 closes; send me the
     file (or its first 1 MB) and I add a real-image test.
   - `2D C2 77 66 F6 23 42 00 9D 64 ...` (the text read straight left to right): GUIDs are stored big-endian. The
     assumption is wrong; tell me and `src/guid.rs` and its tests change.
   - Anything else (for example only the first field swapped): stop and send the 96 bytes; do not guess.
4. Optional cross-check: `vhdkit-cli inspect C:\temp\t.vhdx`. If it opens and reports 64 MB, the constants are
   right (the open cannot succeed otherwise).

**2. Legacy VHD spec is absent (D2). DECIDED 2026-12-04: legacy VHD is out; nothing to do.** Original text follows. What: the VHD specification is not in `D:\reference`; `vhd.*` rows are blocked
(`ROADMAP.md:73`, `docs/sources.md:26`). Options: supply the document and keep VHD as a second milestone; or drop VHD.
Recommended: supply it only when you want VHD parents; until then VHDX only. Cost: none to wait; a VHD parent in a
chain is refused meanwhile.

## B. Caps and defaults (D6)

**3. Chain-wide overlay budget.** What: `OpenOptions::with_chain_overlay_budget` exists but is off by default, so a
64-file chain may replay logs of 64 times the 64 MiB per-file cap (4 GiB) (`src/disk.rs:88,98,145`,
`ROADMAP.md` D6). Options: keep off; default 256 MiB (proposed); other. Recommended: 256 MiB on. Cost: too low and a
legitimate chain with large logs fails with `Limit`; too high or off and a hostile chain can hold gigabytes.

**4. 128-byte overlay overhead.** What: each replayed write is charged 128 bytes of bookkeeping on top of 4,096
(data) or 32 (zero) (`src/log.rs:79`, `src/log.rs:526`; an estimate, "rounded up"). Options: keep; change the figure.
Recommended: keep. Cost: too low understates memory by a small factor; too high refuses logs a little earlier.

**5. Other default caps.** Per-file overlay 64 MiB (`src/log.rs:66`); file length 2^50 (`src/disk.rs:36`,
`src/log.rs:70`); chain depth 64 (`src/parent.rs:46`); log scan 16 times the log length (`src/log.rs:74`, the
constant `SCAN_BUDGET_FACTOR`); inspect budget 8 MiB read and 4,096 entries scanned (`src/inspect.rs:33,36`).
Options: keep; change. Recommended: keep. Cost: a legitimate image over a cap is refused with `Limit` (CLI exit 3);
fixable by the caller's builder, so low.

## C. Choices where the specification is silent or ambiguous

**6. Which region table copy (D8).** Two copies exist; the text does not say which wins when one is bad. The code
uses the first valid and reports whether the other was valid and equal (`src/region.rs:9,232`, `TableRead`
fields at 226-228). Options: first valid (default); prefer the copy with the better-scoring other fields; refuse unless
both agree. Recommended: keep. Cost: with two valid but different copies we may read a stale one; refusing instead
would reject images Windows opens.

**7. Zero-size virtual disk refused.** The spec does not say (`src/meta.rs:113-124`, `docs/sources.md:130`).
Options: refuse (default); accept as an empty disk. Recommended: refuse. Cost: a real zero-size image would not open;
accepting needs a BAT with no entries, which 2.5 does not describe.

**8. Zero-length region refused.** (`src/region.rs:51-52`, `docs/sources.md:169`.) Options: refuse; accept and skip.
Recommended: refuse. Cost: low; a real file with one would fail to open.

**9. Region `Required` non-zero counts as required.** Only 1 is defined (`src/region.rs:54-55`). Options: any
non-zero (default, conservative); only 1. Recommended: keep. Cost: an image with some other non-zero value on an
unknown region is refused rather than opened.

**10. `FileOffsetMB` uniqueness only for present blocks.** Offsets of undefined and unmapped entries may be stale per
the spec, so they are neither exposed nor checked (`src/bat.rs:276-277`, `docs/sources.md:191-193`, listed there as
open). Options: present only (default); also count stale offsets that point into valid space. Recommended: keep.
Cost: a stale duplicate is not reported; checking it would refuse images Windows tolerates.

**11. Undefined and unmapped blocks read as zeros** (also in differencing images). The spec permits several
behaviours; the zeros choice rests on Appendix A note 11 (`src/disk.rs:10-12`, `docs/sources.md:239`). Options: zeros
(default); read the file's old bytes; defer to parent. Recommended: keep. Cost: a consumer expecting stale data gets
zeros (safe); the others can leak host data.

**12. Parent shorter than its child. Superseded by item 19a: the default is now zeros.** When this page was written a
read past the parent's end failed at read time with the parent's range error. It now reads as zeros and `plan_read`
reports a `Zero` extent (`docs/sources.md`, "Differencing child larger than its parent"). Original options: error;
read zeros past the parent's end. The cost noted then: zeros could hide a wrong parent; the error made a grown child
unreadable in the grown area.

**13. Log entry wrapping past the ring end.** An entry may continue sector by sector at the ring start
(`src/log.rs:19-21`, "spec not explicit; unconfirmed against Windows", `docs/sources.md:202`). Options: allow
(default); refuse. Recommended: keep, confirm with a real image that has a wrapped log. Cost: if Windows never wraps,
none; if it does and we refused, such an image would be corrupt to us.

**14. Step 7 "not greater" versus "less than".** 2.3.3 step 7 reads "less than"; the scan stops when the new tail is
`<=` the old (`src/log.rs:22-24,841-842`, `docs/sources.md:204`). Options: `<=` (default, terminates);
literal `<`. Recommended: keep. Cost: literal `<` can loop on a sequence that fills the ring; `<=` could stop one
step early only if the spec meant to continue on equality, which no read of it supports.

**15. 64 TB read as 64 times 2^40 bytes (R9).** (`src/meta.rs:47-49`, `docs/sources.md:119`.) Options: 2^40
(default); 10^12. Recommended: keep. Cost: a size between 64 * 10^12 and 64 * 2^40 is accepted or refused wrongly
(about 10 percent of range, only at the very top).

**16. `parent_linkage2` accepted.** The PDF text says it "can't be present" (sic); Appendix A note 12 implies it can
(`src/parent.rs:236-238`, `docs/sources.md:120`). Options: accept as an alternative match (default); refuse a
locator that has it. Recommended: keep. Cost: refusing would reject images mid-merge; accepting is only wrong if
the spec truly forbids it, which is not how Appendix A note 12 reads.

**17. Locator path content not validated.** The `\\?\` and "volume_path MUST NOT contain other forms" rules are not
enforced, to stay lenient on real images (`src/parent.rs:14-16`, `docs/sources.md:228`). Options: lenient (default);
enforce. Recommended: keep (the library never opens a path; the caller does). Cost: a malformed path is passed on to
the opener unflagged.

**18. Reserved fields: strict in some places, ignored in others.** BAT reserved bits and metadata reserved fields
refused when non-zero; File Parameters reserved flags and region table `Reserved` ignored (`docs/sources.md:131-133,167`,
`src/bat.rs:181`). Options: keep the mix (follows the "MUST be 0 and ignored" wording); make all strict; make all
lenient. Recommended: keep. Cost: a future-format flag is accepted in some places and refused in others.

**19. Fresh-image log.** `needed()` is a non-zero `LogGuid` with a non-zero `LogLength`; it cannot tell an empty
initialised ring from a populated one, so a populated ring with no valid sequence is `Corrupt`
(`src/log.rs:95`, `docs/sources.md:208-209`). Whether that is right for a newly created image needs a real image,
so a fresh image settles it: run `vhdkit-cli inspect` on one. Partly settled: the nine images made by Hyper-V
`New-VHD` on 2026-12-04 carry a zero `LogGuid`, so `needed()` is false for them and none was reported corrupt
(`docs/sources.md`, "Windows-written images"); a fresh image from a tool that writes a non-zero `LogGuid` over an empty
ring has not been seen. Cost: such an image could be reported corrupt.

**19a. Child larger than its parent (default; you may reverse it).** 2.6.2.4 requires only an equal logical sector
size, not equal virtual sizes. The part of a parent run that lies beyond the parent's virtual size reads as zeros, and
`plan_read` reports it as a `Zero` extent (`src/disk.rs`, `next_piece`; `tests/diff.rs`). What Windows does is
unverified. Options: zeros (default); refuse at open when the child is larger; fail the read. Recommended: keep.
Cost: if Windows refuses such a chain, we read an image it would not open.

## D. Process and publishing

**20. `publish = false` / crates.io. DECIDED 2026-12-05: publish.** `publish = false` was removed from `vhdkit` and
`vhdkit-cli`; `vhdkit` and `vhdkit-cli` 0.1.0 (2026-12-05) and 0.1.1 (2026-12-14) are on crates.io, and
`vhdkit-allocprobe` is never published (`docs/publishing.md`). Original text: name `vhdkit` was free on 2026-12-03
(D1; trademarks not checked). Options: stay private (default); publish later. Recommended: stay private until item 1 is
closed and a real image is tested (both were done before the decision). Cost of publishing early: an API and GUID text
format that may change are then frozen under semver.

**21. Patents (D7).** Whether a Microsoft promise covers [MS-VHDX] was not checked (`ROADMAP.md` D7), and no record says
it was checked before the crates were published. Options: check before publishing; ignore. Recommended: check before
item 20. Cost: only relevant if published, which it now is.

**22. Merge or push the `vhdkit-cli` branch. CLOSED: merged (pull request #1, commit `fe9af9c`).** Original text:
`vhdkit-cli` was about 38 commits ahead of `main` (`main` at d952a7d); the branch was
pushed to origin on 2026-12-03, `main` was not touched. Options: merge into `main` locally; push both; keep as is. Recommended: merge into `main` locally after
you read this page, push when the CI leg in item 23 is decided. Cost: leaving it split means the CLI, the
`inspect` rows and later fixes are on a branch only.

**23. CI Linux CLI leg. CLOSED 2026-12-04: the leg was green and `continue-on-error` was removed (`21e5fc8`).** Original
text: `ubuntu-latest` x `vhdkit-cli` ran with `continue-on-error` because the CLI had never run on Linux
(`.github/workflows/ci.yml`, `docs/ci-proposal.md`). Options: keep it non-blocking until it is green once
(default); make it blocking now; drop Linux for the CLI. Recommended: keep non-blocking, remove the line after the
first green run. Cost: blocking now could fail the whole workflow on a first run nobody has seen.

**24. Other open decisions from the roadmap.** D3 Python bindings: not now, separate crate if ever. D4 hive consumer:
a thin adapter in `winhive`, not here. D5 `std` adapter: a feature-gated `ReadAt` adapter, off by default, versus
examples only (`ROADMAP.md`, D3 to D5). Recommended: as stated there. Cost: low; each can be reversed later.
