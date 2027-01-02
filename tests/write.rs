//! The writer (`vhdx.write.*`, ROADMAP.md D10, `docs/writer-plan.md`). Nothing is built yet; these stubs name the
//! obligations and are filled in, never deleted.

#[test]
#[ignore = "vhdx.write.store: not built"]
fn a_store_is_written_only_through_the_trait() {}

#[test]
#[ignore = "vhdx.write.create: not built"]
fn a_created_image_reads_back_as_zeros() {}

#[test]
#[ignore = "vhdx.write.import: not built"]
fn an_imported_image_reads_back_as_the_raw_bytes() {}

#[test]
#[ignore = "vhdx.write.child: not built"]
fn a_new_child_reads_as_its_parent() {}

#[test]
#[ignore = "vhdx.write.cli: not built"]
fn the_cli_never_overwrites_an_input() {}

#[test]
#[ignore = "vhdx.write.session: not built"]
fn headers_change_before_anything_else() {}

#[test]
#[ignore = "vhdx.write.log: not built"]
fn metadata_changes_go_through_the_log() {}

#[test]
#[ignore = "vhdx.write.replay: not built"]
fn a_pending_log_is_applied_before_writing() {}

#[test]
#[ignore = "vhdx.write.alloc: not built"]
fn a_new_block_holds_the_write_and_zeros() {}

#[test]
#[ignore = "vhdx.write.bitmap: not built"]
fn a_partial_write_to_a_child_keeps_the_parent_elsewhere() {}

#[test]
#[ignore = "vhdx.write.crash: not built"]
fn every_cut_point_opens_and_keeps_flushed_writes() {}

#[test]
#[ignore = "vhdx.write.windows: not built"]
fn windows_reads_what_was_written() {}
