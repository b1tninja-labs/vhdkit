//! The virtual-disk reader: where the bytes of a virtual range are (sections 2.4, 2.5, 2.5.1.1).
//!
//! [`Image::open`] reads the structures in the order the specification gives them (file type
//! identifier, current header, region table, metadata, BAT geometry, parent locator), refuses an
//! image whose log must be replayed unless the caller asked for a replay in memory, and never
//! writes. A read is planned as a lazy iterator of [`Extent`]s that tile the requested range
//! ([`Image::plan_read`]), never as a copy: a run of zeros is one extent however long it is.
//! [`Image::read_at`] fills a caller buffer from the plan.
//!
//! Block policy (2.5.1.1): a zero block reads as zeros; a block that is not present reads as zeros in
//! a fixed or dynamic image and defers to the parent in a differencing image; an undefined or
//! unmapped block has several permitted behaviours and this reader picks zeros (Appendix A note 11:
//! returning old data could leak private data); a fully present block reads from the file and its
//! sector bitmap is never consulted; a partially present block (differencing only) takes each
//! sector from this file when its bit in the sector bitmap is 1 and from the parent when it is 0
//! (2.4, bit 0 of byte 0 describes the first sector).
//!
//! A differencing image's parents are found by a [`ParentOpener`] the caller supplies; this crate
//! never opens a path. [`Image::open_chain`] walks the chain iteratively with a depth cap and a seen
//! set, keyed on each file's header `FileWriteGuid` (Windows gives a differencing child its parent's
//! Virtual Disk ID).

use core::fmt;

use alloc::boxed::Box;
#[cfg(feature = "write")]
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::bat::{Bat, EntryWindow, Geometry, PayloadState, SECTOR_BITMAP_BLOCK_SIZE};
use crate::header::{self, FileTypeIdentifier, Header};
use crate::log::{self, Overlay, ReplayLimits};
use crate::meta::Metadata;
use crate::parent::{self, Candidate, ChainGuard, ParentLocator};
use crate::region;
use crate::source::read_array;
use crate::{ByteSource, Error, Guid};

/// The largest source this reader accepts by default: 2^50 bytes, a generous bound (owner decision D6
/// may lower it).
pub const DEFAULT_MAX_FILE_LEN: u64 = 1 << 50;

/// The deepest parent chain accepted by default, the child included.
pub const DEFAULT_MAX_CHAIN_DEPTH: usize = parent::DEFAULT_MAX_DEPTH;

/// Where a run of virtual-disk bytes comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    /// The run reads as zeros: a zero block, or an unallocated block under the zeros policy
    /// (2.5.1.1 and Appendix A note 11).
    Zero {
        /// Length of the run in bytes.
        len: u64,
    },
    /// The run is stored in this file.
    File {
        /// File offset of the first byte.
        offset: u64,
        /// Length of the run in bytes.
        len: u64,
    },
    /// The run is defined by the parent of a differencing image (2.5.1.1). It sits at the same
    /// virtual offset in the parent.
    Parent {
        /// Length of the run in bytes.
        len: u64,
    },
}

impl Extent {
    /// The length of the run in bytes.
    #[must_use]
    pub const fn len(&self) -> u64 {
        match *self {
            Self::Zero { len } | Self::File { len, .. } | Self::Parent { len } => len,
        }
    }

    /// Whether the run is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// How an image is opened. Every limit is a named constant with a builder method to lower it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenOptions {
    replay_log: bool,
    replay_limits: ReplayLimits,
    max_file_len: u64,
    max_chain_depth: usize,
    chain_overlay_budget: Option<u64>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            replay_log: false,
            replay_limits: ReplayLimits::default(),
            max_file_len: DEFAULT_MAX_FILE_LEN,
            max_chain_depth: DEFAULT_MAX_CHAIN_DEPTH,
            chain_overlay_budget: None,
        }
    }
}

impl OpenOptions {
    /// The defaults: no log replay (an image that needs one is refused), the default caps.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replay the log in memory when the image needs it. The file is never written (2.3.3,
    /// Appendix A note 5).
    #[must_use]
    pub const fn with_log_replay(mut self, replay: bool) -> Self {
        self.replay_log = replay;
        self
    }

