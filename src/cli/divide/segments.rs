//! Preflight and streaming emission for per-track media fragments.

use super::*;
use crate::boxes::iso14496_12::{
    Elst, ElstEntry, TFHD_BASE_DATA_OFFSET_PRESENT, TFHD_DEFAULT_BASE_IS_MOOF,
    TRUN_DATA_OFFSET_PRESENT, Tfdt, Trex, Trun, UUID_FRAGMENT_ABSOLUTE_TIMING,
};
use crate::codec::{CodecBox, ImmutableBox, MutableBox, marshal, unmarshal};
use crate::header::box_header_size_for_payload;

const TFDT: FourCc = FourCc::from_bytes(*b"tfdt");
const UUID: FourCc = FourCc::from_bytes(*b"uuid");
const EDTS: FourCc = FourCc::from_bytes(*b"edts");
const ELST: FourCc = FourCc::from_bytes(*b"elst");
const TRAF: FourCc = FourCc::from_bytes(*b"traf");
const TRUN: FourCc = FourCc::from_bytes(*b"trun");
const TREX: FourCc = FourCc::from_bytes(*b"trex");
pub(super) const MVEX: FourCc = FourCc::from_bytes(*b"mvex");

fn invalid(message: &str) -> DivideError {
    invalid_input(message.to_owned())
}

fn children<R: Read + Seek>(reader: &mut R, parent: BoxInfo) -> Result<Vec<BoxInfo>, DivideError> {
    parent.seek_to_payload(reader)?;
    let mut remaining = parent.payload_size()?;
    let mut children = Vec::new();
    while remaining != 0 {
        let child = BoxInfo::read(reader)?;
        remaining = remaining
            .checked_sub(child.size())
            .ok_or_else(|| invalid("fragment child exceeds its parent"))?;
        child.seek_to_end(reader)?;
        children.push(child);
    }
    Ok(children)
}

fn decode<R: Read + Seek, B: Default + CodecBox>(
    reader: &mut R,
    info: BoxInfo,
) -> Result<B, DivideError> {
    info.seek_to_payload(reader)?;
    let size = info.payload_size()?;
    let mut value = B::default();
    let used = unmarshal(reader, size, &mut value, None).map_err(io::Error::other)?;
    if used != size {
        return Err(invalid("unexpected trailing data in fragment fields"));
    }
    Ok(value)
}

// Sum only the part of each presentation interval before the edit. Decode
// order may differ from presentation order, and a frame can straddle the cut.
pub(super) fn presentation_clip<R: Read + Seek>(
    reader: &mut R,
    segment: &crate::probe::SegmentInfo,
    mut occurrence: usize,
    next_decode_time: u64,
    trim: u64,
) -> Result<(u64, u64), DivideError> {
    use crate::boxes::iso14496_12::TRUN_SAMPLE_DURATION_PRESENT;
    reader.seek(SeekFrom::Start(segment.moof_offset))?;
    let moof = BoxInfo::read(reader)?;
    for traf in children(reader, moof)?
        .into_iter()
        .filter(|b| b.box_type() == TRAF)
    {
        let parts = children(reader, traf)?;
        let header = parts
            .iter()
            .find(|b| b.box_type() == TFHD)
            .ok_or(DivideError::MissingTrackId)?;
        if decode::<_, Tfhd>(reader, *header)?.track_id != segment.track_id {
            continue;
        }
        if occurrence != 0 {
            occurrence -= 1;
            continue;
        }
        let start = if parts
            .iter()
            .any(|b| b.box_type() == FourCc::from_bytes(*b"tfdt"))
            || crate::fragment_time::fallback(reader, &traf)?.is_some()
        {
            segment.base_media_decode_time
        } else {
            next_decode_time
        };
        let mut dts = i128::from(start);
        let mut clipped = 0;
        let mut account = |duration: u64, offset: i64| {
            let pts = dts + i128::from(offset);
            clipped += (i128::from(trim) - pts).clamp(0, i128::from(duration)) as u64;
            dts += i128::from(duration);
        };
        for part in parts.into_iter().filter(|b| b.box_type() == TRUN) {
            let run: Trun = decode(reader, part)?;
            if run.entries.is_empty() {
                account(
                    u64::from(segment.default_sample_duration) * u64::from(run.sample_count),
                    0,
                );
            }
            for (index, entry) in run.entries.iter().enumerate() {
                let duration = if run.flags() & TRUN_SAMPLE_DURATION_PRESENT != 0 {
                    entry.sample_duration
                } else {
                    segment.default_sample_duration
                };
                account(
                    u64::from(duration),
                    run.sample_composition_time_offset(index),
                );
            }
        }
        return Ok((start, clipped));
    }
    Err(DivideError::MissingTrackId)
}

