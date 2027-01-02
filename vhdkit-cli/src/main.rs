//! `vhdkit-cli inspect | blocks | read | import | child`: a child-process front end of [`vhdkit`] for callers that
//! must not load an image parser in-process (a privileged broker looking at untrusted files).
//!
//! Every input is opened read-only. `inspect` never follows a parent; `blocks`, `read` and `child`
//! follow one only inside a directory the caller names with `--parent-dir`. Nothing uses the
//! network, and the only file ever written is the output of `read`, `import` or `child`, which is a
//! new file. JSON goes to stdout and diagnostics to stderr, neither of them when it is redirected
//! onto an input.
//!
//! Exit codes: 0 ok, 2 `invalid` (any invalid, hostile or truncated structure, and an unsupported
//! version), 3 `limit`, 4 `io` or `usage`. A panic is caught and reported as `invalid` with a fixed
//! message. An internal deadline of [`DEADLINE`] ends the process with `io` (for `read`, `import`
//! and `child` it is the longest time without progress).
//!
//! # GUID text and identity
//!
//! Every GUID is printed lowercase in the 8-4-4-4-12 form, with the first three fields read
//! little-endian from the file: the packet representation of [MS-DTYP] 2.3.4.2. [MS-VHDX] does not
//! state the byte order of its GUIDs (`docs/sources.md` R7), so this order was confirmed against seven
//! real images on 2026-12-03 (`ROADMAP.md`, `vhdx.guid`; `docs/sources.md`). `bytes_read` counts
//! what the library asked of the file, and is never above `--max-bytes`.

mod args;
mod blocks;
mod chain;
mod create;
mod input;
mod inspect_cmd;
mod json;
mod output;
mod read;
mod store;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use vhdkit::Error;

/// The internal deadline: generous, since the work is bounded by the read budget and the caps.
const DEADLINE: Duration = Duration::from_secs(60);

/// Serialises output on stdout between the worker and the deadline thread; `true` once the last
/// line has been written.
static OUTPUT: Mutex<bool> = Mutex::new(false);

/// The partial output file of `read`, `import` or `child`, removed by whoever ends the process before it is published.
static PARTIAL: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Counts the steps of a copy or a creation, so its deadline is one of no progress rather than of total time.
static PROGRESS: AtomicU64 = AtomicU64::new(0);

/// Why the run failed: the JSON kind, the exit code and a short message that never holds file bytes,
/// paths or any other text taken from the image.
struct Failure {
    kind: &'static str,
    code: u8,
    message: String,
}

impl Failure {
    fn new(kind: &'static str, code: u8, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
        }
    }

    fn usage(message: &str) -> Self {
        Self::new("usage", 4, message)
    }

    fn io(message: impl Into<String>) -> Self {
        Self::new("io", 4, message)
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
        Self::new(kind, code, e.to_string())
    }
}

/// Test seam, compiled into debug builds only (never into `--release`): the process-boundary tests
/// set `VHDKIT_CLI_TEST_FAULT` to reach the panic handler and the deadline, which no valid or
/// hostile image can reach.
#[cfg(debug_assertions)]
fn test_fault(point: &str) {
    match std::env::var("VHDKIT_CLI_TEST_FAULT").as_deref() {
        Ok("panic") if point == "start" => panic!("test fault"),
        Ok("stall") if point == "start" => stall(),
        Ok("stall-mid") if point == "mid" => stall(),
        Ok("panic-mid") if point == "mid" => panic!("test fault"),
        _ => {}
    }
}

#[cfg(debug_assertions)]
fn stall() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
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

/// Remove the partial output, if one exists.
fn discard_partial() {
    let mut partial = PARTIAL.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(p) = partial.take() {
        if std::fs::remove_file(&p).is_err() {
            diagnostic("could not remove the partial output (its name ends in .partial-<pid>)");
        }
    }
}

/// Print the one line and exit; only the first caller ever prints.
fn finish(line: &str, code: u8) -> ! {
    let mut done = OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    let mut code = code;
    if !*done {
        *done = true;
        let mut out = std::io::stdout().lock();
        let written = out
            .write_all(line.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .and_then(|()| out.flush());
        // A success that nobody could read is not one: the caller must not trust it.
        if written.is_err() && code == 0 {
            diagnostic("cannot write the output");
            code = 4;
        }
    }
    std::process::exit(i32::from(code));
}

/// One short line on stderr. A closed or broken stderr must not stop the JSON on stdout, which
/// `eprintln!` would (it panics when the write fails).
fn diagnostic(message: &str) {
    to_stderr(format_args!("vhdkit-cli: {message}"));
}

/// The only way to stderr: nothing is written to it when it is an input file.
fn to_stderr(line: std::fmt::Arguments<'_>) {
    if !output::STDERR_IS_INPUT.load(Ordering::Relaxed) {
        let _ = writeln!(std::io::stderr(), "{line}");
    }
}

/// Where the JSON error line of a failure goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Report {
    /// stdout: the normal contract.
    Stdout,
    /// stderr only: stdout carries the bytes of `read --output -`.
    Stderr,
}