    /// The limits of the replay.
    #[must_use]
    pub const fn with_replay_limits(mut self, limits: ReplayLimits) -> Self {
        self.replay_limits = limits;
        self
    }

    /// Refuse a source longer than `bytes`.
    #[must_use]
    pub const fn with_max_file_len(mut self, bytes: u64) -> Self {
        self.max_file_len = bytes;
        self
    }

    #[cfg(feature = "write")]
    pub(crate) const fn max_file_len(&self) -> u64 {
        self.max_file_len
    }

    #[cfg(feature = "write")]
    pub(crate) const fn max_chain_depth(&self) -> usize {
        self.max_chain_depth
    }

    /// Allow at most `depth` files in a parent chain, the child included.
    #[must_use]
    pub const fn with_max_chain_depth(mut self, depth: usize) -> Self {
        self.max_chain_depth = depth;
        self
    }

    /// Cap the overlay memory of a whole parent chain at `bytes`, summed over every file that
    /// replays a log. The default is no chain-wide cap (`None`): each file is held only to the
    /// per-file cap of [`ReplayLimits`], so a chain of `max_chain_depth` files may hold that many
    /// times the per-file cap. A file whose replay would take the total over `bytes` fails with
    /// [`Error::Limit`].
    #[must_use]
    pub const fn with_chain_overlay_budget(mut self, bytes: u64) -> Self {
        self.chain_overlay_budget = Some(bytes);
        self
    }
}

/// Supplies the parent of a differencing image. The library hands over the candidate paths in the
/// order [MS-VHDX] 2.6.2.6.3 gives and never opens one itself.
pub trait ParentOpener<S> {
    /// Try the candidates in order and return the first source that opens, or `None` when none does.
    ///
    /// # Errors
    ///
    /// Whatever the caller's lookup reports; the chain open stops with it.
    fn open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<S>, Error>;
}

/// The structures every open reads, shared by [`Image`] and the bounded inspection.
pub(crate) struct Structure {
    pub(crate) meta: Metadata,
    pub(crate) bat: Bat,
    pub(crate) locator: Option<ParentLocator>,
    /// `(offset, length)` of every region of the table and of the log, sorted by offset. They do
    /// not overlap ([`region::RegionTable::resolve`] checked), and no block may lie over any.
    pub(crate) reserved: Vec<(u64, u64)>,
}

/// Read the region table, the metadata and the BAT description (2.2.3, 2.5, 2.6) from `src`.
pub(crate) fn read_structure<S: ByteSource + ?Sized>(
    src: &S,
    header: &Header,
) -> Result<Structure, Error> {
    let table = region::read(src)?;
    let log = (header.log_length != 0).then_some((header.log_offset, u64::from(header.log_length)));
    let regions = table.table.resolve(log)?;
    let mut reserved: Vec<(u64, u64)> = table
        .table
        .entries
        .iter()
        .map(|e| (e.file_offset, u64::from(e.length)))
        .chain(log)
        .filter(|&(_, len)| len != 0)
        .collect();
    reserved.sort_unstable();
    let meta = Metadata::read(src, regions.metadata.offset, regions.metadata.length)?;
    let geometry = Geometry::new(
        meta.virtual_disk_size,
        meta.file_parameters.block_size,
        meta.logical_sector_size,
    )?;
    let has_parent = meta.file_parameters.has_parent;
    let bat = Bat::new(
        geometry,
        has_parent,
        regions.bat.offset,
        regions.bat.length,
        src.len(),
    )?;
    let locator = ParentLocator::require(has_parent, meta.parent_locator.as_deref())?;
    Ok(Structure {
        meta,
        bat,
        locator,
        reserved,
    })
}

/// Metadata sectors a writable session has changed and not yet published through its log, by file
/// offset. Reads see them over the file.
#[cfg(feature = "write")]
pub(crate) type Pending = BTreeMap<u64, Box<[u8; log::SECTOR_SIZE]>>;

/// The bytes of the file, with the replayed log over them when it was replayed.
enum Backing<S> {
    Plain(S),
    Replayed {
        base: S,
        overlay: Overlay,
    },
    #[cfg(feature = "write")]
    Writing {
        base: S,
        pending: Pending,
    },
}

