//! A bounded, read-only inspection of one image (for callers that must vet a file before using it).
//!
//! [`inspect`] reads the file type identifier, the current header, the region table, the metadata
//! and (for a non-differencing image) a bounded run of BAT entries, and reports what they say. It
//! never follows a parent, never replays the log (it only says whether one is pending) and never
//! writes. With a log pending ([`Inspection::log_pending`]) every value read past the headers is
//! the file's before replay: it may be stale, or the inspection may fail on a valid image. 2.3.3
//! requires replay before such reads; use [`Image::open`](crate::disk::Image::open) with replay for
//! values to act on. Every byte it reads goes through a counter that fails with [`Error::Limit`] once
//! [`Limits::max_bytes_read`] would be passed, and every count and length is checked before it sizes
//! an allocation, so a hostile image gives an error and not a hang.
//!
//! Disk type. The specification names the differencing type by the `HasParent` flag (2.6.2.1); it
//! has no field that says "fixed" or "dynamic". `LeaveBlockAllocated` is "intended to be used to
//! create a fixed VHDX file that is fully provisioned" (2.6.2.1) and a fixed file's default block
//! state is fully present (2.5.1.1), yet the state table allows other states in a fixed file too.
//! So [`DiskType::Fixed`] is reported only when `LeaveBlockAllocated` is set **and** every payload
//! block entry was scanned and is fully present; [`DiskType::Dynamic`] when `LeaveBlockAllocated`
//! is clear or some block is not fully present; [`DiskType::Undetermined`] when the flag is set and
//! the scan stopped at its cap with every scanned block fully present. This is a reading of the
//! flags, not a statement of the specification.

use alloc::vec::Vec;
use core::cell::Cell;

use crate::bat::PayloadState;
use crate::disk::read_structure;
use crate::header::{self, FileTypeIdentifier};
use crate::log;
use crate::parent::{Entry, VhdxParent};
use crate::{ByteSource, Error, Guid, MIB};

/// The default cap on the bytes an inspection reads: 8 MiB. The structures it must read total at
/// most about 1.3 MiB (two 64 KB region tables, a 64 KB metadata table, items and a parent locator
/// of at most 1 MB), plus 8 bytes per BAT entry scanned.
pub const DEFAULT_MAX_BYTES_READ: u64 = 8 * MIB;

/// The default cap on the payload block entries scanned to classify the disk type.
pub const DEFAULT_MAX_ENTRIES_SCANNED: u64 = 4096;

/// The caps of an inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes read from the source in total; more is [`Error::Limit`].
    pub max_bytes_read: u64,
    /// The most payload block entries read to classify the disk type.
    pub max_entries_scanned: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes_read: DEFAULT_MAX_BYTES_READ,
            max_entries_scanned: DEFAULT_MAX_ENTRIES_SCANNED,
        }
    }
}

/// The type of the disk; see the module note for how it is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskType {
    /// `LeaveBlockAllocated` set and every payload block fully present.
    Fixed,
    /// `LeaveBlockAllocated` clear, or a block that is not fully present.
    Dynamic,
    /// `HasParent` set (2.6.2.1).
    Differencing,
    /// `LeaveBlockAllocated` set, but the scan cap stopped the check of the blocks.
    Undetermined,
}

/// The parent locator of a differencing image: every entry, and the VHDX fields parsed from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentInfo {
    /// The locator type; always the VHDX type, since any other is refused (2.6.2.6.1).
    pub locator_type: Guid,
    /// Every key and value, in file order.
    pub entries: Vec<Entry>,
    /// The linkage values and the paths in the order 2.6.2.6.3 evaluates them.
    pub vhdx: VhdxParent,
}

/// What an inspection found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inspection {
    /// The disk type.
    pub disk_type: DiskType,
    /// The virtual disk size in bytes.
    pub virtual_size: u64,
    /// The payload block size in bytes.
    pub block_size: u32,
    /// The logical sector size in bytes.
    pub logical_sector_size: u32,
    /// The physical sector size in bytes.
    pub physical_sector_size: u32,
    /// The Virtual Disk ID.
    pub virtual_disk_id: Guid,
    /// The header's `DataWriteGuid`.
    pub data_write_guid: Guid,
    /// The header's `FileWriteGuid`.
    pub file_write_guid: Guid,
    /// The `LeaveBlockAllocated` flag.
    pub leave_block_allocated: bool,
    /// Whether a log is pending replay. Nothing was replayed, so when this is `true` the other
    /// values may be stale (the header's GUIDs excepted).
    pub log_pending: bool,
    /// How many payload block entries were read to classify the disk.
    pub entries_scanned: u64,
    /// The parent locator, for a differencing image.
    pub parent: Option<ParentInfo>,
    /// Bytes read from the source.
    pub bytes_read: u64,
}

