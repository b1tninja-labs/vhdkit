//! `vhdkit-cli inspect [--max-bytes N] [--max-entries N] <path>`
//!
//! A child-process front end of [`vhdkit::inspect`] for callers that must not load an image parser
//! in-process (a privileged broker inspecting untrusted files). It opens the file read-only, never
//! follows a parent, opens no other file and uses no network, and prints exactly one line of JSON
//! on stdout; diagnostics go to stderr only.
//!
//! Success is exit 0 with `{"ok":true,...}`. Failure is `{"ok":false,"error":{"kind":...,"message":...}}`
//! with exit 2 for `invalid` (any invalid, hostile or truncated structure, and an unsupported
//! version), 3 for `limit` and 4 for `io` or `usage`. A panic is caught and reported as `invalid`
//! with a fixed message. An internal deadline of [`DEADLINE`] ends the process with `io` if the
//! work somehow outlasts it.
//!
//! # GUID text and identity
//!
//! Every GUID is printed lowercase in the 8-4-4-4-12 form, with the first three fields read
//! little-endian from the file: the packet representation of [MS-DTYP] 2.3.4.2. [MS-VHDX] does not
//! state the byte order of its GUIDs (`docs/sources.md` R7), so this order was confirmed against seven real images on 2026-12-03
//! (`ROADMAP.md`, `vhdx.guid`; `docs/sources.md`). `bytes_read` counts what the
//! library asked of the file, and is never above `--max-bytes`.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

use vhdkit::inspect::{DiskType, Inspection, Limits, inspect};
use vhdkit::{ByteSource, Error, Guid};

/// The internal deadline: generous, since the work is bounded by the read budget.
const DEADLINE: Duration = Duration::from_secs(60);

/// Serialises the single line of output between the worker and the deadline thread.
static OUTPUT: Mutex<bool> = Mutex::new(false);

/// A file opened read-only, read by position. Nothing here writes, seeks a shared cursor or opens
/// another file.
struct FileSource {
    file: File,
    len: u64,
}

#[cfg(not(any(windows, unix)))]
compile_error!(
    "vhdkit-cli reads by position and supports only Windows (seek_read) and Unix (read_at) targets"
);

impl FileSource {
    fn open(path: &str) -> std::io::Result<Self> {
        // Look before opening: `metadata` follows symlinks and does not open the path, so a FIFO or
        // a device node is refused here instead of blocking in `open` on Unix. A race remains (the
        // path may be swapped for a FIFO between this check and the open); without a dependency or
        // `unsafe` the file cannot be opened with `O_NONBLOCK`, and the internal deadline is the
        // backstop for that window. The check on the opened handle below stays.
        if !std::fs::metadata(path)?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE: never block a running host.
            options.share_mode(7);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(Self {
            file,
            len: meta.len(),
        })
    }

    fn read_some(&self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        #[cfg(windows)]
        {
            std::os::windows::fs::FileExt::seek_read(&self.file, buf, offset)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::FileExt::read_at(&self.file, buf, offset)
        }
    }
}

impl ByteSource for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(Error::Truncated)?;
        if end > self.len {
            return Err(Error::Truncated);
        }
        let mut done = 0usize;
        while done < buf.len() {
            match self.read_some(&mut buf[done..], offset + done as u64) {
                Ok(0) => return Err(Error::Truncated),
                Ok(n) => done += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(Error::Source),
            }
        }
        Ok(())
    }
}

/// Why the run failed: the JSON kind, the exit code and a short message that never holds file bytes.
struct Failure {
    kind: &'static str,
    code: u8,
    message: String,
}

impl Failure {
    fn usage(message: &str) -> Self {
        Self {
            kind: "usage",
            code: 4,
            message: message.to_owned(),
        }
    }
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        let (kind, code) = match e {
            Error::Limit(_) => ("limit", 3),
            Error::Source => ("io", 4),
            _ => ("invalid", 2),
        };
        // `Display` of the library error names a structure, never file contents.
        Self {
            kind,
            code,
            message: e.to_string(),
        }
    }
}

struct Args {
    limits: Limits,
    path: String,
}

fn parse_args(args: &[String]) -> Result<Args, Failure> {
    let mut it = args.iter();
    if it.next().map(String::as_str) != Some("inspect") {
        return Err(Failure::usage(
            "usage: vhdkit-cli inspect [--max-bytes N] [--max-entries N] <path>",
        ));
    }
    let mut limits = Limits::default();
    let (mut seen_bytes, mut seen_entries) = (false, false);
    let mut path: Option<String> = None;
    while let Some(arg) = it.next() {
        match arg.as_str() {
            flag @ ("--max-bytes" | "--max-entries") => {
                let seen = if flag == "--max-bytes" {
                    &mut seen_bytes
                } else {
                    &mut seen_entries
                };
                if *seen {
                    return Err(Failure::usage("repeated option"));
                }
                *seen = true;
                let value: u64 = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| Failure::usage("option needs a number"))?;
                if flag == "--max-bytes" {
                    limits.max_bytes_read = value;
                } else {
                    limits.max_entries_scanned = value;
                }
            }
            "--" => {
                let rest: Vec<&String> = it.by_ref().collect();
                if path.is_some() || rest.len() != 1 {
                    return Err(Failure::usage("exactly one path expected"));
                }
                path = Some(rest[0].clone());
            }
            other if other.starts_with("--") => return Err(Failure::usage("unknown option")),
            other => {
                if path.is_some() {
                    return Err(Failure::usage("exactly one path expected"));
                }
                path = Some(other.to_owned());
            }
        }
    }
    let path = path.ok_or_else(|| Failure::usage("a path is required"))?;
    Ok(Args { limits, path })
}