impl<S: ByteSource> ByteSource for Backing<S> {
    fn len(&self) -> u64 {
        match self {
            Self::Plain(s) => s.len(),
            Self::Replayed { base, overlay } => overlay.over(base).len(),
            #[cfg(feature = "write")]
            Self::Writing { base, .. } => base.len(),
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        match self {
            Self::Plain(s) => s.read_at(offset, buf),
            Self::Replayed { base, overlay } => overlay.over(base).read_at(offset, buf),
            #[cfg(feature = "write")]
            Self::Writing { base, pending } => {
                base.read_at(offset, buf)?;
                // The read succeeded, so the end is inside the file and cannot wrap.
                let end = offset + buf.len() as u64;
                let from = offset.saturating_sub(log::SECTOR_SIZE as u64 - 1);
                for (&at, sector) in pending.range(from..end) {
                    let (start, stop) = (at.max(offset), (at + log::SECTOR_SIZE as u64).min(end));
                    // Every difference is within a sector or within `buf`.
                    let narrow = |n: u64| usize::try_from(n).map_err(|_| Error::Truncated);
                    if start < stop {
                        let (to, from, n) = (
                            narrow(start - offset)?,
                            narrow(start - at)?,
                            narrow(stop - start)?,
                        );
                        buf[to..to + n].copy_from_slice(&sector[from..from + n]);
                    }
                }
                Ok(())
            }
        }
    }
}

/// An opened VHDX image.
pub struct Image<S> {
    backing: Backing<S>,
    header: Header,
    reserved: Vec<(u64, u64)>,
    meta: Metadata,
    bat: Bat,
    locator: Option<ParentLocator>,
    parent: Option<Box<Image<S>>>,
    replayed: bool,
}

impl<S> fmt::Debug for Image<S> {
    /// Prints the header, the BAT geometry and whether the image is differencing; the byte source
    /// is not printed, so `S` needs no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("header", &self.header)
            .field("geometry", self.bat.geometry())
            .field("has_parent", &self.meta.file_parameters.has_parent)
            .field("replayed", &self.replayed)
            .finish_non_exhaustive()
    }
}

impl<S: ByteSource> Image<S> {
    /// Open one image. A differencing image opens without its parent; reads that need the parent
    /// fail until it is supplied through [`open_chain`](Self::open_chain). The entries of its parent
    /// locator are not checked here, so that the child's own data stays readable when they are bad:
    /// [`ParentLocator::vhdx`] and `open_chain` check them (2.6.2.6.3).
    ///
    /// ```
    #[doc = include_str!("../docs/tiny_image.txt")]
    /// use vhdkit::disk::{Image, OpenOptions};
    ///
    /// let img = Image::open(&image[..], &OpenOptions::new()).unwrap();
    /// assert_eq!(img.virtual_size(), 1 << 20);
    /// assert!(!img.has_parent());
    ///
    /// // A source over `max_file_len` is refused before any byte is read.
    /// let small = OpenOptions::new().with_max_file_len(1024);
    /// assert!(Image::open(&image[..], &small).is_err());
    /// // So is a buffer that holds no image.
    /// assert!(Image::open(&[0u8; 4096][..], &OpenOptions::new()).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Limit`] when the source is over `max_file_len`; [`Error::Unsupported`] when the log
    /// must be replayed and the options do not ask for it; otherwise whatever the structure readers
    /// report for a malformed image.
    pub fn open(source: S, options: &OpenOptions) -> Result<Self, Error> {
        if source.len() > options.max_file_len {
            return Err(Error::Limit("image size"));
        }
        FileTypeIdentifier::read(&source)?;
        let header = header::read_current(&source)?.header;
        header.check_supported()?;
        let (backing, replayed) = if log::needed(&header) {
            if !options.replay_log {
                return Err(Error::Unsupported("log replay required"));
            }
            match log::replay(&source, &header, options.replay_limits)? {
                Some(overlay) => (
                    Backing::Replayed {
                        base: source,
                        overlay,
                    },
                    true,
                ),
                None => (Backing::Plain(source), false),
            }
        } else {
            (Backing::Plain(source), false)
        };
        let st = read_structure(&backing, &header)?;
        Ok(Self {
            backing,
            header,
            reserved: st.reserved,
            meta: st.meta,
            bat: st.bat,
            locator: st.locator,
            parent: None,
            replayed,
        })
    }

