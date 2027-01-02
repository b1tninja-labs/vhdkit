//! Writing VHDX images (`ROADMAP.md` D10, `docs/writer-plan.md`), behind the `write` feature.
//!
//! Three things are built: an empty dynamic or fixed image ([`create`]), an image holding the bytes
//! of a raw stream ([`import`]) and an empty differencing child of a parent ([`create_child`]).
//! They write only into an empty store. The output is read back by this crate's reader; Windows has
//! been tried on one imported dynamic image and an empty child of it (`docs/sources.md`), and on
//! nothing else.
//!
//! An existing image is opened writably with [`Session`]: it updates the headers, applies a pending
//! log to the file, can replace a child's parent locator paths and writes disk data
//! ([`Session::write_at`]), durable after [`Session::flush`] or [`Session::close`]. Windows has been
//! tried on a few images a session wrote (`docs/sources.md`).
//!
//! # What the caller supplies
//!
//! A [`ByteStore`] and every new GUID. The crate has no source of randomness, so the GUIDs must be
//! fresh random values from the caller; a zero one is refused. For a child the caller also supplies
//! the parent locator paths ([`ParentPaths`]).
//!
//! # Order of writes
//!
//! The body (length, region tables, metadata, blocks, BAT) is written and flushed first; the file
//! type identifier and the two headers, which carry different sequence numbers, are written last and
//! flushed. Until the identifier and one header are in place the store does not open as an image,
//! and once they are the body under them is already stable. No log entry is written: the image has
//! a 1 MB log with a zero `LogGuid` (2.2.2).
//!
//! # Errors and incomplete output
//!
//! Every argument is checked before the store is touched. An error from the store or from a source
//! ends the call and leaves the store partly written: discard it. (If the failed call was the final
//! flush, the store may hold the complete image.)
//!
//! # Parents
//!
//! A child records its parent's `DataWriteGuid`. **Writing to the parent afterwards breaks every
//! child of it**: the crate cannot know that an image has children, so the host must keep a parent
//! read-only.
//!
//! Section numbers are those of [MS-VHDX].

use alloc::string::String;
use alloc::vec::Vec;

use crate::bat::{self, Geometry};
use crate::disk::Image;
use crate::header::{
    FILE_TYPE_OFFSET, FILE_TYPE_SIGNATURE, FILE_TYPE_SIZE, HEADER_1_OFFSET, HEADER_2_OFFSET,
    HEADER_SIGNATURE, HEADER_SIZE, Header, SUPPORTED_LOG_VERSION, SUPPORTED_VERSION,
};
use crate::meta::{self, MetadataTable};
use crate::{ByteSource, Error, Guid, MIB, crc32c, log, parent, region};

pub use crate::session::{Session, SessionIdentity, SessionOptions};

/// A [`ByteSource`] that can also be written: what an image is created in.
///
/// The writer assumes only this:
///
/// * [`set_len`](Self::set_len) sets the length; bytes gained by growth read as zeros.
/// * [`write_at`](Self::write_at) replaces bytes inside the current length and does not change it.
///   The writer never writes past the end: it sets the length first.
/// * [`flush`](Self::flush) returns once every earlier `write_at` and `set_len` is stable. Nothing
///   else about order is assumed: before a flush, any of them may be lost or applied in part.
///
/// [`len`](ByteSource::len) and [`read_at`](ByteSource::read_at) must see the writes made so far.
/// A failure is reported as [`Error::Source`].
pub trait ByteStore: ByteSource {
    /// Write all of `buf` at `offset`.
    ///
    /// # Errors
    ///
    /// [`Error::Source`] when the bytes cannot be written.
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error>;

    /// Set the length of the store to `len` bytes.
    ///
    /// # Errors
    ///
    /// [`Error::Source`] when the length cannot be set.
    fn set_len(&mut self, len: u64) -> Result<(), Error>;

    /// Make every earlier write and length change stable.
    ///
    /// # Errors
    ///
    /// [`Error::Source`] when they cannot be made stable.
    fn flush(&mut self) -> Result<(), Error>;
}

/// The block size [`CreateOptions`] starts with: 32 MiB.
pub const DEFAULT_BLOCK_SIZE: u32 = 32 * 1024 * 1024;

/// The block size [`ChildOptions`] starts with: 2 MiB (`docs/writer-plan.md`, W3).
pub const DEFAULT_CHILD_BLOCK_SIZE: u32 = 2 * 1024 * 1024;

/// The most bytes of metadata items a child copies from its parent, summed (a cap of this crate).
pub const MAX_COPIED_METADATA: u64 = 16 * MIB;