fn add_box(buf: &mut Vec<u8>, kind: FourCc, data: &[u8]) {
    buf.extend(BoxInfo::new(kind, data.len() as u64 + 8).encode());
    buf.extend_from_slice(data);
}

fn add_typed<B: CodecBox>(buf: &mut Vec<u8>, value: &B) -> Result<(), DivideError> {
    let mut data = Vec::new();
    marshal(&mut data, value, None).map_err(io::Error::other)?;
    add_box(buf, value.box_type(), &data);
    Ok(())
}

// Absolute timestamps can start before zero. Bias the entire track by the
// lead-in and remove it once in the initialization segment.
fn add_preroll_edit(buf: &mut Vec<u8>, mut list: Elst, preroll: u64) -> Result<(), DivideError> {
    if list.entries.is_empty() {
        list.entry_count = 1;
        list.entries.push(ElstEntry {
            media_rate_integer: 1,
            ..Default::default()
        });
    }
    let index = if PresentationEdit::has_delay(&list) {
        1
    } else if list.entries.len() == 1
        && list.entries[0].media_rate_integer == 1
        && list.media_time(0) >= 0
    {
        0
    } else {
        return Err(invalid(
            "cannot apply fragment preroll to a complex edit list",
        ));
    };
    for i in 0..list.entries.len() {
        list.entries[i].segment_duration_v1 = list.segment_duration(i);
        list.entries[i].media_time_v1 = list.media_time(i);
    }
    list.set_version(1);
    let time = list
        .media_time(index)
        .checked_add_unsigned(preroll)
        .ok_or(DivideError::NumericOverflow)?;
    list.entries[index].media_time_v1 = time;
    add_typed(buf, &list)
}

pub(super) fn track_with_preroll<R: Read + Seek>(
    reader: &mut R,
    trak: BoxInfo,
    preroll: u64,
) -> Result<Vec<u8>, DivideError> {
    let mut body = Vec::new();
    let mut edits = Vec::new();
    let mut found = false;
    for child in children(reader, trak)? {
        if child.box_type() != EDTS {
            body.extend(read_raw_box_bytes(reader, &child)?);
            continue;
        }
        for item in children(reader, child)? {
            if item.box_type() == ELST {
                if found {
                    return Err(invalid("multiple edit lists for fragment preroll"));
                }
                add_preroll_edit(&mut edits, decode(reader, item)?, preroll)?;
                found = true;
            } else {
                edits.extend(read_raw_box_bytes(reader, &item)?);
            }
        }
    }
    if !found {
        add_preroll_edit(&mut edits, Elst::default(), preroll)?;
    }
    add_box(&mut body, EDTS, &edits);
    let mut bytes = Vec::new();
    add_box(&mut bytes, TRAK, &body);
    Ok(bytes)
}