    /// Open an image and its whole parent chain through `opener`.
    ///
    /// For each differencing file the locator's candidates go to the opener; the parent it returns
    /// is opened, its header `DataWriteGuid` must match the recorded linkage (2.6.2.6.3), and its
    /// logical sector size must equal the child's. The walk is iterative. Each file enters a
    /// [`ChainGuard`] under its header **`FileWriteGuid`** (not its Virtual Disk ID: Windows gives a differencing child the same Virtual Disk ID and `DataWriteGuid` as its parent), so a file that names itself, or a cycle through
    /// several files, is an error, as is a chain deeper than `max_chain_depth`.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open) for every file, [`Error::Invalid`] for a parent not found, a linkage
    /// mismatch or a sector size mismatch, [`Error::Corrupt`] for a loop and [`Error::Limit`] for a
    /// chain over the depth cap.
    ///
    /// ```
    #[doc = include_str!("../docs/tiny_image.txt")]
    /// use vhdkit::Error;
    /// use vhdkit::disk::{Image, OpenOptions, ParentOpener};
    /// use vhdkit::parent::Candidate;
    ///
    /// /// Looks parents up in a table; this one is empty, so it never finds one.
    /// struct NoParents;
    /// impl<'a> ParentOpener<&'a [u8]> for NoParents {
    ///     fn open_parent(&mut self, candidates: &[Candidate<'_>]) -> Result<Option<&'a [u8]>, Error> {
    ///         // A real opener tries `candidates` in order, by `kind` and `path`.
    ///         let _ = candidates;
    ///         Ok(None)
    ///     }
    /// }
    ///
    /// // A non-differencing image has no parent, so the opener is never asked.
    /// let img = Image::open_chain(&image[..], &OpenOptions::new(), &mut NoParents).unwrap();
    /// assert!(img.parent().is_none());
    /// ```
    pub fn open_chain<O: ParentOpener<S>>(
        source: S,
        options: &OpenOptions,
        opener: &mut O,
    ) -> Result<Self, Error> {
        let mut guard = ChainGuard::new(options.max_chain_depth);
        let mut spent = 0u64;
        let first = Self::open(source, &Self::within_budget(options, spent))?;
        spent = spent.saturating_add(first.overlay_charged());
        guard.enter(first.file_write_guid())?;
        let mut chain = alloc::vec![first];
        while let Some((vp, sector)) = chain.last().and_then(|child| {
            child
                .locator
                .as_ref()
                .map(|l| (l.vhdx(), child.logical_sector_size()))
        }) {
            let vp = vp?;
            let candidates: Vec<Candidate<'_>> = vp.candidates().collect();
            let src = opener
                .open_parent(&candidates)?
                .ok_or(Error::Invalid("parent not found"))?;
            let parent = Self::open(src, &Self::within_budget(options, spent))?;
            spent = spent.saturating_add(parent.overlay_charged());
            vp.check_linkage(parent.data_write_guid())?;
            if parent.logical_sector_size() != sector {
                return Err(Error::Invalid("parent logical sector size differs"));
            }
            guard.enter(parent.file_write_guid())?;
            chain.push(parent);
        }
        let mut next: Option<Box<Self>> = None;
        while let Some(mut image) = chain.pop() {
            image.parent = next.take();
            next = Some(Box::new(image));
        }
        next.map(|b| *b).ok_or(Error::Corrupt("empty chain"))
    }

    /// The options for the next file of a chain: the per-file overlay cap lowered to what the
    /// chain-wide budget has left, when there is a budget.
    fn within_budget(options: &OpenOptions, spent: u64) -> OpenOptions {
        let mut o = *options;
        if let Some(budget) = options.chain_overlay_budget {
            let left = budget.saturating_sub(spent);
            o.replay_limits = o
                .replay_limits
                .with_overlay_cap(o.replay_limits.overlay_cap().min(left));
        }
        o
    }

    /// The overlay memory this file holds, zero when its log was not replayed.
    fn overlay_charged(&self) -> u64 {
        match &self.backing {
            Backing::Plain(_) => 0,
            #[cfg(feature = "write")]
            Backing::Writing { .. } => 0,
            Backing::Replayed { overlay, .. } => overlay.charged(),
        }
    }

