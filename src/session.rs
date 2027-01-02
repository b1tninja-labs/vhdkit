//! A writable session on an existing image: header updates (2.2.2.1), the log (2.3), the replay
//! of a pending log into the file (2.3.3) and disk writes with block allocation and sector bitmaps
//! (2.4, 2.5.1), as `docs/writer-plan.md` sets them out.
//!
//! # For the block writer
//!
//! [`Session::write_at`] goes through these, and nothing else writes the store:
//!
//! * [`Session::extend`] appends space at the next 1 MB boundary.
//! * [`Session::write_raw`] writes bytes no log entry covers: payload blocks and new sector bitmap
//!   blocks, never a structure.
//! * [`Session::commit`] makes a set of metadata changes atomically through the log. It flushes
//!   first, so data written before it is stable before the entry that publishes it.
//! * [`Session::mark_visible_change`] publishes the new `DataWriteGuid`; call it before the first
//!   `write_raw` a reader could see. A commit with [`Visibility::Visible`] calls it itself.
//! * [`Session::operation`] wraps a public method made of several of these, so that a failure or a
//!   panic part way leaves the session poisoned. Each of the above does it for itself too.
//!
//! BAT and bitmap changes are not committed at once. They collect as whole sectors that reads see
//! over the file, and [`Session::publish`] commits them in one entry: on a flush, on close, and
//! when the next block's changes would not fit the entry. One block's changes are added together,
//! so every commit leaves a valid image, and the commit flushes the payload first.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;

use crate::bat::PayloadState;
use crate::disk::{Extent, Image, OpenOptions, Pending};
use crate::header::{HEADER_1_OFFSET, HEADER_2_OFFSET, Header, HeaderSlot};
use crate::log::{Overlay, SECTOR_SIZE};
use crate::logwrite::{self, Change, EntryFields};
use crate::meta::{self, MetadataTable};
use crate::write::{self, ByteStore, ParentPaths};
use crate::{ByteSource, Error, Guid, KIB, MIB, header, parent, region};

const SECTOR: u64 = SECTOR_SIZE as u64;

/// The end of the two header slots. Neither the log nor a replayed write may go below it.
const HEADERS_END: u64 = HEADER_2_OFFSET + 64 * KIB;

/// The log made for an image that has none: 1 MB, the smallest 2.2.2 allows.
const NEW_LOG_LENGTH: u64 = MIB;

/// `PAYLOAD_BLOCK_FULLY_PRESENT` and `SB_BLOCK_PRESENT` (2.5.1.1, 2.5.1.2).
const PRESENT: u64 = 6;

/// `PAYLOAD_BLOCK_PARTIALLY_PRESENT` (2.5.1.1).
const PARTIALLY_PRESENT: u64 = 7;

/// Zero ranges are written in pieces of this many bytes.
const ZERO_PIECE: usize = 64 * 1024;

const POISONED: Error = Error::Invalid("session failed earlier; reopen the image");

/// The new identities a writable open needs. Each must be a fresh random GUID: the crate has no
/// source of randomness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionIdentity {
    /// The new `FileWriteGuid` (2.2.2), published by the open.
    pub file_write_guid: Guid,
    /// The new `DataWriteGuid` (2.2.2), published before the first change a reader could see.
    pub data_write_guid: Guid,
    /// The `LogGuid` of the session's log (2.2.2), published when the log is first used.
    pub log_guid: Guid,
}

/// How a session is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionOptions {
    open: OpenOptions,
    max_bat_entries: u64,
    max_bat_blocks: usize,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            open: OpenOptions::new(),
            // 64 TB in 1 MB blocks, with the sector bitmap entries.
            max_bat_entries: 1 << 27,
            max_bat_blocks: 1 << 22,
        }
    }
}

impl SessionOptions {
    /// The defaults: [`OpenOptions::new`], and a BAT scan of at most 2^27 entries and 2^22
    /// allocated blocks (64 MiB of memory).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The limits of the read of the image. A pending log is always replayed.
    #[must_use]
    pub const fn with_open_options(mut self, options: OpenOptions) -> Self {
        self.open = options;
        self
    }

    /// The caps of the full BAT check a writable open runs ([`Image::validate_bat`]).
    #[must_use]
    pub const fn with_bat_limits(mut self, entries: u64, blocks: usize) -> Self {
        self.max_bat_entries = entries;
        self.max_bat_blocks = blocks;
        self
    }
}

/// Whether a change alters what a reader of the virtual disk can see (2.2.2, `DataWriteGuid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Visibility {
    /// A block state, a bitmap bit, disk data or user-visible metadata.
    Visible,
    /// Anything else, such as parent locator paths.
    Invisible,
}

/// Where the next log entry goes.
#[derive(Clone, Copy, Debug)]
struct Ring {
    offset: u64,
    length: u64,
    next: u64,
    sequence: u64,
}