pub(super) fn write_mvex<R: Read + Seek>(
    reader: &mut R,
    info: BoxInfo,
    tracks: &mut BTreeMap<u32, TrackOutput>,
) -> Result<(), DivideError> {
    let placeholder = BoxInfo::new(MVEX, info.header_size()).with_header_size(info.header_size());
    for track in tracks.values_mut() {
        track.init_writer.start_box(placeholder)?;
    }
    for child in children(reader, info)? {
        if child.box_type() == TREX {
            let defaults: Trex = decode(reader, child)?;
            if let Some(track) = tracks.get_mut(&defaults.track_id) {
                track
                    .init_writer
                    .write_all(&read_raw_box_bytes(reader, &child)?)?;
            }
        } else {
            let bytes = read_raw_box_bytes(reader, &child)?;
            for track in tracks.values_mut() {
                track.init_writer.write_all(&bytes)?;
            }
        }
    }
    for track in tracks.values_mut() {
        track.init_writer.end_box()?;
    }
    info.seek_to_end(reader)?;
    Ok(())
}

struct Segment {
    track: u32,
    metadata: Vec<u8>,
    ranges: Vec<(u64, u64)>,
}

impl Segment {
    fn emit<R: Read + Seek>(
        &self,
        outputs: &mut DivideOutputs,
        reader: &mut R,
        track: &mut TrackOutput,
    ) -> Result<(), DivideError> {
        let index = track.next_segment_index;
        let mut file = outputs.create(track.output_dir.join(segment_file_name(index)))?;
        file.write_all(&self.metadata)?;
        for &(start, size) in &self.ranges {
            reader.seek(SeekFrom::Start(start))?;
            if io::copy(&mut reader.take(size), &mut file)? != size {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
        }
        if track.segment_bytes.len() >= track.timeline.ticks.len() {
            return Err(invalid("fragment count changed during division"));
        }
        track.segment_bytes.push(file.stream_position()?);
        track.next_segment_index = index.checked_add(1).ok_or(DivideError::NumericOverflow)?;
        Ok(())
    }
}

struct Fragment<'a> {
    moof: BoxInfo,
    mdat: BoxInfo,
    common: Vec<u8>,
    previous_end: u64,
    defaults: &'a BTreeMap<u32, u32>,
}

