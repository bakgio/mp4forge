//! ETSI TS 103 190 AC-4 sample-entry and decoder-configuration box definitions.

use super::iso14496_12::AudioSampleEntry;
use crate::boxes::BoxRegistry;
use crate::codec::{
    CodecBox, FieldHooks, FieldTable, FieldValue, FieldValueError, FieldValueRead, FieldValueWrite,
    ImmutableBox, MutableBox,
};
use crate::{FourCc, codec_field};

fn missing_field(field_name: &'static str) -> FieldValueError {
    FieldValueError::MissingField { field_name }
}

fn unexpected_field(field_name: &'static str, value: FieldValue) -> FieldValueError {
    FieldValueError::UnexpectedType {
        field_name,
        expected: "matching codec field value",
        actual: value.kind_name(),
    }
}

/// AC-4 decoder configuration box carried by `ac-4` sample entries.
///
/// The decoder-specific syntax is intentionally preserved as raw bytes so the box remains
/// roundtrip-safe while the crate grows its typed AC-4 coverage incrementally.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dac4 {
    pub data: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(crate) struct Ac4Presentation {
    pub bitstream_version: u8,
    pub version: u8,
    pub mdcompat: u8,
}

impl Dac4 {
    // Read only the presentation prefix needed for manifest signaling. Keep
    // unknown DSI versions and ambiguous presentation sets opaque.
    pub(crate) fn presentation(&self) -> Option<Ac4Presentation> {
        let data = &self.data;
        let &[first, second, third, flags, ..] = data.as_slice() else {
            return None;
        };
        let bitstream_version = ((first & 31) << 2) | (second >> 6);
        let count = u16::from_be_bytes([second & 1, third]);
        if first >> 5 != 1 || bitstream_version != 2 || !matches!(count, 1 | 2) {
            return None;
        }
        // 24 header bits, b_program_id, optional ID and UUID, then 66
        // bitrate bits padded to the next byte boundary.
        let mut offset = 12;
        if flags & 0x80 != 0 {
            offset += 2;
            if data.get(5)? & 0x40 != 0 {
                offset += 16;
            }
        }
        let mut selected = None;
        for index in 0..count {
            let version = *data.get(offset)?;
            let mut size = usize::from(*data.get(offset + 1)?);
            offset += 2;
            if size == 255 {
                size += usize::from(u16::from_be_bytes(
                    data.get(offset..offset + 2)?.try_into().ok()?,
                ));
                offset += 2;
            }
            let prefix = *data.get(offset..offset + size)?.first()?;
            offset += size;
            // IMS may be followed by one legacy presentation.
            if index == 0 {
                if !matches!(version, 1 | 2) || (version == 1 && count == 2) || prefix >> 3 == 6 {
                    return None;
                }
                selected = Some(Ac4Presentation {
                    bitstream_version,
                    version,
                    mdcompat: prefix & 7,
                });
            } else if version != 1 {
                return None;
            }
        }
        selected
    }
}

impl FieldHooks for Dac4 {}

impl ImmutableBox for Dac4 {
    fn box_type(&self) -> FourCc {
        FourCc::from_bytes(*b"dac4")
    }
}

impl MutableBox for Dac4 {}

impl FieldValueRead for Dac4 {
    fn field_value(&self, field_name: &'static str) -> Result<FieldValue, FieldValueError> {
        match field_name {
            "Data" => Ok(FieldValue::Bytes(self.data.clone())),
            _ => Err(missing_field(field_name)),
        }
    }
}

impl FieldValueWrite for Dac4 {
    fn set_field_value(
        &mut self,
        field_name: &'static str,
        value: FieldValue,
    ) -> Result<(), FieldValueError> {
        match (field_name, value) {
            ("Data", FieldValue::Bytes(data)) => {
                self.data = data;
                Ok(())
            }
            (field_name, value) => Err(unexpected_field(field_name, value)),
        }
    }
}

impl CodecBox for Dac4 {
    const FIELD_TABLE: FieldTable =
        FieldTable::new(&[codec_field!("Data", 0, with_bit_width(8), as_bytes())]);
}

/// Registers the currently implemented ETSI TS 103 190 boxes in `registry`.
pub fn register_boxes(registry: &mut BoxRegistry) {
    registry.register_any::<AudioSampleEntry>(FourCc::from_bytes(*b"ac-4"));
    registry.register::<Dac4>(FourCc::from_bytes(*b"dac4"));
}
