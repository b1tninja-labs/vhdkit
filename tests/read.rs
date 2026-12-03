//! The virtual-disk reader (MS-VHDX 2.4, 2.5.1.1). Stubs for unbuilt rows of `ROADMAP.md` (M2).

#[test]
#[ignore = "vhdx.read.states: not built (M2)"]
fn zero_state_returns_zeros() {}

#[test]
#[ignore = "vhdx.read.states: not built (M2)"]
fn undefined_and_unmapped_return_zeros_by_policy() {}

#[test]
#[ignore = "vhdx.read.extents: not built (M2)"]
fn extents_tile_the_range() {}

#[test]
#[ignore = "vhdx.read.extents: not built (M2)"]
fn range_past_end_is_an_error() {}

#[test]
#[ignore = "vhdx.read.extents: not built (M2)"]
fn huge_zero_range_is_one_extent() {}

#[test]
#[ignore = "vhdx.read.fixed: not built (M2)"]
fn fixed_image_round_trips_a_pattern() {}

#[test]
#[ignore = "vhdx.read.dynamic: not built (M2)"]
fn dynamic_image_mixed_states() {}

#[test]
#[ignore = "vhdx.read.dynamic: not built (M2)"]
fn sector_bitmap_never_inspected_for_dynamic() {}
