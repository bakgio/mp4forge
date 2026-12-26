use super::*;
use crate::mux::mp4::visual_sample_entry_immediate_children;

fn decode_hex(bytes: &str) -> Vec<u8> {
    assert_eq!(bytes.len() % 2, 0);
    bytes
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| {
            let text = std::str::from_utf8(chunk).unwrap();
            u8::from_str_radix(text, 16).unwrap()
        })
        .collect()
}

#[test]
fn build_h264_sample_entry_from_avc_config_includes_default_colr_when_requested() {
    let avcc = AVCDecoderConfiguration {
        configuration_version: 1,
        profile: 100,
        profile_compatibility: 0,
        level: 13,
        length_size_minus_one: 3,
        num_of_sequence_parameter_sets: 1,
        sequence_parameter_sets: vec![AVCParameterSet {
            length: 24,
            nal_unit: decode_hex("6764000DAC34E505067E7840000019000005DAA3C50A4580"),
        }],
        num_of_picture_parameter_sets: 1,
        picture_parameter_sets: vec![AVCParameterSet {
            length: 5,
            nal_unit: decode_hex("68EEB2C8B0"),
        }],
        high_profile_fields_enabled: true,
        chroma_format: 1,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
        num_of_sequence_parameter_set_ext: 0,
        sequence_parameter_sets_ext: Vec::new(),
    };

    let (sample_entry_box, _, _) =
        build_h264_sample_entry_from_avc_config_with_options(&avcc, "test", true).unwrap();
    let child_boxes = visual_sample_entry_immediate_children(&sample_entry_box).unwrap();
    assert!(
        child_boxes
            .iter()
            .any(|child_box| child_box.get(4..8) == Some(&b"colr"[..]))
    );
}

#[test]
fn high_444_import_recovers_missing_avcc_extensions_from_sps() {
    let avcc = AVCDecoderConfiguration {
        configuration_version: 1,
        profile: 244,
        level: 10,
        length_size_minus_one: 3,
        num_of_sequence_parameter_sets: 1,
        sequence_parameter_sets: vec![AVCParameterSet {
            length: 25,
            nal_unit: decode_hex("67f4000a90d9b2884d80880000030008000003001078912cb0"),
        }],
        num_of_picture_parameter_sets: 1,
        picture_parameter_sets: vec![AVCParameterSet {
            length: 6,
            nal_unit: decode_hex("68ebe3c44844"),
        }],
        ..Default::default()
    };
    let (entry, width, height) =
        build_h264_sample_entry_from_avc_config_with_options(&avcc, "test", false).unwrap();
    assert_eq!((width, height), (64, 64));
    let children = visual_sample_entry_immediate_children(&entry).unwrap();
    let config = children
        .iter()
        .find(|child| &child[4..8] == b"avcC")
        .unwrap();
    assert!(config.ends_with(&[0xff, 0xfa, 0xfa, 0]));
}

#[test]
fn default_raw_h264_sample_timing_uses_25_fps_cadence() {
    assert_eq!(default_raw_h264_sample_timing(), (25_000, 1_000));
}