/// The most bytes [`import`] reads from its source in one call, and so the size of its data buffer.
pub const IMPORT_CHUNK: usize = 1024 * 1024;

/// The log preallocated by creation: 1 MB, the smallest non-zero multiple 2.2.2 allows.
const LOG_LENGTH: u32 = 1024 * 1024;

/// BAT entries are written in pieces of this many bytes.
const BAT_PIECE: usize = 64 * 1024;

/// The `Required` value of a region table entry (2.2.3.2).
const REGION_REQUIRED: u32 = 1;

/// `PAYLOAD_BLOCK_ZERO`: the block must read as zeros (2.5.1.1).
const ZERO: u64 = 2;

/// `PAYLOAD_BLOCK_FULLY_PRESENT` (2.5.1.1).
const FULLY_PRESENT: u64 = 6;

/// The creator field of the file type identifier: diagnostic only (2.2.1).
const CREATOR: &str = "vhdkit";

/// The identities of a new image. Each must be a fresh random GUID; a zero one is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewIdentity {
    /// The header's `FileWriteGuid` (2.2.2).
    pub file_write_guid: Guid,
    /// The header's `DataWriteGuid` (2.2.2).
    pub data_write_guid: Guid,
    /// The Virtual Disk ID (2.6.2.3).
    pub virtual_disk_id: Guid,
}

/// The identities of a new differencing child. The Virtual Disk ID is not among them: it is
/// virtual-disk metadata, copied from the parent (2.6.1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildIdentity {
    /// The child's `FileWriteGuid`; refused when it equals that of any file of the parent chain.
    pub file_write_guid: Guid,
    /// The child's `DataWriteGuid`; refused when it equals the parent's (`docs/writer-plan.md`, W4).
    pub data_write_guid: Guid,
}

/// The shape of an image made by [`create`] or [`import`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateOptions {
    block_size: u32,
    logical_sector_size: u32,
    physical_sector_size: u32,
    fixed: bool,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            block_size: DEFAULT_BLOCK_SIZE,
            logical_sector_size: 512,
            physical_sector_size: 4096,
            fixed: false,
        }
    }
}

impl CreateOptions {
    /// A dynamic image with 32 MiB blocks, 512-byte logical and 4096-byte physical sectors.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The payload block size: a power of two from 1 MiB to 256 MiB (2.6.2.1).
    #[must_use]
    pub const fn with_block_size(mut self, bytes: u32) -> Self {
        self.block_size = bytes;
        self
    }

    /// The logical sector size: 512 or 4096 (2.6.2.4).
    #[must_use]
    pub const fn with_logical_sector_size(mut self, bytes: u32) -> Self {
        self.logical_sector_size = bytes;
        self
    }

    /// The physical sector size: 512 or 4096 (2.6.2.5).
    #[must_use]
    pub const fn with_physical_sector_size(mut self, bytes: u32) -> Self {
        self.physical_sector_size = bytes;
        self
    }

    /// A fixed image: `LeaveBlockAllocated` is set and every block is allocated and fully present
    /// (2.6.2.1, 2.5.1.1). The store is given the full length; whether zeros take space on the
    /// host is the store's business.
    #[must_use]
    pub const fn with_fixed(mut self, fixed: bool) -> Self {
        self.fixed = fixed;
        self
    }
}

/// The shape of a child made by [`create_child`]. Everything else comes from the parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildOptions {
    block_size: u32,
}

impl Default for ChildOptions {
    fn default() -> Self {
        Self {
            block_size: DEFAULT_CHILD_BLOCK_SIZE,
        }
    }
}

impl ChildOptions {
    /// 2 MiB blocks.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The child's payload block size: a power of two from 1 MiB to 256 MiB (2.6.2.1). It need
    /// not equal the parent's.
    #[must_use]
    pub const fn with_block_size(mut self, bytes: u32) -> Self {
        self.block_size = bytes;
        self
    }
}

/// Where a child says its parent is (2.6.2.6.3). At least one path is required. The crate never
/// opens them and cannot check that they lead to the parent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParentPaths<'a> {
    /// `relative_path`: relative to the child's path, `\` separated, for example `.\base.vhdx`.
    pub relative: Option<&'a str>,
    /// `volume_path`: begins with `\\?\Volume{` and holds no `/`.
    pub volume: Option<&'a str>,
    /// `absolute_win32_path`: begins with `\\?\` and holds no `/`. Files written by Windows omit
    /// the prefix; this writer follows the text (`docs/writer-plan.md`, W1).
    pub absolute_win32: Option<&'a str>,
}

