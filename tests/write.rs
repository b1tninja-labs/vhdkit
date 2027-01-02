//! The writer (`vhdx.write.*`, ROADMAP.md D10, `docs/writer-plan.md`). Rows of later phases are
//! `#[ignore]` stubs that name the obligation; they are filled in, never deleted.
//!
//! Everything created is read back by this crate's reader and compared with a model. Reader and
//! writer come from one hand, so they can share a misreading: Windows has not opened these images.
//!
//! The store here ([`Disk`]) is sparse and records what is done to it. Without the `write` feature
//! this file is empty: run `cargo test --features write`.
#![cfg(feature = "write")]
#![allow(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    clippy::unreadable_literal
)]

extern crate alloc;

mod common;
#[path = "common/fault.rs"]
mod fault;

use std::cell::Cell;

use common::{ImageBuilder, MB, PathOpener, WIN_SEQ, braced, guid, windows_log};
use fault::{Disk, Op, Shared, cut_everywhere};
use vhdkit::bat::PayloadState;
use vhdkit::crc32c::checksum;
use vhdkit::disk::{Extent, Image, OpenOptions, ParentOpener};
use vhdkit::header::Header;
use vhdkit::inspect::{DiskType, Limits, inspect};
use vhdkit::meta::{Metadata, MetadataTable, TABLE_LEN};
use vhdkit::parent::Candidate;
use vhdkit::region;
use vhdkit::write::{
    ChildIdentity, ChildOptions, CreateOptions, DEFAULT_CHILD_BLOCK_SIZE, IMPORT_CHUNK,
    NewIdentity, ParentPaths, Session, SessionIdentity, SessionOptions, create, create_child,
    import,
};
use vhdkit::{ByteSource, ByteStore, Error, Guid};

/// A raw source of `len` bytes, zero except for the given pieces; it notes the longest read.
struct Raw {
    len: u64,
    pieces: Vec<(u64, Vec<u8>)>,
    longest: Cell<usize>,
    fail_from: u64,
}

impl Raw {
    fn new(len: u64, pieces: &[(u64, &[u8])]) -> Self {
        Self {
            len,
            pieces: pieces.iter().map(|&(at, b)| (at, b.to_vec())).collect(),
            longest: Cell::new(0),
            fail_from: u64::MAX,
        }
    }

    fn model(&self) -> Vec<u8> {
        let mut out = vec![0; self.len as usize];
        for (at, bytes) in &self.pieces {
            out[*at as usize..*at as usize + bytes.len()].copy_from_slice(bytes);
        }
        out
    }
}

impl ByteSource for Raw {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let end = offset + buf.len() as u64;
        if end > self.len {
            return Err(Error::Truncated);
        }
        if end > self.fail_from {
            return Err(Error::Source);
        }
        self.longest.set(self.longest.get().max(buf.len()));
        buf.fill(0);
        for (at, bytes) in &self.pieces {
            let from = (*at).max(offset);
            let to = (at + bytes.len() as u64).min(end);
            if from < to {
                buf[(from - offset) as usize..(to - offset) as usize]
                    .copy_from_slice(&bytes[(from - at) as usize..(to - at) as usize]);
            }
        }
        Ok(())
    }
}

/// Hands out one parent whatever the candidates are.
struct Only<'a>(&'a Disk);

impl<'a> ParentOpener<&'a Disk> for Only<'a> {
    fn open_parent(&mut self, _: &[Candidate<'_>]) -> Result<Option<&'a Disk>, Error> {
        Ok(Some(self.0))
    }
}

fn ids() -> NewIdentity {
    NewIdentity {
        file_write_guid: guid(0x11),
        data_write_guid: guid(0x12),
        virtual_disk_id: guid(0x13),
    }
}

fn child_ids() -> ChildIdentity {
    ChildIdentity {
        file_write_guid: guid(0x21),
        data_write_guid: guid(0x22),
    }
}

fn paths() -> ParentPaths<'static> {
    ParentPaths {
        relative: Some(r".\base.vhdx"),
        volume: Some(r"\\?\Volume{26A21BDA-A627-11D7-9931-806E6F6E6963}\vm\base.vhdx"),
        absolute_win32: Some(r"\\?\d:\vm\base.vhdx"),
    }
}

fn small() -> CreateOptions {
    CreateOptions::new().with_block_size(MB as u32)
}

fn open(disk: &Disk) -> Image<&Disk> {
    Image::open(disk, &OpenOptions::new()).unwrap()
}

fn content<S: ByteSource>(image: &Image<S>) -> Vec<u8> {
    let mut out = vec![0xEE; image.virtual_size() as usize];
    image.read_at(0, &mut out).unwrap();
    out
}

fn validate<S: ByteSource>(image: &Image<S>) {
    image.validate_bat(1 << 20, 1 << 20).unwrap();
}

/// A raw disk with data at the places that matter for 1 MiB blocks: nothing in blocks 0 and 2, the
/// last byte of block 1, the first of block 3 and a partial last block.
fn sample_raw() -> Raw {
    Raw::new(
        4 * MB + 1536,
        &[
            (2 * MB - 1, &[7]),
            (3 * MB, &[9; 700]),
            (4 * MB + 1000, &[5; 536]),
        ],
    )
}

fn imported(raw: &Raw, options: &CreateOptions) -> Disk {
    let mut disk = Disk::default();
    import(&mut disk, raw, &ids(), options).unwrap();
    disk
}

fn metadata_of(disk: &Disk) -> (MetadataTable, Metadata, u64) {
    let regions = region::read(disk)
        .unwrap()
        .table
        .resolve(Some((MB, MB)))
        .unwrap();
    let raw: [u8; TABLE_LEN] = disk
        .bytes(regions.metadata.offset, TABLE_LEN)
        .try_into()
        .unwrap();
    (
        MetadataTable::parse(&raw).unwrap(),
        Metadata::read(disk, regions.metadata.offset, regions.metadata.length).unwrap(),
        regions.metadata.offset,
    )
}

#[test]
fn a_store_is_written_only_through_the_trait() {
    let raw = sample_raw();
    let disk = imported(&raw, &small());

    // The body is flushed before the identifier and the headers, and those are flushed last.
    let flushes: Vec<usize> = (0..disk.ops.len())
        .filter(|&i| matches!(disk.ops[i], Op::Flush))
        .collect();
    assert_eq!(flushes.len(), 2);
    assert_eq!(flushes[1], disk.ops.len() - 1);
    let last: Vec<u64> = disk.ops[flushes[0] + 1..flushes[1]]
        .iter()
        .map(|op| match op {
            Op::Write(at, _) => *at,
            _ => panic!("only writes between the flushes"),
        })
        .collect();
    assert_eq!(last, [0, 64 * 1024, 128 * 1024]);
    assert!(disk.ops[..flushes[0]].iter().all(|op| match op {
        Op::Write(at, _) => *at >= 192 * 1024,
        _ => true,
    }));

    // The GUIDs in the file are the caller's.
    let image = open(&disk);
    assert_eq!(image.file_write_guid(), ids().file_write_guid);
    assert_eq!(image.data_write_guid(), ids().data_write_guid);
    assert_eq!(image.virtual_disk_id(), ids().virtual_disk_id);

    // A store that is not empty is refused before it is touched.
    let mut used = Disk::default();
    used.set_len(1).unwrap();
    assert_eq!(
        create(&mut used, MB, &ids(), &small()),
        Err(Error::Invalid("store is not empty"))
    );
    assert_eq!(used.ops.len(), 1);

    // A failure of any single operation ends the call with that error, and nothing follows it.
    for i in 0..disk.ops.len() {
        let mut failing = Disk {
            fail_at: Some(i),
            ..Disk::default()
        };
        assert_eq!(
            import(&mut failing, &raw, &ids(), &small()),
            Err(Error::Source),
            "operation {i}"
        );
        assert_eq!(failing.ops.len(), i);
    }
}

#[test]
fn a_created_image_reads_back_as_zeros() {
    for (size, block, lss, pss) in [
        (512, MB, 512, 512),
        (3 * MB + 512, MB, 512, 4096),
        (64 * MB, 32 * MB, 4096, 4096),
        (300 * MB, 256 * MB, 512, 4096),
    ] {
        for fixed in [false, true] {
            let options = CreateOptions::new()
                .with_block_size(block as u32)
                .with_logical_sector_size(lss)
                .with_physical_sector_size(pss)
                .with_fixed(fixed);
            let mut disk = Disk::default();
            create(&mut disk, size, &ids(), &options).unwrap();

            let blocks = size.div_ceil(block);
            let expected = 4 * MB + if fixed { blocks * block } else { 0 };
            assert_eq!(disk.len(), expected, "{size} {block} {fixed}");

            let image = open(&disk);
            assert_eq!(image.virtual_size(), size);
            assert_eq!(u64::from(image.block_size()), block);
            assert_eq!(image.logical_sector_size(), lss);
            assert_eq!(image.physical_sector_size(), pss);
            assert!(!image.has_parent() && !image.log_replayed());
            validate(&image);
            if size <= 8 * MB {
                assert!(content(&image).iter().all(|&b| b == 0));
            }
            for extent in image.plan_read(0, size).unwrap() {
                match extent.unwrap() {
                    Extent::Zero { .. } => assert!(!fixed),
                    Extent::File { .. } => assert!(fixed),
                    Extent::Parent { .. } => panic!("no parent"),
                }
            }
            let report = inspect(&disk, Limits::default()).unwrap();
            let kind = if fixed {
                DiskType::Fixed
            } else {
                DiskType::Dynamic
            };
            assert_eq!(report.disk_type, kind);

            // The header section: identifier, two headers that differ only in sequence number, a
            // preallocated log that no GUID names, two equal region tables.
            assert_eq!(disk.bytes(0, 8), b"vhdxfile");
            let header = |at| Header::parse(&disk.bytes(at, 4096).try_into().unwrap()).unwrap();
            let (first, second) = (header(64 * 1024), header(128 * 1024));
            assert_eq!((first.sequence_number, second.sequence_number), (1, 2));
            for h in [first, second] {
                assert_eq!((h.log_offset, u64::from(h.log_length)), (MB, MB));
                assert_eq!((h.log_guid, h.log_version, h.version), (Guid::ZERO, 0, 1));
                assert_eq!(h.file_write_guid, ids().file_write_guid);
                assert_eq!(h.data_write_guid, ids().data_write_guid);
            }
            let tables = region::read(&disk).unwrap();
            assert!(tables.other_valid && tables.copies_agree);
            assert!(tables.table.entries.iter().all(|e| e.required == 1));

            // Every known item carries the flags of the table in 2.6.2.
            let (table, meta, _) = metadata_of(&disk);
            assert_eq!(meta.file_parameters.leave_block_allocated, fixed);
            assert_eq!(table.entries().len(), 5);
            for e in table.entries() {
                assert!(e.is_required && !e.is_user);
                assert_eq!(e.is_virtual_disk, e.item_id != Guid::ITEM_FILE_PARAMETERS);
            }
        }
    }
}

