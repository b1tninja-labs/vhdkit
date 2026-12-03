//! Metadata table and required items (MS-VHDX 2.6.1 to 2.6.2). Stubs for unbuilt rows of
//! `ROADMAP.md`; the File Parameters and size bounds are tested in `tests/params.rs`.

#[test]
#[ignore = "vhdx.meta.table: not built (M1)"]
fn item_outside_region_rejected() {}

#[test]
#[ignore = "vhdx.meta.table: not built (M1)"]
fn too_many_user_entries_rejected() {}

#[test]
#[ignore = "vhdx.meta.table: not built (M1)"]
fn zero_length_item_is_empty() {}

#[test]
#[ignore = "vhdx.meta.required: not built (M1)"]
fn unknown_required_item_refuses_open() {}

#[test]
#[ignore = "vhdx.meta.required: not built (M1)"]
fn missing_known_item_is_an_error() {}