/// Create an empty image of `virtual_size` bytes in `store`, which must be empty. Every byte of the
/// virtual disk reads as zero.
///
/// ```
/// # use vhdkit::{ByteSource, ByteStore, Error, Guid};
/// # use vhdkit::disk::{Image, OpenOptions};
/// use vhdkit::write::{CreateOptions, NewIdentity, create};
/// # struct Mem(Vec<u8>);
/// # impl ByteSource for Mem {
/// #     fn len(&self) -> u64 { self.0.len() as u64 }
/// #     fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
/// #         self.0[..].read_at(offset, buf)
/// #     }
/// # }
/// # impl ByteStore for Mem {
/// #     fn write_at(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
/// #         let at = offset as usize;
/// #         self.0.get_mut(at..at + buf.len()).ok_or(Error::Source)?.copy_from_slice(buf);
/// #         Ok(())
/// #     }
/// #     fn set_len(&mut self, len: u64) -> Result<(), Error> {
/// #         self.0.resize(len as usize, 0);
/// #         Ok(())
/// #     }
/// #     fn flush(&mut self) -> Result<(), Error> { Ok(()) }
/// # }
/// // `Mem` is a `ByteStore` over a `Vec<u8>`. Use fresh random GUIDs in real code.
/// let ids = NewIdentity {
///     file_write_guid: Guid::from_bytes([1; 16]),
///     data_write_guid: Guid::from_bytes([2; 16]),
///     virtual_disk_id: Guid::from_bytes([3; 16]),
/// };
/// let mut store = Mem(Vec::new());
/// create(&mut store, 64 << 20, &ids, &CreateOptions::new()).unwrap();
/// let image = Image::open(store, &OpenOptions::new()).unwrap();
/// assert_eq!(image.virtual_size(), 64 << 20);
/// ```
///
/// # Errors
///
/// [`Error::Invalid`] for a zero GUID, a size, block size or sector size outside 2.6.2, or a store
/// that is not empty; otherwise the store's errors.
pub fn create<T: ByteStore + ?Sized>(
    store: &mut T,
    virtual_size: u64,
    identity: &NewIdentity,
    options: &CreateOptions,
) -> Result<(), Error> {
    new_image(store, None::<&[u8]>, virtual_size, identity, options)
}

/// Create an image in `store`, which must be empty, whose virtual disk holds the bytes of `raw`
/// (a raw disk image). The virtual size is the length of `raw`.
///
/// `raw` is read in order, at most [`IMPORT_CHUNK`] bytes at a time. In a dynamic image a block
/// that is all zeros is not allocated: it is marked `PAYLOAD_BLOCK_ZERO`, which every reader must
/// read as zeros (2.5.1.1). (The blocks of a [`create`]d dynamic image are left
/// `PAYLOAD_BLOCK_NOT_PRESENT`, as Windows leaves them.)
///
/// # Errors
///
/// As [`create`]; [`Error::Invalid`] when the length of `raw` is zero, over 64 TB or not a multiple
/// of the logical sector size; `raw`'s read errors.
pub fn import<T: ByteStore + ?Sized, S: ByteSource + ?Sized>(
    store: &mut T,
    raw: &S,
    identity: &NewIdentity,
    options: &CreateOptions,
) -> Result<(), Error> {
    new_image(store, Some(raw), raw.len(), identity, options)
}