#[test]
fn a_fixed_image_places_every_block_across_bat_pieces_and_chunks() {
    // 9000 blocks of 1 MiB: the BAT is written in two 64 KiB pieces and holds two sector bitmap
    // entries (chunk ratio 4096).
    let blocks = 9000;
    let mut disk = Disk::default();
    create(&mut disk, blocks * MB, &ids(), &small().with_fixed(true)).unwrap();
    assert_eq!(disk.len(), (4 + blocks) * MB);
    let image = open(&disk);
    validate(&image);
    for n in 0..blocks {
        let plan: Vec<_> = image.plan_read(n * MB, MB).unwrap().collect();
        assert_eq!(
            plan,
            [Ok(Extent::File {
                offset: (4 + n) * MB,
                len: MB
            })],
            "block {n}"
        );
    }
}

#[test]
fn the_largest_disk_is_created_without_holding_its_bat() {
    let size = 64 * MB * MB;
    let mut disk = Disk::default();
    create(&mut disk, size, &ids(), &small()).unwrap();
    assert!(
        disk.pages.len() < 100,
        "nothing but the structures is written"
    );
    let image = open(&disk);
    let mut end = [1u8; 512];
    image.read_at(size - 512, &mut end).unwrap();
    assert_eq!(end, [0; 512]);
    // 2^26 payload entries and 2^14 - 1 interleaved bitmap entries, rounded up to 1 MiB.
    let regions = region::read(&disk).unwrap().table.resolve(None).unwrap();
    assert_eq!(regions.bat.length, 513 * MB);
}

#[test]
fn bad_arguments_leave_the_store_untouched() {
    let raw = Raw::new(1024, &[]);
    let mut disk = Disk::default();
    let zero = |f: fn(&mut NewIdentity)| {
        let mut i = ids();
        f(&mut i);
        i
    };
    for identity in [
        zero(|i| i.file_write_guid = Guid::ZERO),
        zero(|i| i.data_write_guid = Guid::ZERO),
        zero(|i| i.virtual_disk_id = Guid::ZERO),
    ] {
        let want = Err(Error::Invalid("zero GUID"));
        assert_eq!(create(&mut disk, MB, &identity, &small()), want);
        assert_eq!(import(&mut disk, &raw, &identity, &small()), want);
    }
    for size in [0, 511, MB + 1, 64 * MB * MB + 512, u64::MAX] {
        assert!(create(&mut disk, size, &ids(), &small()).is_err(), "{size}");
    }
    for options in [
        small().with_block_size(0),
        small().with_block_size(3 * MB as u32),
        small().with_block_size(512 * MB as u32),
        small().with_logical_sector_size(1024),
        small().with_physical_sector_size(0),
    ] {
        assert!(create(&mut disk, MB, &ids(), &options).is_err());
    }
    // A raw disk must be a whole number of logical sectors.
    for len in [0, 100, 1024] {
        let options = small().with_logical_sector_size(4096);
        assert!(import(&mut disk, &Raw::new(len, &[]), &ids(), &options).is_err());
    }
    assert!(disk.ops.is_empty());
}

#[test]
fn an_imported_image_reads_back_as_the_raw_bytes() {
    let raw = sample_raw();
    for (lss, fixed) in [(512, false), (512, true)] {
        let disk = imported(
            &raw,
            &small().with_logical_sector_size(lss).with_fixed(fixed),
        );
        // Blocks 1, 3 and 4 hold data; 0 and 2 are all zero and take no space.
        let blocks = if fixed { 5 } else { 3 };
        assert_eq!(disk.len(), (4 + blocks) * MB);
        let image = open(&disk);
        assert_eq!(image.virtual_size(), raw.len());
        validate(&image);
        assert_eq!(content(&image), raw.model());
        let zero_blocks = (0..5)
            .filter(|n| {
                let plan = image.plan_read(n * MB, 512).unwrap().next().unwrap();
                matches!(plan, Ok(Extent::Zero { .. }))
            })
            .count();
        assert_eq!(zero_blocks, if fixed { 0 } else { 2 });
    }

    // 4096-byte sectors and a block larger than one read.
    let raw = Raw::new(
        6 * MB,
        &[(0, &[1]), (3 * MB - 1, &[2, 3]), (6 * MB - 1, &[4])],
    );
    let options = CreateOptions::new()
        .with_block_size(4 * MB as u32)
        .with_logical_sector_size(4096);
    let disk = imported(&raw, &options);
    assert_eq!(content(&open(&disk)), raw.model());
    assert_eq!(raw.longest.get(), IMPORT_CHUNK);

    // A raw disk of zeros allocates nothing.
    let disk = imported(&Raw::new(8 * MB, &[]), &small());
    assert_eq!(disk.len(), 4 * MB);

    // The source's failure is reported, and what is left does not open.
    let mut raw = sample_raw();
    raw.fail_from = 3 * MB;
    let mut disk = Disk::default();
    assert_eq!(
        import(&mut disk, &raw, &ids(), &small()),
        Err(Error::Source)
    );
    assert!(Image::open(&disk, &OpenOptions::new()).is_err());
}

fn child_of(parent: &Disk) -> Disk {
    let mut child = Disk::default();
    let parent = open(parent);
    create_child(
        &mut child,
        &parent,
        &child_ids(),
        &paths(),
        &ChildOptions::new(),
    )
    .unwrap();
    child
}

#[test]
fn a_new_child_reads_as_its_parent() {
    let raw = sample_raw();
    for lss in [512, 4096] {
        let raw = Raw::new(
            raw.len().next_multiple_of(4096),
            &[(2 * MB - 1, &[7]), (3 * MB, &[9; 700])],
        );
        let parent = imported(&raw, &small().with_logical_sector_size(lss));
        let before = parent.ops.len();
        let child = child_of(&parent);
        assert_eq!(parent.ops.len(), before);
        assert_eq!(child.len(), 4 * MB, "no block is allocated");

        let image = Image::open_chain(&child, &OpenOptions::new(), &mut Only(&parent)).unwrap();
        assert!(image.has_parent());
        assert_eq!(image.block_size(), DEFAULT_CHILD_BLOCK_SIZE);
        assert_eq!(image.virtual_size(), raw.len());
        assert_eq!(image.logical_sector_size(), lss);
        assert_eq!(image.physical_sector_size(), 4096);
        assert_eq!(image.virtual_disk_id(), ids().virtual_disk_id);
        assert_eq!(image.file_write_guid(), child_ids().file_write_guid);
        assert_eq!(image.data_write_guid(), child_ids().data_write_guid);
        validate(&image);
        assert_eq!(content(&image), raw.model());
        assert!(
            image
                .plan_read(0, raw.len())
                .unwrap()
                .all(|e| matches!(e, Ok(Extent::Parent { .. })))
        );

        // A child of the child, through the whole chain.
        let mut grandchild = Disk::default();
        let identity = ChildIdentity {
            file_write_guid: guid(0x31),
            data_write_guid: guid(0x32),
        };
        let options = ChildOptions::new().with_block_size(MB as u32);
        create_child(&mut grandchild, &image, &identity, &paths(), &options).unwrap();
        let mut files = Chain(vec![&child, &parent].into_iter());
        let all = Image::open_chain(&grandchild, &OpenOptions::new(), &mut files).unwrap();
        assert_eq!(content(&all), raw.model());
        assert_eq!(u64::from(all.block_size()), MB);
    }
}

/// Hands out parents in order.
struct Chain<'a>(std::vec::IntoIter<&'a Disk>);

