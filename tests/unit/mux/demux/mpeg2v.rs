use super::parse_mpeg2_decoder_specific_info;

#[test]
fn parse_mpeg2_decoder_specific_info_reads_sequence_extension_size_bits() {
    let decoder_specific_info = [
        0x00, 0x00, 0x01, 0xB3, 0x14, 0x00, 0xB4, 0x33, 0xFF, 0xFF, 0xE0, 0x18, 0x00, 0x00, 0x01,
        0xB5, 0x14, 0x8A, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x40,
    ];
    let parsed = parse_mpeg2_decoder_specific_info(&decoder_specific_info, "test").unwrap();

    assert_eq!(parsed.width, 320);
    assert_eq!(parsed.height, 180);
    assert_eq!(parsed.pixel_aspect_ratio, Some((1, 1)));
    assert_eq!(parsed.object_type_indication, 0x61);
}