/// An existing image open for writing, over the caller's [`ByteStore`]. `P` is the byte source of
/// the parents of a differencing image, which are only read.
///
/// Opening publishes the new `FileWriteGuid` in both headers before anything else, and applies a
/// pending log to the file. [`write_at`](Self::write_at), [`read_at`](Self::read_at),
/// [`flush`](Self::flush) and [`virtual_size`](Self::virtual_size) are what a disk backend needs.
///
/// **Writes are durable only after [`flush`](Self::flush) or [`close`](Self::close).** Until then a
/// crash, or dropping the session, may lose any of them; each logical sector then holds its old or
/// a new value.
///
/// Blocks are only appended: nothing is trimmed, reused or compacted, and a block allocated but not
/// published before a crash stays as unused space.
///
/// An error from the store poisons the session: every later call fails, [`close`](Self::close)
/// included, and recovery is opening the image again, which replays the log. Dropping a session
/// without closing it is the same case.
pub struct Session<T: ByteStore, P: ByteSource = T> {
    image: Image<T>,
    parent: Option<Box<Image<P>>>,
    /// The slot that holds the current header.
    slot: HeaderSlot,
    identity: SessionIdentity,
    data_write_published: bool,
    log: Option<Ring>,
    /// Something was written since the last flush.
    dirty: bool,
    poisoned: bool,
    /// How many [`guarded`](Self::guarded) calls are running; left above zero by a panic.
    running: u32,
    max_file_len: u64,
}

impl<T: ByteStore, P: ByteSource> fmt::Debug for Session<T, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("image", &self.image)
            .field("poisoned", &self.is_poisoned())
            .finish_non_exhaustive()
    }
}

impl<T: ByteStore> Session<T> {
    /// Open a fixed or dynamic image for writing.
    ///
    /// Everything is checked before the store is written: the image as [`Image::open`] reads it
    /// with its log replayed, the whole BAT ([`Image::validate_bat`]) and the GUIDs.
    ///
    /// # Errors
    ///
    /// As [`Image::open`] and [`Image::validate_bat`]; [`Error::Invalid`] for a differencing
    /// image, a zero or reused GUID, a structure past the end of the file or a log that writes over
    /// the headers or itself; [`Error::Limit`] for a header sequence number about to overflow or a
    /// log that would extend the file past the
    /// [size cap](crate::disk::OpenOptions::with_max_file_len);
    /// the store's errors.
    pub fn open(
        store: T,
        identity: &SessionIdentity,
        options: &SessionOptions,
    ) -> Result<Self, Error> {
        Self::start(store, None, identity, None, options)
    }
}

impl<T: ByteStore, P: ByteSource> Session<T, P> {
    /// Open a differencing image for writing. `parent` must have been opened with its whole chain
    /// ([`Image::open_chain`]) and have no pending log; it is only read.
    ///
    /// With `paths`, parent locator paths that differ from the ones given are replaced by them,
    /// through the log (2.6.2.6.3). Without, stale paths are left, which the specification does not
    /// allow (`docs/writer-plan.md`).
    ///
    /// **Writing to a parent later breaks this child**, and writing to this image breaks any child
    /// of it: the crate cannot know that an image has children.
    ///
    /// # Errors
    ///
    /// As [`open`](Session::open); also [`Error::Invalid`] for an image that is not differencing, a
    /// parent whose `DataWriteGuid` or sector size does not match, a parent opened without its
    /// chain or an ill-formed path; [`Error::Unsupported`] for a parent with a pending log;
    /// [`Error::Corrupt`] for a chain that holds this file; [`Error::Limit`] for a chain over the
    /// depth cap or a locator that does not fit the metadata region or one log entry.
    pub fn open_child(
        store: T,
        parent: Image<P>,
        identity: &SessionIdentity,
        paths: Option<&ParentPaths<'_>>,
        options: &SessionOptions,
    ) -> Result<Self, Error> {
        Self::start(store, Some(parent), identity, paths, options)
    }

    fn start(
        store: T,
        parent: Option<Image<P>>,
        identity: &SessionIdentity,
        paths: Option<&ParentPaths<'_>>,
        options: &SessionOptions,
    ) -> Result<Self, Error> {
        // Reading only, up to `update_headers`.
        let image = Image::open(store, &options.open.with_log_replay(true))?;
        image.validate_bat(options.max_bat_entries, options.max_bat_blocks)?;
        check_identity(&image, identity)?;
        match &parent {
            Some(parent) => check_chain(&image, parent, identity, options)?,
            None if image.has_parent() => {
                return Err(Error::Invalid("differencing image needs its parent"));
            }
            None => {}
        }
        let len = image.backing().len();
        if image.reserved().iter().any(|&(o, l)| o + l > len) {
            return Err(Error::Invalid("structure past the end of the file"));
        }
        // Enough for every header update a session makes: two each for the open, the replay, the
        // log, the data GUID and the close.
        if image.header().sequence_number.checked_add(16).is_none() {
            return Err(Error::Limit("header sequence number"));
        }
        let locator = match paths {
            Some(paths) => LocatorUpdate::plan(&image, paths)?,
            None => None,
        };
        let (image, overlay) = image.into_plain();
        if let Some(overlay) = &overlay {
            check_replay(overlay, image.header(), options.open.max_file_len())?;
        }
        // From the file, not from under the log.
        let slot = header::read_current(image.backing())?.slot;

        let mut session = Self {
            image,
            parent: parent.map(Box::new),
            slot,
            identity: *identity,
            data_write_published: false,
            log: None,
            dirty: false,
            poisoned: false,
            running: 0,
            max_file_len: options.open.max_file_len(),
        };
        // Headers first (2.2.2.1), with the log left where it is.
        let file_write_guid = identity.file_write_guid;
        session.update_headers(|h| h.file_write_guid = file_write_guid)?;
        if let Some(overlay) = overlay {
            session.apply(&overlay)?;
            // The file holds the log's updates, stably: leave the log.
            session.update_headers(|h| h.log_guid = Guid::ZERO)?;
        }
        if let Some(update) = locator {
            let changes: Vec<Change<'_>> = update
                .sectors
                .iter()
                .map(|(&offset, bytes)| Change::Sector { offset, bytes })
                .collect();
            session.commit(&changes, Visibility::Invisible)?;
            session.image.set_locator(&update.item)?;
        }
        Ok(session)
    }

