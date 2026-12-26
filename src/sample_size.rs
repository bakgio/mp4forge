/// Decode the full-box payload of a compact sample size table.
pub(crate) fn decode_compact_sizes(payload: &[u8]) -> Result<Vec<u32>, String> {
    let Some((header, data)) = payload.split_at_checked(12) else {
        return Err("has a truncated stz2 sample size table".into());
    };
    if header[0] != 0 {
        return Err(format!("uses unsupported stz2 version {}", header[0]));
    }
    let count = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
    let width = header[7];
    let expected = match width {
        4 => Some(count.div_ceil(2)),
        8 => Some(count),
        16 => count.checked_mul(2),
        _ => return Err(format!("uses unsupported stz2 field size {width}")),
    };
    if expected != Some(data.len()) {
        return Err(format!(
            "has stz2 sample_count {count} with {} size bytes",
            data.len()
        ));
    }
    Ok(match width {
        4 => {
            if count % 2 == 1 && data[data.len() - 1] & 15 != 0 {
                return Err(format!(
                    "has a non-zero unused stz2 nibble at byte {}",
                    data.len() - 1
                ));
            }
            data.iter()
                .flat_map(|byte| [u32::from(byte >> 4), u32::from(byte & 15)])
                .take(count)
                .collect()
        }
        8 => data.iter().copied().map(u32::from).collect(),
        16 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u32::from(u16::from_be_bytes(pair)))
            .collect(),
        _ => unreachable!(),
    })
}
