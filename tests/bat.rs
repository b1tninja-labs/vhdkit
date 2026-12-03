//! The BAT geometry and entry layout (MS-VHDX 2.4, 2.5, 2.5.1; vhdx.bat.*). The equations are the
//! ones read from the equation images of 2.5 (docs/sources.md); every expected number below is worked
//! by hand from them. Figure 6 gives the chunk-ratio-4 interleave. The state, offset and
//! payload-state rows are not built and are `#[ignore]` stubs.

use vhdkit::bat::{BatEntry, Geometry};
use vhdkit::{Error, MIB};

const GIB: u64 = 1 << 30;

/// Block size 1 MB with 512-byte sectors gives chunk ratio 2^23 * 512 / 2^20 = 4096; a geometry
/// with chunk ratio 4 does not exist in the legal parameter range (the smallest ratio is 16), so
/// Figure 6's ratio is exercised through the index functions on the smallest legal ratio below and
/// checked against the figure's pattern with the ratio read from the geometry.
#[test]
fn equations_by_hand() {
    // 1 GiB, 1 MiB blocks, 512 B sectors: ratio 4096; 1024 payload blocks; ceil(1024/4096) = 1 bitmap
    // block; dynamic total = 1024 + Fl(1023/4096) = 1024; differencing total = 1 * 4097.
    let g = Geometry::new(GIB, 1 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 4096);
    assert_eq!(g.payload_blocks(), 1024);
    assert_eq!(g.sector_bitmap_blocks(), 1);
    assert_eq!(g.total_entries(false), 1024);
    assert_eq!(g.total_entries(true), 4097);
    assert_eq!(g.chunk_size(), 1 << 32);

    // 16 GiB, 256 MiB blocks, 512 B sectors: ratio 2^32/2^28 = 16; 64 payload blocks; 4 bitmap
    // blocks; dynamic total = 64 + Fl(63/16) = 67; differencing = 4 * 17 = 68.
    let g = Geometry::new(16 * GIB, 256 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 16);
    assert_eq!(g.payload_blocks(), 64);
    assert_eq!(g.sector_bitmap_blocks(), 4);
    assert_eq!(g.total_entries(false), 67);
    assert_eq!(g.total_entries(true), 68);

    // 4096 B sectors: ratio 2^23 * 4096 / 2^20 = 32768 for 1 MiB blocks.
    let g = Geometry::new(MIB, 1 << 20, 4096).unwrap();
    assert_eq!(g.chunk_ratio(), 32768);
    assert_eq!((g.payload_blocks(), g.sector_bitmap_blocks()), (1, 1));
    assert_eq!(g.total_entries(false), 1);
    assert_eq!(g.total_entries(true), 32769);

    // A disk that is not a whole number of blocks rounds up: 1 MiB + 512 B -> 2 blocks.
    let g = Geometry::new(MIB + 512, 1 << 20, 512).unwrap();
    assert_eq!(g.payload_blocks(), 2);
    assert_eq!(g.total_entries(false), 2);
}

/// Figure 6: with chunk ratio 4 the entries run PB0 PB1 PB2 PB3 SB0 PB4 PB5 PB6 PB7 SB1. The legal
/// ratio is at least 16, so the pattern is checked on the ratio-16 geometry: payload block n sits at
/// n + n/16 and the entry of bitmap block c at c * 17 + 16, which for ratio 4 would be n + n/4 and
/// c * 5 + 4, the indices of the figure (SB0 at 4, PB4 at 5, PB7 at 8, SB1 at 9).
#[test]
fn interleave_with_chunk_ratio_four() {
    let g = Geometry::new(16 * GIB, 256 << 20, 512).unwrap();
    assert_eq!(g.chunk_ratio(), 16);
    // Chunk 0: payload blocks 0..16 at indices 0..16, then SB0 at 16.
    assert_eq!(g.payload_entry_index(0), Some(0));
    assert_eq!(g.payload_entry_index(15), Some(15));
    assert_eq!(g.bitmap_entry_index(0), Some(16));
    // Chunk 1 starts right after.
    assert_eq!(g.payload_entry_index(16), Some(17));
    assert_eq!(g.payload_entry_index(31), Some(32));
    assert_eq!(g.bitmap_entry_index(1), Some(33));
    // The last payload block of a dynamic image is the last entry (2.5).
    let last = g.payload_blocks() - 1;
    assert_eq!(
        g.payload_entry_index(last),
        Some(g.total_entries(false) - 1)
    );
    // The last bitmap entry of a differencing image is the last entry (2.5).
    let last_chunk = g.sector_bitmap_blocks() - 1;
    assert_eq!(
        g.bitmap_entry_index(last_chunk),
        Some(g.total_entries(true) - 1)
    );
    // Out of range.
    assert_eq!(g.payload_entry_index(g.payload_blocks()), None);
    assert_eq!(g.bitmap_entry_index(g.sector_bitmap_blocks()), None);
}