    /// The current header.
    #[must_use]
    pub const fn header(&self) -> &Header {
        self.image.header()
    }

    /// The virtual disk size in bytes.
    #[must_use]
    pub const fn virtual_size(&self) -> u64 {
        self.image.virtual_size()
    }

    /// The payload block size in bytes.
    #[must_use]
    pub const fn block_size(&self) -> u32 {
        self.image.block_size()
    }

    /// The logical sector size in bytes.
    #[must_use]
    pub const fn logical_sector_size(&self) -> u32 {
        self.image.logical_sector_size()
    }

    /// The parent locator of a differencing image.
    #[must_use]
    pub const fn parent_locator(&self) -> Option<&parent::ParentLocator> {
        self.image.parent_locator()
    }

    /// Whether an earlier failure has ended the session.
    #[must_use]
    pub const fn is_poisoned(&self) -> bool {
        self.poisoned || self.running != 0
    }

    /// Fill `buf` with the bytes of the virtual disk at `offset`.
    ///
    /// # Errors
    ///
    /// As [`Image::read_at`]; [`Error::Invalid`] on a poisoned session.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        if self.is_poisoned() {
            return Err(POISONED);
        }
        let plan = self.image.plan_read(offset, buf.len() as u64)?;
        let mut pos = offset;
        let mut rest = buf;
        for extent in plan {
            let extent = extent?;
            let n = usize::try_from(extent.len()).map_err(|_| Error::Limit("read length"))?;
            let (head, tail) = core::mem::take(&mut rest).split_at_mut(n);
            match extent {
                Extent::Zero { .. } => head.fill(0),
                Extent::File { offset: at, .. } => self.image.backing().read_at(at, head)?,
                Extent::Parent { .. } => {
                    let parent = self
                        .parent
                        .as_deref()
                        .ok_or(Error::Unsupported("parent not opened"))?;
                    // A child may be larger than its parent; the rest reads as zeros, as the
                    // reader has it.
                    let left = parent.virtual_size().saturating_sub(pos);
                    let within = usize::try_from(left).map_or(n, |l| l.min(n));
                    let (from_parent, beyond) = head.split_at_mut(within);
                    if !from_parent.is_empty() {
                        parent.read_at(pos, from_parent)?;
                    }
                    beyond.fill(0);
                }
            }
            pos += n as u64;
            rest = tail;
        }
        Ok(())
    }

    /// Write `data` to the virtual disk at `offset`. Both the offset and the length are multiples of
    /// the [logical sector size](Self::logical_sector_size).
    ///
    /// A block that holds data already is written in place, with no flush and no log entry. Another
    /// block is appended to the file (2.5.1.1); in a child a write that does not fill it makes it
    /// partially present, its sector bitmap saying which sectors are this file's (2.4). The first
    /// write of a session publishes the new `DataWriteGuid` before anything else.
    ///
    /// The bytes are visible to [`read_at`](Self::read_at) on return and durable only after
    /// [`flush`](Self::flush) or [`close`](Self::close).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a range that is not aligned or passes the end of the virtual disk, and
    /// on a poisoned session; these write nothing and leave the session as it was. The store's
    /// errors, and [`Error::Limit`] when the file would pass the
    /// [size cap](crate::disk::OpenOptions::with_max_file_len), poison the session; part of the
    /// data may then have been written.
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<(), Error> {
        if self.is_poisoned() {
            return Err(POISONED);
        }
        let sector = u64::from(self.logical_sector_size());
        let len = data.len() as u64;
        if offset % sector != 0 || len % sector != 0 {
            return Err(Error::Invalid(
                "write not aligned to the logical sector size",
            ));
        }
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.virtual_size())
        {
            return Err(Error::Invalid("write past the end of the virtual disk"));
        }
        if data.is_empty() {
            return Ok(());
        }
        self.operation(|s| {
            s.mark_visible_change()?;
            let block_size = u64::from(s.block_size());
            let mut pos = offset;
            let mut rest = data;
            while !rest.is_empty() {
                let within = pos % block_size;
                let n = usize::try_from(block_size - within)
                    .map_or(rest.len(), |room| room.min(rest.len()));
                let (piece, tail) = rest.split_at(n);
                s.write_block(pos / block_size, within, piece)?;
                pos += n as u64;
                rest = tail;
            }
            Ok(())
        })
    }

    /// The part of a write that falls in one block, starting `within` bytes into it.
    fn write_block(&mut self, block: u64, within: u64, data: &[u8]) -> Result<(), Error> {
        let bat = *self.image.bat();
        let geometry = *bat.geometry();
        let entry = bat.payload_entry(self.image.backing(), block)?;
        let block_size = u64::from(geometry.block_size());
        let sector = u64::from(geometry.logical_sector_size());
        // The block's bits in the sector bitmap of its chunk. A block is at least 256 sectors and a
        // power of two of them, so its bits are whole bytes.
        let chunk = block / geometry.chunk_ratio();
        let bits = block_size / sector;
        let first_bit = (block % geometry.chunk_ratio()) * bits;
        let written = within / sector..(within + data.len() as u64) / sector;

        match (entry.state, entry.file_offset) {
            (PayloadState::FullyPresent, Some(at)) => self.write_raw(at + within, data),
            (PayloadState::PartiallyPresent, Some(at)) => {
                // Invisible until its bit is set, which is published after it is flushed.
                self.write_raw(at + within, data)?;
                let bitmap = bat
                    .bitmap_entry(self.image.backing(), chunk)?
                    .file_offset
                    .ok_or(Error::Corrupt(
                        "partially present block without a sector bitmap block",
                    ))?;
                let from = written.start / 8;
                let len = usize::try_from(written.end.div_ceil(8) - from)
                    .map_err(|_| Error::Limit("sector bitmap"))?;
                let bytes_at = bitmap + first_bit / 8 + from;
                let mut old = alloc::vec![0u8; len];
                self.image.backing().read_at(bytes_at, &mut old)?;
                let mut new = old.clone();
                set_bits(&mut new, written.start - from * 8..written.end - from * 8);
                if new == old {
                    return Ok(());
                }
                let mut changed = Pending::new();
                patch(&mut changed, self.image.backing(), bytes_at, &new)?;
                self.stage(changed)
            }
            (state, _) => {
                // The new block reads as zeros around the data.
                let at = self.extend(block_size)?;
                self.write_raw(at + within, data)?;
                let start = block * block_size;
                let fills = within == 0
                    && data.len() as u64 == block_size.min(geometry.virtual_disk_size() - start);
                // Only a block that defers to the parent keeps deferring where it is not written.
                let partial =
                    state == PayloadState::NotPresent && self.image.has_parent() && !fills;
                let mut changed = Pending::new();
                if partial {
                    let bitmap = if let Some(offset) =
                        bat.bitmap_entry(self.image.backing(), chunk)?.file_offset
                    {
                        offset
                    } else {
                        let offset = self.extend(MIB)?;
                        let index = geometry
                            .bitmap_entry_index(chunk)
                            .ok_or(Error::Invalid("sector bitmap block index"))?;
                        let value = PRESENT | ((offset / MIB) << 20);
                        let at = bat.entry_at(index);
                        patch(&mut changed, self.image.backing(), at, &value.to_le_bytes())?;
                        offset
                    };
                    // The whole range: a bit left from before must not claim an unwritten sector.
                    let len =
                        usize::try_from(bits / 8).map_err(|_| Error::Limit("sector bitmap"))?;
                    let mut range = alloc::vec![0u8; len];
                    set_bits(&mut range, written);
                    let to = bitmap + first_bit / 8;
                    patch(&mut changed, self.image.backing(), to, &range)?;
                }
                let index = geometry
                    .payload_entry_index(block)
                    .ok_or(Error::Invalid("payload block index"))?;
                let state = if partial { PARTIALLY_PRESENT } else { PRESENT };
                let value = state | ((at / MIB) << 20);
                let to = bat.entry_at(index);
                patch(&mut changed, self.image.backing(), to, &value.to_le_bytes())?;
                self.stage(changed)
            }
        }
    }

    /// Add one block's metadata changes to those not yet published, publishing these first when
    /// both would not fit one log entry.
    fn stage(&mut self, changed: Pending) -> Result<(), Error> {
        let most = self.max_changes_per_commit();
        let pending = self.image.pending_mut().ok_or(POISONED)?;
        let added = changed.keys().filter(|&k| !pending.contains_key(k)).count();
        // `changed` was built over the pending sectors, so it stays right once they are in the file.
        if (pending.len() + added) as u64 > most {
            self.publish()?;
        }
        self.image.pending_mut().ok_or(POISONED)?.extend(changed);
        Ok(())
    }

    /// Commit the metadata changes collected so far.
    fn publish(&mut self) -> Result<(), Error> {
        let pending = self
            .image
            .pending_mut()
            .map(core::mem::take)
            .unwrap_or_default();
        let changes: Vec<Change<'_>> = pending
            .iter()
            .map(|(&offset, bytes)| Change::Sector { offset, bytes })
            .collect();
        self.commit(&changes, Visibility::Visible)
    }

    /// Publish what is pending, if anything, and leave every write so far stable.
    fn settle(&mut self) -> Result<(), Error> {
        if self.image.has_pending() {
            // The commit ends with a flush.
            self.publish()
        } else {
            self.flush_store()
        }
    }

    /// Make every write so far stable.
    ///
    /// # Errors
    ///
    /// The store's error, which poisons the session.
    pub fn flush(&mut self) -> Result<(), Error> {
        self.operation(Self::settle)
    }

    /// Flush, then mark the log empty in both headers, and give the store back.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] on a poisoned session; the store's errors. Either way the store is
    /// dropped: open the image again.
    pub fn close(mut self) -> Result<T, Error> {
        self.operation(|s| {
            s.settle()?;
            if s.log.is_some() {
                s.update_headers(|h| h.log_guid = Guid::ZERO)?;
            }
            Ok(())
        })?;
        Ok(self.image.into_store())
    }

    /// Give the store back without closing: nothing is written or flushed, and writes since the
    /// last [`flush`](Self::flush) may be lost. A log in use stays in use, and the next open replays
    /// it.
    #[must_use]
    pub fn into_store(self) -> T {
        self.image.into_store()
    }

    /// What every public method that writes goes through: refused on a poisoned session, and `f`
    /// runs [`guarded`](Self::guarded).
    pub(crate) fn operation<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<R, Error>,
    ) -> Result<R, Error> {
        if self.is_poisoned() {
            return Err(POISONED);
        }
        self.guarded(f)
    }

    /// Run `f` so that a failure, or a panic, leaves the session poisoned. Calls nest: the steps
    /// of an operation guard themselves.
    fn guarded<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, Error>) -> Result<R, Error> {
        if self.poisoned {
            return Err(POISONED);
        }
        self.running += 1;
        let result = f(self);
        self.running -= 1;
        // Sticky: a caller that drops an inner error does not clear it.
        self.poisoned |= result.is_err();
        result
    }

    /// Append `len` bytes, rounded up to 1 MB, at the first 1 MB boundary that is past the end of
    /// the file and of every region and the log. Returns their offset; they read as zeros, and
    /// are not stable before a flush.
    pub(crate) fn extend(&mut self, len: u64) -> Result<u64, Error> {
        if self.poisoned {
            return Err(POISONED);
        }
        let (at, end) = self.next_extent(len)?;
        self.guarded(|s| s.set_len(end))?;
        Ok(at)
    }

    /// Where `len` more bytes go, and the file length they make.
    fn next_extent(&self, len: u64) -> Result<(u64, u64), Error> {
        let used = self
            .image
            .reserved()
            .iter()
            .map(|&(o, l)| o + l)
            .max()
            .unwrap_or(0);
        let at = self
            .image
            .backing()
            .len()
            .max(used)
            .checked_next_multiple_of(MIB);
        let end = at
            .zip(len.checked_next_multiple_of(MIB))
            .and_then(|(at, len)| at.checked_add(len))
            .filter(|&end| end <= self.max_file_len);
        at.zip(end).ok_or(Error::Limit("image size"))
    }

    /// Write bytes that no log entry covers: a payload or sector bitmap block, inside the file and
    /// clear of every region and the log. Not for a range a commit has changed.
    pub(crate) fn write_raw(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        if self.poisoned {
            return Err(POISONED);
        }
        self.check_target(offset, buf.len() as u64)?;
        if self
            .image
            .reserved()
            .iter()
            .any(|&(o, l)| offset < o + l && o < offset + buf.len() as u64)
        {
            return Err(Error::Invalid("data write over a structure"));
        }
        self.guarded(|s| s.write(offset, buf))
    }

    /// Publish the session's `DataWriteGuid`, once, before the first change a reader could see.
    pub(crate) fn mark_visible_change(&mut self) -> Result<(), Error> {
        if self.poisoned {
            return Err(POISONED);
        }
        if self.data_write_published {
            return Ok(());
        }
        let guid = self.identity.data_write_guid;
        self.guarded(|s| s.update_headers(|h| h.data_write_guid = guid))?;
        self.data_write_published = true;
        Ok(())
    }

    /// The most [`Change`]s one [`commit`](Self::commit) takes, whatever their kind: 126 for a
    /// 1 MB log.
    pub(crate) fn max_changes_per_commit(&self) -> u64 {
        let sectors = logwrite::max_entry_sectors(self.log_length());
        let mut n = sectors.saturating_sub(1);
        while n > 0 && logwrite::entry_sectors(n, n) > sectors {
            n -= 1;
        }
        n
    }

    fn log_length(&self) -> u64 {
        match u64::from(self.header().log_length) {
            0 => NEW_LOG_LENGTH,
            n => n,
        }
    }

    /// Make `changes` through the log, atomically: after a crash the image holds all of them or
    /// none (2.3). They are 4 KB aligned, lie past the first 1 MB, inside the file and clear of
    /// the log, and do not overlap each other.
    ///
    /// On return they are applied and stable. An argument that is refused leaves the session as it
    /// was; [`Error::Limit`] means the set is too large for one entry, and the caller has to split
    /// it into sets that each leave a valid image.
    pub(crate) fn commit(
        &mut self,
        changes: &[Change<'_>],
        visibility: Visibility,
    ) -> Result<(), Error> {
        if self.poisoned {
            return Err(POISONED);
        }
        if changes.is_empty() {
            return Ok(());
        }
        let data = changes
            .iter()
            .filter(|c| matches!(c, Change::Sector { .. }))
            .count();
        if logwrite::entry_sectors(changes.len() as u64, data as u64)
            > logwrite::max_entry_sectors(self.log_length())
        {
            return Err(Error::Limit("log entry over half the log"));
        }
        let mut extents = Vec::with_capacity(changes.len());
        for c in changes {
            if c.offset() % SECTOR != 0 || c.len() % SECTOR != 0 || c.len() == 0 {
                return Err(Error::Invalid("log change alignment"));
            }
            self.check_target(c.offset(), c.len())?;
            extents.push((c.offset(), c.len()));
        }
        extents.sort_unstable();
        if extents.windows(2).any(|w| w[0].0 + w[0].1 > w[1].0) {
            return Err(Error::Invalid("log changes overlap"));
        }
        if visibility == Visibility::Visible {
            self.mark_visible_change()?;
        }
        self.guarded(|s| s.log_and_apply(changes))
    }

    /// A range that may be changed: past the header section, inside the file, clear of the log.
    fn check_target(&self, offset: u64, len: u64) -> Result<(), Error> {
        let h = self.header();
        let file = self.image.backing().len();
        let end = offset
            .checked_add(len)
            .filter(|&end| offset >= MIB && end <= file)
            .ok_or(Error::Invalid("write outside the file"))?;
        // A zero `LogLength` is no log (2.2.2): its offset names nothing to stay clear of.
        if h.log_length != 0
            && offset < h.log_offset + u64::from(h.log_length)
            && h.log_offset < end
        {
            return Err(Error::Invalid("write over the log"));
        }
        Ok(())
    }

    fn log_and_apply(&mut self, changes: &[Change<'_>]) -> Result<(), Error> {
        // FlushedFileOffset and LastFileOffset are multiples of 1 MB (2.3.1.1), so the file is.
        let len = self.image.backing().len();
        let rounded = len
            .checked_next_multiple_of(MIB)
            .ok_or(Error::Limit("image size"))?;
        if rounded != len {
            self.set_len(rounded)?;
        }
        // Data and length are stable before the entry that speaks of them.
        if self.dirty {
            self.flush_store()?;
        }
        let mut ring = match self.log {
            Some(ring) => ring,
            None => self.start_log()?,
        };
        let file = self.image.backing().len();
        let entry = logwrite::encode_entry(
            changes,
            &EntryFields {
                log_guid: self.identity.log_guid,
                sequence: ring.sequence,
                // Less than the log length, which is a `u32`.
                tail: u32::try_from(ring.next).map_err(|_| Error::Limit("log position"))?,
                flushed_file_offset: file,
                last_file_offset: file,
            },
        )?;
        // The entry may wrap past the end of the ring.
        let room = usize::try_from(ring.length - ring.next).unwrap_or(usize::MAX);
        let (first, rest) = entry.split_at(entry.len().min(room));
        self.write(ring.offset + ring.next, first)?;
        if !rest.is_empty() {
            self.write(ring.offset, rest)?;
        }
        self.flush_store()?;
        ring.next = (ring.next + entry.len() as u64) % ring.length;
        ring.sequence = ring
            .sequence
            .checked_add(1)
            .ok_or(Error::Limit("log sequence number"))?;
        self.log = Some(ring);

        for change in changes {
            match *change {
                Change::Sector { offset, bytes } => self.write(offset, bytes)?,
                Change::Zero { offset, len } => self.zero(offset, len)?,
            }
        }
        self.flush_store()
    }

    /// Put an empty entry in the log region, then name it in the headers, so that a non-zero
    /// `LogGuid` never stands without a valid entry (2.3.3).
    ///
    /// Both headers hold a zero `LogGuid` here, so no live log space is overwritten.
    fn start_log(&mut self) -> Result<Ring, Error> {
        let h = *self.header();
        let (offset, length, fresh) = if h.log_length == 0 {
            let (at, end) = self.next_extent(NEW_LOG_LENGTH)?;
            self.set_len(end)?;
            self.flush_store()?;
            (at, NEW_LOG_LENGTH, true)
        } else {
            (h.log_offset, u64::from(h.log_length), false)
        };
        // Above the numbers of any earlier session, whose entries may still lie in the region:
        // header sequence numbers only grow.
        let sequence = h
            .sequence_number
            .checked_mul(1 << 32)
            .unwrap_or(h.sequence_number);
        let file = self.image.backing().len();
        let entry = logwrite::encode_entry(
            &[],
            &EntryFields {
                log_guid: self.identity.log_guid,
                sequence,
                tail: 0,
                flushed_file_offset: file - file % MIB,
                last_file_offset: file,
            },
        )?;
        self.write(offset, &entry)?;
        self.flush_store()?;
        let guid = self.identity.log_guid;
        let log_length = u32::try_from(length).map_err(|_| Error::Limit("log length"))?;
        self.update_headers(|h| {
            h.log_guid = guid;
            h.log_offset = offset;
            h.log_length = log_length;
            h.log_version = header::SUPPORTED_LOG_VERSION;
        })?;
        if fresh {
            self.image.add_reserved(offset, length);
        }
        Ok(Ring {
            offset,
            length,
            next: entry.len() as u64 % length,
            sequence: sequence
                .checked_add(1)
                .ok_or(Error::Limit("log sequence number"))?,
        })
    }

    /// Write the replayed log into the file, extend it and flush (2.3.3). Only the visible part of
    /// each write is written, so the work is bounded by the file, and doing it again after a cut
    /// gives the same file.
    fn apply(&mut self, overlay: &Overlay) -> Result<(), Error> {
        let len = self.image.backing().len();
        let end = overlay
            .virtual_len()
            .checked_next_multiple_of(MIB)
            .ok_or(Error::Limit("image size"))?;
        if end > len {
            self.set_len(end)?;
        }
        for (at, n, data) in overlay.writes() {
            match data {
                Some(bytes) => self.write(at, bytes)?,
                // Beyond the old length the growth already reads as zeros.
                None => self.zero(at, n.min(len.saturating_sub(at)))?,
            }
        }
        self.flush_store()
    }

    /// Publish a header change: written to the slot that is not current and flushed, then the same
    /// to the other (2.2.2.1), so that both are up to date and one is always whole.
    fn update_headers(&mut self, change: impl Fn(&mut Header)) -> Result<(), Error> {
        for _ in 0..2 {
            let mut next = *self.header();
            change(&mut next);
            next.sequence_number = next
                .sequence_number
                .checked_add(1)
                .ok_or(Error::Limit("header sequence number"))?;
            let (slot, at) = match self.slot {
                HeaderSlot::First => (HeaderSlot::Second, HEADER_2_OFFSET),
                HeaderSlot::Second => (HeaderSlot::First, HEADER_1_OFFSET),
            };
            let bytes = write::encode_header(&next);
            self.write(at, &bytes)?;
            self.flush_store()?;
            next.checksum = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            self.image.set_header(next);
            self.slot = slot;
        }
        Ok(())
    }

    // The three store operations. Nothing else touches the store.

    fn write(&mut self, offset: u64, buf: &[u8]) -> Result<(), Error> {
        self.dirty = true;
        self.image.store_mut()?.write_at(offset, buf)
    }

    fn set_len(&mut self, len: u64) -> Result<(), Error> {
        self.dirty = true;
        self.image.store_mut()?.set_len(len)?;
        self.image.set_file_len(len);
        Ok(())
    }

    fn flush_store(&mut self) -> Result<(), Error> {
        self.image.store_mut()?.flush()?;
        self.dirty = false;
        Ok(())
    }

    fn zero(&mut self, mut offset: u64, mut len: u64) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let zeros = alloc::vec![0u8; ZERO_PIECE];
        while len > 0 {
            let n = usize::try_from(len).map_or(ZERO_PIECE, |l| l.min(ZERO_PIECE));
            self.write(offset, &zeros[..n])?;
            offset += n as u64;
            len -= n as u64;
        }
        Ok(())
    }
}