impl<'a> ParentOpener<&'a Disk> for Chain<'a> {
    fn open_parent(&mut self, _: &[Candidate<'_>]) -> Result<Option<&'a Disk>, Error> {
        Ok(self.0.next())
    }
}

#[test]
fn a_child_of_a_parent_this_writer_did_not_make_reads_as_it() {
    let mut builder = ImageBuilder::new(3 * MB, MB as u32, 512).windows_layout();
    builder.present_block(1, |i| (i % 251) as u8);
    let parent_bytes = builder.build();
    let parent = Image::open(&parent_bytes[..], &OpenOptions::new()).unwrap();
    let mut child = Disk::default();
    let paths = ParentPaths {
        relative: Some("parent.vhdx"),
        ..ParentPaths::default()
    };
    create_child(
        &mut child,
        &parent,
        &child_ids(),
        &paths,
        &ChildOptions::new(),
    )
    .unwrap();
    let child_bytes = child.bytes(0, child.len() as usize);
    let mut opener = PathOpener::new(vec![("parent.vhdx", &parent_bytes[..])]);
    let chain = Image::open_chain(&child_bytes[..], &OpenOptions::new(), &mut opener).unwrap();
    assert_eq!(content(&chain), content(&parent));
    assert_eq!(chain.virtual_disk_id(), parent.virtual_disk_id());
}

#[test]
fn a_child_locator_holds_the_linkage_and_the_callers_paths() {
    let parent = imported(&sample_raw(), &small());
    let child = child_of(&parent);
    let image = open(&child);
    let entries: Vec<(&str, &str)> = image
        .parent_locator()
        .unwrap()
        .entries()
        .iter()
        .map(|e| (e.key.as_str(), e.value.as_str()))
        .collect();
    let linkage = braced(ids().data_write_guid);
    let p = paths();
    assert_eq!(
        entries,
        [
            ("parent_linkage", linkage.as_str()),
            ("relative_path", p.relative.unwrap()),
            ("volume_path", p.volume.unwrap()),
            ("absolute_win32_path", p.absolute_win32.unwrap()),
        ]
    );
    // A linkage with letters in it is written in lowercase.
    let identity = NewIdentity {
        data_write_guid: guid(0xAB),
        ..ids()
    };
    let mut other = Disk::default();
    create(&mut other, MB, &identity, &small()).unwrap();
    assert_eq!(
        open(&child_of(&other))
            .parent_locator()
            .unwrap()
            .get("parent_linkage"),
        Some("{abababab-abab-abab-abab-abababababab}")
    );
}

/// Append an entry to a created image's metadata table, its bytes at `at` within the region.
fn add_item(disk: &mut Disk, id: Guid, flags: u32, at: u32, bytes: &[u8]) {
    let (table, _, region) = metadata_of(disk);
    let count = table.entries().len();
    let mut entry = [0u8; 32];
    entry[..16].copy_from_slice(id.as_bytes());
    entry[16..20].copy_from_slice(&at.to_le_bytes());
    entry[20..24].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    entry[24..28].copy_from_slice(&flags.to_le_bytes());
    disk.put(region + 32 + 32 * count as u64, &entry);
    disk.put(region + 10, &(count as u16 + 1).to_le_bytes());
    if !bytes.is_empty() {
        disk.put(region + u64::from(at), bytes);
    }
}

#[test]
fn a_child_copies_every_virtual_disk_item_and_no_file_item() {
    let mut parent = imported(&sample_raw(), &small());
    // 1 IsUser, 2 IsVirtualDisk, 4 IsRequired.
    add_item(
        &mut parent,
        guid(0xA1),
        1 | 2,
        0x11000,
        b"user, of the disk",
    );
    add_item(&mut parent, guid(0xA2), 1, 0x12000, b"user, of the file");
    add_item(&mut parent, guid(0xA3), 2, 0x13000, b"system, of the disk");
    add_item(&mut parent, guid(0xA4), 0, 0x14000, b"system, of the file");
    add_item(&mut parent, guid(0xA5), 1 | 2, 0, b"");
    let child = child_of(&parent);

    let (table, _, region) = metadata_of(&child);
    let items: Vec<(Guid, bool, bool, Vec<u8>)> = table
        .entries()
        .iter()
        .filter(|e| (0xA1..=0xA5).any(|n| e.item_id == guid(n)))
        .map(|e| {
            let bytes = child.bytes(region + u64::from(e.offset), e.length as usize);
            (e.item_id, e.is_user, e.is_required, bytes)
        })
        .collect();
    assert_eq!(
        items,
        [
            (guid(0xA1), true, false, b"user, of the disk".to_vec()),
            (guid(0xA3), false, false, b"system, of the disk".to_vec()),
            (guid(0xA5), true, false, Vec::new()),
        ]
    );
    // FileParameters, four known disk items, three copied, the locator.
    assert_eq!(table.entries().len(), 9);
    assert!(table.system_item(&Guid::ITEM_PARENT_LOCATOR).is_some());
    Image::open_chain(&child, &OpenOptions::new(), &mut Only(&parent)).unwrap();
}

#[test]
fn a_child_of_items_over_the_cap_is_a_limit() {
    let mut parent = imported(&sample_raw(), &small());
    // 17 items of 1 MiB do not fit the 1 MiB region this writer makes, so move the region to the
    // end of the file, enlarge it and point both region tables at it.
    let bytes = vec![0x5A; MB as usize];
    let regions = region::read(&parent).unwrap().table.resolve(None).unwrap();
    let old = parent.bytes(regions.metadata.offset, MB as usize);
    let moved = parent.len();
    parent.put(moved, &old);
    parent.put(moved + 18 * MB - 1, &[0]);
    let mut table = parent.bytes(192 * 1024, 64 * 1024);
    let entry = 16 + 32;
    table[entry + 16..entry + 24].copy_from_slice(&moved.to_le_bytes());
    table[entry + 24..entry + 28].copy_from_slice(&(18 * MB as u32).to_le_bytes());
    table[4..8].fill(0);
    let crc = checksum(&table);
    table[4..8].copy_from_slice(&crc.to_le_bytes());
    parent.put(192 * 1024, &table);
    parent.put(256 * 1024, &table);
    for i in 0..17u8 {
        add_item(
            &mut parent,
            guid(0x60 + i),
            1 | 2,
            (u32::from(i) + 1) * MB as u32,
            &bytes,
        );
    }
    let mut child = Disk::default();
    let image = open(&parent);
    assert_eq!(
        create_child(
            &mut child,
            &image,
            &child_ids(),
            &paths(),
            &ChildOptions::new()
        ),
        Err(Error::Limit("parent virtual disk metadata"))
    );
    assert!(child.ops.is_empty());
}

#[test]
fn a_child_is_refused_for_bad_arguments_and_parents() {
    let parent_disk = imported(&sample_raw(), &small());
    let parent = open(&parent_disk);
    let mut out = Disk::default();
    let mut refused = |parent: &Image<&Disk>, identity: ChildIdentity, paths: ParentPaths<'_>| {
        let result = create_child(&mut out, parent, &identity, &paths, &ChildOptions::new());
        assert!(out.ops.is_empty());
        result.unwrap_err()
    };
    let with = |file, data| ChildIdentity {
        file_write_guid: file,
        data_write_guid: data,
    };
    let good = child_ids();
    for identity in [
        with(Guid::ZERO, good.data_write_guid),
        with(good.file_write_guid, Guid::ZERO),
        with(ids().file_write_guid, good.data_write_guid),
        with(good.file_write_guid, ids().data_write_guid),
    ] {
        assert!(matches!(
            refused(&parent, identity, paths()),
            Error::Invalid(_)
        ));
    }

    let none = ParentPaths::default();
    let long = "a".repeat(32768);
    for bad in [
        none,
        ParentPaths {
            relative: Some(""),
            ..none
        },
        ParentPaths {
            relative: Some(r"\base.vhdx"),
            ..none
        },
        ParentPaths {
            relative: Some("../base.vhdx"),
            ..none
        },
        ParentPaths {
            relative: Some(r"d:\base.vhdx"),
            ..none
        },
        ParentPaths {
            relative: Some("a\0b"),
            ..none
        },
        ParentPaths {
            relative: Some(&long),
            ..none
        },
        ParentPaths {
            volume: Some(r"\\?\d:\base.vhdx"),
            ..paths()
        },
        ParentPaths {
            absolute_win32: Some(r"d:\base.vhdx"),
            ..paths()
        },
        ParentPaths {
            absolute_win32: Some(r"\\?\"),
            ..paths()
        },
    ] {
        assert!(
            matches!(refused(&parent, good, bad), Error::Invalid(_)),
            "{bad:?}"
        );
    }
    // The longest value a 16-bit length holds is accepted.
    let longest = "a".repeat(32767);
    let mut child = Disk::default();
    let ok = ParentPaths {
        relative: Some(&longest),
        ..none
    };
    create_child(&mut child, &parent, &good, &ok, &ChildOptions::new()).unwrap();
    assert_eq!(
        open(&child).parent_locator().unwrap().get("relative_path"),
        Some(longest.as_str())
    );

    assert!(
        create_child(
            &mut Disk::default(),
            &parent,
            &good,
            &paths(),
            &ChildOptions::new().with_block_size(1000)
        )
        .is_err()
    );
    assert_eq!(
        create_child(&mut child, &parent, &good, &paths(), &ChildOptions::new()),
        Err(Error::Invalid("store is not empty"))
    );

    // A differencing parent without its chain, and a grandparent's FileWriteGuid.
    let middle = child_of(&parent_disk);
    let alone = open(&middle);
    let next = with(guid(0x31), guid(0x32));
    assert_eq!(
        refused(&alone, next, paths()),
        Error::Invalid("parent chain not opened")
    );
    let chain = Image::open_chain(&middle, &OpenOptions::new(), &mut Only(&parent_disk)).unwrap();
    assert_eq!(
        refused(&chain, with(ids().file_write_guid, guid(0x32)), paths()),
        Error::Invalid("child FileWriteGuid equals an ancestor's")
    );
}

#[test]
fn a_child_of_a_parent_with_a_pending_log_is_refused() {
    let mut parent = imported(&sample_raw(), &small());
    // Made while the parent was clean, so that the log below is an ancestor's.
    let middle = child_of(&parent);
    let log_guid = guid(0x7E);
    parent.put(
        MB,
        &windows_log(log_guid, WIN_SEQ, 3 * MB + 512 * 1024, &[0; 4096]),
    );
    for at in [64 * 1024, 128 * 1024] {
        let mut h = parent.bytes(at, 4096);
        h[48..64].copy_from_slice(log_guid.as_bytes());
        h[4..8].fill(0);
        let crc = checksum(&h);
        h[4..8].copy_from_slice(&crc.to_le_bytes());
        parent.put(at, &h);
    }
    let replaying = OpenOptions::new().with_log_replay(true);
    let image = Image::open(&parent, &replaying).unwrap();
    assert!(image.log_replayed());
    let mut child = Disk::default();
    assert_eq!(
        create_child(
            &mut child,
            &image,
            &child_ids(),
            &paths(),
            &ChildOptions::new()
        ),
        Err(Error::Unsupported("parent with a pending log"))
    );
    assert!(child.ops.is_empty());
    let chain = Image::open_chain(&middle, &replaying, &mut Only(&parent)).unwrap();
    let identity = ChildIdentity {
        file_write_guid: guid(0x31),
        data_write_guid: guid(0x32),
    };
    assert_eq!(
        create_child(
            &mut child,
            &chain,
            &identity,
            &paths(),
            &ChildOptions::new()
        ),
        Err(Error::Unsupported("parent with a pending log"))
    );
    assert!(child.ops.is_empty());
}

#[test]
fn locator_paths_use_backslashes() {
    // 2.6.2.6.3 names `\` as the separator, and Windows does not normalise a `\\?\` path.
    let parent_disk = imported(&sample_raw(), &small());
    let parent = open(&parent_disk);
    for bad in [
        ParentPaths {
            volume: Some(r"\\?\Volume{26A21BDA-A627-11D7-9931-806E6F6E6963}/vm/base.vhdx"),
            ..paths()
        },
        ParentPaths {
            absolute_win32: Some(r"\\?\d:/vm/base.vhdx"),
            ..paths()
        },
    ] {
        let mut out = Disk::default();
        let result = create_child(&mut out, &parent, &child_ids(), &bad, &ChildOptions::new());
        assert!(matches!(result, Err(Error::Invalid(_))), "{bad:?}");
        assert!(out.ops.is_empty());
    }
}

#[test]
fn a_childs_own_items_carry_the_flags_of_the_specification() {
    // 2.6.2: File Parameters and the Parent Locator are required file metadata; the other four are
    // required virtual-disk metadata. A fixed parent's LeaveBlockAllocated is not the child's.
    let parent = imported(&sample_raw(), &small().with_fixed(true));
    let child = child_of(&parent);
    let (table, _, region) = metadata_of(&child);
    assert_eq!(table.entries().len(), 6);
    for e in table.entries() {
        let of_file =
            e.item_id == Guid::ITEM_FILE_PARAMETERS || e.item_id == Guid::ITEM_PARENT_LOCATOR;
        assert_eq!(
            (e.is_user, e.is_virtual_disk, e.is_required),
            (false, !of_file, true),
            "{:?}",
            e.item_id
        );
    }
    let fp = table.system_item(&Guid::ITEM_FILE_PARAMETERS).unwrap();
    // BlockSize, then the flags word with only HasParent (bit 1).
    let mut want = DEFAULT_CHILD_BLOCK_SIZE.to_le_bytes().to_vec();
    want.extend_from_slice(&2u32.to_le_bytes());
    assert_eq!(child.bytes(region + u64::from(fp.offset), 8), want);
    // The creator text of the identifier (2.2.1), UTF-16.
    let creator: Vec<u8> = "vhdkit\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(child.bytes(8, creator.len()), creator);
}

#[test]
fn a_childs_bat_is_sized_for_its_sector_bitmaps() {
    // 31 chunks of 4,096 blocks and one block more: the 127,008 entries of the dynamic parent fit
    // 1 MiB of BAT, the 32 * 4,097 = 131,104 of a differencing image do not (2.5).
    let mut parent = Disk::default();
    create(&mut parent, (31 * 4096 + 1) * MB, &ids(), &small()).unwrap();
    let mut child = Disk::default();
    create_child(
        &mut child,
        &open(&parent),
        &child_ids(),
        &paths(),
        &ChildOptions::new().with_block_size(MB as u32),
    )
    .unwrap();
    let bat = |disk: &Disk| region::read(disk).unwrap().table.resolve(None).unwrap().bat;
    assert_eq!(bat(&parent).length, MB);
    assert_eq!(bat(&child).length, 2 * MB);
    Image::open_chain(&child, &OpenOptions::new(), &mut Only(&parent)).unwrap();
}

/// Give a created image's metadata table `total` entries by adding empty virtual-disk items.
fn fill_table(disk: &mut Disk, total: u16) {
    let (table, _, region) = metadata_of(disk);
    for i in table.entries().len() as u16..total {
        let mut entry = [0u8; 32];
        entry[..2].copy_from_slice(&i.to_le_bytes());
        entry[15] = 0xF0;
        // IsVirtualDisk.
        entry[24] = 2;
        disk.put(region + 32 + 32 * u64::from(i), &entry);
    }
    disk.put(region + 10, &total.to_le_bytes());
}

#[test]
fn a_child_metadata_table_holds_at_most_2047_entries() {
    // A child has one entry more than a parent whose items are all copied: the locator.
    for (entries, fits) in [(2046, true), (2047, false)] {
        let mut parent = imported(&sample_raw(), &small());
        fill_table(&mut parent, entries);
        let mut child = Disk::default();
        let result = create_child(
            &mut child,
            &open(&parent),
            &child_ids(),
            &paths(),
            &ChildOptions::new(),
        );
        if fits {
            result.unwrap();
            assert_eq!(metadata_of(&child).0.entries().len(), 2047);
        } else {
            assert_eq!(result, Err(Error::Limit("metadata table entries")));
            assert!(child.ops.is_empty());
        }
    }
}

fn chained<'a>(disk: &'a Disk, parent: &'a Disk) -> Image<&'a Disk> {
    let options = OpenOptions::new().with_log_replay(true);
    Image::open_chain(disk, &options, &mut Only(parent)).unwrap()
}

/// The sample image under other GUIDs.
fn imported_as(tag: u8) -> Disk {
    let mut disk = Disk::default();
    let identity = NewIdentity {
        file_write_guid: guid(tag),
        data_write_guid: guid(tag + 1),
        virtual_disk_id: guid(tag + 2),
    };
    import(&mut disk, &sample_raw(), &identity, &small()).unwrap();
    disk
}

/// Everything a reader can see of an image, or `None` when it does not open. A state that opens and
/// then fails a check or a read is a test failure.
fn seen(disk: &Disk, parent: Option<&Disk>) -> Option<(Vec<Guid>, u64, u32, Vec<u8>)> {
    let options = OpenOptions::new().with_log_replay(true);
    let image = match parent {
        None => Image::open(disk, &options),
        Some(p) => Image::open_chain(disk, &options, &mut Only(p)),
    }
    .ok()?;
    validate(&image);
    Some((
        vec![
            image.file_write_guid(),
            image.data_write_guid(),
            image.virtual_disk_id(),
        ],
        image.virtual_size(),
        image.block_size(),
        content(&image),
    ))
}

fn check_cuts(done: &Disk, parent: Option<&Disk>, sector: usize) {
    let complete = seen(done, parent).unwrap();
    let empty = Disk::default();
    let (opened, refused) = cut_everywhere(&empty, &done.ops, sector, 4096, &mut |disk, _| {
        seen(disk, parent).is_some_and(|got| {
            assert!(got == complete, "a cut state opens and differs");
            true
        })
    });
    assert!(opened > 1 && refused > 1, "{opened} {refused}");
}

#[test]
fn every_cut_of_a_creation_opens_complete_or_not_at_all() {
    for (lss, fixed) in [(512, false), (4096, false), (512, true)] {
        let options = small().with_logical_sector_size(lss).with_fixed(fixed);
        let mut disk = Disk::default();
        create(&mut disk, 3 * MB, &ids(), &options).unwrap();
        check_cuts(&disk, None, lss as usize);

        let raw = Raw::new(3 * MB, &[(0, &[3; 5000]), (2 * MB + 9000, &[4; 10])]);
        check_cuts(&imported(&raw, &options), None, lss as usize);
    }
    let parent = imported(&sample_raw(), &small());
    check_cuts(&child_of(&parent), Some(&parent), 512);
}

#[test]
fn a_new_block_of_an_import_is_described_by_the_bat() {
    let disk = imported(&sample_raw(), &small());
    let regions = region::read(&disk).unwrap().table.resolve(None).unwrap();
    let states: Vec<u64> = (0..5)
        .map(|i| {
            u64::from_le_bytes(
                disk.bytes(regions.bat.offset + 8 * i, 8)
                    .try_into()
                    .unwrap(),
            )
        })
        .collect();
    assert_eq!(states, [2, 6 | (4 << 20), 2, 6 | (5 << 20), 6 | (6 << 20)]);
    assert_eq!(
        PayloadState::from_raw((states[1] & 7) as u8),
        Ok(PayloadState::FullyPresent)
    );
}

#[test]
#[ignore = "vhdx.write.cli: built; tested in vhdkit-cli/tests/import_child.rs"]
fn the_cli_never_overwrites_an_input() {}

fn session_ids() -> SessionIdentity {
    ids_from(0x31)
}

fn ids_from(n: u8) -> SessionIdentity {
    SessionIdentity {
        file_write_guid: guid(n),
        data_write_guid: guid(n + 1),
        log_guid: guid(n + 2),
    }
}

/// An open of a file that an earlier session may have written: GUIDs of its own.
fn later_ids() -> SessionIdentity {
    ids_from(0x61)
}

fn session(disk: &Shared) -> Result<Session<Shared>, Error> {
    Session::open(disk.clone(), &session_ids(), &SessionOptions::new())
}

fn child_session<'a>(
    disk: &Shared,
    parent: &'a Disk,
    paths: Option<&ParentPaths<'_>>,
) -> Result<Session<Shared, &'a Disk>, Error> {
    Session::open_child(
        disk.clone(),
        open(parent),
        &session_ids(),
        paths,
        &SessionOptions::new(),
    )
}