/// Escape a string as a JSON string literal.
fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn guid_text(g: &Guid) -> String {
    g.to_string().to_ascii_lowercase()
}

fn json_guid(out: &mut String, g: Option<&Guid>) {
    match g {
        Some(g) => {
            let _ = write!(out, "\"{}\"", guid_text(g));
        }
        None => out.push_str("null"),
    }
}

/// The success line.
fn render(r: &Inspection) -> String {
    let disk_type = match r.disk_type {
        DiskType::Fixed => "fixed",
        DiskType::Dynamic => "dynamic",
        DiskType::Differencing => "differencing",
        DiskType::Undetermined => "undetermined",
    };
    let mut o = String::new();
    let _ = write!(
        o,
        "{{\"ok\":true,\"disk_type\":\"{disk_type}\",\"virtual_size\":{},\"block_size\":{},\
         \"logical_sector_size\":{},\"physical_sector_size\":{},",
        r.virtual_size, r.block_size, r.logical_sector_size, r.physical_sector_size
    );
    o.push_str("\"virtual_disk_id\":");
    json_guid(&mut o, Some(&r.virtual_disk_id));
    o.push_str(",\"data_write_guid\":");
    json_guid(&mut o, Some(&r.data_write_guid));
    o.push_str(",\"file_write_guid\":");
    json_guid(&mut o, Some(&r.file_write_guid));
    let _ = write!(o, ",\"log_pending\":{},\"parent_paths\":[", r.log_pending);
    if let Some(p) = &r.parent {
        for (i, c) in p.vhdx.candidates().enumerate() {
            if i > 0 {
                o.push(',');
            }
            json_str(&mut o, c.path);
        }
    }
    o.push_str("],\"parent_entries\":[");
    if let Some(p) = &r.parent {
        for (i, e) in p.entries.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("{\"key\":");
            json_str(&mut o, &e.key);
            o.push_str(",\"value\":");
            json_str(&mut o, &e.value);
            o.push('}');
        }
    }
    o.push_str("],\"parent_linkage\":");
    json_guid(&mut o, r.parent.as_ref().map(|p| &p.vhdx.linkage));
    o.push_str(",\"parent_linkage2\":");
    json_guid(
        &mut o,
        r.parent.as_ref().and_then(|p| p.vhdx.linkage2.as_ref()),
    );
    let _ = write!(o, ",\"bytes_read\":{}}}", r.bytes_read);
    o
}

fn render_failure(f: &Failure) -> String {
    let mut o = String::from("{\"ok\":false,\"error\":{\"kind\":\"");
    o.push_str(f.kind);
    o.push_str("\",\"message\":");
    json_str(&mut o, &f.message);
    o.push_str("}}");
    o
}

/// Test seam, compiled into debug builds only (never into `--release`): the process-boundary tests
/// set `VHDKIT_CLI_TEST_FAULT` to `panic` or `stall` to reach the panic handler and the deadline,
/// which no valid or hostile image can reach.
#[cfg(debug_assertions)]
fn test_fault() {
    match std::env::var("VHDKIT_CLI_TEST_FAULT").as_deref() {
        Ok("panic") => panic!("test fault"),
        Ok("stall") => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        _ => {}
    }
}

/// The deadline: [`DEADLINE`], or in a debug build the milliseconds of `VHDKIT_CLI_TEST_DEADLINE_MS`.
fn deadline() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("VHDKIT_CLI_TEST_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    DEADLINE
}

fn run(args: &[String]) -> Result<String, Failure> {
    #[cfg(debug_assertions)]
    test_fault();
    let args = parse_args(args)?;
    let source = FileSource::open(&args.path).map_err(|e| Failure {
        kind: "io",
        code: 4,
        // The kind of the OS error, never the path or the contents.
        message: format!("cannot open the file: {}", e.kind()),
    })?;
    let result = inspect(&source, args.limits)?;
    Ok(render(&result))
}

/// Print the one line and exit; only the first caller ever prints.
fn finish(line: &str, code: u8) -> ! {
    let mut done = OUTPUT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !*done {
        *done = true;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
    std::process::exit(i32::from(code));
}

/// One short line on stderr. A closed or broken stderr must not stop the JSON on stdout, which
/// `eprintln!` would (it panics when the write fails).
fn diagnostic(message: &str) {
    let _ = writeln!(std::io::stderr(), "vhdkit-cli: {message}");
}

fn main() -> ExitCode {
    // No panic message on stdout, and a short one on stderr.
    std::panic::set_hook(Box::new(|_| diagnostic("internal error")));
    // `args()` would panic on a non-Unicode argument, outside the handler below; report it instead.
    let Ok(args) = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect::<Result<Vec<String>, _>>()
    else {
        let f = Failure::usage("an argument is not valid Unicode");
        diagnostic(&f.message);
        finish(&render_failure(&f), f.code)
    };
    std::thread::spawn(|| {
        std::thread::sleep(deadline());
        let f = Failure {
            kind: "io",
            code: 4,
            message: "internal deadline exceeded".to_owned(),
        };
        finish(&render_failure(&f), f.code);
    });
    match std::panic::catch_unwind(|| run(&args)) {
        Ok(Ok(line)) => finish(&line, 0),
        Ok(Err(f)) => {
            diagnostic(&f.message);
            finish(&render_failure(&f), f.code)
        }
        Err(_) => {
            let f = Failure {
                kind: "invalid",
                code: 2,
                message: "internal error".to_owned(),
            };
            finish(&render_failure(&f), f.code)
        }
    }
}
