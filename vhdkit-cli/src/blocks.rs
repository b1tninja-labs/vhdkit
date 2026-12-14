//! `blocks`: the allocation map of the virtual disk, one JSON line per run.

use std::io::Write as _;
use std::ops::ControlFlow;
use std::sync::PoisonError;

use vhdkit::disk::{Extent, Image};

use crate::input::FileSource;
use crate::{Failure, OUTPUT, args, chain};

/// The default cap on the runs reported.
const DEFAULT_MAX_RUNS: u64 = 65_536;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zero,
    /// Stored in the file that many steps up the chain, 0 being the image itself.
    File(usize),
    /// Defined by a parent that was not opened.
    Parent,
}

fn line(text: &str) -> Result<(), Failure> {
    let _lock = OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush())
        .map_err(|e| Failure::io(format!("cannot write the output: {}", e.kind())))
}

/// Joins adjacent runs of one kind and writes them, up to a cap.
struct Runs {
    pending: Option<(Kind, u64, u64)>,
    written: u64,
    covered: u64,
    max: u64,
    truncated: bool,
}

impl Runs {
    fn flush(&mut self) -> Result<(), Failure> {
        let Some((kind, offset, length)) = self.pending.take() else {
            return Ok(());
        };
        if self.written >= self.max {
            self.truncated = true;
            return Ok(());
        }
        let (name, depth) = match kind {
            Kind::Zero => ("zero", None),
            Kind::File(d) => ("file", Some(d)),
            Kind::Parent => ("parent", None),
        };
        let depth = depth.map_or(String::new(), |d| format!(",\"depth\":{d}"));
        line(&format!(
            "{{\"type\":\"{name}\",\"offset\":{offset},\"length\":{length}{depth}}}"
        ))?;
        self.written += 1;
        self.covered += length;
        Ok(())
    }

    fn push(&mut self, kind: Kind, offset: u64, length: u64) -> Result<ControlFlow<()>, Failure> {
        match &mut self.pending {
            Some((k, _, len)) if *k == kind => *len += length,
            _ => {
                self.flush()?;
                if self.truncated || self.max == 0 {
                    self.truncated = true;
                    return Ok(ControlFlow::Break(()));
                }
                self.pending = Some((kind, offset, length));
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

/// Walk `length` bytes at `offset` of `image`, going into an opened parent for its parent runs. The
/// recursion is as deep as the chain, which the library caps.
fn walk(
    image: &Image<FileSource>,
    depth: usize,
    offset: u64,
    length: u64,
    runs: &mut Runs,
) -> Result<ControlFlow<()>, Failure> {
    let mut at = offset;
    for extent in image.plan_read(offset, length)? {
        let extent = extent?;
        let len = extent.len();
        let flow = match (extent, image.parent()) {
            (Extent::Zero { .. }, _) => runs.push(Kind::Zero, at, len)?,
            (Extent::File { .. }, _) => runs.push(Kind::File(depth), at, len)?,
            (Extent::Parent { .. }, Some(parent)) => walk(parent, depth + 1, at, len, runs)?,
            (Extent::Parent { .. }, None) => runs.push(Kind::Parent, at, len)?,
        };
        if flow.is_break() {
            return Ok(flow);
        }
        at += len;
    }
    Ok(ControlFlow::Continue(()))
}

pub fn run(args: &[String]) -> Result<(), Failure> {
    let parsed = args::parse(args, &["--max-runs"], &["--parent-dir"], &[])?;
    let max = parsed.number("--max-runs")?.unwrap_or(DEFAULT_MAX_RUNS);
    let opened = chain::open(&parsed.path, parsed.value("--parent-dir"))?;
    let image = &opened.image;
    line(&format!(
        "{{\"ok\":true,\"type\":\"disk\",\"virtual_size\":{},\"block_size\":{},\
         \"logical_sector_size\":{},\"differencing\":{},\"parents_opened\":{}}}",
        image.virtual_size(),
        image.block_size(),
        image.logical_sector_size(),
        image.has_parent(),
        opened.inputs.paths.len() - 1,
    ))?;
    let mut runs = Runs {
        pending: None,
        written: 0,
        covered: 0,
        max,
        truncated: false,
    };
    if walk(image, 0, 0, image.virtual_size(), &mut runs)?.is_continue() {
        runs.flush()?;
    }
    line(&format!(
        "{{\"type\":\"end\",\"runs\":{},\"covered\":{},\"truncated\":{}}}",
        runs.written, runs.covered, runs.truncated
    ))
}
