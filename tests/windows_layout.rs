//! The layout Windows (Hyper-V `New-VHD`) writes, which nine real images showed differs from the
//! default of `tests/common/mod.rs` in ways the parsers tolerate and nothing else pinned: a reserved
//! 1 MiB log that is never empty but never matches the header, metadata at 2 MiB and the BAT at
//! 3 MiB, metadata items packed with no padding, a stale copy of the last table entry past the
//! table's count, a parent locator packed the same way, and a differencing child that shares its
//! parent's Virtual Disk ID and `DataWriteGuid`. Every image here is built with
//! `ImageBuilder::windows_layout`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::unreadable_literal,
    clippy::doc_markdown,
    clippy::too_many_lines
)]

mod common;

use common::{ImageBuilder, MB, PathOpener, WIN_SEQ, braced, guid, windows_locator, windows_log};
use vhdkit::disk::{Extent, Image, OpenOptions};
use vhdkit::header;
use vhdkit::inspect::{DiskType, Limits, inspect};
use vhdkit::log::{ReplayLimits, needed, replay};
use vhdkit::parent::PathKind;
use vhdkit::{Error, Guid};

const ABSOLUTE: &str = r"D:\vms\parent.vhdx";
const RELATIVE: &str = r".\parent.vhdx";
const VOLUME: &str = r"\\?\Volume{0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0}\vms\parent.vhdx";

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn plan(image: &Image<&[u8]>, offset: u64, len: u64) -> Vec<Extent> {
    image
        .plan_read(offset, len)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn base() -> ImageBuilder {
    ImageBuilder::new(4 * MB, 1 << 20, 512).windows_layout()
}

#[test]
fn windows_layout_bytes_are_what_windows_writes() {
    let mut b = base();
    b.present_block(0, |_| 0x55);
    let img = b.build();
    // Header section 1 MiB, log at 1 MiB, metadata at 2 MiB, BAT at 3 MiB.
    assert_eq!((b.metadata_offset(), b.bat_offset()), (2 * MB, 3 * MB));
    // Both headers: sequence numbers 4 and 5, Version 1, LogVersion 0, the reserved log, no LogGuid.
    for (at, seq) in [(65536usize, 4u64), (131072, 5)] {
        let h = &img[at..at + 4096];
        assert_eq!(le64(h, 8), seq);
        assert_eq!(&h[48..64], &[0u8; 16]);
        assert_eq!(&h[64..66], &[0, 0]);
        assert_eq!(&h[66..68], &[1, 0]);
        assert_eq!((le32(h, 68), le64(h, 72)), (0x100000, 0x100000));
    }
    // Region table: the BAT first, then metadata, both Required.
    let t = &img[196608..196608 + 65536];
    assert_eq!(le32(t, 8), 2);
    assert_eq!(&t[16..32], Guid::REGION_BAT.as_bytes());
    assert_eq!(le64(t, 32), 3 * MB);
    assert_eq!(le32(t, 44), 1);
    assert_eq!(&t[48..64], Guid::REGION_METADATA.as_bytes());
    assert_eq!(le64(t, 64), 2 * MB);
    assert_eq!(le32(t, 76), 1);
    // Metadata table: five entries here, items packed from 0x10000 (8, 8, 4, 4, 16 bytes).
    let m = &img[2 * MB as usize..3 * MB as usize];
    assert_eq!(u16::from_le_bytes([m[10], m[11]]), 5);
    let order = [
        Guid::ITEM_FILE_PARAMETERS,
        Guid::ITEM_VIRTUAL_DISK_SIZE,
        Guid::ITEM_LOGICAL_SECTOR_SIZE,
        Guid::ITEM_PHYSICAL_SECTOR_SIZE,
        Guid::ITEM_VIRTUAL_DISK_ID,
    ];
    let mut at = 0x10000u32;
    for (i, (id, len)) in order.iter().zip([8u32, 8, 4, 4, 16]).enumerate() {
        let e = 32 + 32 * i;
        assert_eq!(&m[e..e + 16], id.as_bytes());
        assert_eq!((le32(m, e + 16), le32(m, e + 20)), (at, len));
        at += len;
    }
    // The stale copy of the last entry sits at index EntryCount, so the bytes after the table's
    // last entry are not zero.
    assert_eq!(&m[32 + 32 * 5..32 + 32 * 6], &m[32 + 32 * 4..32 + 32 * 5]);
    assert!(m[32 + 32 * 5..32 + 32 * 6].iter().any(|&x| x != 0));
}

#[test]
fn windows_layout_opens_plans_and_validates() {
    let mut b = base();
    let m0 = b.present_block(0, |i| (i % 251) as u8);
    let img = b.build();
    let image = Image::open(&img[..], &OpenOptions::new()).unwrap();
    assert!(!image.log_replayed());
    assert_eq!(image.virtual_size(), 4 * MB);
    assert_eq!(image.virtual_disk_id(), guid(0xD1));
    image.validate_bat(1 << 20, 1 << 20).unwrap();
    assert_eq!(
        plan(&image, 0, 2 * MB),
        [
            Extent::File {
                offset: m0 * MB,
                len: MB
            },
            Extent::Zero { len: MB }
        ]
    );
    let mut buf = [0u8; 8];
    image.read_at(251, &mut buf).unwrap();
    assert_eq!(buf, [0, 1, 2, 3, 4, 5, 6, 7]);
    let r = inspect(&img[..], Limits::default()).unwrap();
    assert_eq!(r.disk_type, DiskType::Dynamic);
    assert_eq!(r.virtual_disk_id, guid(0xD1));
    assert!(!r.log_pending);
}

#[test]
fn a_zero_log_guid_over_valid_but_foreign_entries_is_never_replayed() {
    let mut b = base();
    let m0 = b.present_block(0, |_| 0x55);
    let img = b.build();
    // The region really holds entries: the first sector of each is a loge, not zeros.
    assert_eq!(&img[MB as usize..MB as usize + 4], b"loge");
    assert_eq!(&img[MB as usize + 4096..MB as usize + 4100], b"loge");
    assert_eq!(le64(&img, MB as usize + 16), WIN_SEQ);
    assert!(le32(&img, MB as usize + 20) != 0, "high half is set");
    let h = header::read_current(&&img[..]).unwrap().header;
    assert!(h.log_guid.is_zero());
    assert_eq!((h.log_offset, h.log_length), (MB, 1 << 20));
    assert!(!needed(&h));
    assert!(
        replay(&&img[..], &h, ReplayLimits::default())
            .unwrap()
            .is_none()
    );
    // Asking for replay changes nothing: the data descriptor would overwrite the BAT at 3 MiB if it
    // were applied, and the image opens, validates and reads as built.
    let image = Image::open(&img[..], &OpenOptions::new().with_log_replay(true)).unwrap();
    assert!(!image.log_replayed());
    image.validate_bat(1 << 20, 1 << 20).unwrap();
    assert_eq!(
        plan(&image, 0, MB),
        [Extent::File {
            offset: m0 * MB,
            len: MB
        }]
    );
    let r = inspect(&img[..], Limits::default()).unwrap();
    assert!(!r.log_pending);
}

#[test]
fn a_matching_log_guid_in_the_windows_layout_replays() {
    let g = guid(0x5E);
    let sector = [0xCDu8; 4096];
    // A payload block at 4 MiB; the log overwrites its first sector and zeroes the next fifteen.
    let mut probe = base();
    let m0 = probe.present_block(0, |_| 0x55);
    let mut b = base().with_windows_log(windows_log(g, WIN_SEQ, m0 * MB, &sector));
    assert_eq!(b.present_block(0, |_| 0x55), m0);
    b.log_guid = g;
    let img = b.build();
    let h = header::read_current(&&img[..]).unwrap().header;
    assert!(needed(&h));
    // Without the request the image is refused, never read stale.
    assert!(matches!(
        Image::open(&img[..], &OpenOptions::new()),
        Err(Error::Unsupported(_))
    ));
    let r = inspect(&img[..], Limits::default()).unwrap();
    assert!(r.log_pending);
    let image = Image::open(&img[..], &OpenOptions::new().with_log_replay(true)).unwrap();
    assert!(image.log_replayed());
    let mut buf = vec![0u8; 16 * 4096];
    image.read_at(0, &mut buf).unwrap();
    assert!(buf[..4096].iter().all(|&x| x == 0xCD));
    assert!(buf[4096..].iter().all(|&x| x == 0));
    // The bytes after the replayed range are the block's own.
    let mut tail = [0u8; 4];
    image.read_at(16 * 4096, &mut tail).unwrap();
    assert_eq!(tail, [0x55; 4]);
    // The file itself was not written.
    let at = (m0 * MB) as usize;
    assert_eq!(&img[at..at + 4], &[0x55; 4]);
}

#[test]
fn a_windows_differencing_child_shares_its_parents_identity_and_chains() {
    let mut p = base();
    p.present_block(0, |_| 0x55);
    let parent = p.build();
    let mut c = ImageBuilder::new(4 * MB, 1 << 20, 512)
        .windows_layout()
        .differencing(windows_locator(p.data_write, ABSOLUTE, RELATIVE, VOLUME));
    // The same Virtual Disk ID and DataWriteGuid as the parent; only the FileWriteGuid differs.
    c.disk_id = p.disk_id;
    c.data_write = p.data_write;
    c.file_write = guid(0xC3);
    let m1 = c.present_block(1, |_| 0x66);
    let child = c.build();
    // The locator item is packed right after the five fixed items: not 4 KiB aligned.
    let m = &child[2 * MB as usize..3 * MB as usize];
    assert_eq!(u16::from_le_bytes([m[10], m[11]]), 6);
    assert_eq!(
        &m[32 + 32 * 5..32 + 32 * 5 + 16],
        Guid::ITEM_PARENT_LOCATOR.as_bytes()
    );
    assert_eq!(le32(m, 32 + 32 * 5 + 16), 0x10028);
    // Stale copy of the locator entry at index 6.
    assert_eq!(&m[32 + 32 * 6..32 + 32 * 7], &m[32 + 32 * 5..32 + 32 * 6]);
    assert!(!ABSOLUTE.starts_with(r"\\?\"));

    let mut opener = PathOpener::new(vec![(RELATIVE, &parent[..])]);
    let image = Image::open_chain(&child[..], &OpenOptions::new(), &mut opener).unwrap();
    // Every candidate is offered in the specified order, the absolute one without a prefix.
    assert_eq!(
        opener.asked[0],
        [
            (PathKind::Relative, RELATIVE.to_string()),
            (PathKind::Volume, VOLUME.to_string()),
            (PathKind::AbsoluteWin32, ABSOLUTE.to_string()),
        ]
    );
    let vp = image.parent_locator().unwrap().vhdx().unwrap();
    assert_eq!(braced(vp.linkage), braced(p.data_write));
    assert_eq!(vp.linkage2, Some(Guid::ZERO));
    let up = image.parent().unwrap();
    assert_eq!(image.virtual_disk_id(), up.virtual_disk_id());
    assert_eq!(image.data_write_guid(), up.data_write_guid());
    assert_ne!(image.file_write_guid(), up.file_write_guid());
    image.validate_bat(1 << 20, 1 << 20).unwrap();
    up.validate_bat(1 << 20, 1 << 20).unwrap();
    assert_eq!(
        plan(&image, 0, 2 * MB),
        [
            Extent::Parent { len: MB },
            Extent::File {
                offset: m1 * MB,
                len: MB
            }
        ]
    );
    let mut buf = [0u8; 2];
    image.read_at(0, &mut buf).unwrap();
    assert_eq!(buf, [0x55; 2]);
    image.read_at(MB, &mut buf).unwrap();
    assert_eq!(buf, [0x66; 2]);
    let r = inspect(&child[..], Limits::default()).unwrap();
    assert_eq!(r.disk_type, DiskType::Differencing);
    assert!(!r.log_pending);
}