fn header_at(disk: &Disk, at: u64) -> Header {
    Header::parse(&disk.bytes(at, 4096).try_into().unwrap()).unwrap()
}

/// `w64` for a write of 4 KB at 64 KB, `f` for a flush, `s` for a length change.
fn shape(ops: &[Op]) -> Vec<String> {
    ops.iter()
        .map(|op| match op {
            Op::Write(at, bytes) => format!("w{}+{}", at / 1024, bytes.len() / 1024),
            Op::SetLen(len) => format!("s{}", len / 1024),
            Op::Flush => "f".to_string(),
        })
        .collect()
}

/// New paths, long enough that the locator item grows.
fn moved() -> ParentPaths<'static> {
    ParentPaths {
        relative: Some(
            r"..\a-longer-directory-name\and-another-one\and-one-more-to-be-sure-it-grows\base.vhdx",
        ),
        volume: None,
        absolute_win32: Some(
            r"\\?\e:\a-longer-directory-name\and-another-one\and-one-more-to-be-sure-it-grows\base.vhdx",
        ),
    }
}

fn paths_of(image: &Image<&Disk>) -> (Option<String>, Option<String>, Option<String>) {
    let parent = image.parent_locator().unwrap().vhdx().unwrap();
    (
        parent.relative_path,
        parent.volume_path,
        parent.absolute_win32_path,
    )
}

#[test]
fn headers_change_before_anything_else() {
    let base = imported(&sample_raw(), &small());
    let disk = Shared::new(base.fresh());
    let session = session(&disk).unwrap();
    let opened = disk.disk();

    // The slot that is not current (header 2 is) is written first; each write is flushed.
    assert_eq!(shape(&opened.ops), ["w64+4", "f", "w128+4", "f"]);
    for (at, sequence) in [(64 * 1024, 3), (128 * 1024, 4)] {
        let h = header_at(&opened, at);
        assert_eq!(h.sequence_number, sequence);
        assert_eq!(h.file_write_guid, session_ids().file_write_guid);
        // Nothing a reader sees has changed, and no log is in use.
        assert_eq!(h.data_write_guid, ids().data_write_guid);
        assert_eq!(h.log_guid, Guid::ZERO);
        assert_eq!((h.log_offset, u64::from(h.log_length)), (MB, MB));
    }
    assert_eq!(session.header(), &header_at(&opened, 128 * 1024));
    assert_eq!(session.virtual_size(), 4 * MB + 1536);
    assert_eq!(u64::from(session.block_size()), MB);
    assert_eq!(session.logical_sector_size(), 512);
    let mut got = vec![0xEE; session.virtual_size() as usize];
    session.read_at(0, &mut got).unwrap();
    assert!(got == sample_raw().model());

    // Closing a session that used no log only flushes.
    let disk = session.close().unwrap().disk();
    assert_eq!(shape(&disk.ops[4..]), ["f"]);
    validate(&open(&disk));

    // The current header is the one that is written over last, whichever slot it is in.
    let mut swapped = base.fresh();
    let (one, two) = (
        swapped.bytes(64 * 1024, 4096),
        swapped.bytes(128 * 1024, 4096),
    );
    swapped.put(64 * 1024, &two);
    swapped.put(128 * 1024, &one);
    let disk = Shared::new(swapped);
    drop(self::session(&disk).unwrap());
    assert_eq!(shape(&disk.disk().ops), ["w128+4", "f", "w64+4", "f"]);
}

#[test]
fn a_writable_open_that_is_refused_writes_nothing() {
    let base = imported(&sample_raw(), &small());
    let child = child_of(&base);
    let options = SessionOptions::new();
    let refused = |disk: &Disk, identity: SessionIdentity, options: &SessionOptions| {
        let disk = Shared::new(disk.fresh());
        let error = Session::open(disk.clone(), &identity, options)
            .map(|_| ())
            .unwrap_err();
        assert!(disk.disk().ops.is_empty(), "{error}");
        error
    };
    let good = session_ids();
    for (identity, error) in [
        (
            SessionIdentity {
                file_write_guid: Guid::ZERO,
                ..good
            },
            "zero GUID",
        ),
        (
            SessionIdentity {
                data_write_guid: Guid::ZERO,
                ..good
            },
            "zero GUID",
        ),
        (
            SessionIdentity {
                log_guid: Guid::ZERO,
                ..good
            },
            "zero GUID",
        ),
        (
            SessionIdentity {
                file_write_guid: ids().file_write_guid,
                ..good
            },
            "new GUID equals the one it replaces",
        ),
        (
            SessionIdentity {
                data_write_guid: ids().data_write_guid,
                ..good
            },
            "new GUID equals the one it replaces",
        ),
    ] {
        assert_eq!(refused(&base, identity, &options), Error::Invalid(error));
    }
    assert_eq!(
        refused(&child, good, &options),
        Error::Invalid("differencing image needs its parent")
    );

    // Two blocks at one offset: an in-place write would damage the other, so the open refuses
    // what a read would take.
    let mut shared_block = base.fresh();
    let bat = region::read(&base)
        .unwrap()
        .table
        .resolve(None)
        .unwrap()
        .bat;
    let first = base.bytes(bat.offset + 8, 8);
    shared_block.put(bat.offset + 3 * 8, &first);
    assert_eq!(content(&open(&shared_block)).len(), 4 * MB as usize + 1536);
    assert_eq!(
        refused(&shared_block, good, &options),
        Error::Invalid("BAT blocks overlap or share an offset")
    );
    assert_eq!(
        refused(&base, good, &options.with_bat_limits(4, 100)),
        Error::Limit("BAT entries scanned")
    );

    // A header sequence number with no room left.
    let mut last = base.fresh();
    let mut header = last.bytes(128 * 1024, 4096);
    header[8..16].copy_from_slice(&(u64::MAX - 3).to_le_bytes());
    header[4..8].fill(0);
    let crc = checksum(&header);
    header[4..8].copy_from_slice(&crc.to_le_bytes());
    last.put(128 * 1024, &header);
    assert_eq!(
        refused(&last, good, &options),
        Error::Limit("header sequence number")
    );
}