    /// The bytes the image is read from, the replayed log over them when there is one.
    #[cfg(feature = "write")]
    pub(crate) const fn backing(&self) -> &impl ByteSource {
        &self.backing
    }

    /// The image over its plain source, and the replayed writes it was read through, which the
    /// caller puts into the file: what was read from the image holds for the file then.
    #[cfg(feature = "write")]
    pub(crate) fn into_plain(self) -> (Self, Option<Overlay>) {
        let (base, overlay) = match self.backing {
            Backing::Plain(base) | Backing::Writing { base, .. } => (base, None),
            Backing::Replayed { base, overlay } => (base, Some(overlay)),
        };
        let mut image = Self {
            backing: Backing::Writing {
                base,
                pending: Pending::new(),
            },
            replayed: false,
            ..self
        };
        let len = image.backing.len();
        image
            .bat
            .set_file_len(overlay.as_ref().map_or(len, Overlay::virtual_len));
        (image, overlay)
    }

    /// The source itself, for writing. Only an image over its plain source has one.
    #[cfg(feature = "write")]
    pub(crate) fn store_mut(&mut self) -> Result<&mut S, Error> {
        match &mut self.backing {
            Backing::Plain(s) | Backing::Writing { base: s, .. } => Ok(s),
            Backing::Replayed { .. } => Err(Error::Invalid("image under a replayed log")),
        }
    }

    #[cfg(feature = "write")]
    pub(crate) fn into_store(self) -> S {
        match self.backing {
            Backing::Plain(s)
            | Backing::Replayed { base: s, .. }
            | Backing::Writing { base: s, .. } => s,
        }
    }

    /// The unpublished metadata of a writable session; `None` before [`into_plain`](Self::into_plain).
    #[cfg(feature = "write")]
    pub(crate) fn pending_mut(&mut self) -> Option<&mut Pending> {
        match &mut self.backing {
            Backing::Writing { pending, .. } => Some(pending),
            Backing::Plain(_) | Backing::Replayed { .. } => None,
        }
    }

    #[cfg(feature = "write")]
    pub(crate) fn has_pending(&self) -> bool {
        matches!(&self.backing, Backing::Writing { pending, .. } if !pending.is_empty())
    }

    #[cfg(feature = "write")]
    pub(crate) const fn bat(&self) -> &Bat {
        &self.bat
    }

    /// `(offset, length)` of every region and of the log, sorted by offset.
    #[cfg(feature = "write")]
    pub(crate) fn reserved(&self) -> &[(u64, u64)] {
        &self.reserved
    }

    #[cfg(feature = "write")]
    pub(crate) fn add_reserved(&mut self, offset: u64, len: u64) {
        self.reserved.push((offset, len));
        self.reserved.sort_unstable();
    }

    #[cfg(feature = "write")]
    pub(crate) fn set_header(&mut self, header: Header) {
        self.header = header;
    }

    #[cfg(feature = "write")]
    pub(crate) fn set_file_len(&mut self, len: u64) {
        self.bat.set_file_len(len);
    }

    #[cfg(feature = "write")]
    pub(crate) fn set_locator(&mut self, item: &[u8]) -> Result<(), Error> {
        self.locator = Some(ParentLocator::parse(item)?);
        self.meta.parent_locator = Some(item.to_vec());
        Ok(())
    }

    /// The current header the image was opened with.
    #[must_use]
    pub const fn header(&self) -> &Header {
        &self.header
    }

    /// The BAT geometry.
    #[must_use]
    pub const fn geometry(&self) -> &Geometry {
        self.bat.geometry()
    }

    /// The virtual disk size in bytes.
    #[must_use]
    pub const fn virtual_size(&self) -> u64 {
        self.meta.virtual_disk_size
    }

    /// The payload block size in bytes.
    #[must_use]
    pub const fn block_size(&self) -> u32 {
        self.meta.file_parameters.block_size
    }

    /// The logical sector size in bytes.
    #[must_use]
    pub const fn logical_sector_size(&self) -> u32 {
        self.meta.logical_sector_size
    }

