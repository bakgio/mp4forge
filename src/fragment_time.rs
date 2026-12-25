//! Decode-time fallback for fragments carrying absolute timing in a UUID.
#[cfg(feature = "async")]
use crate::async_io::AsyncReadSeek;
use crate::boxes::iso14496_12::{
    UUID_FRAGMENT_ABSOLUTE_TIMING, decode_uuid_fragment_absolute_timing,
};
#[cfg(feature = "async")]
use crate::extract::extract_boxes_async;
use crate::extract::{ExtractError, extract_boxes};
use crate::walk::BoxPath;
use crate::{BoxInfo, FourCc};
use std::io::{self, Read, Seek};
#[cfg(feature = "async")]
use tokio::io::AsyncReadExt;

const UUID: FourCc = FourCc::from_bytes(*b"uuid");

#[derive(Default, Clone, Copy)]
pub(crate) struct FragmentTime {
    pub start: u64,
    pub preroll: u64,
}

impl FragmentTime {
    pub fn from_tfdt(start: u64) -> Self {
        Self { start, preroll: 0 }
    }

    fn absolute(bytes: &[u8]) -> Result<Self, ExtractError> {
        let timing =
            decode_uuid_fragment_absolute_timing("FragmentAbsoluteTime", bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid fragment absolute timing",
                )
            })?;
        let start = timing.fragment_absolute_time;
        // A v1 time just before zero can be encoded in two's complement.
        // Require the fragment to cross zero before interpreting it as preroll.
        if timing.version == 1
            && start > i64::MAX as u64
            && start.wrapping_neg() <= timing.fragment_absolute_duration
        {
            return Ok(Self {
                start: 0,
                preroll: start.wrapping_neg(),
            });
        }
        Ok(Self::from_tfdt(start))
    }
}

fn payload_size(size: u64) -> Result<usize, ExtractError> {
    match size {
        28 => Ok(12),
        36 => Ok(20),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid fragment absolute timing length",
        )
        .into()),
    }
}

fn accept(result: &mut Option<FragmentTime>, data: &[u8]) -> Result<(), ExtractError> {
    if result.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "multiple fragment absolute timing boxes",
        )
        .into());
    }
    *result = Some(FragmentTime::absolute(data)?);
    Ok(())
}

pub(crate) fn fallback<R: Read + Seek>(
    reader: &mut R,
    traf: &BoxInfo,
) -> Result<Option<FragmentTime>, ExtractError> {
    let mut result = None;
    for info in extract_boxes(reader, Some(traf), &[BoxPath::from([UUID])])? {
        let size = info.payload_size()?;
        if size < 16 {
            continue;
        }
        info.seek_to_payload(reader)?;
        let mut id = [0; 16];
        reader.read_exact(&mut id)?;
        if id != UUID_FRAGMENT_ABSOLUTE_TIMING {
            continue;
        }
        let mut data = [0; 20];
        let payload = &mut data[..payload_size(size)?];
        reader.read_exact(payload)?;
        accept(&mut result, payload)?;
    }
    Ok(result)
}

#[cfg(feature = "async")]
pub(crate) async fn fallback_async<R: AsyncReadSeek>(
    reader: &mut R,
    traf: &BoxInfo,
) -> Result<Option<FragmentTime>, ExtractError> {
    let mut result = None;
    for info in extract_boxes_async(reader, Some(traf), &[BoxPath::from([UUID])]).await? {
        let size = info.payload_size()?;
        if size < 16 {
            continue;
        }
        info.seek_to_payload_async(reader).await?;
        let mut id = [0; 16];
        reader.read_exact(&mut id).await?;
        if id != UUID_FRAGMENT_ABSOLUTE_TIMING {
            continue;
        }
        let mut data = [0; 20];
        let payload = &mut data[..payload_size(size)?];
        reader.read_exact(payload).await?;
        accept(&mut result, payload)?;
    }
    Ok(result)
}