impl Fragment<'_> {
    fn split<R: Read + Seek>(
        &mut self,
        reader: &mut R,
        parts: &[BoxInfo],
        header: Tfhd,
        decode_time: Option<u64>,
    ) -> Result<Segment, DivideError> {
        let flags = header.flags();
        let trex_size = self
            .defaults
            .get(&header.track_id)
            .copied()
            .unwrap_or_default();
        let mut rebased = header.clone();
        rebased.set_flags((flags & !TFHD_BASE_DATA_OFFSET_PRESENT) | TFHD_DEFAULT_BASE_IS_MOOF);
        let mut traf = Vec::new();
        add_typed(&mut traf, &rebased)?;
        if let Some(time) = decode_time {
            let mut tfdt = Tfdt::default();
            tfdt.set_version(1);
            tfdt.base_media_decode_time_v1 = time;
            add_typed(&mut traf, &tfdt)?;
        }
        let mut base = self.previous_end;
        let mut next = base;
        let mut size = 0u64;
        let mut ranges = Vec::new();
        let mut runs = Vec::new();
        for &part in parts {
            match part.box_type() {
                TFHD => {}
                TFDT if decode_time.is_some() => {}
                UUID if decode_time.is_some() => {
                    let mut id = [0; 16];
                    if part.payload_size()? < 16 {
                        return Err(invalid("truncated fragment UUID"));
                    }
                    part.seek_to_payload(reader)?;
                    reader.read_exact(&mut id)?;
                    if id != UUID_FRAGMENT_ABSOLUTE_TIMING {
                        return Err(invalid(
                            "cannot relocate a divided fragment with auxiliary offsets or private data",
                        ));
                    }
                }
                TRUN => {
                    let mut run: Trun = decode(reader, part)?;
                    let length = crate::fragment::run_size(&run, &header, trex_size)
                        .ok_or_else(|| invalid("missing sample sizes for divided track run"))?;
                    if runs.is_empty() {
                        base = crate::fragment::data_base(
                            &header,
                            &self.moof,
                            self.previous_end,
                            Some(&self.mdat),
                            Some(&run),
                            trex_size,
                        );
                        next = base;
                    }
                    if run.check_flag(TRUN_DATA_OFFSET_PRESENT) {
                        next = base
                            .checked_add_signed(i64::from(run.data_offset))
                            .ok_or(DivideError::NumericOverflow)?;
                    }
                    let end = next
                        .checked_add(length)
                        .ok_or(DivideError::NumericOverflow)?;
                    if length > 0
                        && (next < self.mdat.offset() + self.mdat.header_size()
                            || end > self.mdat.offset() + self.mdat.size())
                    {
                        return Err(invalid("track run lies outside the paired media payload"));
                    }
                    ranges.push((next, length));
                    next = end;
                    run.set_flags(run.flags() | TRUN_DATA_OFFSET_PRESENT);
                    runs.push((run, size));
                    size = size
                        .checked_add(length)
                        .ok_or(DivideError::NumericOverflow)?;
                }
                kind if matches!(kind.as_bytes(), b"saio" | b"senc" | b"uuid") => {
                    return Err(invalid(
                        "cannot relocate a divided fragment with auxiliary offsets or private data",
                    ));
                }
                _ => traf.extend(read_raw_box_bytes(reader, &part)?),
            }
        }
        self.previous_end = next;
        let media_header = box_header_size_for_payload(size);
        let media_size = size
            .checked_add(media_header)
            .ok_or(DivideError::NumericOverflow)?;
        let prefix = traf.len();
        for (run, _) in &runs {
            add_typed(&mut traf, run)?;
        }
        let payload_start = 16 + self.common.len() as u64 + traf.len() as u64 + media_header;
        traf.truncate(prefix);
        for (mut run, offset) in runs {
            run.data_offset = payload_start
                .checked_add(offset)
                .and_then(|pos| i32::try_from(pos).ok())
                .ok_or(DivideError::NumericOverflow)?;
            add_typed(&mut traf, &run)?;
        }
        let mut body = self.common.clone();
        add_box(&mut body, TRAF, &traf);
        let mut metadata = Vec::new();
        add_box(&mut metadata, MOOF, &body);
        metadata.extend(
            BoxInfo::new(MDAT, media_size)
                .with_header_size(media_header)
                .encode(),
        );
        Ok(Segment {
            track: header.track_id,
            metadata,
            ranges,
        })
    }
}

