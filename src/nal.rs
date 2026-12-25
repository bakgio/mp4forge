//! Bitstream readers shared by the parameter set parser and elementary stream importers.
use crate::bitio::BitReader;
use std::io::Read;

#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) enum NalError {
    Invalid { spec: String, message: String },
    LayoutOverflow(&'static str),
}

pub(crate) fn nal_to_rbsp(nal: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zero_count = 0_u8;
    for &byte in nal {
        if zero_count == 2 && byte == 0x03 {
            zero_count = 0;
            continue;
        }
        rbsp.push(byte);
        if byte == 0 {
            zero_count = zero_count.saturating_add(1);
        } else {
            zero_count = 0;
        }
    }
    rbsp
}

pub(crate) fn skip_bits_labeled<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
    label: &str,
) -> Result<(), NalError>
where
    R: Read,
{
    let _ = reader.read_bits(width).map_err(|error| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("failed to read {label} bitstream: {error}"),
    })?;
    Ok(())
}

pub(crate) fn read_bit_labeled<R>(
    reader: &mut BitReader<R>,
    spec: &str,
    label: &str,
) -> Result<bool, NalError>
where
    R: Read,
{
    reader.read_bit().map_err(|error| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("failed to read {label} bitstream: {error}"),
    })
}

pub(crate) fn read_bits_u8_labeled<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
    label: &str,
) -> Result<u8, NalError>
where
    R: Read,
{
    let bits = reader.read_bits(width).map_err(|error| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("failed to read {label} bitstream: {error}"),
    })?;
    let mut value = 0_u16;
    for byte in bits {
        value = (value << 8) | u16::from(byte);
    }
    u8::try_from(value).map_err(|_| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("{label} bitfield does not fit in u8"),
    })
}

pub(crate) fn read_bits_u16_labeled<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
    label: &str,
) -> Result<u16, NalError>
where
    R: Read,
{
    let bits = reader.read_bits(width).map_err(|error| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("failed to read {label} bitstream: {error}"),
    })?;
    let mut value = 0_u32;
    for byte in bits {
        value = (value << 8) | u32::from(byte);
    }
    u16::try_from(value).map_err(|_| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("{label} bitfield does not fit in u16"),
    })
}

pub(crate) fn read_bits_u32_labeled<R>(
    reader: &mut BitReader<R>,
    width: usize,
    spec: &str,
    label: &str,
) -> Result<u32, NalError>
where
    R: Read,
{
    let bits = reader.read_bits(width).map_err(|error| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("failed to read {label} bitstream: {error}"),
    })?;
    let mut value = 0_u64;
    for byte in bits {
        value = (value << 8) | u64::from(byte);
    }
    u32::try_from(value).map_err(|_| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("{label} bitfield does not fit in u32"),
    })
}

pub(crate) fn read_ue_labeled<R>(
    reader: &mut BitReader<R>,
    spec: &str,
    label: &str,
) -> Result<u32, NalError>
where
    R: Read,
{
    let mut leading_zero_bits = 0_u32;
    while !read_bit_labeled(reader, spec, label)? {
        leading_zero_bits = leading_zero_bits
            .checked_add(1)
            .ok_or(NalError::LayoutOverflow("Exp-Golomb prefix"))?;
        if leading_zero_bits > 31 {
            return Err(NalError::Invalid {
                spec: spec.to_string(),
                message: format!("{label} Exp-Golomb prefix is too large"),
            });
        }
    }
    if leading_zero_bits == 0 {
        return Ok(0);
    }
    let suffix = read_bits_u32_labeled(reader, leading_zero_bits as usize, spec, label)?;
    Ok((1_u32 << leading_zero_bits) - 1 + suffix)
}

pub(crate) fn read_se_labeled<R>(
    reader: &mut BitReader<R>,
    spec: &str,
    label: &str,
) -> Result<i32, NalError>
where
    R: Read,
{
    let code_num = read_ue_labeled(reader, spec, label)?;
    let magnitude = i32::try_from(code_num.div_ceil(2)).map_err(|_| NalError::Invalid {
        spec: spec.to_string(),
        message: format!("{label} signed Exp-Golomb value is too large"),
    })?;
    if code_num % 2 == 0 {
        Ok(-magnitude)
    } else {
        Ok(magnitude)
    }
}
