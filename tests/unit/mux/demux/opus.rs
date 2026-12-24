use super::parse_opus_tags_encoder_metadata;

#[test]
fn parse_opus_tags_encoder_metadata_prefers_encoder_comment() {
    let comment = b"encoder=Lavc61.2.100 libopus";
    let mut packet = Vec::from(&b"OpusTags"[..]);
    packet.extend_from_slice(&12_u32.to_le_bytes());
    packet.extend_from_slice(b"Lavf61.0.100");
    packet.extend_from_slice(&1_u32.to_le_bytes());
    packet.extend_from_slice(&(comment.len() as u32).to_le_bytes());
    packet.extend_from_slice(comment);

    assert_eq!(
        parse_opus_tags_encoder_metadata(&packet).as_deref(),
        Some("Lavc61.2.100 libopus")
    );
}

#[test]
fn parse_opus_tags_encoder_metadata_ignores_vendor_without_encoder_comment() {
    let mut packet = Vec::from(&b"OpusTags"[..]);
    packet.extend_from_slice(&5_u32.to_le_bytes());
    packet.extend_from_slice(b"Lavf1");
    packet.extend_from_slice(&0_u32.to_le_bytes());

    assert_eq!(parse_opus_tags_encoder_metadata(&packet), None);
}

#[test]
fn parse_opus_tags_encoder_metadata_rejects_truncated_packet() {
    let mut packet = Vec::from(&b"OpusTags"[..]);
    packet.extend_from_slice(&10_u32.to_le_bytes());
    packet.extend_from_slice(b"short");

    assert_eq!(parse_opus_tags_encoder_metadata(&packet), None);
}
