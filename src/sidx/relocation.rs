use super::*;
use crate::boxes::iso14496_12::{Co64, Saio, Stco};
use crate::boxes::iso14496_12::{
    TFHD_BASE_DATA_OFFSET_PRESENT, TFHD_DEFAULT_BASE_IS_MOOF, TFHD_DEFAULT_SAMPLE_SIZE_PRESENT,
    TRUN_DATA_OFFSET_PRESENT, TRUN_SAMPLE_SIZE_PRESENT, Tfra,
};
use std::collections::HashMap;

const DINF: FourCc = FourCc::from_bytes(*b"dinf");
const DREF: FourCc = FourCc::from_bytes(*b"dref");
const URL: FourCc = FourCc::from_bytes(*b"url ");
const STCO: FourCc = FourCc::from_bytes(*b"stco");
const CO64: FourCc = FourCc::from_bytes(*b"co64");
const SAIO: FourCc = FourCc::from_bytes(*b"saio");
const MINF: FourCc = FourCc::from_bytes(*b"minf");
const STBL: FourCc = FourCc::from_bytes(*b"stbl");
const ILOC: FourCc = FourCc::from_bytes(*b"iloc");
const META: FourCc = FourCc::from_bytes(*b"meta");
const CMOV: FourCc = FourCc::from_bytes(*b"cmov");
const MFRA: FourCc = FourCc::from_bytes(*b"mfra");
const TFRA: FourCc = FourCc::from_bytes(*b"tfra");