    /// The physical sector size in bytes.
    #[must_use]
    pub const fn physical_sector_size(&self) -> u32 {
        self.meta.physical_sector_size
    }

    /// The Virtual Disk ID.
    #[must_use]
    pub const fn virtual_disk_id(&self) -> Guid {
        self.meta.virtual_disk_id
    }

    /// The header's `DataWriteGuid`.
    #[must_use]
    pub const fn data_write_guid(&self) -> Guid {
        self.header.data_write_guid
    }

    /// The header's `FileWriteGuid`.
    #[must_use]
    pub const fn file_write_guid(&self) -> Guid {
        self.header.file_write_guid
    }

    /// Whether the file is a differencing file.
    #[must_use]
    pub const fn has_parent(&self) -> bool {
        self.meta.file_parameters.has_parent
    }

    /// The parent locator of a differencing image.
    #[must_use]
    pub const fn parent_locator(&self) -> Option<&ParentLocator> {
        self.locator.as_ref()
    }

    /// The opened parent, when the image was opened with [`open_chain`](Self::open_chain).
    #[must_use]
    pub fn parent(&self) -> Option<&Self> {
        self.parent.as_deref()
    }

    /// Whether the log was replayed in memory when the image was opened.
    #[must_use]
    pub const fn log_replayed(&self) -> bool {
        self.replayed
    }

    /// Scan the whole BAT for the rules that span entries (2.5.1): unique offsets, no block over
    /// another block, any region of the region table (known or not) or the log. It is not part of
    /// `open` because it costs one read per entry; both caps are checked before any work. A read
    /// already refuses a block over a region or the log; only this scan finds two entries that
    /// share or overlap a block, and entries no read has touched.
    ///
    /// # Errors
    ///
    /// [`Error::Limit`] over a cap, [`Error::Invalid`] for a violation.
    pub fn validate_bat(&self, max_entries: u64, max_tracked: usize) -> Result<(), Error> {
        self.bat
            .validate_all(&self.backing, &self.reserved, max_entries, max_tracked)
    }

    /// Refuse a block of `len` bytes at `offset` that lies over a region or the log (2.5.1,
    /// 2.2.3.2): its bytes are a structure of the file, not disk data. `offset + len` is inside the
    /// file, which the BAT accessor checked.
    fn check_clear(&self, offset: u64, len: u64) -> Result<(), Error> {
        let i = self.reserved.partition_point(|&(o, l)| o + l <= offset);
        match self.reserved.get(i) {
            Some(&(o, _)) if o < offset + len => {
                Err(Error::Invalid("BAT block overlaps another structure"))
            }
            _ => Ok(()),
        }
    }