/// Create an empty differencing child of `parent` in `store`, which must be empty. The child reads
/// as its parent does. The parent is only read.
///
/// The child copies every virtual-disk metadata item of the parent, user items included (2.6.1.2):
/// the virtual size, disk ID and sector sizes among them. Its locator holds the parent's
/// `DataWriteGuid` as `parent_linkage` and the paths given; no `parent_linkage2` is written
/// (`docs/writer-plan.md`, W2).
///
/// A parent with a pending log is refused ([`Session`] applies one to the file).
///
/// A differencing `parent` must have been opened with its whole chain
/// ([`Image::open_chain`]), so that the new `FileWriteGuid` can be compared with every ancestor's.
///
/// # Errors
///
/// [`Error::Unsupported`] when the parent or an ancestor has a pending log, even one replayed in
/// memory;
/// [`Error::Invalid`] for a differencing parent opened without its chain, a zero or reused GUID, a
/// missing or ill-formed path, a bad block size or a store that is not empty; [`Error::Limit`] when
/// the parent's virtual-disk metadata is over [`MAX_COPIED_METADATA`] or does not fit one table
/// with the child's two items; otherwise the parent's read errors and the store's errors.
pub fn create_child<T: ByteStore + ?Sized, P: ByteSource>(
    store: &mut T,
    parent: &Image<P>,
    identity: &ChildIdentity,
    paths: &ParentPaths<'_>,
    options: &ChildOptions,
) -> Result<(), Error> {
    require_guid(identity.file_write_guid)?;
    require_guid(identity.data_write_guid)?;
    if identity.data_write_guid == parent.data_write_guid() {
        return Err(Error::Invalid("child DataWriteGuid equals the parent's"));
    }
    let mut link = Some(parent);
    while let Some(image) = link {
        if log::needed(image.header()) {
            return Err(Error::Unsupported("parent with a pending log"));
        }
        if identity.file_write_guid == image.file_write_guid() {
            return Err(Error::Invalid("child FileWriteGuid equals an ancestor's"));
        }
        if image.has_parent() && image.parent().is_none() {
            return Err(Error::Invalid("parent chain not opened"));
        }
        link = image.parent();
    }
    let geometry = Geometry::new(
        parent.virtual_size(),
        options.block_size,
        parent.logical_sector_size(),
    )?;
    let locator = encode_locator(parent.data_write_guid(), paths)?;

    let source = parent.backing();
    let mut items = alloc::vec![file_parameters(options.block_size, false, true)];
    copy_virtual_disk_items(parent, &mut items)?;
    items.push(Item {
        id: Guid::ITEM_PARENT_LOCATOR,
        flags: meta::FLAG_IS_REQUIRED,
        data: Data::Own(locator),
    });

    let new = Blueprint {
        geometry,
        has_parent: true,
        fixed: false,
        file_write_guid: identity.file_write_guid,
        data_write_guid: identity.data_write_guid,
        items,
    };
    write_image(store, &new, source, None::<&[u8]>)
}

fn new_image<T: ByteStore + ?Sized, S: ByteSource + ?Sized>(
    store: &mut T,
    raw: Option<&S>,
    virtual_size: u64,
    identity: &NewIdentity,
    options: &CreateOptions,
) -> Result<(), Error> {
    require_guid(identity.file_write_guid)?;
    require_guid(identity.data_write_guid)?;
    require_guid(identity.virtual_disk_id)?;
    meta::validate_sector_size(options.physical_sector_size)?;
    let geometry = Geometry::new(
        virtual_size,
        options.block_size,
        options.logical_sector_size,
    )?;
    let of_disk = |id, bytes: &[u8]| Item {
        id,
        flags: meta::FLAG_IS_VIRTUAL_DISK | meta::FLAG_IS_REQUIRED,
        data: Data::Own(bytes.to_vec()),
    };
    let items = alloc::vec![
        file_parameters(options.block_size, options.fixed, false),
        of_disk(Guid::ITEM_VIRTUAL_DISK_SIZE, &virtual_size.to_le_bytes()),
        of_disk(
            Guid::ITEM_LOGICAL_SECTOR_SIZE,
            &options.logical_sector_size.to_le_bytes()
        ),
        of_disk(
            Guid::ITEM_PHYSICAL_SECTOR_SIZE,
            &options.physical_sector_size.to_le_bytes()
        ),
        of_disk(
            Guid::ITEM_VIRTUAL_DISK_ID,
            identity.virtual_disk_id.as_bytes()
        ),
    ];
    let new = Blueprint {
        geometry,
        has_parent: false,
        fixed: options.fixed,
        file_write_guid: identity.file_write_guid,
        data_write_guid: identity.data_write_guid,
        items,
    };
    let no_parent: &[u8] = &[];
    write_image(store, &new, no_parent, raw)
}

fn require_guid(guid: Guid) -> Result<(), Error> {
    if guid.is_zero() {
        Err(Error::Invalid("zero GUID"))
    } else {
        Ok(())
    }
}

/// Where the bytes of a metadata item come from.
enum Data {
    Own(Vec<u8>),
    /// A range of the parent, inside its metadata region; `len` is at most 1 MB.
    Parent {
        offset: u64,
        len: u32,
    },
}

/// One metadata item to be written; `flags` is the flags word of its table entry (2.6.1.2).
struct Item {
    id: Guid,
    flags: u32,
    data: Data,
}

impl Item {
    fn len(&self) -> u32 {
        match &self.data {
            // Own items are the known ones and a locator of at most four short strings.
            Data::Own(bytes) => u32::try_from(bytes.len()).unwrap_or(u32::MAX),
            Data::Parent { len, .. } => *len,
        }
    }
}

