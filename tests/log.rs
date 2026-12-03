//! The log (MS-VHDX 2.3 to 2.3.3). Stubs for unbuilt rows of `ROADMAP.md` (M3).

#[test]
#[ignore = "vhdx.log.detect: not built (M3)"]
fn zero_guid_is_not_replayed() {}

#[test]
#[ignore = "vhdx.log.detect: not built (M3)"]
fn needed_is_reported_when_not_requested() {}

#[test]
#[ignore = "vhdx.log.entry: not built (M3)"]
fn entry_with_bad_checksum_rejected() {}

#[test]
#[ignore = "vhdx.log.entry: not built (M3)"]
fn guid_mismatch_entry_invalid() {}

#[test]
#[ignore = "vhdx.log.entry: not built (M3)"]
fn descriptor_count_beyond_entry_rejected() {}

#[test]
#[ignore = "vhdx.log.descriptors: not built (M3)"]
fn data_sector_reassembled_with_leading_and_trailing_bytes() {}

#[test]
#[ignore = "vhdx.log.descriptors: not built (M3)"]
fn descriptor_sequence_mismatch_invalid() {}

#[test]
#[ignore = "vhdx.log.sequence: not built (M3)"]
fn active_sequence_selected_from_ring() {}

#[test]
#[ignore = "vhdx.log.sequence: not built (M3)"]
fn no_valid_sequence_is_corrupt() {}

#[test]
#[ignore = "vhdx.log.sequence: not built (M3)"]
fn scan_terminates_on_adversarial_ring() {}

#[test]
#[ignore = "vhdx.log.overlay: not built (M3)"]
fn overlay_changes_read_not_file() {}

#[test]
#[ignore = "vhdx.log.overlay: not built (M3)"]
fn offsets_past_eof_extend_virtual_file() {}

#[test]
#[ignore = "vhdx.log.overlay: not built (M3)"]
fn overlay_cap_enforced() {}