#[test]
fn a_child_is_opened_writably_only_over_its_parent() {
    let parent = imported(&sample_raw(), &small());
    let child = child_of(&parent);
    let options = SessionOptions::new();
    let refused = |parent: &Disk, identity: SessionIdentity, options: &SessionOptions| {
        let disk = Shared::new(child.fresh());
        let parent = open(parent);
        let error = Session::open_child(disk.clone(), parent, &identity, None, options)
            .map(|_| ())
            .unwrap_err();
        assert!(disk.disk().ops.is_empty(), "{error}");
        error
    };
    let good = session_ids();
    assert_eq!(
        refused(&imported_as(0x41), good, &options),
        Error::Invalid("parent DataWriteGuid does not match the linkage")
    );
    assert_eq!(
        refused(
            &parent,
            SessionIdentity {
                file_write_guid: ids().file_write_guid,
                ..good
            },
            &options
        ),
        Error::Invalid("child FileWriteGuid equals an ancestor's")
    );
    assert_eq!(
        refused(
            &parent,
            SessionIdentity {
                data_write_guid: ids().data_write_guid,
                ..good
            },
            &options
        ),
        Error::Invalid("child DataWriteGuid equals the parent's")
    );
    let shallow = options.with_open_options(OpenOptions::new().with_max_chain_depth(1));
    assert_eq!(
        refused(&parent, good, &shallow),
        Error::Limit("parent chain depth")
    );
    // A dynamic image is not a child.
    let disk = Shared::new(parent.fresh());
    assert_eq!(
        child_session(&disk, &parent, None).map(|_| ()),
        Err(Error::Invalid("image is not differencing"))
    );
    assert!(disk.disk().ops.is_empty());

    // Over its parent it reads as the parent does, through the session too.
    let disk = Shared::new(child.fresh());
    let session = child_session(&disk, &parent, None).unwrap();
    let mut got = vec![0xEE; session.virtual_size() as usize];
    session.read_at(0, &mut got).unwrap();
    assert!(got == sample_raw().model());
    assert_eq!(shape(&disk.disk().ops), ["w64+4", "f", "w128+4", "f"]);

    // A child larger than its parent reads as zeros where the parent ends (as `Image` does).
    let mut small_parent = ImageBuilder::new(MB, MB as u32, 512);
    small_parent.present_block(0, |_| 0x77);
    let linkage = braced(small_parent.data_write);
    let mut larger = ImageBuilder::new(2 * MB, MB as u32, 512).differencing(common::locator(&[
        ("parent_linkage", &linkage),
        ("relative_path", r".\p.vhdx"),
    ]));
    larger.file_write = guid(0x5B);
    let small_parent = Disk::from_bytes(&small_parent.build());
    let disk = Shared::new(Disk::from_bytes(&larger.build()));
    let session = child_session(&disk, &small_parent, None).unwrap();
    let mut got = vec![0xEE; 2 * MB as usize];
    session.read_at(0, &mut got).unwrap();
    assert!(got[..MB as usize].iter().all(|&b| b == 0x77));
    assert!(got[MB as usize..].iter().all(|&b| b == 0));
}

#[test]
fn metadata_changes_go_through_the_log() {
    let parent = imported(&sample_raw(), &small());
    let child = child_of(&parent);
    let (table, _, region) = metadata_of(&child);
    let old = *table.system_item(&Guid::ITEM_PARENT_LOCATOR).unwrap();

    // The paths it has already: nothing but the headers is written.
    let disk = Shared::new(child.fresh());
    drop(child_session(&disk, &parent, Some(&paths())).unwrap());
    assert_eq!(disk.disk().ops.len(), 4);

    let disk = Shared::new(child.fresh());
    let session = child_session(&disk, &parent, Some(&moved())).unwrap();
    let opened = disk.disk();
    // The locator's table entry and the item, one sector each, through an entry of three.
    let table_sector = format!("w{}+4", region / 1024);
    let item_sector = format!("w{}+4", (region + u64::from(old.offset)) / 1024);
    assert_eq!(
        shape(&opened.ops[4..]),
        [
            // An empty entry, stable before either header names the log.
            "w1024+4",
            "f",
            "w64+4",
            "f",
            "w128+4",
            "f",
            // The entry with the changes, stable before they are applied; applied, stable.
            "w1028+12",
            "f",
            &table_sector,
            &item_sector,
            "f",
        ]
    );
    let header = header_at(&opened, 128 * 1024);
    assert_eq!(header.log_guid, session_ids().log_guid);
    // Parent paths are not something a reader of the disk sees.
    assert_eq!(header.data_write_guid, child_ids().data_write_guid);
    assert_eq!(
        session
            .parent_locator()
            .unwrap()
            .vhdx()
            .unwrap()
            .relative_path
            .as_deref(),
        moved().relative
    );

    // Closing flushes and empties the log in both headers.
    let disk = session.close().unwrap().disk();
    assert_eq!(
        shape(&disk.ops[opened.ops.len()..]),
        ["f", "w64+4", "f", "w128+4", "f"]
    );
    for at in [64 * 1024, 128 * 1024] {
        assert_eq!(header_at(&disk, at).log_guid, Guid::ZERO);
    }
    let image = chained(&disk, &parent);
    validate(&image);
    assert!(!image.log_replayed());
    assert_eq!(
        paths_of(&image),
        (
            moved().relative.map(String::from),
            None,
            moved().absolute_win32.map(String::from)
        )
    );
    let linkage = image.parent_locator().unwrap().get("parent_linkage");
    assert_eq!(
        linkage,
        Some(braced(ids().data_write_guid).to_lowercase()).as_deref()
    );
    assert!(content(&image) == sample_raw().model());

    // A second session over the same log, back to shorter paths.
    let disk = Shared::new(disk.fresh());
    Session::open_child(
        disk.clone(),
        open(&parent),
        &later_ids(),
        Some(&paths()),
        &SessionOptions::new(),
    )
    .unwrap()
    .close()
    .unwrap();
    let disk = disk.disk();
    assert_eq!(
        paths_of(&chained(&disk, &parent)),
        paths_of(&chained(&child, &parent))
    );
}

#[test]
fn a_locator_that_outgrows_its_place_moves_to_free_space() {
    let parent = imported(&sample_raw(), &small());
    let mut child = child_of(&parent);
    let (table, _, _) = metadata_of(&child);
    let old = *table.system_item(&Guid::ITEM_PARENT_LOCATOR).unwrap();
    // An item right after the locator.
    let after = old.offset + old.length;
    add_item(&mut child, guid(0x55), 0, after, &[0x66; 100]);

    let disk = Shared::new(child.fresh());
    child_session(&disk, &parent, Some(&moved()))
        .unwrap()
        .close()
        .unwrap();
    let disk = disk.disk();
    let (table, _, region) = metadata_of(&disk);
    let new = *table.system_item(&Guid::ITEM_PARENT_LOCATOR).unwrap();
    assert!(new.length > old.length);
    assert_eq!(new.offset, after + 100);
    assert_eq!(disk.bytes(region + u64::from(after), 100), [0x66; 100]);
    assert_eq!(
        paths_of(&chained(&disk, &parent)).0.as_deref(),
        moved().relative
    );
}

/// An image whose log is pending: a Windows layout whose log overwrites 4 KB of a present block
/// and zeros the 60 KB after.
fn pending() -> Disk {
    let mut b = ImageBuilder::new(4 * MB, MB as u32, 512).windows_layout();
    let block = b.present_block(0, |_| 1) * MB;
    b.log_guid = guid(0x7E);
    let log = windows_log(guid(0x7E), WIN_SEQ, block, &[0xAB; 4096]);
    Disk::from_bytes(&b.with_windows_log(log).build())
}

fn replayed(disk: &Disk) -> Image<&Disk> {
    Image::open(disk, &OpenOptions::new().with_log_replay(true)).unwrap()
}

#[test]
fn a_pending_log_is_applied_before_writing() {
    let base = pending();
    let want = content(&replayed(&base));
    assert_eq!(want[0], 0xAB);
    assert!(Image::open(&base, &OpenOptions::new()).is_err());

    let disk = Shared::new(base.fresh());
    let session = session(&disk).unwrap();
    let opened = disk.disk();
    let shape = shape(&opened.ops);
    // Headers with the log still named, the writes and a flush, and only then no log.
    let (head, rest) = shape.split_at(4);
    assert_eq!(head, ["w64+4", "f", "w128+4", "f"]);
    let (applied, left) = rest.split_at(rest.len() - 4);
    assert_eq!(left, ["w64+4", "f", "w128+4", "f"]);
    assert_eq!(applied.last().unwrap(), "f");
    assert!(applied.len() > 1);
    let Op::Write(_, first) = &opened.ops[0] else {
        panic!("header")
    };
    let first = Header::parse(first.as_slice().try_into().unwrap()).unwrap();
    assert_eq!(first.log_guid, guid(0x7E));
    assert_eq!(first.file_write_guid, session_ids().file_write_guid);

    let mut got = vec![0; want.len()];
    session.read_at(0, &mut got).unwrap();
    assert!(got == want);
    let disk = session.close().unwrap().disk();
    let image = open(&disk);
    assert!(!image.log_replayed());
    assert!(content(&image) == want);

    // A log that writes over the headers, or over itself, is refused before anything is written.
    for (target, error) in [
        (64 * 1024, "log writes over the headers"),
        (MB + 8192, "log writes over itself"),
    ] {
        let mut b = ImageBuilder::new(4 * MB, MB as u32, 512).windows_layout();
        b.log_guid = guid(0x7E);
        let log = windows_log(guid(0x7E), WIN_SEQ, target, &[0xAB; 4096]);
        let disk = Shared::new(Disk::from_bytes(&b.with_windows_log(log).build()));
        assert_eq!(self::session(&disk).map(|_| ()), Err(Error::Invalid(error)));
        assert!(disk.disk().ops.is_empty());
    }
}

/// Cut every step of a writable open of `base`, and of the open after each cut that `judge`
/// passed: `look` must find the old or the new state, and say which.
fn cut_opens(
    base: &Disk,
    ops: &[Op],
    writable: &dyn Fn(&Shared) -> Result<(), Error>,
    look: &dyn Fn(&Disk) -> bool,
) {
    let mut states = Vec::new();
    let mut n = 0u32;
    let (new, old) = cut_everywhere(base, ops, 512, 64, &mut |state, _| {
        n += 1;
        if n % 23 == 0 {
            states.push(state.fresh());
        }
        look(state)
    });
    assert!(new > 0);
    let _ = old;
    assert!(states.len() > 5);
    for state in states {
        let was = look(&state);
        let disk = Shared::new(state.fresh());
        writable(&disk).unwrap();
        let after = disk.disk();
        cut_everywhere(&state, &after.ops, 4096, 8, &mut |twice, _| {
            let after_second_cut = look(twice);
            // What had been done stays done.
            assert!(after_second_cut || !was, "an update was lost");
            true
        });
    }
}

#[test]
fn every_cut_of_a_replay_and_of_the_session_after_it_keeps_the_log_updates() {
    let base = pending();
    let want = content(&replayed(&base));
    let disk = Shared::new(base.fresh());
    session(&disk).unwrap().close().unwrap();
    let ops = disk.disk().ops;
    let look = |state: &Disk| {
        let image = replayed(state);
        validate(&image);
        assert!(content(&image) == want, "the log's updates");
        true
    };
    let writable = |disk: &Shared| {
        Session::open(disk.clone(), &later_ids(), &SessionOptions::new())?
            .close()
            .map(|_| ())
    };
    cut_opens(&base, &ops, &writable, &look);
}

