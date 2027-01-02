# vhdkit-cli

`vhdkit-cli` is the command-line binary of the `vhdkit` package, behind its `cli` feature (off by default):

    cargo install vhdkit --features cli

That works from the first release after 0.2.0; from a checkout, `cargo install --path . --features cli`. Until 0.2.0 it
was a separate package, `vhdkit-cli`: its 0.1.0, 0.1.1 and 0.2.0 stay on crates.io and get no further releases.

A child-process front end of `vhdkit::inspect` for a caller that must not load an image parser in its own process (a
privileged broker looking at an untrusted file). `inspect` makes one bounded, read-only inspection of one VHDX file and
prints one line of JSON; `blocks` prints the allocation map of the virtual disk; `read` extracts bytes of the virtual
disk; `import` makes a new VHDX image from a raw disk file and `child` an empty differencing child of a parent (both
since 0.2.0). Inputs are only ever opened read-only. It is a separate binary target, so the `vhdkit` library
keeps `unsafe` forbidden, does no I/O and has no dependencies.

## Contract

The commands are `inspect`, `blocks`, `read`, `import` and `child`. This section, up to "`blocks`", is about `inspect`;
the exit codes, the error line and the option rules hold for all five.

    vhdkit-cli inspect [--max-bytes N] [--max-entries N] <path>

- `--max-bytes N`: the most bytes read from the file in total (default 8 MiB). More is a `limit` error.
- `--max-entries N`: the most payload block entries scanned to classify the disk type (default 4096). The scan stopping
  early gives `"disk_type":"undetermined"`, not an error.
- Each option may appear once and takes a decimal number. `--` ends the options. Exactly one path is required.
- A value option (`--output`, `--parent-dir`) never takes a value that starts with `--` (it is a forgotten value, a
  usage error); write such a name as `./--name`. A `--output` ending in a
  separator or in a `.` component names a directory and is refused.
- If the one line on stdout cannot be written (a closed pipe), the run exits 4 even though the work succeeded.
- stdout is exactly one line: a JSON object followed by a newline. Diagnostics go to stderr only, and never hold file
  bytes or the path.
- The file is opened read-only, with share mode read, write and delete on Windows (it never blocks a running host), and
  by positioned reads. It is never written, no parent is followed, no other file is opened and there is no network.
  A path that is not a regular file is an `io` error.