fn check_identity<S: ByteSource>(
    image: &Image<S>,
    identity: &SessionIdentity,
) -> Result<(), Error> {
    let h = image.header();
    for (new, old) in [
        (identity.file_write_guid, h.file_write_guid),
        (identity.data_write_guid, h.data_write_guid),
        (identity.log_guid, h.log_guid),
    ] {
        if new.is_zero() {
            return Err(Error::Invalid("zero GUID"));
        }
        if new == old {
            return Err(Error::Invalid("new GUID equals the one it replaces"));
        }
    }
    Ok(())
}

fn check_chain<S: ByteSource, P: ByteSource>(
    child: &Image<S>,
    parent: &Image<P>,
    identity: &SessionIdentity,
    options: &SessionOptions,
) -> Result<(), Error> {
    let locator = child
        .parent_locator()
        .ok_or(Error::Invalid("image is not differencing"))?;
    locator.vhdx()?.check_linkage(parent.data_write_guid())?;
    if parent.logical_sector_size() != child.logical_sector_size() {
        return Err(Error::Invalid("parent logical sector size differs"));
    }
    if identity.data_write_guid == parent.data_write_guid() {
        return Err(Error::Invalid("child DataWriteGuid equals the parent's"));
    }
    let mut link = Some(parent);
    // The child is the first file of the chain.
    let mut depth = 1usize;
    while let Some(image) = link {
        depth = depth.saturating_add(1);
        if depth > options.open.max_chain_depth() {
            return Err(Error::Limit("parent chain depth"));
        }
        if crate::log::needed(image.header()) {
            return Err(Error::Unsupported("parent with a pending log"));
        }
        if image.file_write_guid() == child.file_write_guid() {
            return Err(Error::Corrupt("parent chain loop"));
        }
        if image.file_write_guid() == identity.file_write_guid {
            return Err(Error::Invalid("child FileWriteGuid equals an ancestor's"));
        }
        if image.has_parent() && image.parent().is_none() {
            return Err(Error::Invalid("parent chain not opened"));
        }
        link = image.parent();
    }
    Ok(())
}

