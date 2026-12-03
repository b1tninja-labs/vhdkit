//! Parent locator and parent chain (MS-VHDX 2.6.2.6 to 2.6.2.6.3). Stubs for unbuilt rows of
//! `ROADMAP.md` (M4).

#[test]
#[ignore = "vhdx.parent.locator: not built (M4)"]
fn missing_locator_with_has_parent_rejected() {}

#[test]
#[ignore = "vhdx.parent.locator: not built (M4)"]
fn entry_outside_item_rejected() {}

#[test]
#[ignore = "vhdx.parent.locator: not built (M4)"]
fn duplicate_keys_rejected() {}

#[test]
#[ignore = "vhdx.parent.locator: not built (M4)"]
fn unknown_locator_type_refused() {}

#[test]
#[ignore = "vhdx.parent.vhdx-type: not built (M4)"]
fn candidates_are_offered_in_spec_order() {}

#[test]
#[ignore = "vhdx.parent.vhdx-type: not built (M4)"]
fn no_path_entry_is_an_error() {}

#[test]
#[ignore = "vhdx.parent.linkage: not built (M4)"]
fn linkage_mismatch_refused() {}

#[test]
#[ignore = "vhdx.parent.linkage: not built (M4)"]
fn linkage2_accepted() {}

#[test]
#[ignore = "vhdx.parent.chain: not built (M4)"]
fn self_referencing_chain_rejected() {}

#[test]
#[ignore = "vhdx.parent.chain: not built (M4)"]
fn depth_cap_enforced() {}

#[test]
#[ignore = "vhdx.parent.chain: not built (M4)"]
fn cycle_through_two_files_rejected() {}
