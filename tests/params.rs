//! File Parameters and the size bounds of MS-VHDX 2.6.2.1 to 2.6.2.5 (vhdx.meta.params). The
//! 8-byte item is hand-built from its figure: `BlockSize` at 0, then a flags word with
//! `LeaveBlockAllocated` in bit 0 and `HasParent` in bit 1.

mod common;

use common::{ImageBuilder, MB, braced, locator};
use vhdkit::inspect::{DiskType, Limits, inspect};
use vhdkit::meta::{
    FileParameters, MAX_VIRTUAL_DISK_SIZE, validate_block_size, validate_sector_size,
    validate_virtual_disk_size,
};
use vhdkit::{Error, MIB};

fn item(block: u32, flags: u32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&block.to_le_bytes());
    b[4..].copy_from_slice(&flags.to_le_bytes());
    b
}

#[test]
fn file_parameters_flags() {
    let p = FileParameters::parse(&item(32 << 20, 0)).unwrap();
    assert_eq!(
        (p.block_size, p.leave_block_allocated, p.has_parent),
        (32 << 20, false, false)
    );
    let p = FileParameters::parse(&item(1 << 20, 1)).unwrap();
    assert!(p.leave_block_allocated && !p.has_parent);
    let p = FileParameters::parse(&item(1 << 20, 2)).unwrap();
    assert!(!p.leave_block_allocated && p.has_parent);
    // Reserved bits are ignored.
    let p = FileParameters::parse(&item(1 << 20, 0xFFFF_FFFC)).unwrap();
    assert!(!p.leave_block_allocated && !p.has_parent);
}

#[test]
fn block_size_bounds_and_power_of_two() {
    for ok in [1u32 << 20, 2 << 20, 32 << 20, 256 << 20] {
        assert!(validate_block_size(ok).is_ok(), "{ok}");
        assert!(FileParameters::parse(&item(ok, 0)).is_ok());
    }
    for bad in [
        0u32,
        1,
        512 * 1024,
        (1 << 20) + 1,
        3 << 20,
        512 << 20,
        u32::MAX,
    ] {
        assert_eq!(
            validate_block_size(bad),
            Err(Error::Invalid("block size")),
            "{bad}"
        );
        assert!(FileParameters::parse(&item(bad, 0)).is_err());
    }
}

#[test]
fn disk_size_over_64tb_rejected() {
    assert_eq!(MAX_VIRTUAL_DISK_SIZE, 64 * 1024 * 1024 * MIB);
    assert!(validate_virtual_disk_size(MAX_VIRTUAL_DISK_SIZE, 512).is_ok());
    assert_eq!(
        validate_virtual_disk_size(MAX_VIRTUAL_DISK_SIZE + 512, 512),
        Err(Error::Invalid("virtual disk size"))
    );
    // Not a multiple of the logical sector size.
    assert!(validate_virtual_disk_size(MIB + 512, 4096).is_err());
    assert!(validate_virtual_disk_size(MIB + 4096, 4096).is_ok());
    assert!(validate_virtual_disk_size(u64::MAX, 512).is_err());
}

#[test]
fn leave_block_allocated_ignored_when_has_parent_is_set() {
    // Both flag bits are read as stored...
    let p = FileParameters::parse(&item(1 << 20, 3)).unwrap();
    assert!(p.leave_block_allocated && p.has_parent);
    // ...but the disk type follows HasParent alone: a fully provisioned differencing image with
    // LeaveBlockAllocated set is still differencing, never Fixed.
    let mut b = ImageBuilder::new(4 * MB, 1 << 20, 512).differencing(locator(&[
        ("relative_path", r".\parent.vhdx"),
        ("parent_linkage", &braced(common::guid(0xE1))),
    ]));
    b.leave_allocated = true;
    for block in 0..4 {
        b.present_block(block, |_| 1);
    }
    let r = inspect(b.build().as_slice(), Limits::default()).unwrap();
    assert!(r.leave_block_allocated);
    assert_eq!(r.disk_type, DiskType::Differencing);
}

#[test]
fn sector_size_other_than_512_or_4096_rejected() {
    assert!(validate_sector_size(512).is_ok());
    assert!(validate_sector_size(4096).is_ok());
    for bad in [0u32, 1, 256, 1024, 2048, 8192, u32::MAX] {
        assert_eq!(
            validate_sector_size(bad),
            Err(Error::Invalid("sector size")),
            "{bad}"
        );
    }
}
