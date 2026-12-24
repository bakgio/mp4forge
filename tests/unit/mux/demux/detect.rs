use std::path::Path;

use super::{
    DetectedContainerPathKind, DetectedPathTrackKind,
    detect_container_path_kind_from_path_and_prefix, detect_path_track_kind_from_prefix,
};
use crate::mux::MuxRawCodec;

#[test]
fn dts_wrapper_prefix_with_visible_core_sync_detects_as_native_raw() {
    let mut prefix = b"DTSHDHDRdemo".to_vec();
    prefix.extend_from_slice(&[0x7F, 0xFE, 0x80, 0x01, 0x00, 0x00, 0x00]);
    assert_eq!(
        detect_path_track_kind_from_prefix(&prefix),
        DetectedPathTrackKind::Raw(MuxRawCodec::Dts)
    );
}

#[test]
fn dts_wrapper_prefix_without_visible_core_sync_stays_import_only() {
    assert!(matches!(
        detect_path_track_kind_from_prefix(b"DTSHDHDRdemo"),
        DetectedPathTrackKind::Mp4ImportOnly(_)
    ));
}

#[test]
fn gsf_signature_detects_as_container_path() {
    assert_eq!(
        detect_container_path_kind_from_path_and_prefix(Path::new("demo.bin"), b"GS5F\x01demo"),
        Some(DetectedContainerPathKind::Gsf)
    );
}

#[test]
fn ghi_extension_detects_as_container_path() {
    assert_eq!(
        detect_container_path_kind_from_path_and_prefix(Path::new("demo.ghix"), b"<MPD"),
        Some(DetectedContainerPathKind::Ghi)
    );
}

#[test]
fn ambiguous_mpeg4_part2_prefix_prefers_mp4v_detection() {
    let prefix = [
        0x00, 0x00, 0x01, 0xB0, 0x01, 0x00, 0x00, 0x01, 0xB5, 0x89, 0x13, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x01, 0x20, 0x00, 0xC4, 0x8D, 0x88, 0x00, 0xCD, 0x0A, 0x04, 0x1E, 0x14, 0x43,
        0x00, 0x00, 0x01, 0xB2, 0x4C, 0x61, 0x76, 0x63, 0x36, 0x31, 0x2E, 0x32, 0x2E, 0x31, 0x30,
        0x30, 0x00, 0x00, 0x01, 0xB3, 0x00, 0x10, 0x07, 0x00, 0x00, 0x01, 0xB6, 0x10, 0x60, 0xB1,
        0x82, 0x99, 0xB7, 0xF1,
    ];
    assert_eq!(
        detect_path_track_kind_from_prefix(&prefix),
        DetectedPathTrackKind::Raw(MuxRawCodec::Mp4v)
    );
}