/// Everything about an image that is not payload.
struct Blueprint {
    geometry: Geometry,
    has_parent: bool,
    fixed: bool,
    file_write_guid: Guid,
    data_write_guid: Guid,
    items: Vec<Item>,
}

fn file_parameters(block_size: u32, leave_allocated: bool, has_parent: bool) -> Item {
    // Bit 0 LeaveBlockAllocated, bit 1 HasParent (2.6.2.1).
    let flags = u32::from(leave_allocated) | (u32::from(has_parent) << 1);
    let mut bytes = Vec::with_capacity(meta::FILE_PARAMETERS_SIZE);
    bytes.extend_from_slice(&block_size.to_le_bytes());
    bytes.extend_from_slice(&flags.to_le_bytes());
    Item {
        id: Guid::ITEM_FILE_PARAMETERS,
        flags: meta::FLAG_IS_REQUIRED,
        data: Data::Own(bytes),
    }
}

/// Append the parent's virtual-disk items to `items`, in the parent's table order: every entry
/// with `IsVirtualDisk` set, and the four known virtual-disk items whatever the parent's flag says.
fn copy_virtual_disk_items<P: ByteSource>(
    parent: &Image<P>,
    items: &mut Vec<Item>,
) -> Result<(), Error> {
    let source = parent.backing();
    let header = parent.header();
    let log = (header.log_length != 0).then_some((header.log_offset, u64::from(header.log_length)));
    let regions = region::read(source)?.table.resolve(log)?;
    let mut raw = alloc::vec![0u8; meta::TABLE_LEN];
    source.read_at(regions.metadata.offset, &mut raw)?;
    let raw: &[u8; meta::TABLE_LEN] = raw.as_slice().try_into().map_err(|_| Error::Truncated)?;
    let table = MetadataTable::parse(raw)?;
    table.check_within_region(regions.metadata.length)?;

    let mut total = 0u64;
    for e in table.entries() {
        let system = !e.is_user;
        if system
            && (e.item_id == Guid::ITEM_FILE_PARAMETERS || e.item_id == Guid::ITEM_PARENT_LOCATOR)
        {
            continue;
        }
        let known = system
            && [
                Guid::ITEM_VIRTUAL_DISK_SIZE,
                Guid::ITEM_VIRTUAL_DISK_ID,
                Guid::ITEM_LOGICAL_SECTOR_SIZE,
                Guid::ITEM_PHYSICAL_SECTOR_SIZE,
            ]
            .contains(&e.item_id);
        if !known && !e.is_virtual_disk {
            continue;
        }
        total += u64::from(e.length);
        if total > MAX_COPIED_METADATA {
            return Err(Error::Limit("parent virtual disk metadata"));
        }
        let mut flags = meta::FLAG_IS_VIRTUAL_DISK;
        if e.is_user {
            flags |= meta::FLAG_IS_USER;
        }
        if e.is_required || known {
            flags |= meta::FLAG_IS_REQUIRED;
        }
        let offset = regions
            .metadata
            .offset
            .checked_add(u64::from(e.offset))
            .ok_or(Error::Truncated)?;
        items.push(Item {
            id: e.item_id,
            flags,
            data: Data::Parent {
                offset,
                len: e.length,
            },
        });
    }
    // The locator is still to be added.
    if items.len() >= usize::from(meta::MAX_TABLE_ENTRIES) {
        return Err(Error::Limit("metadata table entries"));
    }
    Ok(())
}

/// The parent locator item of the VHDX type (2.6.2.6 to 2.6.2.6.3): a 20-byte header, 12-byte
/// entries, then the UTF-16LE strings.
fn encode_locator(linkage: Guid, paths: &ParentPaths<'_>) -> Result<Vec<u8>, Error> {
    check_paths(paths)?;
    let mut text = String::from("{");
    for c in alloc::format!("{linkage}").chars() {
        text.push(c.to_ascii_lowercase());
    }
    text.push('}');

    let mut pairs: Vec<(&str, &str)> = alloc::vec![(parent::KEY_PARENT_LINKAGE, &text)];
    for (key, path) in [
        (parent::KEY_RELATIVE_PATH, paths.relative),
        (parent::KEY_VOLUME_PATH, paths.volume),
        (parent::KEY_ABSOLUTE_WIN32_PATH, paths.absolute_win32),
    ] {
        if let Some(path) = path {
            pairs.push((key, path));
        }
    }
    encode_locator_pairs(&pairs)
}