/// A replayed write may change anything but the headers, and not the log it is read from; the file
/// it leaves, a multiple of 1 MB, stays within the size cap.
fn check_replay(overlay: &Overlay, header: &Header, max_file_len: u64) -> Result<(), Error> {
    if overlay
        .virtual_len()
        .checked_next_multiple_of(MIB)
        .is_none_or(|len| len > max_file_len)
    {
        return Err(Error::Limit("image size"));
    }
    let log_end = header.log_offset + u64::from(header.log_length);
    for (at, n, _) in overlay.writes() {
        if at < HEADERS_END {
            return Err(Error::Invalid("log writes over the headers"));
        }
        if at < log_end && header.log_offset < at + n {
            return Err(Error::Invalid("log writes over itself"));
        }
    }
    Ok(())
}

/// New parent locator paths as the sectors of the metadata region they change.
struct LocatorUpdate {
    item: Vec<u8>,
    sectors: Pending,
}

impl LocatorUpdate {
    /// `None` when the image already holds these paths. Nothing is written.
    fn plan<S: ByteSource>(
        image: &Image<S>,
        paths: &ParentPaths<'_>,
    ) -> Result<Option<Self>, Error> {
        let old = image
            .parent_locator()
            .ok_or(Error::Invalid("image is not differencing"))?;
        write::check_paths(paths)?;
        let keys = [
            (parent::KEY_RELATIVE_PATH, paths.relative),
            (parent::KEY_VOLUME_PATH, paths.volume),
            (parent::KEY_ABSOLUTE_WIN32_PATH, paths.absolute_win32),
        ];
        if keys.iter().all(|&(key, path)| old.get(key) == path) {
            return Ok(None);
        }
        // Every other entry is kept as it is, `parent_linkage` first among them.
        let mut pairs: Vec<(&str, &str)> = old
            .entries()
            .iter()
            .filter(|e| !keys.iter().any(|&(key, _)| key == e.key))
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        pairs.extend(keys.iter().filter_map(|&(key, path)| Some((key, path?))));
        let item = write::encode_locator_pairs(&pairs)?;
        let length = u32::try_from(item.len())
            .ok()
            .filter(|&n| n <= meta::MAX_ITEM_LENGTH)
            .ok_or(Error::Limit("parent locator"))?;

        let source = image.backing();
        let h = image.header();
        let log = (h.log_length != 0).then_some((h.log_offset, u64::from(h.log_length)));
        let region = region::read(source)?.table.resolve(log)?.metadata;
        let mut raw = alloc::vec![0u8; meta::TABLE_LEN];
        source.read_at(region.offset, &mut raw)?;
        let raw: &[u8; meta::TABLE_LEN] =
            raw.as_slice().try_into().map_err(|_| Error::Truncated)?;
        let table = MetadataTable::parse(raw)?;
        table.check_within_region(region.length)?;
        let (index, entry) = table
            .entries()
            .iter()
            .enumerate()
            .find(|(_, e)| !e.is_user && e.item_id == Guid::ITEM_PARENT_LOCATOR)
            .ok_or(Error::Invalid("missing known metadata item"))?;

        // In place when it fits, else the first gap that holds it.
        let offset = if length <= entry.length {
            u64::from(entry.offset)
        } else {
            let mut others: Vec<(u64, u64)> = table
                .entries()
                .iter()
                .enumerate()
                .filter(|&(i, e)| i != index && e.length != 0)
                .map(|(_, e)| (u64::from(e.offset), u64::from(e.length)))
                .collect();
            others.sort_unstable();
            let mut free = u64::from(meta::MIN_ITEM_OFFSET);
            for (o, l) in others {
                if o >= free + u64::from(length) {
                    break;
                }
                free = free.max(o + l);
            }
            if free + u64::from(length) > region.length {
                return Err(Error::Limit("metadata region full"));
            }
            free
        };
        let new_offset = u32::try_from(offset).map_err(|_| Error::Limit("metadata"))?;

        let mut sectors = Pending::new();
        let at = meta::TABLE_HEADER_SIZE + index * meta::TABLE_ENTRY_SIZE;
        let mut fields = [0u8; 8];
        fields[..4].copy_from_slice(&new_offset.to_le_bytes());
        fields[4..].copy_from_slice(&length.to_le_bytes());
        patch(
            &mut sectors,
            source,
            region.offset + at as u64 + 16,
            &fields,
        )?;
        patch(&mut sectors, source, region.offset + offset, &item)?;

        // One entry, checked here so that nothing is written for a set that cannot be.
        let n = sectors.len() as u64;
        let log_length = if h.log_length == 0 {
            NEW_LOG_LENGTH
        } else {
            u64::from(h.log_length)
        };
        if logwrite::entry_sectors(n, n) > logwrite::max_entry_sectors(log_length) {
            return Err(Error::Limit("log entry over half the log"));
        }
        Ok(Some(Self { item, sectors }))
    }
}