- On Windows a path in a device namespace (`\\.\`, `\\?\GLOBALROOT`, `\??\`, a `pipe` share, `NUL`, `CON` and so on,
  also as the target of a link) is refused **before any call opens it**: opening a named pipe, even to read its
  metadata, connects to the pipe server, which may then impersonate the caller.
- A panic is caught and reported as `invalid` with the message `internal error` (stderr says `vhdkit-cli: internal
  error`). An internal 60 second deadline ends the process with an `io` error, `internal deadline exceeded`, if the
  work somehow outlasts it; the work is bounded by `--max-bytes`, so this is a backstop.

### Redirection onto an input

Every command refuses, with a `usage` error, a stdout or stderr redirected onto an input (`>>`, `1<>`, `2>>`), by
any name including a hard link: the image or raw file, anything else the command line names, and each parent that is opened. Nothing
is written to the stream that is the input, so with stdout on it the error line goes to stderr, and with both
(`>> image 2>&1`) only the exit code (4) reports it. The limits:

- A parent that is not opened (no `--parent-dir`, or the run failed before reaching it) is not recognised.
- `>` onto the image truncates it in the shell before this program starts and cannot be prevented.
- A shell that writes the file itself (PowerShell's `>>`) gives this program a pipe, which cannot be checked.
- Unix compares device and inode. Windows has no file identity in safe std: a file counts as the input when its
  creation time equals the input's and the input cannot be opened sharing no writing. Inputs are examined by path, so one
  that cannot be opened for reading is still recognised. The command word itself is not taken as a path.

### Exit codes

| Code | `error.kind` | Meaning |
|---|---|---|
| 0 | none (`"ok":true`) | done |
| 2 | `invalid` | any invalid, hostile, corrupt or truncated structure, an unsupported version or unknown required item, and a caught panic |
| 3 | `limit` | a cap was reached (`--max-bytes`, or a structure count over a limit) |
| 4 | `io` or `usage` | the file could not be opened or read, is not a regular file, the deadline passed, or the command line is wrong |

### Success line

`{"ok":true, ...}` with these fields, in this order:

| Field | Type | Notes |
|---|---|---|
| `ok` | `true` | |
| `disk_type` | string | `fixed`, `dynamic`, `differencing` or `undetermined`. Fixed versus dynamic is not a field of the format: `fixed` is LeaveBlockAllocated set with every scanned payload entry fully present, else `dynamic`; `undetermined` when the scan cap stopped early |
| `virtual_size` | number | bytes |
| `block_size` | number | bytes |
| `logical_sector_size` | number | bytes |
| `physical_sector_size` | number | bytes |
| `virtual_disk_id` | string | GUID text, see below |
| `data_write_guid` | string | GUID text |
| `file_write_guid` | string | GUID text |
| `log_pending` | bool | a log needs replaying. It is reported, never replayed |
| `parent_paths` | array of strings | the candidate paths, in the order [MS-VHDX] 2.6.2.6.3 gives (`relative_path`, `volume_path`, `absolute_win32_path`), whatever order the file holds them; empty when there is no parent |
| `parent_entries` | array of `{"key":string,"value":string}` | every parent locator entry in file order; empty when there is no parent |
| `parent_linkage` | string or `null` | GUID text; `null` when there is no parent |
| `parent_linkage2` | string or `null` | GUID text; `null` when absent |
| `bytes_read` | number | bytes the library asked of the file; never above `--max-bytes` |

Strings are JSON-escaped. C0 and C1 controls, DEL, the line and paragraph separators, bidirectional controls,
zero-width characters, the byte order mark and tag characters are written as `\uxxxx`, so a string from an image can
neither drive a terminal, reorder a line nor split it.

### Error line

    {"ok":false,"error":{"kind":"<invalid|limit|io|usage>","message":"<short text>"}}

The message names a structure or a failure (`truncated image`, `bytes read over the limit`, `a path is required`,
`cannot open the file: <OS error kind>`), never file contents.

### `blocks`

    vhdkit-cli blocks [--max-runs N] [--parent-dir DIR] <path>

JSON lines on stdout, one object a line. The first is the disk, then one per run in virtual disk order, then `end`:

    {"ok":true,"type":"disk","virtual_size":8388608,"block_size":1048576,"logical_sector_size":512,"differencing":false,"parents_opened":0}
    {"type":"file","offset":0,"length":2097152,"depth":0}
    {"type":"zero","offset":2097152,"length":6291456}
    {"type":"end","runs":2,"covered":8388608,"truncated":false}

- `zero`: reads as zeros. `file`: stored in the image `depth` steps up the chain (0 is `<path>` itself). `parent`: a
  differencing image defers to a parent that was not opened (no `--parent-dir`).
- Adjacent runs of one kind (and one depth) are merged, so a run says nothing about where its bytes sit in the file.
- At most `--max-runs` runs (default 65536) are written. If there are more, `truncated` is `true` and `covered` says
  how many bytes from offset 0 the written runs account for.
- **The map is complete only if the last line is `"type":"end"`.** A failure part way ends the output with the error
  line instead; the exit code says which.
- The 60 second deadline is for the whole run.

### `read`

    vhdkit-cli read --offset N --length N --output FILE|- [--force] [--max-length N] [--parent-dir DIR] <path>

Copies `length` bytes at virtual `offset` in 1 MiB pieces. Offsets and lengths are decimal byte counts and need no
alignment. On success with a file, stdout is `{"ok":true,"offset":N,"length":N}`. With `--output -`, stdout holds
**only the bytes of the disk**; the error line goes to stderr, and a failure part way leaves a short stream, so check
the exit code. A terminal is refused as stdout.

- `--max-length N`: the cap on `--length`, default 1 GiB; a longer request is a `limit` error before anything is opened.
- The output is written as `FILE.partial-<pid>` beside `FILE` and renamed when complete. A failure, a panic or the
  deadline removes the partial file; a killed process leaves it, under that name, never as `FILE`. On Unix it is
  created with mode 0600.
- An existing `FILE` is refused without `--force`, and is replaced, never written into. A directory, link, device or
  pipe is refused even with `--force`, as are (Windows) a `:` in the name (a stream of another file) and a trailing dot
  or space.
- The output may not be the image or an opened parent, whatever it is called. Unix compares device and inode. Windows
  has no file identity in safe std, so the existing output is opened sharing nothing, which fails for any file this run
  (or any other process) holds open. For a redirected stdout or stderr, see "Redirection onto an input".
- For a differencing image read without `--parent-dir`, a range that needs the parent is refused before any output
  exists, and `--force` never replaces a VHDX file (it might be a parent this run never looked for).
- The deadline is 60 seconds **without progress**, not in total.
- An image whose log needs replaying is refused (`unsupported log replay required`), by `blocks` too.
- An image that is being written while it is read (a running machine) can give an inconsistent copy. Nothing detects it.

### `import`

    vhdkit-cli import --output FILE [--block-size N] [--logical-sector-size N] [--physical-sector-size N]
                      [--fixed] [--force] <raw>

Makes a new VHDX image whose virtual disk holds the bytes of the file `<raw>`; the virtual size is its length, which
must be a positive multiple of the logical sector size and at most 64 TiB (else `invalid`). Nothing is padded.

- `--block-size N`: a power of two from 1048576 to 268435456 bytes, default 33554432 (32 MiB).
- `--logical-sector-size`, `--physical-sector-size`: 512 or 4096; default 512 and 4096.
- `--fixed`: every block is allocated. The default is dynamic, where a block that is all zeros is not allocated.
- The success line is
  `{"ok":true,"virtual_size":N,"block_size":N,"virtual_disk_id":"...","data_write_guid":"...","file_write_guid":"..."}`.
- A raw file that is written while it is read gives an inconsistent copy. Nothing detects it.

### `child`

    vhdkit-cli child --output FILE [--block-size N] [--parent-dir DIR] [--force] <parent>

Makes an empty differencing child of the VHDX image `<parent>`: it reads as its parent does. **Do not write to the
parent afterwards; that breaks every child of it**, and nothing here can protect it.

- `--block-size N`: as for `import`, default 2097152 (2 MiB). The virtual size, disk ID and sector sizes are the
  parent's.
- A parent that is itself differencing needs `--parent-dir`, with the rules below. A parent or ancestor with a pending
  log is refused, and so is a chain that the child would make longer than 64 files (`limit`).
- The child records where the parent is, with links resolved: `relative_path` from the child's directory, `\`
  separated, and on Windows `absolute_win32_path` with the `\\?\` prefix that the specification requires (files written
  by Windows omit it; whether Windows accepts it here has not been checked). There is no `volume_path`. A parent on
  another drive or share has no relative path. Off Windows only the relative path is recorded, so the child has no
  absolute path. A parent whose file name `--parent-dir` would not accept is refused (`usage`).
- The success line is
  `{"ok":true,"virtual_size":N,"block_size":N,"data_write_guid":"...","file_write_guid":"...","parent_linkage":"..."}`.
  `inspect` shows the recorded paths.

### The output of `import` and `child`

- The new GUIDs are random bytes from the operating system (the `getrandom` crate).
- `--output` must name a file; `-` is refused. The image is written as `FILE.partial-<pid>` beside `FILE`, flushed to
  disk and renamed when complete. A failure, a panic or the deadline removes the partial file; a killed process leaves
  it, under that name, never as `FILE`. On Unix it is created with mode 0600. The directory itself is not synced.
- An existing `FILE` is refused without `--force`. `--force` replaces it, never writing into it, but **never replaces a
  VHDX file**, which may be the parent of an image this run cannot know about: remove it first. The other refusals of
  `read` hold: a directory, link, device or pipe, an input by any name, and (Windows) a `:` or a trailing dot or space.
- The deadline is 60 seconds **without progress**, not in total.

### Parents: `--parent-dir`

Without it no parent is opened. With it, the whole chain is opened, and each parent must be a file **directly inside
DIR** named by the final component of one of the image's parent paths (`relative_path`, `volume_path`,
`absolute_win32_path`, in that order). The rest of the path is ignored, so `..`, absolute and UNC paths are never
followed; a name that is `..`, holds `:` or control characters, or (Windows) ends in a dot or space is not used; a
parent that is a link is refused. The library checks the parent's `data_write_guid` against the linkage and the sector
size, and caps the chain at 64. As the linkage cannot tell members of one Windows-written family apart (see below), DIR
should hold only the parents you mean. A parent not found is an `io` error.

For `blocks`, `read` and `child`, a range outside the virtual disk and a missing option are `usage` errors, and a parent needed
but not allowed is `usage`.

### GUID text

A GUID is printed lowercase in the 8-4-4-4-12 form, with the first three fields read little-endian from the file (the
[MS-DTYP] 2.3.4.2 packet representation). [MS-VHDX] does not state its GUID byte order (`docs/sources.md` R7), so the
text of `virtual_disk_id`, `data_write_guid`, `file_write_guid`, `parent_linkage` and `parent_linkage2` was
confirmed against seven real images on 2026-12-03 (and nine more on 2026-12-04) (`docs/sources.md`, "Real-image check"; `ROADMAP.md`, `vhdx.guid`).

**Do not use `virtual_disk_id` or `data_write_guid` to recognise a file or to detect a loop when walking a chain
yourself.** A differencing child written by Windows (`New-VHD -Differencing`) carries the same `virtual_disk_id` and
`data_write_guid` as its parent (`docs/sources.md`, "Windows-written images"). Use `file_write_guid`, as the library's
own chain walk does, together with a depth cap.

## Example

**Real output.** From a file made by Windows (`New-VHD -Dynamic`, 4096-byte sectors) on 2026-12-04, release build:

    $ vhdkit-cli inspect dyn4k.vhdx
    {"ok":true,"disk_type":"dynamic","virtual_size":67108864,"block_size":33554432,"logical_sector_size":4096,"physical_sector_size":4096,"virtual_disk_id":"a9196367-af28-4ece-ae18-f6b4e1d00143","data_write_guid":"a9196367-af28-4ece-ae18-f6b4e1d00143","file_write_guid":"a4eee666-d82c-4ef0-954a-9d69e5e92cd8","log_pending":false,"parent_paths":[],"parent_entries":[],"parent_linkage":null,"parent_linkage2":null,"bytes_read":205376}
    $ echo $?
    0

A differencing child written by Windows (`New-VHD -Differencing`) gives `"disk_type":"differencing"` and three
`parent_paths`: the relative path (`.\dyn.vhdx`, JSON-escaped as `".\\dyn.vhdx"`), the volume path
(`\\?\Volume{guid}\...`) and the absolute path (`D:\...\dyn.vhdx`), in that order. `parent_entries` lists the five
entries in file order (`parent_linkage`, `absolute_win32_path`, `relative_path`, `volume_path`, `parent_linkage2`), and
`parent_linkage2` is the all-zero GUID, which means "no second linkage". `parent_linkage` equals the parent's
`data_write_guid`.

### What a caller must do with the parent paths

The paths are the writer's text, never opened as written by this tool, and they are untrusted:

- `relative_path` is relative to the **directory of the child file**, not to the caller's working directory; it uses
  `\` separators and may contain `..`. Resolve it against the child's directory and confine the result.
- `absolute_win32_path` is a plain `D:\...` path as Windows writes it (the specification says it begins with `\\?\`;
  Windows does not); `volume_path` names a volume by GUID with no drive letter and only resolves on the machine that
  wrote the file. Do not strip a prefix by length.
- On Unix a path with backslashes is one file name; convert separators deliberately.
- `parent_linkage` is the `data_write_guid` of the whole Windows-written family (a child, its parent and its
  grandparent share it), so it cannot tell a parent from a grandparent. Pin the parent by path and `file_write_guid`,
  and keep a depth cap.

## Build and test

Run from the repository root:

    cargo fmt --check
    cargo clippy --all-targets --features cli -- -D warnings
    cargo test --features cli
    cargo test --features cli,stable-tests    # adds the test that needs a std newer than 1.85

The sources are in `src/bin/vhdkit-cli/`.

`tests/cli.rs` runs the binary as a child process over derived images and checks the contract above, including that the
file is not modified and a truncation and bit-flip sweep through the process boundary. `tests/blocks_read.rs` covers
`blocks` and `read`, `tests/import_child.rs` covers `import` and `child` (and `tests/special_files.rs` the paths that are not regular files): partial outputs, the input-as-output refusals (a parent too), hostile parent names, the run cap,
the deadline, every escaped character class and, on Windows, that no spelling of a named pipe connects to it (it starts
a PowerShell pipe server). Minimum supported Rust version 1.85.

## Platforms

Windows opens with `share_mode(7)` and reads with `seek_read`; Unix reads with `read_at` from `std::os::unix::fs`.
CI (`.github/workflows/ci.yml`) builds and tests the binary on `ubuntu-latest` and `windows-latest` (the release build
too, since the panic and deadline seams exist only in debug builds), and on Rust 1.85. The Linux leg has been a blocking
check since 2026-12-04 (commit `21e5fc8`, which removed `continue-on-error`).