/// The rules of the three path entries: at least one, and each well formed.
pub(crate) fn check_paths(paths: &ParentPaths<'_>) -> Result<(), Error> {
    const RELATIVE: Error = Error::Invalid("relative parent path");
    const VOLUME: Error = Error::Invalid("volume parent path");
    const ABSOLUTE: Error = Error::Invalid("absolute parent path");
    if paths
        .relative
        .is_some_and(|p| p.is_empty() || p.starts_with('\\') || p.contains(['/', ':']))
    {
        return Err(RELATIVE);
    }
    // Both are extended-length paths, which Windows does not normalise: `\` separates them.
    if paths
        .volume
        .is_some_and(|p| !p.starts_with(r"\\?\Volume{") || p.contains('/'))
    {
        return Err(VOLUME);
    }
    if paths
        .absolute_win32
        .is_some_and(|p| !p.starts_with(r"\\?\") || p.len() == 4 || p.contains('/'))
    {
        return Err(ABSOLUTE);
    }
    for (path, error) in [
        (paths.relative, RELATIVE),
        (paths.volume, VOLUME),
        (paths.absolute_win32, ABSOLUTE),
    ] {
        if let Some(path) = path {
            // A value length is 16 bits (2.6.2.6.2), and a string holds no NUL.
            let bytes = path.encode_utf16().take(1 << 15).count() * 2;
            if path.contains('\0') || bytes > usize::from(u16::MAX) {
                return Err(error);
            }
        }
    }
    if paths.relative.is_none() && paths.volume.is_none() && paths.absolute_win32.is_none() {
        return Err(Error::Invalid("no parent path"));
    }
    Ok(())
}

/// A locator item of the VHDX type holding `pairs` in order.
pub(crate) fn encode_locator_pairs(pairs: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
    let mut out = alloc::vec![0u8; parent::HEADER_SIZE + parent::ENTRY_SIZE * pairs.len()];
    out[..16].copy_from_slice(Guid::LOCATOR_TYPE_VHDX.as_bytes());
    let count = u16::try_from(pairs.len()).map_err(|_| Error::Limit("parent locator entries"))?;
    put16(&mut out, 18, count);
    for (i, (key, value)) in pairs.iter().enumerate() {
        let at = parent::HEADER_SIZE + parent::ENTRY_SIZE * i;
        for (string, offset_at, length_at) in [(key, at, at + 8), (value, at + 4, at + 10)] {
            let start = out.len();
            for unit in string.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            // A path is checked to fit; a kept entry was read from such a field.
            let length = u16::try_from(out.len() - start).map_err(|_| Error::Limit("path"))?;
            let start = u32::try_from(start).map_err(|_| Error::Limit("path"))?;
            put32(&mut out, offset_at, start);
            put16(&mut out, length_at, length);
        }
    }
    Ok(out)
}

/// Write a whole image into the empty `store`. `parent` supplies the items copied from a parent and
/// `raw` the payload, if any.
fn write_image<T, P, S>(
    store: &mut T,
    new: &Blueprint,
    parent: &P,
    raw: Option<&S>,
) -> Result<(), Error>
where
    T: ByteStore + ?Sized,
    P: ByteSource + ?Sized,
    S: ByteSource + ?Sized,
{
    // A crash must not leave an older image's headers over new contents.
    if !store.is_empty() {
        return Err(Error::Invalid("store is not empty"));
    }
    let geometry = &new.geometry;
    let items_length: u64 = new.items.iter().map(|i| u64::from(i.len())).sum();
    // The header section, then the log, the metadata region, the BAT region and the blocks.
    let log_offset = MIB;
    let metadata_offset = log_offset + u64::from(LOG_LENGTH);
    let metadata_length = (meta::TABLE_SIZE + items_length).next_multiple_of(MIB);
    let bat_offset = metadata_offset + metadata_length;
    let bat_length =
        (geometry.total_entries(new.has_parent) * bat::ENTRY_SIZE).next_multiple_of(MIB);
    let data_offset = bat_offset + bat_length;
    let block = u64::from(geometry.block_size());
    let end = if new.fixed {
        geometry
            .payload_blocks()
            .checked_mul(block)
            .and_then(|n| n.checked_add(data_offset))
            .ok_or(Error::Limit("image size"))?
    } else {
        data_offset
    };
    let metadata_region = u32::try_from(metadata_length).map_err(|_| Error::Limit("metadata"))?;
    let bat_region = u32::try_from(bat_length).map_err(|_| Error::Limit("BAT"))?;

    store.set_len(end)?;

    let table = region_table(&[
        (Guid::REGION_BAT, bat_offset, bat_region),
        (Guid::REGION_METADATA, metadata_offset, metadata_region),
    ]);
    store.write_at(region::TABLE_1_OFFSET, &table)?;
    store.write_at(region::TABLE_2_OFFSET, &table)?;

    write_metadata(store, metadata_offset, &new.items, parent)?;

    if new.fixed || raw.is_some() {
        write_blocks(store, new, bat_offset, data_offset, raw)?;
    }

    store.flush()?;

    store.write_at(FILE_TYPE_OFFSET, &file_type_identifier())?;
    let log = (log_offset, LOG_LENGTH);
    store.write_at(HEADER_1_OFFSET, &header(1, new, log))?;
    store.write_at(HEADER_2_OFFSET, &header(2, new, log))?;
    store.flush()
}

/// The metadata table and the items, packed from 64 KB in table order (2.6).
fn write_metadata<T: ByteStore + ?Sized, P: ByteSource + ?Sized>(
    store: &mut T,
    region: u64,
    items: &[Item],
    parent: &P,
) -> Result<(), Error> {
    let mut table = alloc::vec![0u8; meta::TABLE_LEN];
    table[..8].copy_from_slice(&meta::TABLE_SIGNATURE);
    let count = u16::try_from(items.len()).map_err(|_| Error::Limit("metadata table entries"))?;
    put16(&mut table, 10, count);
    let mut next = meta::MIN_ITEM_OFFSET;
    for (i, item) in items.iter().enumerate() {
        let at = meta::TABLE_HEADER_SIZE + i * meta::TABLE_ENTRY_SIZE;
        let len = item.len();
        table[at..at + 16].copy_from_slice(item.id.as_bytes());
        // An empty item has offset zero (2.6.1.2).
        put32(&mut table, at + 16, if len == 0 { 0 } else { next });
        put32(&mut table, at + 20, len);
        put32(&mut table, at + 24, item.flags);
        if len != 0 {
            let to = region + u64::from(next);
            match &item.data {
                Data::Own(bytes) => store.write_at(to, bytes)?,
                Data::Parent { offset, .. } => {
                    let mut bytes = alloc::vec![0u8; len as usize];
                    parent.read_at(*offset, &mut bytes)?;
                    store.write_at(to, &bytes)?;
                }
            }
        }
        next = next.checked_add(len).ok_or(Error::Limit("metadata"))?;
    }
    store.write_at(region, &table)
}

/// Allocate and fill the payload blocks and write their BAT entries. A fixed image has every block
/// at its place already; a dynamic one gets a block when a non-zero piece of it turns up.
fn write_blocks<T: ByteStore + ?Sized, S: ByteSource + ?Sized>(
    store: &mut T,
    new: &Blueprint,
    bat_offset: u64,
    data_offset: u64,
    raw: Option<&S>,
) -> Result<(), Error> {
    let geometry = &new.geometry;
    let block = u64::from(geometry.block_size());
    let size = geometry.virtual_disk_size();
    let mut entries = BatPiece::new(bat_offset);
    let mut chunk = alloc::vec![0u8; if raw.is_some() { IMPORT_CHUNK } else { 0 }];
    let mut free = data_offset;
    for n in 0..geometry.payload_blocks() {
        let mut at = new.fixed.then(|| data_offset + n * block);
        if let Some(raw) = raw {
            let start = n * block;
            let end = size.min(start + block);
            let mut pos = start;
            while pos < end {
                // A block is a multiple of 1 MB, so a chunk never crosses into the next one.
                let len =
                    usize::try_from(end - pos).map_or(IMPORT_CHUNK, |rest| rest.min(IMPORT_CHUNK));
                let piece = &mut chunk[..len];
                raw.read_at(pos, piece)?;
                // Zeros are already there: the store grew into them.
                if piece.iter().any(|&b| b != 0) {
                    let base = if let Some(base) = at {
                        base
                    } else {
                        let base = free;
                        free = free.checked_add(block).ok_or(Error::Limit("image size"))?;
                        store.set_len(free)?;
                        at = Some(base);
                        base
                    };
                    store.write_at(base + (pos - start), piece)?;
                }
                pos += len as u64;
            }
        }
        let index = geometry
            .payload_entry_index(n)
            .ok_or(Error::Invalid("payload block"))?;
        // State in bits 0 to 2, the offset in MB from bit 20 (2.5.1).
        let entry = at.map_or(ZERO, |at| FULLY_PRESENT | ((at / MIB) << 20));
        entries.set(store, index, entry)?;
    }
    entries.write(store)
}

/// The one piece of the BAT being filled, so that the table is never held whole.
struct BatPiece {
    region: u64,
    /// Offset of the piece within the region.
    start: u64,
    bytes: Vec<u8>,
    dirty: bool,
}

impl BatPiece {
    fn new(region: u64) -> Self {
        Self {
            region,
            start: 0,
            bytes: alloc::vec![0u8; BAT_PIECE],
            dirty: false,
        }
    }

    /// Set entry `index`. Indexes must not go back to an earlier piece.
    fn set<T: ByteStore + ?Sized>(
        &mut self,
        store: &mut T,
        index: u64,
        value: u64,
    ) -> Result<(), Error> {
        let at = index * bat::ENTRY_SIZE;
        let start = at - at % (BAT_PIECE as u64);
        if start != self.start {
            self.write(store)?;
            self.bytes.fill(0);
            self.start = start;
        }
        // Less than `BAT_PIECE`.
        let within = usize::try_from(at - start).map_err(|_| Error::Limit("BAT"))?;
        self.bytes[within..within + 8].copy_from_slice(&value.to_le_bytes());
        self.dirty = true;
        Ok(())
    }

    /// Write the piece if it holds an entry. The region is a multiple of 1 MB, so a piece that
    /// starts inside it ends inside it.
    fn write<T: ByteStore + ?Sized>(&mut self, store: &mut T) -> Result<(), Error> {
        if self.dirty {
            store.write_at(self.region + self.start, &self.bytes)?;
            self.dirty = false;
        }
        Ok(())
    }
}

/// The file type identifier (2.2.1).
fn file_type_identifier() -> [u8; FILE_TYPE_SIZE] {
    let mut out = [0u8; FILE_TYPE_SIZE];
    out[..8].copy_from_slice(&FILE_TYPE_SIGNATURE);
    for (i, unit) in CREATOR.encode_utf16().enumerate() {
        put16(&mut out, 8 + 2 * i, unit);
    }
    out
}

/// A header of a file with no log to replay (2.2.2): `log` is the preallocated region.
fn header(sequence: u64, new: &Blueprint, log: (u64, u32)) -> Vec<u8> {
    encode_header(&Header {
        checksum: 0,
        sequence_number: sequence,
        file_write_guid: new.file_write_guid,
        data_write_guid: new.data_write_guid,
        log_guid: Guid::ZERO,
        log_version: SUPPORTED_LOG_VERSION,
        version: SUPPORTED_VERSION,
        log_length: log.1,
        log_offset: log.0,
    })
}

/// The 4 KB of a header (2.2.2), its checksum computed; `header.checksum` is ignored.
pub(crate) fn encode_header(header: &Header) -> Vec<u8> {
    let mut out = alloc::vec![0u8; HEADER_SIZE];
    out[..4].copy_from_slice(&HEADER_SIGNATURE);
    put64(&mut out, 8, header.sequence_number);
    out[16..32].copy_from_slice(header.file_write_guid.as_bytes());
    out[32..48].copy_from_slice(header.data_write_guid.as_bytes());
    out[48..64].copy_from_slice(header.log_guid.as_bytes());
    put16(&mut out, 64, header.log_version);
    put16(&mut out, 66, header.version);
    put32(&mut out, 68, header.log_length);
    put64(&mut out, 72, header.log_offset);
    seal(&mut out);
    out
}

/// A region table copy (2.2.3.1, 2.2.3.2).
fn region_table(entries: &[(Guid, u64, u32)]) -> Vec<u8> {
    let mut out = alloc::vec![0u8; region::TABLE_SIZE];
    out[..4].copy_from_slice(&region::SIGNATURE);
    // The caller passes the two known regions.
    put32(
        &mut out,
        8,
        u32::try_from(entries.len()).unwrap_or(u32::MAX),
    );
    for (i, (guid, offset, length)) in entries.iter().enumerate() {
        let at = region::HEADER_SIZE + i * region::ENTRY_SIZE;
        out[at..at + 16].copy_from_slice(guid.as_bytes());
        put64(&mut out, at + 16, *offset);
        put32(&mut out, at + 24, *length);
        put32(&mut out, at + 28, REGION_REQUIRED);
    }
    seal(&mut out);
    out
}

/// Fill the checksum field at byte 4, zero until now, with the CRC-32C of the whole structure.
fn seal(out: &mut [u8]) {
    let crc = crc32c::checksum(out);
    put32(out, 4, crc);
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}