#[test]
fn too_small_region_rejected() {
    let g = Geometry::new(GIB, 1 << 20, 512).unwrap();
    // 1024 entries of 8 bytes for a dynamic image.
    assert!(g.check_region_length(1024 * 8, false).is_ok());
    assert_eq!(
        g.check_region_length(1024 * 8 - 1, false),
        Err(Error::Invalid("BAT region too small"))
    );
    // A differencing image needs 4097 entries.
    assert!(g.check_region_length(4096 * 8, true).is_err());
    assert!(g.check_region_length(4097 * 8, true).is_ok());
}

#[test]
fn geometry_refuses_out_of_range_parameters() {
    assert!(Geometry::new(0, 1 << 20, 512).is_err());
    assert!(Geometry::new(GIB, (1 << 20) - 1, 512).is_err());
    assert!(Geometry::new(GIB, 3 << 20, 512).is_err());
    assert!(Geometry::new(GIB, 512 << 20, 512).is_err());
    assert!(Geometry::new(GIB, 1 << 20, 1024).is_err());
    assert!(Geometry::new(GIB + 1, 1 << 20, 512).is_err());
    // The largest legal disk is 64 TiB with 1 MiB blocks and 4096-byte sectors: no overflow.
    let g = Geometry::new(64 * MIB * MIB, 1 << 20, 4096).unwrap();
    assert_eq!(g.payload_blocks(), 1 << 26);
    assert!(g.check_region_length(u64::MAX, true).is_ok());
}

#[test]
fn entry_bit_layout() {
    // State in the low 3 bits, 17 reserved bits, FileOffsetMB in bits 20..64 (2.5.1).
    let raw = (0x1234u64 << 20) | 6;
    let e = BatEntry::decode(raw).unwrap();
    assert_eq!((e.state, e.file_offset_mb), (6, 0x1234));
    assert_eq!(e.file_offset(), 0x1234 * MIB);
    assert_eq!(
        BatEntry::decode(raw | (1 << 3)),
        Err(Error::Invalid("BAT entry reserved bits"))
    );
    assert_eq!(
        BatEntry::decode(raw | (1 << 19)),
        Err(Error::Invalid("BAT entry reserved bits"))
    );
    // The largest entry: 44 offset bits shifted by 20 do not overflow.
    let e = BatEntry::decode((((1u64 << 44) - 1) << 20) | 7).unwrap();
    assert_eq!(e.state, 7);
    assert_eq!(e.file_offset_mb, (1u64 << 44) - 1);
    assert_eq!(e.file_offset(), 0xFFFF_FFFF_FFF0_0000);
}

#[test]
#[ignore = "vhdx.bat.offsets: not built (M2)"]
fn offset_past_end_of_file_rejected() {}

#[test]
#[ignore = "vhdx.bat.offsets: not built (M2)"]
fn duplicate_offset_rejected() {}

#[test]
#[ignore = "vhdx.bat.offsets: not built (M2)"]
fn offset_inside_header_section_rejected() {}

#[test]
#[ignore = "vhdx.bat.payload-states: not built (M2)"]
fn reserved_states_refused() {}

#[test]
#[ignore = "vhdx.bat.payload-states: not built (M2)"]
fn partially_present_in_dynamic_rejected() {}