    /// Plan the read of `len` bytes at virtual `offset`: a lazy iterator of extents that tile the
    /// range exactly, split at block boundaries (adjacent zero runs, and adjacent parent runs, are
    /// merged). No allocation depends on `len`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the range passes the end of the virtual disk. The iterator's items
    /// carry the errors of the BAT entries and the sector bitmap it meets; it ends after the first.
    ///
    /// ```
    #[doc = include_str!("../docs/tiny_image.txt")]
    /// use vhdkit::disk::{Extent, Image, OpenOptions};
    ///
    /// let img = Image::open(&image[..], &OpenOptions::new()).unwrap();
    /// let extents: Vec<Extent> = img.plan_read(0, 4096).unwrap().collect::<Result<_, _>>().unwrap();
    /// // The block is mapped at 3 MiB in the file: the whole range is one run of file bytes.
    /// assert_eq!(extents, [Extent::File { offset: 3 << 20, len: 4096 }]);
    ///
    /// // A range past the end of the virtual disk is refused up front.
    /// assert!(img.plan_read(1 << 20, 1).is_err());
    /// ```
    pub fn plan_read(&self, offset: u64, len: u64) -> Result<Plan<'_, S>, Error> {
        let end = offset
            .checked_add(len)
            .ok_or(Error::Invalid("read range"))?;
        if end > self.virtual_size() {
            return Err(Error::Invalid("read past the end of the virtual disk"));
        }
        // The payload entries this range touches, plus the sector bitmap entries interleaved among
        // them and some slack. A parent read for a few hundred bytes then reads a few dozen bytes of
        // BAT instead of a full window (one read per `Parent` extent otherwise, 128 times the data).
        let block = u64::from(self.block_size());
        let span = if len == 0 {
            0
        } else {
            (end - 1) / block - offset / block + 1
        };
        let entries = span + span / self.geometry().chunk_ratio() + 3;
        Ok(Plan {
            image: self,
            pos: offset,
            end,
            pending: None,
            window: EntryWindow::for_entries(entries),
        })
    }

    /// Fill `buf` with the bytes at virtual `offset`. Parent extents are read from the opened
    /// parent chain.
    ///
    /// # Errors
    ///
    /// As [`plan_read`](Self::plan_read); [`Error::Unsupported`] when an extent needs a parent that
    /// was not opened; the parent's own errors. A range beyond the parent's virtual size (a child
    /// larger than its parent) reads as zeros.
    ///
    /// ```
    #[doc = include_str!("../docs/tiny_image.txt")]
    /// use vhdkit::disk::{Image, OpenOptions};
    ///
    /// let img = Image::open(&image[..], &OpenOptions::new()).unwrap();
    /// let mut buf = [0xFFu8; 8];
    /// img.read_at(0, &mut buf).unwrap();
    /// assert_eq!(&buf, b"hello\0\0\0");
    ///
    /// // Reading past the end of the virtual disk is an error and fills nothing.
    /// let mut tail = [0u8; 2];
    /// assert!(img.read_at((1 << 20) - 1, &mut tail).is_err());
    /// ```
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let mut pos = offset;
        let mut rest = buf;
        let plan = self.plan_read(offset, rest.len() as u64)?;
        for extent in plan {
            let extent = extent?;
            let n = usize::try_from(extent.len()).map_err(|_| Error::Limit("read length"))?;
            let (head, tail) = core::mem::take(&mut rest).split_at_mut(n);
            match extent {
                Extent::Zero { .. } => head.fill(0),
                Extent::File { offset: at, .. } => self.backing.read_at(at, head)?,
                Extent::Parent { .. } => self
                    .parent
                    .as_deref()
                    .ok_or(Error::Unsupported("parent not opened"))?
                    .read_at(pos, head)?,
            }
            pos += n as u64;
            rest = tail;
        }
        Ok(())
    }

    /// The extent for the part of the block at `pos` that ends by `end`. A parent run is cut at
    /// the parent's virtual size: the part beyond it is a zero run, because a child may be larger
    /// than its parent (2.6.2.4 requires only the same logical sector size) and the parent has no
    /// bytes there. What Windows does for that range is unverified.
    fn next_piece(&self, pos: u64, end: u64, window: &mut EntryWindow) -> Result<Extent, Error> {
        let piece = self.raw_piece(pos, end, window)?;
        let (Extent::Parent { len }, Some(parent)) = (piece, self.parent.as_deref()) else {
            return Ok(piece);
        };
        let parent_end = parent.virtual_size();
        Ok(if pos >= parent_end {
            Extent::Zero { len }
        } else {
            // pos < parent_end, so the subtraction cannot wrap.
            Extent::Parent {
                len: len.min(parent_end - pos),
            }
        })
    }

    /// The extent for the part of the block at `pos` that ends by `end`, before the parent's size
    /// is applied.
    fn raw_piece(&self, pos: u64, end: u64, window: &mut EntryWindow) -> Result<Extent, Error> {
        let block_size = u64::from(self.block_size());
        let block = pos / block_size;
        let within = pos % block_size;
        let len = (block_size - within).min(end - pos);
        let entry = self
            .bat
            .payload_entry_windowed(&self.backing, block, window)?;
        // The offset is there only for the states that locate contents in this file.
        if let Some(offset) = entry.file_offset {
            self.check_clear(offset, block_size)?;
        }
        Ok(match entry.state {
            PayloadState::NotPresent if self.has_parent() => Extent::Parent { len },
            PayloadState::NotPresent
            | PayloadState::Undefined
            | PayloadState::Zero
            | PayloadState::Unmapped => Extent::Zero { len },
            PayloadState::FullyPresent => Extent::File {
                offset: block_offset(entry.file_offset, within)?,
                len,
            },
            PayloadState::PartiallyPresent => {
                self.partial_piece(block, pos, len, block_offset(entry.file_offset, within)?)?
            }
        })
    }

    /// One run of a partially present block: the leading sectors that share one bitmap bit.
    fn partial_piece(&self, block: u64, pos: u64, len: u64, file_at: u64) -> Result<Extent, Error> {
        let geometry = self.geometry();
        let sector = u64::from(self.logical_sector_size());
        let chunk = block / geometry.chunk_ratio();
        let bitmap = self.bat.bitmap_entry(&self.backing, chunk)?;
        let bitmap_at = bitmap.file_offset.ok_or(Error::Corrupt(
            "partially present block without a sector bitmap block",
        ))?;
        self.check_clear(bitmap_at, SECTOR_BITMAP_BLOCK_SIZE)?;
        let first = (pos % geometry.chunk_size()) / sector;
        let skip = pos % sector;
        let sectors = (skip + len).div_ceil(sector);
        let (set, run) = self.bit_run(bitmap_at, first, sectors)?;
        let run_len = (run * sector - skip).min(len);
        Ok(if set {
            Extent::File {
                offset: file_at,
                len: run_len,
            }
        } else {
            Extent::Parent { len: run_len }
        })
    }

    /// The value of bit `first` of the sector bitmap at `bitmap_at` and how many consecutive bits
    /// (at most `max`) share it. Bit 0 of byte 0 is the first sector (2.4).
    fn bit_run(&self, bitmap_at: u64, first: u64, max: u64) -> Result<(bool, u64), Error> {
        const WINDOW: u64 = 64;
        const WINDOW_LEN: usize = 64;
        let mut value = None;
        let mut sector = first;
        let stop = first + max;
        while sector < stop {
            let window = (sector / 8) / WINDOW * WINDOW;
            let bytes = read_array::<WINDOW_LEN, _>(&self.backing, bitmap_at + window)?;
            while sector < stop && (sector / 8) / WINDOW * WINDOW == window {
                let byte =
                    bytes[usize::try_from(sector / 8 - window).map_err(|_| Error::Truncated)?];
                let bit = (byte >> (sector % 8)) & 1 == 1;
                match value {
                    None => value = Some(bit),
                    Some(v) if v != bit => return Ok((v, sector - first)),
                    Some(_) => {}
                }
                sector += 1;
            }
        }
        Ok((value.unwrap_or(false), sector - first))
    }
}