/// Lay `bytes` at `offset` over `sectors`, reading each from `source` when first touched.
fn patch<S: ByteSource + ?Sized>(
    sectors: &mut Pending,
    source: &S,
    mut offset: u64,
    mut bytes: &[u8],
) -> Result<(), Error> {
    while !bytes.is_empty() {
        let start = offset - offset % SECTOR;
        let within = usize::try_from(offset - start).map_err(|_| Error::Truncated)?;
        let n = (SECTOR_SIZE - within).min(bytes.len());
        if let alloc::collections::btree_map::Entry::Vacant(e) = sectors.entry(start) {
            let mut sector = Box::new([0u8; SECTOR_SIZE]);
            source.read_at(start, sector.as_mut_slice())?;
            e.insert(sector);
        }
        if let Some(sector) = sectors.get_mut(&start) {
            sector[within..within + n].copy_from_slice(&bytes[..n]);
        }
        offset += n as u64;
        bytes = &bytes[n..];
    }
    Ok(())
}

/// Set the bits of `range`, which lies inside `bytes`: bit 0 of byte 0 is the first (2.4).
fn set_bits(bytes: &mut [u8], range: core::ops::Range<u64>) {
    for bit in range {
        if let Some(byte) = usize::try_from(bit / 8).ok().and_then(|i| bytes.get_mut(i)) {
            *byte |= 1 << (bit % 8);
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
