use super::*;
use crate::boxes::iso14496_12::{
    TFHD_BASE_DATA_OFFSET_PRESENT, TFHD_DEFAULT_BASE_IS_MOOF, TFHD_DEFAULT_SAMPLE_SIZE_PRESENT,
    TRUN_DATA_OFFSET_PRESENT, TRUN_SAMPLE_SIZE_PRESENT, Tfra,
};
use std::collections::HashMap;

const MFRA: FourCc = FourCc::from_bytes(*b"mfra");
const TFRA: FourCc = FourCc::from_bytes(*b"tfra");

pub(super) struct Edit {
    pub offset: u64,
    pub end: u64,
    pub bytes: Vec<u8>,
}

pub(super) fn span(start: u64, end: u64) -> Result<u64, SidxRewriteError> {
    end.checked_sub(start)
        .ok_or(SidxRewriteError::NumericOverflow {
            field_name: "rewrite span",
        })
}

fn metadata_error(error: SidxAnalysisError) -> SidxRewriteError {
    match error {
        SidxAnalysisError::Io(e) => e.into(),
        SidxAnalysisError::Header(e) => e.into(),
        SidxAnalysisError::Codec(e) => e.into(),
        other => io::Error::new(io::ErrorKind::InvalidData, other).into(),
    }
}

fn paths() -> [BoxPath; 5] {
    [
        BoxPath::from([MOOV, MVEX, TREX]),
        BoxPath::from([MOOF]),
        BoxPath::from([MOOF, TRAF, TFHD]),
        BoxPath::from([MOOF, TRAF, TRUN]),
        BoxPath::from([MFRA, TFRA]),
    ]
}

struct Relocation {
    start: u64,
    end: u64,
    delta: i128,
    edits: Vec<Edit>,
    default_sizes: HashMap<u32, u32>,
    moof: u64,
    base: u64,
    run_end: u64,
    sample_size: u32,
}

impl Relocation {
    fn new(start: u64, removed: u64, inserted: u64) -> Result<Self, SidxRewriteError> {
        Ok(Self {
            start,
            end: checked_add_rewrite(start, removed, "index end")?,
            delta: i128::from(inserted) - i128::from(removed),
            edits: Vec::new(),
            default_sizes: HashMap::new(),
            moof: 0,
            base: 0,
            run_end: 0,
            sample_size: 0,
        })
    }

    fn map(&self, position: u64) -> Result<u64, SidxRewriteError> {
        if position < self.start {
            return Ok(position);
        }
        if position < self.end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fragment offset points inside the replaced index",
            )
            .into());
        }
        u64::try_from(i128::from(position) + self.delta).map_err(|_| {
            SidxRewriteError::NumericOverflow {
                field_name: "relocated fragment offset",
            }
        })
    }

    fn patch<const N: usize>(
        &mut self,
        offset: u64,
        bytes: [u8; N],
    ) -> Result<(), SidxRewriteError> {
        self.edits.push(Edit {
            offset,
            end: checked_add_rewrite(offset, N as u64, "offset field end")?,
            bytes: bytes.to_vec(),
        });
        Ok(())
    }

    fn start_moof(&mut self, offset: u64) {
        self.moof = offset;
        self.run_end = offset;
    }

    fn tfhd(&mut self, payload: u64, tfhd: &Tfhd) -> Result<(), SidxRewriteError> {
        // With neither base flag, the first traf inherits the moof start and later
        // trafs inherit the preceding fragment's data end (in the original layout).
        self.base = if tfhd.flags() & TFHD_BASE_DATA_OFFSET_PRESENT != 0 {
            let base = tfhd.base_data_offset;
            let relocated = self.map(base)?;
            if relocated != base {
                self.patch(payload + 8, relocated.to_be_bytes())?;
            }
            base
        } else if tfhd.flags() & TFHD_DEFAULT_BASE_IS_MOOF != 0 {
            self.moof
        } else {
            self.run_end
        };
        self.run_end = self.base;
        self.sample_size = if tfhd.flags() & TFHD_DEFAULT_SAMPLE_SIZE_PRESENT != 0 {
            tfhd.default_sample_size
        } else {
            self.default_sizes
                .get(&tfhd.track_id)
                .copied()
                .unwrap_or_default()
        };
        Ok(())
    }

    fn trun(&mut self, payload: u64, trun: &Trun) -> Result<(), SidxRewriteError> {
        let start = if trun.flags() & TRUN_DATA_OFFSET_PRESENT != 0 {
            let target = self
                .base
                .checked_add_signed(i64::from(trun.data_offset))
                .ok_or(SidxRewriteError::NumericOverflow {
                    field_name: "run data target",
                })?;
            let relative = i128::from(self.map(target)?) - i128::from(self.map(self.base)?);
            let delta = i32::try_from(relative).map_err(|_| SidxRewriteError::NumericOverflow {
                field_name: "relocated run data offset",
            })?;
            if delta != trun.data_offset {
                self.patch(payload + 8, delta.to_be_bytes())?;
            }
            target
        } else {
            self.run_end
        };
        let size = if trun.flags() & TRUN_SAMPLE_SIZE_PRESENT != 0 {
            trun.entries.iter().map(|e| u64::from(e.sample_size)).sum()
        } else {
            u64::from(trun.sample_count) * u64::from(self.sample_size)
        };
        self.run_end = checked_add_rewrite(start, size, "run data end")?;
        Ok(())
    }

    fn tfra(&mut self, payload: u64, table: &Tfra) -> Result<(), SidxRewriteError> {
        let width = if table.version() == 1 { 8 } else { 4 };
        let stride = 2 * width
            + 3
            + u64::from(table.length_size_of_traf_num)
            + u64::from(table.length_size_of_trun_num)
            + u64::from(table.length_size_of_sample_num);
        for i in 0..table.entries.len() {
            let old = table.moof_offset(i);
            let new = self.map(old)?;
            if new == old {
                continue;
            }
            let offset = payload + 16 + width + i as u64 * stride;
            if table.version() == 1 {
                self.patch(offset, new.to_be_bytes())?;
            } else {
                let value = u32::try_from(new).map_err(|_| SidxRewriteError::NumericOverflow {
                    field_name: "version 0 tfra moof offset",
                })?;
                self.patch(offset, value.to_be_bytes())?;
            }
        }
        Ok(())
    }
}

