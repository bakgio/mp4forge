use super::*;

#[test]
fn dts_core_sample_entry_uses_btrt_child() {
    let sample_entry_box = build_dts_sample_entry_box(
        DtsTrackDescriptor {
            sample_rate: 48_000,
            sample_duration: 4096,
            channel_count: 4,
            sample_depth: 24,
        },
        Btrt::default(),
        DTSC,
    )
    .unwrap();

    assert!(sample_entry_box.windows(4).any(|window| window == b"btrt"));
    assert!(!sample_entry_box.windows(4).any(|window| window == b"ddts"));
}
