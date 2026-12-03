//! Differencing images: sector bitmap and reads (MS-VHDX 2.4, 2.5.1.1, 2.5.1.2). Stubs for unbuilt
//! rows of `ROADMAP.md` (M4).

#[test]
#[ignore = "vhdx.diff.bitmap: not built (M4)"]
fn bitmap_bit_order() {}

#[test]
#[ignore = "vhdx.diff.bitmap: not built (M4)"]
fn partially_present_without_bitmap_is_corrupt() {}

#[test]
#[ignore = "vhdx.diff.bitmap: not built (M4)"]
fn fully_present_ignores_bitmap() {}

#[test]
#[ignore = "vhdx.diff.reads: not built (M4)"]
fn mixed_block_splits_into_file_and_parent_extents() {}

#[test]
#[ignore = "vhdx.diff.reads: not built (M4)"]
fn sector_size_mismatch_rejected() {}