#[test]
fn every_cut_of_a_locator_update_keeps_the_old_paths_or_the_new() {
    let parent = imported(&sample_raw(), &small());
    let mut child = child_of(&parent);
    // An item after the locator, so that the update moves it and changes two places.
    let (table, _, _) = metadata_of(&child);
    let old = *table.system_item(&Guid::ITEM_PARENT_LOCATOR).unwrap();
    add_item(
        &mut child,
        guid(0x55),
        0,
        old.offset + old.length,
        &[0x66; 100],
    );
    let old_paths = paths_of(&chained(&child, &parent));
    let new_paths = (
        moved().relative.map(String::from),
        None,
        moved().absolute_win32.map(String::from),
    );

    let writable = |disk: &Shared| {
        Session::open_child(
            disk.clone(),
            open(&parent),
            &later_ids(),
            Some(&moved()),
            &SessionOptions::new(),
        )?
        .close()
        .map(|_| ())
    };
    let disk = Shared::new(child.fresh());
    child_session(&disk, &parent, Some(&moved()))
        .unwrap()
        .close()
        .unwrap();
    let look = |state: &Disk| {
        let options = OpenOptions::new().with_log_replay(true);
        let image = Image::open_chain(state, &options, &mut Only(&parent)).unwrap();
        validate(&image);
        assert!(content(&image) == sample_raw().model());
        let got = paths_of(&image);
        assert!(got == old_paths || got == new_paths, "{got:?}");
        got == new_paths
    };
    cut_opens(&child, &disk.disk().ops, &writable, &look);
}

#[test]
fn a_store_failure_during_a_writable_open_leaves_old_or_new() {
    let parent = imported(&sample_raw(), &small());
    let child = child_of(&parent);
    let old_paths = paths_of(&chained(&child, &parent));
    let total = {
        let disk = Shared::new(child.fresh());
        child_session(&disk, &parent, Some(&moved()))
            .unwrap()
            .close()
            .unwrap();
        disk.disk().ops.len()
    };
    for fail in 0..total {
        let disk = Shared::new(Disk {
            fail_at: Some(fail),
            ..child.fresh()
        });
        let result = child_session(&disk, &parent, Some(&moved())).and_then(Session::close);
        assert_eq!(result.map(|_| ()), Err(Error::Source), "operation {fail}");
        let left = disk.disk();
        assert_eq!(left.ops.len(), fail, "nothing follows the failure");
        let image = chained(&left, &parent);
        assert!(content(&image) == sample_raw().model());
        let got = paths_of(&image);
        assert!(got == old_paths || got.0.as_deref() == moved().relative);
        // And the next open finishes the job.
        let disk = Shared::new(left.fresh());
        Session::open_child(
            disk.clone(),
            open(&parent),
            &later_ids(),
            Some(&moved()),
            &SessionOptions::new(),
        )
        .unwrap()
        .close()
        .unwrap();
        let disk = disk.disk();
        assert_eq!(
            paths_of(&chained(&disk, &parent)).0.as_deref(),
            moved().relative
        );
    }
}

// Disk writes (`vhdx.write.alloc`, `.bitmap`, `.log`, `.crash`).

/// Bytes that no zero, parent sector or other write holds.
fn pattern(tag: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| tag ^ (i / 512) as u8).collect()
}

const PARENT_TAG: u8 = 0xA5;

/// Six blocks of 1 MB, the last one short, with nothing zero in any of them.
fn full_parent(lss: u32) -> Disk {
    let len = 5 * MB + 8192;
    let raw = Raw::new(len, &[(0, &pattern(PARENT_TAG, len as usize))]);
    imported(&raw, &small().with_logical_sector_size(lss))
}

fn bat_offset(disk: &Disk) -> u64 {
    region::read(disk)
        .unwrap()
        .table
        .resolve(None)
        .unwrap()
        .bat
        .offset
}

fn bat_value(disk: &Disk, index: u64) -> u64 {
    let at = bat_offset(disk) + 8 * index;
    u64::from_le_bytes(disk.bytes(at, 8).try_into().unwrap())
}

fn set_bat(disk: &mut Disk, index: u64, value: u64) {
    let at = bat_offset(disk) + 8 * index;
    disk.put(at, &value.to_le_bytes());
}

/// An offset field that means nothing: past the end of the file.
const STALE: u64 = 900 << 20;

/// A dynamic image of six 1 MB blocks (the last one short) in the states 0, 1, 2, 3, 6 and 0.
fn mixed_dynamic(lss: u32) -> Disk {
    let len = 5 * MB + 8192;
    let raw = Raw::new(len, &[(4 * MB, &pattern(0x44, MB as usize))]);
    let mut disk = imported(&raw, &small().with_logical_sector_size(lss));
    for (block, value) in [(0, 0), (1, 1 | STALE), (3, 3 | STALE), (5, 0)] {
        set_bat(&mut disk, block, value);
    }
    disk
}

/// The index of the sector bitmap entry of chunk 0 for 1 MB blocks (2.5).
const fn bitmap_index(lss: u32) -> u64 {
    (1 << 23) * lss as u64 / MB
}

/// A child of `parent` with blocks of 1 MB in the states 0, 2, 3, 1, 0 and 0. With `stale`, its
/// sector bitmap block is there already with every bit set.
fn mixed_child(parent: &Disk, stale: bool) -> Disk {
    let mut child = Disk::default();
    let options = ChildOptions::new().with_block_size(MB as u32);
    let lss = open(parent).logical_sector_size();
    create_child(&mut child, &open(parent), &child_ids(), &paths(), &options).unwrap();
    for (block, value) in [(1, 2), (2, 3 | STALE), (3, 1 | STALE)] {
        set_bat(&mut child, block, value);
    }
    if stale {
        let at = child.len();
        child.put(at, &vec![0xFF; MB as usize]);
        set_bat(&mut child, bitmap_index(lss), 6 | at);
    }
    child.fresh()
}

/// What a mixed child reads as before it is written.
fn child_model(parent: &Disk) -> Vec<u8> {
    let mut model = content(&open(parent));
    model[MB as usize..4 * MB as usize].fill(0);
    model
}

fn apply_write(model: &mut [u8], offset: u64, data: &[u8]) {
    model[offset as usize..offset as usize + data.len()].copy_from_slice(data);
}

fn read_all<P: ByteSource>(session: &Session<Shared, P>) -> Vec<u8> {
    let mut out = vec![0xEE; session.virtual_size() as usize];
    session.read_at(0, &mut out).unwrap();
    out
}

fn states(disk: &Disk, blocks: u64) -> Vec<u64> {
    (0..blocks).map(|i| bat_value(disk, i) & 7).collect()
}

fn op_count(disk: &Shared) -> usize {
    disk.0.borrow().ops.len()
}

fn flushes(ops: &[Op]) -> usize {
    ops.iter().filter(|op| matches!(op, Op::Flush)).count()
}

#[test]
fn a_new_block_holds_the_write_and_zeros() {
    for lss in [512u32, 4096] {
        let base = mixed_dynamic(lss);
        let unit = u64::from(lss);
        let mut model = content(&open(&base));
        let disk = Shared::new(base.fresh());
        let mut session = session(&disk).unwrap();
        let before = disk.disk().len();
        let size = session.virtual_size();
        for (i, (offset, len)) in [
            (3 * unit, 2 * unit),
            // Across the ends of blocks 1 and 2, and in place in blocks 0 and 4.
            (MB - unit, 2 * unit),
            (2 * MB - unit, 2 * unit),
            (3 * MB, MB),
            (4 * MB + unit, unit),
            (0, unit),
            (size - unit, unit),
        ]
        .into_iter()
        .enumerate()
        {
            let data = pattern(0x10 + i as u8, len as usize);
            session.write_at(offset, &data).unwrap();
            apply_write(&mut model, offset, &data);
            assert!(
                read_all(&session) == model,
                "write {i}, before it is published"
            );
        }
        session.flush().unwrap();
        assert!(read_all(&session) == model);
        let left = session.close().unwrap().disk();
        // Five blocks are new: 0, 1, 2, 3 and 5.
        assert_eq!(left.len(), before + 5 * MB);
        assert_eq!(states(&left, 6), [6; 6]);
        let image = open(&left);
        validate(&image);
        assert!(content(&image) == model);
        assert_eq!(image.data_write_guid(), session_ids().data_write_guid);
    }
}

#[test]
fn a_write_to_a_fixed_image_is_in_place() {
    let mut base = Disk::default();
    create(&mut base, 3 * MB, &ids(), &small().with_fixed(true)).unwrap();
    let disk = Shared::new(base.fresh());
    let mut session = session(&disk).unwrap();
    let opened = op_count(&disk);
    session.write_at(MB - 512, &pattern(7, 1024)).unwrap();
    // The DataWriteGuid, in both headers, and then the data, split at the block boundary: no flush
    // after it and no log.
    assert_eq!(
        shape(&disk.disk().ops[opened..]),
        ["w64+4", "f", "w128+4", "f", "w5119+0", "w5120+0"]
    );
    let header = header_at(&disk.disk(), 64 * 1024);
    assert_eq!(header.data_write_guid, session_ids().data_write_guid);
    assert_eq!(header.log_guid, Guid::ZERO);
    let mut model = vec![0; 3 * MB as usize];
    apply_write(&mut model, MB - 512, &pattern(7, 1024));
    assert!(content(&open(&session.close().unwrap().disk())) == model);
}

#[test]
fn a_refused_or_empty_write_changes_nothing() {
    for lss in [512u32, 4096] {
        let disk = Shared::new(mixed_dynamic(lss).fresh());
        let mut session = session(&disk).unwrap();
        let opened = op_count(&disk);
        let size = session.virtual_size();
        let unit = lss as usize;
        let unaligned = Err(Error::Invalid(
            "write not aligned to the logical sector size",
        ));
        let past = Err(Error::Invalid("write past the end of the virtual disk"));
        assert_eq!(session.write_at(1, &vec![1; unit]), unaligned);
        assert_eq!(session.write_at(0, &vec![1; unit - 1]), unaligned);
        assert_eq!(session.write_at(size, &vec![1; unit]), past);
        assert_eq!(
            session.write_at(u64::MAX - u64::from(lss) + 1, &vec![1; unit]),
            past
        );
        assert_eq!(session.write_at(size, &[]), Ok(()));
        assert_eq!(op_count(&disk), opened);
        assert!(!session.is_poisoned());
        session.write_at(0, &vec![1; unit]).unwrap();
    }
}