pub(super) fn collect<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    removed: u64,
    inserted: u64,
) -> Result<Vec<Edit>, SidxRewriteError> {
    if removed == inserted {
        return Ok(Vec::new());
    }
    let mut state = Relocation::new(start, removed, inserted)?;
    reader.seek(SeekFrom::Start(0))?;
    let boxes = extract_boxes(reader, None, &paths()).map_err(|e| metadata_error(e.into()))?;
    for info in boxes {
        let payload = info.offset() + info.header_size();
        match info.box_type() {
            MOOF => state.start_moof(info.offset()),
            TREX => {
                let trex = read_payload_as::<_, Trex>(reader, &info).map_err(metadata_error)?;
                state
                    .default_sizes
                    .insert(trex.track_id, trex.default_sample_size);
            }
            TFHD => state.tfhd(
                payload,
                &read_payload_as::<_, Tfhd>(reader, &info).map_err(metadata_error)?,
            )?,
            TRUN => state.trun(
                payload,
                &read_payload_as::<_, Trun>(reader, &info).map_err(metadata_error)?,
            )?,
            TFRA => state.tfra(
                payload,
                &read_payload_as::<_, Tfra>(reader, &info).map_err(metadata_error)?,
            )?,
            _ => {}
        }
    }
    Ok(state.edits)
}

#[cfg(feature = "async")]
pub(super) async fn collect_async<R: AsyncReadSeek>(
    reader: &mut R,
    start: u64,
    removed: u64,
    inserted: u64,
) -> Result<Vec<Edit>, SidxRewriteError> {
    if removed == inserted {
        return Ok(Vec::new());
    }
    let mut state = Relocation::new(start, removed, inserted)?;
    reader.seek(SeekFrom::Start(0)).await?;
    let boxes = extract_boxes_async(reader, None, &paths())
        .await
        .map_err(|e| metadata_error(e.into()))?;
    for info in boxes {
        let payload = info.offset() + info.header_size();
        match info.box_type() {
            MOOF => state.start_moof(info.offset()),
            TREX => {
                let trex = read_payload_as_async::<_, Trex>(reader, &info)
                    .await
                    .map_err(metadata_error)?;
                state
                    .default_sizes
                    .insert(trex.track_id, trex.default_sample_size);
            }
            TFHD => state.tfhd(
                payload,
                &read_payload_as_async::<_, Tfhd>(reader, &info)
                    .await
                    .map_err(metadata_error)?,
            )?,
            TRUN => state.trun(
                payload,
                &read_payload_as_async::<_, Trun>(reader, &info)
                    .await
                    .map_err(metadata_error)?,
            )?,
            TFRA => state.tfra(
                payload,
                &read_payload_as_async::<_, Tfra>(reader, &info)
                    .await
                    .map_err(metadata_error)?,
            )?,
            _ => {}
        }
    }
    Ok(state.edits)
}
