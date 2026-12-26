use super::{parse_ac4_frame_header, parse_ac4_stream, serialize_ac4_dac4};

const TEST_AC4_FRAME_HEX: &str = concat!(
    "ac41ffff00015cbfcee7984004a7012e2c20304d805c8458d0a0c06013b58354cb613912144b0232be85",
    "4b4800025c71fd3eaacd4a86324c1498a4bd6021dfa8b016b42115ba6b684770fd34e31a264f66703f14",
    "090541b22397fd7c837ef68f05211a79862d48d5c46d87857bedd9f69bbdb26682bcf49b036bccb100ab84",
    "4568e5a54fc32e4302233b9144cb4bd0ca86c64794cf4e7eca5191e8d8c48ccef686868ae56b5f5e416097",
    "07ad77775b5bfa5b61bff5f32ed963f6caee5ac968a743e60e578f5a4892c90101e18a7246f88c51161028",
    "870564d088f0799f9d11701ecd86f202692868b8649e14e10f0304bc20f4b47d06b3ba58fcd3c950fecd1a",
    "137dd410334797b62d82ed35073d1131e2f10a02ce51c269e1248e423c299956b2c53ad26a6c5ddcb1d7cd",
    "c999265bb1954775fbc72cd8cf322a47091169f3fff19ff6aca15a5894fe68d2fa20c1f55000000000f010",
    "4a51e02094a880a3c134b5ff00",
);

fn decode_test_hex_bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for index in (0..hex.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&hex[index..index + 2], 16).unwrap());
    }
    bytes
}

#[test]
fn retained_ac4_frame_parses_with_expected_channel_count() {
    let mut frame = decode_test_hex_bytes(TEST_AC4_FRAME_HEX);
    frame.extend_from_slice(&[0, 0]);
    let header = parse_ac4_frame_header(
        &frame[..7].try_into().unwrap(),
        u64::try_from(frame.len()).unwrap(),
        0,
        "test.ac4",
    )
    .unwrap();
    let payload = &frame[usize::try_from(header.header_size).unwrap()
        ..usize::try_from(header.header_size + header.frame_payload_size).unwrap()];
    let parsed = parse_ac4_stream(payload, "test.ac4").unwrap();
    assert_eq!(parsed.presentations.len(), 1);
    assert_eq!(
        serialize_ac4_dac4(&parsed, "test.ac4").unwrap(),
        decode_test_hex_bytes("20a601400000001fffffffE0010ff88000004200000250100000030080"),
        "{parsed:#?}"
    );
}