/// Counts and caps the bytes read from the source.
struct Budget<'a, S: ?Sized> {
    inner: &'a S,
    used: Cell<u64>,
    max: u64,
    tripped: Cell<bool>,
}

impl<S: ByteSource + ?Sized> ByteSource for Budget<'_, S> {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let used = self.used.get().saturating_add(buf.len() as u64);
        if used > self.max {
            self.tripped.set(true);
            return Err(Error::Limit("bytes read"));
        }
        self.used.set(used);
        self.inner.read_at(offset, buf)
    }
}

/// Inspect the image in `source` within `limits`.
///
/// ```
#[doc = include_str!("../docs/tiny_image.txt")]
/// use vhdkit::inspect::{DiskType, Limits, inspect};
///
/// let report = inspect(&image[..], Limits::default()).unwrap();
/// assert_eq!(report.disk_type, DiskType::Dynamic);
/// assert_eq!(report.virtual_size, 1 << 20);
/// assert!(!report.log_pending);
///
/// // A byte budget smaller than the structures stops the inspection with `Error::Limit`.
/// let tight = Limits { max_bytes_read: 1024, ..Limits::default() };
/// assert!(matches!(inspect(&image[..], tight), Err(vhdkit::Error::Limit(_))));
///
/// // A buffer that is not an image is an error, not a hang.
/// assert!(inspect(&[0u8; 16][..], Limits::default()).is_err());
/// ```
///
/// # Errors
///
/// [`Error::Limit`] when the byte budget is exhausted (also when a reader would have reported the
/// failed read as a bad copy), else the error of the first invalid structure.
pub fn inspect<S: ByteSource + ?Sized>(source: &S, limits: Limits) -> Result<Inspection, Error> {
    let budget = Budget {
        inner: source,
        used: Cell::new(0),
        max: limits.max_bytes_read,
        tripped: Cell::new(false),
    };
    inspect_inner(&budget, limits).map_err(|e| {
        if budget.tripped.get() {
            Error::Limit("bytes read")
        } else {
            e
        }
    })
}

fn inspect_inner<S: ByteSource + ?Sized>(
    budget: &Budget<'_, S>,
    limits: Limits,
) -> Result<Inspection, Error> {
    FileTypeIdentifier::read(budget)?;
    let header = header::read_current(budget)?.header;
    header.check_supported()?;
    let st = read_structure(budget, &header)?;
    let has_parent = st.meta.file_parameters.has_parent;
    let leave = st.meta.file_parameters.leave_block_allocated;
    let payload_blocks = st.bat.geometry().payload_blocks();
    let mut scanned = 0;
    let mut all_present = true;
    if !has_parent {
        let n = payload_blocks.min(limits.max_entries_scanned);
        while scanned < n {
            if st.bat.payload_entry(budget, scanned)?.state != PayloadState::FullyPresent {
                all_present = false;
            }
            scanned += 1;
        }
    }
    let disk_type = if has_parent {
        DiskType::Differencing
    } else if !leave || !all_present {
        DiskType::Dynamic
    } else if scanned == payload_blocks {
        DiskType::Fixed
    } else {
        DiskType::Undetermined
    };
    let parent = match &st.locator {
        Some(l) => Some(ParentInfo {
            locator_type: Guid::LOCATOR_TYPE_VHDX,
            entries: l.entries().to_vec(),
            vhdx: l.vhdx()?,
        }),
        None => None,
    };
    Ok(Inspection {
        disk_type,
        virtual_size: st.meta.virtual_disk_size,
        block_size: st.meta.file_parameters.block_size,
        logical_sector_size: st.meta.logical_sector_size,
        physical_sector_size: st.meta.physical_sector_size,
        virtual_disk_id: st.meta.virtual_disk_id,
        data_write_guid: header.data_write_guid,
        file_write_guid: header.file_write_guid,
        leave_block_allocated: leave,
        log_pending: log::needed(&header),
        entries_scanned: scanned,
        parent,
        bytes_read: budget.used.get(),
    })
}
