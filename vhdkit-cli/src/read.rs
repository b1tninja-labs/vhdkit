//! `read`: copy a range of the virtual disk to a file or to standard output, in bounded memory.

use std::sync::atomic::Ordering;

use vhdkit::disk::Extent;

use crate::output::{Existing, Sink};
use crate::{Failure, PROGRESS, args, chain};

/// The default cap on `--length`.
const DEFAULT_MAX_LENGTH: u64 = 1 << 30;

/// The buffer, and so the memory the copy needs.
const CHUNK: usize = 1 << 20;

/// Whether the arguments send the bytes to standard output, so that nothing else may go there.
pub fn wants_stdout(args: &[String]) -> bool {
    args.windows(2).any(|w| w[0] == "--output" && w[1] == "-")
}

/// Copy, and return the success line unless the bytes went to standard output.
pub fn run(args: &[String]) -> Result<Option<String>, Failure> {
    let parsed = args::parse(
        args,
        &["--offset", "--length", "--max-length"],
        &["--output", "--parent-dir"],
        &["--force"],
    )?;
    let (Some(offset), Some(length), Some(output)) = (
        parsed.number("--offset")?,
        parsed.number("--length")?,
        parsed.value("--output"),
    ) else {
        return Err(Failure::usage("read needs --offset, --length and --output"));
    };
    if length > parsed.number("--max-length")?.unwrap_or(DEFAULT_MAX_LENGTH) {
        return Err(Failure::new(
            "limit",
            3,
            "length over the limit; raise it with --max-length",
        ));
    }
    let opened = chain::open(&parsed.path, parsed.value("--parent-dir"))?;
    let image = &opened.image;
    if offset
        .checked_add(length)
        .is_none_or(|end| end > image.virtual_size())
    {
        return Err(Failure::usage(
            "the range passes the end of the virtual disk",
        ));
    }
    // Without the parent, find out before anything is written whether the range needs it.
    if image.has_parent() && image.parent().is_none() {
        for extent in image.plan_read(offset, length)? {
            PROGRESS.fetch_add(1, Ordering::Relaxed);
            if matches!(extent?, Extent::Parent { .. }) {
                return Err(Failure::usage(
                    "the range needs the parent image; pass --parent-dir",
                ));
            }
        }
    }
    // A parent that was never opened may be the existing output.
    let chain_open = !image.has_parent() || image.parent().is_some();
    let existing = Existing {
        inputs: &opened.inputs,
        keep_vhdx: (!chain_open).then_some(
            "the output is a VHDX file that may be a parent of this image; remove it first",
        ),
    };
    let mut sink = Sink::create(output, parsed.switch("--force"), &existing)?;
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    while done < length {
        let n = usize::try_from(length - done).map_or(CHUNK, |left| left.min(CHUNK));
        image.read_at(offset + done, &mut buf[..n])?;
        sink.write(&buf[..n])?;
        done += n as u64;
        PROGRESS.fetch_add(1, Ordering::Relaxed);
        #[cfg(debug_assertions)]
        crate::test_fault("mid");
    }
    sink.publish()?;
    Ok((output != "-").then(|| format!("{{\"ok\":true,\"offset\":{offset},\"length\":{length}}}")))
}
