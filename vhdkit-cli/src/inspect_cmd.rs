//! `inspect`: the bounded report of [`vhdkit::inspect`], one line of JSON.

use std::fmt::Write as _;
use std::path::Path;

use vhdkit::Guid;
use vhdkit::inspect::{DiskType, Inspection, Limits, inspect};

use crate::input::FileSource;
use crate::{Failure, args, json};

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
            json::string(&mut o, c.path);
        }
    }
    o.push_str("],\"parent_entries\":[");
    if let Some(p) = &r.parent {
        for (i, e) in p.entries.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("{\"key\":");
            json::string(&mut o, &e.key);
            o.push_str(",\"value\":");
            json::string(&mut o, &e.value);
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

pub fn run(args: &[String]) -> Result<String, Failure> {
    let parsed = args::parse(args, &["--max-bytes", "--max-entries"], &[], &[])?;
    let mut limits = Limits::default();
    if let Some(n) = parsed.number("--max-bytes")? {
        limits.max_bytes_read = n;
    }
    if let Some(n) = parsed.number("--max-entries")? {
        limits.max_entries_scanned = n;
    }
    // The kind of the OS error, never the path or the contents.
    let source = FileSource::open(Path::new(&parsed.path))
        .map_err(|e| Failure::io(format!("cannot open the file: {}", e.kind())))?;
    let result = inspect(&source, limits)?;
    Ok(render(&result))
}