#[test]
fn a_partial_write_to_a_child_keeps_the_parent_elsewhere() {
    for (lss, stale) in [(512u32, true), (512, false), (4096, true)] {
        let parent = full_parent(lss);
        let base = mixed_child(&parent, stale);
        let unit = u64::from(lss);
        let mut model = child_model(&parent);
        assert!(content(&chained(&base, &parent)) == model);
        let disk = Shared::new(base.fresh());
        let mut session = child_session(&disk, &parent, None).unwrap();
        let size = session.virtual_size();
        let writes = [
            // Blocks 0 to 4, a few sectors each; block 5, all of it.
            (unit, 3 * unit),
            (MB + unit, unit),
            (2 * MB + unit, unit),
            (3 * MB + unit, unit),
            (4 * MB + 5 * unit, unit),
            (5 * MB, size - 5 * MB),
            // Blocks 0 and 4 again: new sectors, sectors it has, and a run of both.
            (9 * unit, unit),
            (2 * unit, 4 * unit),
            (unit, unit),
            (4 * MB - unit, 2 * unit),
        ];
        for (i, (offset, len)) in writes.into_iter().enumerate() {
            let data = pattern(0x10 + i as u8, len as usize);
            session.write_at(offset, &data).unwrap();
            apply_write(&mut model, offset, &data);
            assert!(
                read_all(&session) == model,
                "write {i}, before it is published"
            );
            if i % 4 == 3 {
                session.flush().unwrap();
                assert!(read_all(&session) == model, "write {i}, published");
            }
        }
        let left = session.close().unwrap().disk();
        assert_eq!(states(&left, 6), [7, 6, 6, 6, 7, 6]);
        let image = chained(&left, &parent);
        assert!(content(&image) == model);
        // The blocks a partial write made and the one bitmap block.
        let bitmap = bat_value(&left, bitmap_index(lss));
        assert_eq!(bitmap & 7, 6);
        assert_eq!(left.len(), base.len() + 6 * MB + if stale { 0 } else { MB });
        // Block 0's bits are the sectors written, whatever was there before.
        let bits = left.bytes(bitmap >> 20 << 20, (MB / unit / 8) as usize);
        let mut want = vec![0u8; bits.len()];
        for sector in [1, 2, 3, 4, 5, 9] {
            want[sector / 8] |= 1 << (sector % 8);
        }
        assert_eq!(bits, want);
    }
}

#[test]
fn data_written_in_place_needs_no_flush_and_no_commit() {
    let parent = full_parent(512);
    let disk = Shared::new(mixed_child(&parent, false).fresh());
    let mut session = child_session(&disk, &parent, None).unwrap();
    session.write_at(0, &pattern(1, 4096)).unwrap();
    session.write_at(MB, &pattern(2, 4096)).unwrap();
    // Before it is published and after: into a partially present block's own sectors, and into a
    // fully present block.
    for round in 0..2 {
        let before = op_count(&disk);
        session.write_at(512, &pattern(3, 1024)).unwrap();
        session.write_at(MB + 8192, &pattern(4, 512)).unwrap();
        let ops = disk.disk().ops[before..].to_vec();
        assert!(
            matches!(ops[..], [Op::Write(..), Op::Write(..)]),
            "round {round}: {:?}",
            shape(&ops)
        );
        session.flush().unwrap();
    }
    // With nothing to publish, a flush is the store's flush alone.
    let before = op_count(&disk);
    session.flush().unwrap();
    assert_eq!(shape(&disk.disk().ops[before..]), ["f"]);
}

#[test]
fn sequential_allocation_commits_once_per_flush() {
    let mut base = Disk::default();
    create(&mut base, 40 * MB, &ids(), &small()).unwrap();
    let parent = full_parent(512);
    let chunk = vec![7u8; 64 * 1024];

    // 32 new blocks of a dynamic image, 512 writes.
    let disk = Shared::new(base.fresh());
    let mut dynamic = session(&disk).unwrap();
    // The first write of a session: the DataWriteGuid, and the log when it is first used.
    dynamic.write_at(39 * MB, &chunk).unwrap();
    dynamic.flush().unwrap();
    let before = op_count(&disk);
    for i in 0..512 {
        dynamic.write_at(i * 64 * 1024, &chunk).unwrap();
    }
    dynamic.flush().unwrap();
    assert_eq!(flushes(&disk.disk().ops[before..]), 3);

    // A child: 1,024 writes of 4 KB fill four blocks and set every bit.
    let disk = Shared::new(mixed_child(&parent, false).fresh());
    let mut child = child_session(&disk, &parent, None).unwrap();
    child.write_at(5 * MB, &chunk[..4096]).unwrap();
    child.flush().unwrap();
    let before = op_count(&disk);
    for i in 0..1024 {
        child.write_at(i * 4096, &chunk[..4096]).unwrap();
    }
    child.flush().unwrap();
    assert_eq!(flushes(&disk.disk().ops[before..]), 3);
}