pub(crate) struct Edit {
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

#[derive(Clone, Copy)]
struct Shift {
    start: u64,
    end: u64,
    cumulative: i128,
}

#[derive(Default)]
struct Relocation {
    shifts: Vec<Shift>,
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
            shifts: vec![Shift {
                start,
                end: checked_add_rewrite(start, removed, "index end")?,
                cumulative: i128::from(inserted) - i128::from(removed),
            }],
            ..Self::default()
        })
    }

    fn map(&self, position: u64) -> Result<u64, SidxRewriteError> {
        let n = self.shifts.partition_point(|shift| shift.end <= position);
        if self
            .shifts
            .get(n)
            .is_some_and(|shift| position >= shift.start)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "media offset points inside a removed box",
            )
            .into());
        }
        self.shifted(position, n)
    }

    fn boundary(&self, position: u64) -> Result<u64, SidxRewriteError> {
        // Unlike a media address, an index boundary may point to removed padding.
        let n = self.shifts.partition_point(|shift| shift.start < position);
        if n > 0 && position < self.shifts[n - 1].end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "index boundary inside removed box",
            )
            .into());
        }
        self.shifted(position, n)
    }

    fn shifted(&self, position: u64, n: usize) -> Result<u64, SidxRewriteError> {
        let delta = if n == 0 {
            0
        } else {
            self.shifts[n - 1].cumulative
        };
        u64::try_from(i128::from(position) + delta).map_err(|_| SidxRewriteError::NumericOverflow {
            field_name: "relocated fragment offset",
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
    let state = Relocation::new(start, removed, inserted)?;
    reader.seek(SeekFrom::Start(0))?;
    let boxes = extract_boxes(reader, None, &paths()).map_err(|e| metadata_error(e.into()))?;
    collect_offsets(reader, state, boxes)
}

fn external_reference() -> SidxRewriteError {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "size-changing rewrites require self-contained media references",
    )
    .into()
}

fn collect_offsets<R: Read + Seek>(
    reader: &mut R,
    mut state: Relocation,
    boxes: Vec<BoxInfo>,
) -> Result<Vec<Edit>, SidxRewriteError> {
    for info in boxes {
        let payload = info.offset() + info.header_size();
        match info.box_type() {
            MOOF => state.start_moof(info.offset()),
            MOOV => state.start_moof(0),
            URL => {
                let url = read_payload_as::<_, crate::boxes::iso14496_12::Url>(reader, &info)
                    .map_err(metadata_error)?;
                if url.flags() & 1 == 0 {
                    return Err(external_reference());
                }
            }
            SIDX => {
                let index = read_payload_as::<_, Sidx>(reader, &info).map_err(metadata_error)?;
                state.index(info, &index)?;
            }
            STCO => state.chunks(
                payload,
                read_payload_as::<_, Stco>(reader, &info)
                    .map_err(metadata_error)?
                    .chunk_offset,
                false,
            )?,
            CO64 => state.chunks(
                payload,
                read_payload_as::<_, Co64>(reader, &info)
                    .map_err(metadata_error)?
                    .chunk_offset,
                true,
            )?,
            SAIO => state.auxiliary(
                payload,
                read_payload_as::<_, Saio>(reader, &info).map_err(metadata_error)?,
            )?,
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
    let state = Relocation::new(start, removed, inserted)?;
    reader.seek(SeekFrom::Start(0)).await?;
    let boxes = extract_boxes_async(reader, None, &paths())
        .await
        .map_err(|e| metadata_error(e.into()))?;
    collect_offsets_async(reader, state, boxes).await
}

#[cfg(feature = "async")]
async fn collect_offsets_async<R: AsyncReadSeek>(
    reader: &mut R,
    mut state: Relocation,
    boxes: Vec<BoxInfo>,
) -> Result<Vec<Edit>, SidxRewriteError> {
    for info in boxes {
        let payload = info.offset() + info.header_size();
        match info.box_type() {
            MOOF => state.start_moof(info.offset()),
            MOOV => state.start_moof(0),
            URL => {
                let url = read_payload_as_async::<_, crate::boxes::iso14496_12::Url>(reader, &info)
                    .await
                    .map_err(metadata_error)?;
                if url.flags() & 1 == 0 {
                    return Err(external_reference());
                }
            }
            SIDX => state.index(
                info,
                &read_payload_as_async::<_, Sidx>(reader, &info)
                    .await
                    .map_err(metadata_error)?,
            )?,
            STCO => state.chunks(
                payload,
                read_payload_as_async::<_, Stco>(reader, &info)
                    .await
                    .map_err(metadata_error)?
                    .chunk_offset,
                false,
            )?,
            CO64 => state.chunks(
                payload,
                read_payload_as_async::<_, Co64>(reader, &info)
                    .await
                    .map_err(metadata_error)?
                    .chunk_offset,
                true,
            )?,
            SAIO => state.auxiliary(
                payload,
                read_payload_as_async::<_, Saio>(reader, &info)
                    .await
                    .map_err(metadata_error)?,
            )?,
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

impl Relocation {
    fn chunks(
        &mut self,
        payload: u64,
        offsets: Vec<u64>,
        wide: bool,
    ) -> Result<(), SidxRewriteError> {
        let width = if wide { 8 } else { 4 };
        for (i, offset) in offsets.into_iter().enumerate() {
            self.offset_field(payload + 8 + width * i as u64, 0, offset, wide)?;
        }
        Ok(())
    }

    fn auxiliary(&mut self, payload: u64, table: Saio) -> Result<(), SidxRewriteError> {
        let start = payload + if table.flags() & 1 == 0 { 8 } else { 16 };
        let wide = table.version() == 1;
        for i in 0..table.entry_count {
            self.offset_field(
                start + u64::from(i) * if wide { 8 } else { 4 },
                self.moof,
                table.offset(i as usize),
                wide,
            )?;
        }
        Ok(())
    }

    fn offset_field(
        &mut self,
        field: u64,
        base: u64,
        old: u64,
        wide: bool,
    ) -> Result<(), SidxRewriteError> {
        let target = checked_add_rewrite(base, old, "media offset")?;
        let new = span(
            if base == 0 { 0 } else { self.map(base)? },
            self.map(target)?,
        )?;
        if new != old {
            if wide {
                self.patch(field, new.to_be_bytes())?;
            } else {
                let value = u32::try_from(new).map_err(|_| SidxRewriteError::NumericOverflow {
                    field_name: "relocated offset",
                })?;
                self.patch(field, value.to_be_bytes())?;
            }
        }
        Ok(())
    }

    fn index(&mut self, info: BoxInfo, index: &Sidx) -> Result<(), SidxRewriteError> {
        let end = info.offset() + info.size();
        let mut start = checked_add_rewrite(end, index.first_offset(), "index target")?;
        let mut updated = index.clone();
        set_sidx_first_offset(
            &mut updated,
            span(self.boundary(end)?, self.boundary(start)?)?,
        )?;
        for entry in &mut updated.references {
            let next = checked_add_rewrite(start, u64::from(entry.referenced_size), "index range")?;
            let size = span(self.boundary(start)?, self.boundary(next)?)?;
            if size == 0 && entry.referenced_size != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "edit removes an indexed segment",
                )
                .into());
            }
            entry.referenced_size =
                u32::try_from(size).map_err(|_| SidxRewriteError::NumericOverflow {
                    field_name: "index reference size",
                })?;
            start = next;
        }
        if &updated != index {
            let mut bytes = Vec::new();
            marshal(&mut bytes, &updated, None)?;
            self.edits.push(Edit {
                offset: info.offset() + info.header_size(),
                end,
                bytes,
            });
        }
        Ok(())
    }
}

pub(crate) fn for_removals<R: Read + Seek>(
    reader: &mut R,
    boxes: Vec<BoxInfo>,
    removed: &[BoxInfo],
) -> Result<Vec<Edit>, SidxRewriteError> {
    let mut state = Relocation::default();
    let mut cumulative = 0i128;
    for info in removed {
        cumulative -= i128::from(info.size());
        state.shifts.push(Shift {
            start: info.offset(),
            end: info.offset() + info.size(),
            cumulative,
        });
    }
    collect_offsets(reader, state, boxes)
}

pub(crate) fn apply<R: Read + Seek, W: Write>(
    reader: &mut R,
    writer: &mut W,
    mut edits: Vec<Edit>,
    input_end: u64,
) -> Result<(), SidxRewriteError> {
    edits.sort_unstable_by_key(|edit| edit.offset);
    let mut cursor = 0;
    for edit in edits {
        copy_range_exact(reader, writer, cursor, span(cursor, edit.offset)?)?;
        writer.write_all(&edit.bytes)?;
        cursor = edit.end;
    }
    copy_range_exact(reader, writer, cursor, span(cursor, input_end)?)
}

// Track only changes to each box's own serialized prefix. Its descendants
// contribute their own changes, so enclosing size backfills must not count twice.
#[derive(Default)]
pub(crate) struct ResizePlan {
    shifts: Vec<Shift>,
    edited_offsets: bool,
}

impl ResizePlan {
    pub(crate) fn record(&mut self, info: &BoxInfo, old: u64, new: u64, matched: bool) {
        self.edited_offsets |= matched
            && matches!(
                info.box_type(),
                STCO | CO64 | SAIO | TFHD | TRUN | TFRA | SIDX | MDAT | DREF | URL
            );
        if old != new {
            let start = info.offset() + info.header_size();
            let previous = self.shifts.last().map_or(0, |shift| shift.cumulative);
            self.shifts.push(Shift {
                start,
                end: start + old,
                cumulative: previous + i128::from(new) - i128::from(old),
            });
        }
    }

    pub(crate) fn changed(&self) -> bool {
        !self.shifts.is_empty()
    }

    fn prepare(&self, boxes: &[BoxInfo]) -> Result<Relocation, SidxRewriteError> {
        if self.edited_offsets
            || boxes.iter().any(|info| {
                matches!(info.box_type(), ILOC | CMOV)
                    || (info.box_type() == MFRA
                        && self.shifts.iter().any(|shift| {
                            shift.start >= info.offset()
                                && shift.start < info.offset() + info.size()
                        }))
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot relocate this layout during a size-changing rewrite",
            )
            .into());
        }
        Ok(Relocation {
            shifts: self.shifts.clone(),
            ..Relocation::default()
        })
    }

    fn output_positions(self, mut edits: Vec<Edit>) -> Result<Vec<Edit>, SidxRewriteError> {
        let relocation = Relocation {
            shifts: self.shifts,
            ..Relocation::default()
        };
        for edit in &mut edits {
            edit.offset = relocation.map(edit.offset)?;
            edit.end = checked_add_rewrite(edit.offset, edit.bytes.len() as u64, "patch end")?;
        }
        Ok(edits)
    }

    pub(crate) fn patches<R: Read + Seek>(
        self,
        reader: &mut R,
    ) -> Result<Vec<Edit>, SidxRewriteError> {
        let mut scan = OffsetScan::new(reader.seek(SeekFrom::End(0))?);
        while let Some(at) = scan.next_offset() {
            reader.seek(SeekFrom::Start(at))?;
            scan.accept(BoxInfo::read(reader).map_err(|e| metadata_error(e.into()))?)?;
        }
        let boxes = scan.boxes;
        let edits = collect_offsets(reader, self.prepare(&boxes)?, boxes)?;
        self.output_positions(edits)
    }

    #[cfg(feature = "async")]
    pub(crate) async fn patches_async<R: AsyncReadSeek>(
        self,
        reader: &mut R,
    ) -> Result<Vec<Edit>, SidxRewriteError> {
        let mut scan = OffsetScan::new(reader.seek(SeekFrom::End(0)).await?);
        while let Some(at) = scan.next_offset() {
            reader.seek(SeekFrom::Start(at)).await?;
            scan.accept(
                BoxInfo::read_async(reader)
                    .await
                    .map_err(|e| metadata_error(e.into()))?,
            )?;
        }
        let boxes = scan.boxes;
        let edits = collect_offsets_async(reader, self.prepare(&boxes)?, boxes).await?;
        self.output_positions(edits)
    }
}

// Read only headers along paths which can carry media addresses. Skip sample
// payloads and unrelated metadata without decoding or buffering them.
struct OffsetScan {
    at: u64,
    ends: Vec<u64>,
    dref_end: Option<u64>,
    boxes: Vec<BoxInfo>,
}

impl OffsetScan {
    fn new(end: u64) -> Self {
        Self {
            at: 0,
            ends: vec![end],
            dref_end: None,
            boxes: Vec::new(),
        }
    }

    fn next_offset(&mut self) -> Option<u64> {
        while let Some(&end) = self.ends.last() {
            if end - self.at >= 8 {
                return Some(self.at);
            }
            self.at = end;
            self.ends.pop();
        }
        None
    }

    fn accept(&mut self, info: BoxInfo) -> Result<(), SidxRewriteError> {
        let end = checked_add_rewrite(self.at, info.size(), "box end")?;
        if end > *self.ends.last().expect("scanning inside container") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "box exceeds container during relocation",
            )
            .into());
        }
        let kind = info.box_type();
        if self.dref_end.is_some_and(|end| self.at < end) && kind != URL {
            return Err(external_reference());
        }
        if matches!(
            kind,
            MOOV | MOOF
                | MFRA
                | TREX
                | TFHD
                | TRUN
                | TFRA
                | STCO
                | CO64
                | SAIO
                | SIDX
                | URL
                | ILOC
                | CMOV
        ) {
            self.boxes.push(info);
        }
        if matches!(
            kind,
            MOOV | MOOF | MFRA | TRAF | TRAK | MVEX | MDIA | MINF | STBL | META | DINF | DREF
        ) {
            self.ends.push(end);
            self.at += info.header_size();
            if kind == DREF {
                // Full box header and entry count precede the data entries.
                if end - self.at < 8 {
                    return Err(external_reference());
                }
                self.at += 8;
                self.dref_end = Some(end);
            } else if kind == META {
                self.at += (end - self.at).min(4);
            }
        } else {
            self.at = end;
        }
        Ok(())
    }
}