fn visit<R: Read + Seek>(
    reader: &mut R,
    mut accept: impl FnMut(&mut R, Segment) -> Result<(), DivideError>,
) -> Result<(), DivideError> {
    let end = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut pending = None;
    let mut prerolls = BTreeMap::new();
    let mut defaults = BTreeMap::new();
    while reader.stream_position()? < end {
        let info = BoxInfo::read(reader)?;
        if info.size() > end - info.offset() {
            return Err(invalid("incomplete box in fragmented input"));
        }
        match info.box_type() {
            MOOV => {
                let paths = [BoxPath::from([MVEX, TREX])];
                for entry in extract_boxes_with_payload(reader, Some(&info), &paths)? {
                    let trex = entry
                        .payload
                        .as_ref()
                        .as_any()
                        .downcast_ref::<Trex>()
                        .ok_or(DivideError::MissingTrackId)?;
                    defaults.insert(trex.track_id, trex.default_sample_size);
                }
            }
            MOOF => {
                if pending.replace(info).is_some() {
                    return Err(invalid("fragment has no following media payload"));
                }
            }
            MDAT => {
                let moof = pending.take().ok_or(DivideError::UnexpectedMdat)?;
                let boxes = children(reader, moof)?;
                let mut fragment = Fragment {
                    moof,
                    mdat: info,
                    common: Vec::new(),
                    previous_end: moof.offset(),
                    defaults: &defaults,
                };
                let mut trafs = Vec::new();
                for child in boxes {
                    if child.box_type() == TRAF {
                        trafs.push(child);
                    } else {
                        fragment.common.extend(read_raw_box_bytes(reader, &child)?);
                    }
                }
                if trafs.is_empty() {
                    return Err(DivideError::MissingTrackId);
                }
                let single = trafs.len() == 1;
                for traf in trafs {
                    let parts = children(reader, traf)?;
                    let mut headers = parts.iter().filter(|part| part.box_type() == TFHD);
                    let header: Tfhd =
                        decode(reader, *headers.next().ok_or(DivideError::MissingTrackId)?)?;
                    if headers.next().is_some() {
                        return Err(invalid("track fragment has multiple track headers"));
                    }
                    let explicit = parts.iter().find(|p| p.box_type() == TFDT);
                    let fallback =
                        if explicit.is_none() && parts.iter().any(|p| p.box_type() == UUID) {
                            crate::fragment_time::fallback(reader, &traf)?
                        } else {
                            None
                        };
                    let bias = *prerolls
                        .entry(header.track_id)
                        .or_insert_with(|| fallback.map_or(0, |t| t.preroll));
                    let decode_time = if let Some(time) = fallback {
                        Some(
                            time.start
                                .checked_add(bias)
                                .and_then(|v| v.checked_sub(time.preroll))
                                .ok_or(DivideError::NumericOverflow)?,
                        )
                    } else if bias != 0
                        && let Some(info) = explicit
                    {
                        let time: Tfdt = decode(reader, *info)?;
                        Some(
                            time.base_media_decode_time()
                                .checked_add(bias)
                                .ok_or(DivideError::NumericOverflow)?,
                        )
                    } else {
                        None
                    };
                    // Ordinary adjacent, self-relative fragments are already standalone.
                    let segment = if single
                        && decode_time.is_none()
                        && header.flags() & TFHD_BASE_DATA_OFFSET_PRESENT == 0
                        && moof.offset() + moof.size() == info.offset()
                    {
                        Segment {
                            track: header.track_id,
                            metadata: Vec::new(),
                            ranges: vec![(moof.offset(), moof.size() + info.size())],
                        }
                    } else {
                        fragment.split(reader, &parts, header, decode_time)?
                    };
                    accept(reader, segment)?;
                }
            }
            _ => {}
        }
        info.seek_to_end(reader)?;
    }
    if pending.is_some() {
        return Err(invalid("fragment has no following media payload"));
    }
    Ok(())
}

pub(super) fn validate<R: Read + Seek>(
    reader: &mut R,
    plans: &[ValidatedTrackPlan],
) -> Result<(), DivideError> {
    if plans.iter().any(|p| p.timeline.preroll != 0) {
        for trak in crate::extract::extract_boxes(reader, None, &[BoxPath::from([MOOV, TRAK])])? {
            let id = trak_track_id(reader, &trak)?;
            if let Some(plan) = plans
                .iter()
                .find(|p| p.validation.track_id == id && p.timeline.preroll != 0)
            {
                track_with_preroll(reader, trak, plan.timeline.preroll)?;
            }
        }
    }
    let mut remaining: BTreeMap<_, _> = plans
        .iter()
        .map(|plan| (plan.validation.track_id, plan.validation.segment_count))
        .collect();
    visit(reader, |_, segment| {
        let count = remaining
            .get_mut(&segment.track)
            .ok_or(DivideError::UnknownTrack(segment.track))?;
        *count = count
            .checked_sub(1)
            .ok_or_else(|| invalid("fragment count exceeds track plan"))?;
        Ok(())
    })?;
    if remaining.values().any(|count| *count != 0) {
        return Err(invalid("fragment count does not match track plan"));
    }
    Ok(())
}

pub(super) fn write<R: Read + Seek>(
    reader: &mut R,
    tracks: &mut BTreeMap<u32, TrackOutput>,
    outputs: &mut DivideOutputs,
) -> Result<(), DivideError> {
    visit(reader, |reader, segment| {
        let track = tracks
            .get_mut(&segment.track)
            .ok_or(DivideError::UnknownTrack(segment.track))?;
        segment.emit(outputs, reader, track)
    })?;
    for track in tracks.values_mut() {
        track.bandwidth = track.peak_bandwidth();
    }
    Ok(())
}