/// The log writes of `ops`, each with the offsets its descriptors change.
fn log_entries(ops: &[Op]) -> Vec<(Vec<u64>, Vec<u8>)> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Write(at, bytes) if (MB..2 * MB).contains(at) => {
                assert_eq!(&bytes[..4], b"loge", "one write per entry here");
                let count = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
                let offsets = (0..count)
                    .map(|i| {
                        let d = &bytes[64 + 32 * i..][..32];
                        u64::from_le_bytes(d[16..24].try_into().unwrap())
                    })
                    .collect();
                Some((offsets, bytes.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn payload_never_goes_through_the_log() {
    let parent = full_parent(512);
    let base = mixed_child(&parent, false);
    let disk = Shared::new(base.fresh());
    let mut session = child_session(&disk, &parent, None).unwrap();
    let data = vec![0xC3u8; 8192];
    for offset in [0, 8192, MB, 4 * MB - 4096, 0] {
        session.write_at(offset, &data).unwrap();
        session.flush().unwrap();
        session.write_at(offset, &data).unwrap();
    }
    let left = session.close().unwrap().disk();
    let bat = bat_offset(&left);
    let bitmap = bat_value(&left, bitmap_index(512)) >> 20 << 20;
    let entries = log_entries(&left.ops);
    assert!(entries.len() > 4);
    for (offsets, bytes) in &entries {
        for &at in offsets {
            assert!(
                (bat..bat + MB).contains(&at) || (bitmap..bitmap + MB).contains(&at),
                "a descriptor at {at}"
            );
        }
        assert!(
            !bytes.windows(16).any(|w| w == [0xC3; 16]),
            "payload in the log"
        );
    }
    // The payload was written, outside the log.
    assert!(
        left.ops
            .iter()
            .any(|op| matches!(op, Op::Write(_, b) if b.starts_with(&data)))
    );
}

#[test]
fn changes_over_one_entry_are_split_into_valid_commits() {
    // One 512-byte write every 16 MB: each new block of the child changes a bitmap sector of its
    // own, so 200 of them do not fit an entry of 126 sectors.
    const STEP: u64 = 16 * MB;
    let mut parent = Disk::default();
    create(&mut parent, 200 * STEP, &ids(), &small()).unwrap();
    let parent = parent.fresh();
    let mut base = Disk::default();
    let options = ChildOptions::new().with_block_size(MB as u32);
    create_child(&mut base, &open(&parent), &child_ids(), &paths(), &options).unwrap();
    let base = base.fresh();

    let disk = Shared::new(base.fresh());
    let mut session = child_session(&disk, &parent, None).unwrap();
    for i in 0..200 {
        session.write_at(i * STEP, &[i as u8 + 1; 512]).unwrap();
    }
    // One commit was made by the writes themselves.
    let unflushed = log_entries(&disk.disk().ops);
    assert_eq!(unflushed.len(), 2, "the empty first entry and one commit");
    session.flush().unwrap();
    let flushed = op_count(&disk);
    let left = session.into_store().disk();
    let entries = log_entries(&left.ops);
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|(offsets, _)| offsets.len() <= 126));

    let (opened, _) = cut_everywhere(&base, &left.ops, 512, 16, &mut |state, cut| {
        let image = chained(state, &parent);
        validate(&image);
        let mut sector = [0u8; 512];
        for i in 0..200u64 {
            image.read_at(i * STEP, &mut sector).unwrap();
            let new = [i as u8 + 1; 512];
            assert!(
                sector == new || (cut < flushed && sector == [0; 512]),
                "cut {cut}, {i}"
            );
        }
        true
    });
    assert!(opened > 100);
}

#[derive(Clone, Copy)]
enum Step {
    Write(u64, u64),
    Flush,
}

/// What a script did: the content before it, each write with the operations issued when it began,
/// and each flush with the operations issued when it returned and the writes made before it.
struct Script {
    base: Vec<u8>,
    writes: Vec<(usize, u64, Vec<u8>)>,
    flushed: Vec<(usize, usize)>,
}

impl Script {
    fn run<P: ByteSource>(
        disk: &Shared,
        session: &mut Session<Shared, P>,
        steps: &[Step],
        tag: u8,
    ) -> Self {
        let unit = u64::from(session.logical_sector_size());
        let mut script = Self {
            base: read_all(session),
            writes: Vec::new(),
            flushed: Vec::new(),
        };
        let mut model = script.base.clone();
        for step in steps {
            match *step {
                // In sectors, so that a script serves both sector sizes.
                Step::Write(at, len) => {
                    let offset = at / 4096 * 4096 + at % 4096 * unit;
                    let tag = tag + script.writes.len() as u8;
                    let data = pattern(tag, (len * unit) as usize);
                    script.writes.push((op_count(disk), offset, data.clone()));
                    session.write_at(offset, &data).unwrap();
                    apply_write(&mut model, offset, &data);
                }
                Step::Flush => {
                    session.flush().unwrap();
                    script.flushed.push((op_count(disk), script.writes.len()));
                }
            }
            assert!(read_all(session) == model);
        }
        script
    }

    /// Every sector of `got`, seen after `cut` operations, is what it held at the last flush that
    /// had returned or what a write begun since put there.
    fn judge(&self, got: &[u8], cut: usize, unit: usize) {
        let kept = self
            .flushed
            .iter()
            .filter(|&&(done, _)| done <= cut)
            .map(|&(_, writes)| writes)
            .next_back()
            .unwrap_or(0);
        let mut model = self.base.clone();
        for (_, offset, data) in &self.writes[..kept] {
            apply_write(&mut model, *offset, data);
        }
        if got == model {
            return;
        }
        for (i, (sector, old)) in got.chunks(unit).zip(model.chunks(unit)).enumerate() {
            if sector == old {
                continue;
            }
            let at = (i * unit) as u64;
            let newer = self.writes[kept..].iter().any(|(began, offset, data)| {
                *began <= cut
                    && (*offset..*offset + data.len() as u64).contains(&at)
                    && data[(at - offset) as usize..][..unit] == *sector
            });
            assert!(
                newer,
                "cut {cut}, sector {i} is neither old nor new (first byte {:#x}, old {:#x})",
                sector[0], old[0]
            );
        }
    }
}

/// Writes given as `(block * 4096 + sector, sectors)`.
fn script_steps() -> [Vec<Step>; 2] {
    const B: u64 = 4096;
    let first = vec![
        Step::Write(1, 3),
        Step::Write(B + 1, 1),
        Step::Flush,
        // Bits of a published block, sectors it has, and new blocks, before one commit.
        Step::Write(6, 2),
        Step::Write(2, 1),
        Step::Write(B + 1, 2),
        Step::Write(2 * B + 3, 1),
        Step::Write(4 * B + 9, 1),
        Step::Write(4 * B + 9, 1),
        Step::Flush,
        Step::Write(4 * B + 10, 2),
        Step::Write(3 * B + 2, 1),
        Step::Write(2, 5),
        Step::Flush,
        Step::Write(5 * B, 16),
        Step::Write(20, 1),
    ];
    let second = vec![
        Step::Write(30, 2),
        Step::Write(3 * B, 1),
        Step::Write(4 * B + 1, 1),
        Step::Flush,
        Step::Write(31, 2),
        Step::Write(5 * B + 1, 1),
    ];
    [first, second]
}

/// Run the script on `base`, cut it everywhere, and for some of the states left: open it writably
/// again, run more, and cut that too.
fn crash_cuts(base: &Disk, parent: Option<&Disk>, unit: usize) {
    let [first, second] = script_steps();
    let open_writable = |disk: &Shared, ids: SessionIdentity| {
        let options = SessionOptions::new();
        match parent {
            None => Session::open(disk.clone(), &ids, &options).map(Either::Plain),
            Some(parent) => Session::open_child(disk.clone(), open(parent), &ids, None, &options)
                .map(Either::Child),
        }
        .unwrap()
    };
    let look = |state: &Disk| {
        let options = OpenOptions::new().with_log_replay(true);
        let image = match parent {
            None => Image::open(state, &options),
            Some(p) => Image::open_chain(state, &options, &mut Only(p)),
        }
        .unwrap_or_else(|e| panic!("a cut state does not open: {e}"));
        validate(&image);
        content(&image)
    };

    let disk = Shared::new(base.fresh());
    let script = match open_writable(&disk, session_ids()) {
        Either::Plain(mut s) => Script::run(&disk, &mut s, &first, 0x10),
        Either::Child(mut s) => Script::run(&disk, &mut s, &first, 0x10),
    };
    let mut states = Vec::new();
    let mut n = 0u32;
    let ops = disk.disk().ops;
    cut_everywhere(base, &ops, unit, 32, &mut |state, cut| {
        script.judge(&look(state), cut, unit);
        n += 1;
        if n % 97 == 0 {
            states.push(state.fresh());
        }
        true
    });
    assert!(states.len() > 5, "{}", states.len());
    let mut replayed = 0;
    for state in states {
        replayed += u32::from(Image::open(&state, &OpenOptions::new()).is_err());
        let disk = Shared::new(state.fresh());
        let script = match open_writable(&disk, later_ids()) {
            Either::Plain(mut s) => Script::run(&disk, &mut s, &second, 0x60),
            Either::Child(mut s) => Script::run(&disk, &mut s, &second, 0x60),
        };
        assert!(script.base == look(&state));
        cut_everywhere(&state, &disk.disk().ops, unit, 8, &mut |twice, cut| {
            script.judge(&look(twice), cut, unit);
            true
        });
    }
    assert!(replayed > 0);
}

enum Either<'a> {
    Plain(Session<Shared>),
    Child(Session<Shared, &'a Disk>),
}

#[test]
fn every_cut_point_opens_and_keeps_flushed_writes() {
    let parent = full_parent(512);
    crash_cuts(&mixed_child(&parent, true), Some(&parent), 512);
}

#[test]
fn every_cut_point_of_a_child_without_a_bitmap_block_is_old_or_new() {
    let parent = full_parent(4096);
    crash_cuts(&mixed_child(&parent, false), Some(&parent), 4096);
}

#[test]
fn every_cut_point_of_a_dynamic_image_is_old_or_new() {
    crash_cuts(&mixed_dynamic(512), None, 512);
}

#[test]
fn a_write_past_the_first_chunk_uses_that_chunks_entries() {
    // With 1 MB blocks and 512-byte sectors a chunk is 4 GB: 4,096 payload entries, then the
    // chunk's sector bitmap entry.
    const CHUNK: u64 = 4096 * MB;
    let mut base = Disk::default();
    create(&mut base, CHUNK + 4 * MB, &ids(), &small()).unwrap();
    let disk = Shared::new(base.fresh());
    let mut session = session(&disk).unwrap();
    session.write_at(CHUNK + 512, &pattern(1, 1024)).unwrap();
    let parent = session.close().unwrap().disk().fresh();
    assert_eq!(bat_value(&parent, 4097) & 7, 6);

    let mut child = Disk::default();
    let options = ChildOptions::new().with_block_size(MB as u32);
    create_child(&mut child, &open(&parent), &child_ids(), &paths(), &options).unwrap();
    let disk = Shared::new(child.fresh());
    let mut session = Session::open_child(
        disk.clone(),
        open(&parent),
        &later_ids(),
        None,
        &SessionOptions::new(),
    )
    .unwrap();
    session.write_at(CHUNK + 1024, &[9; 512]).unwrap();
    let left = session.close().unwrap().disk();
    // Block 4096 is the entry after the first chunk's bitmap entry; chunk 1's bitmap entry
    // follows its 4,096 payload entries.
    assert_eq!(bat_value(&left, 4097) & 7, 7);
    assert_eq!(bat_value(&left, 2 * 4097 - 1) & 7, 6);
    assert_eq!(bat_value(&left, 4096), 0, "chunk 0 has no bitmap block");
    let image = chained(&left, &parent);
    validate(&image);
    let mut got = vec![0; 2048];
    image.read_at(CHUNK, &mut got).unwrap();
    let mut want = vec![0; 2048];
    apply_write(&mut want, 512, &pattern(1, 1024));
    apply_write(&mut want, 1024, &[9; 512]);
    assert!(got == want);
}

#[test]
fn a_store_failure_during_a_write_poisons_the_session() {
    let parent = full_parent(512);
    let base = mixed_child(&parent, false);
    let model = child_model(&parent);
    let mut new = model.clone();
    apply_write(&mut new, 512, &pattern(1, 1024));
    let run = |disk: &Shared| {
        let mut session = child_session(disk, &parent, None).unwrap();
        let opened = op_count(disk);
        let result = session
            .write_at(512, &pattern(1, 1024))
            .and_then(|()| session.flush());
        (session, opened, result)
    };
    let disk = Shared::new(base.fresh());
    let (_, opened, result) = run(&disk);
    result.unwrap();
    let total = op_count(&disk);
    for fail in opened..total {
        let disk = Shared::new(Disk {
            fail_at: Some(fail),
            ..base.fresh()
        });
        let (mut session, _, result) = run(&disk);
        assert_eq!(result, Err(Error::Source), "operation {fail}");
        assert!(session.is_poisoned());
        assert!(session.write_at(0, &[0; 512]).is_err());
        assert!(session.read_at(0, &mut [0; 512]).is_err());
        assert!(session.flush().is_err());
        assert!(session.close().is_err());
        let left = disk.disk();
        assert_eq!(left.ops.len(), fail, "nothing follows the failure");
        let got = content(&chained(&left, &parent));
        assert!(got == model || got == new, "operation {fail}");
    }
}

#[test]
fn a_large_blocks_bits_span_bitmap_sectors() {
    // A 32 MB block of 512-byte sectors has 65,536 bits: two sectors of the sector bitmap.
    const BLOCK: u64 = 32 * MB;
    let mut base = Disk::default();
    create(&mut base, 2 * BLOCK, &ids(), &small()).unwrap();
    let disk = Shared::new(base.fresh());
    let mut session = session(&disk).unwrap();
    for at in [BLOCK, BLOCK + 20 * MB, 2 * BLOCK - 512] {
        session.write_at(at, &[0xA5; 512]).unwrap();
    }
    let parent = session.close().unwrap().disk().fresh();

    let mut child = Disk::default();
    let options = ChildOptions::new().with_block_size(BLOCK as u32);
    create_child(&mut child, &open(&parent), &child_ids(), &paths(), &options).unwrap();
    // A bitmap block with every bit set, left from before.
    let bitmap = child.len();
    child.put(bitmap, &vec![0xFF; MB as usize]);
    set_bat(&mut child, (1 << 23) * 512 / BLOCK, 6 | bitmap);
    let disk = Shared::new(child.fresh());
    let mut session = Session::open_child(
        disk.clone(),
        open(&parent),
        &later_ids(),
        None,
        &SessionOptions::new(),
    )
    .unwrap();
    let writes = [BLOCK + 512, BLOCK + 16 * MB - 512, 2 * BLOCK - 1024];
    for (i, at) in writes.into_iter().enumerate() {
        session.write_at(at, &pattern(i as u8 + 1, 1024)).unwrap();
        session.flush().unwrap();
    }
    let left = session.close().unwrap().disk();
    assert_eq!(bat_value(&left, 1) & 7, 7);
    let image = chained(&left, &parent);
    validate(&image);
    let mut want = vec![0; BLOCK as usize];
    for at in [0, 20 * MB, BLOCK - 512] {
        apply_write(&mut want, at, &[0xA5; 512]);
    }
    for (i, at) in writes.into_iter().enumerate() {
        apply_write(&mut want, at - BLOCK, &pattern(i as u8 + 1, 1024));
    }
    let mut got = vec![0xEE; BLOCK as usize];
    image.read_at(BLOCK, &mut got).unwrap();
    assert!(got == want);
}

/// 2.2.2: a `LogLength` of zero is no log, and a log of no bytes overlaps nothing, whatever
/// `LogOffset` says.
#[test]
fn a_write_across_the_offset_of_an_absent_log_is_not_a_write_over_the_log() {
    let mut base = Disk::default();
    let options = CreateOptions::new().with_block_size(8 * MB as u32);
    create(&mut base, 32 * MB, &ids(), &options).unwrap();
    // The first block goes to the end of the file: put the offset one MB into it.
    let inside = base.len() + MB;
    for at in [64 * 1024, 128 * 1024] {
        let mut h = base.bytes(at, 4096);
        h[68..72].fill(0);
        h[72..80].copy_from_slice(&inside.to_le_bytes());
        h[4..8].fill(0);
        let crc = checksum(&h);
        h[4..8].copy_from_slice(&crc.to_le_bytes());
        base.put(at, &h);
    }
    let disk = Shared::new(base.fresh());
    let mut session = session(&disk).unwrap();
    session.write_at(MB - 512, &[0x5A; 1024]).unwrap();
    let mut got = [0; 1024];
    session.read_at(MB - 512, &mut got).unwrap();
    assert_eq!(got, [0x5A; 1024]);
    session.close().unwrap();
}

/// A replay may extend the file (2.3.3), but not past the caller's size cap, which
/// [`OpenOptions::with_max_file_len`] puts on writing: the file would then be one the same options
/// refuse to open.
#[test]
fn a_replay_past_the_size_cap_is_refused_before_anything_is_written() {
    let mut b = ImageBuilder::new(4 * MB, MB as u32, 512).windows_layout();
    b.log_guid = guid(0x7E);
    // A data descriptor far past the end of the file.
    let log = windows_log(guid(0x7E), WIN_SEQ, 64 * MB, &[0xAB; 4096]);
    let base = Disk::from_bytes(&b.with_windows_log(log).build());
    let capped =
        SessionOptions::new().with_open_options(OpenOptions::new().with_max_file_len(32 * MB));
    let disk = Shared::new(base.fresh());
    let opened = Session::open(disk.clone(), &session_ids(), &capped);
    assert_eq!(opened.map(|_| ()), Err(Error::Limit("image size")));
    assert!(disk.disk().ops.is_empty());
}

#[test]
#[ignore = "vhdx.write.windows: not built"]
fn windows_reads_what_was_written() {}