fn block_offset(file_offset: Option<u64>, within: u64) -> Result<u64, Error> {
    file_offset
        .and_then(|o| o.checked_add(within))
        .ok_or(Error::Corrupt("present block without a file offset"))
}

/// The lazy plan of a read: extents that tile the range. See [`Image::plan_read`].
pub struct Plan<'a, S> {
    image: &'a Image<S>,
    pos: u64,
    end: u64,
    pending: Option<Extent>,
    window: EntryWindow,
}

impl<S> fmt::Debug for Plan<'_, S> {
    /// Prints the cursor, the end and any pending extent; the image is not printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plan")
            .field("pos", &self.pos)
            .field("end", &self.end)
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl<S: ByteSource> Iterator for Plan<'_, S> {
    type Item = Result<Extent, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.pos >= self.end {
                return self.pending.take().map(Ok);
            }
            let piece = match self.image.next_piece(self.pos, self.end, &mut self.window) {
                Ok(p) => p,
                Err(e) => {
                    self.pos = self.end;
                    self.pending = None;
                    return Some(Err(e));
                }
            };
            self.pos += piece.len();
            if let Some(prev) = self.pending.take() {
                if let Some(merged) = merge(prev, piece) {
                    self.pending = Some(merged);
                } else {
                    self.pending = Some(piece);
                    return Some(Ok(prev));
                }
            } else {
                self.pending = Some(piece);
            }
        }
    }
}

/// Join two adjacent runs of the same kind that need no offset: zeros and parent runs. File runs
/// keep the block boundaries.
const fn merge(a: Extent, b: Extent) -> Option<Extent> {
    match (a, b) {
        (Extent::Zero { len: x }, Extent::Zero { len: y }) => Some(Extent::Zero { len: x + y }),
        (Extent::Parent { len: x }, Extent::Parent { len: y }) => {
            Some(Extent::Parent { len: x + y })
        }
        _ => None,
    }
}