/// End the process for a failure.
fn fail(f: &Failure, report: Report) -> ! {
    discard_partial();
    diagnostic(&f.message);
    let report = if output::STDOUT_IS_INPUT.load(Ordering::Relaxed) {
        Report::Stderr
    } else {
        report
    };
    match report {
        Report::Stdout => finish(&json::failure(f), f.code),
        Report::Stderr => {
            to_stderr(format_args!("{}", json::failure(f)));
            std::process::exit(i32::from(f.code));
        }
    }
}

/// The deadline thread. `inspect` and `blocks` have a total deadline; `read`, `import` and `child`,
/// whose size the caller chooses, end only after a whole deadline without progress.
fn watchdog(command: &str, report: Report) {
    let stall_only = matches!(command, "read" | "import" | "child");
    let streaming = command == "blocks";
    std::thread::spawn(move || {
        loop {
            let before = PROGRESS.load(Ordering::Relaxed);
            std::thread::sleep(deadline());
            if !(stall_only && PROGRESS.load(Ordering::Relaxed) != before) {
                break;
            }
        }
        let f = Failure::io("internal deadline exceeded");
        if streaming {
            // The worker may be blocked inside a write holding the lock (a consumer that stopped
            // reading): never wait for it.
            if let Ok(_lock) = OUTPUT.try_lock() {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{}", json::failure(&f));
                let _ = out.flush();
            }
            diagnostic(&f.message);
            std::process::exit(i32::from(f.code));
        }
        fail(&f, report);
    });
}

fn run(args: &[String]) -> Result<Option<String>, Failure> {
    output::check_arguments(args)?;
    #[cfg(debug_assertions)]
    test_fault("start");
    match args.first().map(String::as_str) {
        Some("inspect") => inspect_cmd::run(&args[1..]).map(Some),
        Some("blocks") => blocks::run(&args[1..]).map(|()| None),
        Some("read") => read::run(&args[1..]),
        Some("import") => create::run_import(&args[1..]).map(Some),
        Some("child") => create::run_child(&args[1..]).map(Some),
        _ => Err(Failure::usage(
            "usage: vhdkit-cli inspect [--max-bytes N] [--max-entries N] <path> | blocks \
             [--max-runs N] [--parent-dir DIR] <path> | read --offset N --length N --output FILE \
             [--force] [--max-length N] [--parent-dir DIR] <path> | import --output FILE \
             [--block-size N] [--logical-sector-size N] [--physical-sector-size N] [--fixed] \
             [--force] <raw> | child --output FILE [--block-size N] [--force] [--parent-dir DIR] \
             <parent>",
        )),
    }
}

fn main() -> ExitCode {
    // No panic message on stdout, and a short one on stderr.
    std::panic::set_hook(Box::new(|_| diagnostic("internal error")));
    // `args()` would panic on a non-Unicode argument, outside the handler below; report it instead.
    let raw: Vec<_> = std::env::args_os().skip(1).collect();
    let Ok(args) = raw
        .iter()
        .map(|a| a.clone().into_string())
        .collect::<Result<Vec<String>, _>>()
    else {
        if let Err(f) = output::check_arguments(&raw) {
            fail(&f, Report::Stdout);
        }
        fail(
            &Failure::usage("an argument is not valid Unicode"),
            Report::Stdout,
        )
    };
    let command = args.first().map_or("", String::as_str);
    let report = if command == "read" && read::wants_stdout(&args[1..]) {
        Report::Stderr
    } else {
        Report::Stdout
    };
    watchdog(command, report);
    match std::panic::catch_unwind(|| run(&args)) {
        Ok(Ok(Some(line))) => finish(&line, 0),
        // The command has written everything itself.
        Ok(Ok(None)) => std::process::exit(0),
        Ok(Err(f)) => fail(&f, report),
        Err(_) => {
            discard_partial();
            let f = Failure::new("invalid", 2, "internal error");
            match report {
                Report::Stdout => finish(&json::failure(&f), f.code),
                Report::Stderr => fail(&f, report),
            }
        }
    }
}
