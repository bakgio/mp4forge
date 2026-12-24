//! Preflight and streaming emission for per-track media fragments.

use super::*;
use crate::boxes::iso14496_12::{
    TFHD_BASE_DATA_OFFSET_PRESENT, TFHD_DEFAULT_BASE_IS_MOOF, TFHD_DEFAULT_SAMPLE_SIZE_PRESENT,
    TRUN_DATA_OFFSET_PRESENT, TRUN_SAMPLE_SIZE_PRESENT, Trex, Trun,
};
use crate::codec::{CodecBox, ImmutableBox, MutableBox, marshal, unmarshal};
use crate::header::box_header_size_for_payload;

const TRAF: FourCc = FourCc::from_bytes(*b"traf");
const TRUN: FourCc = FourCc::from_bytes(*b"trun");
const TREX: FourCc = FourCc::from_bytes(*b"trex");
const MVEX: FourCc = FourCc::from_bytes(*b"mvex");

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

struct Segment {
    track: u32,
    metadata: Vec<u8>,
    ranges: Vec<(u64, u64)>,
    media_size: u64,
}

impl Segment {
    fn emit<R: Read + Seek>(
        &self,
        reader: &mut R,
        track: &mut TrackOutput,
    ) -> Result<(), DivideError> {
        let index = track.next_segment_index;
        let mut file = File::create(track.output_dir.join(segment_file_name(index)))?;
        file.write_all(&self.metadata)?;
        for &(start, size) in &self.ranges {
            reader.seek(SeekFrom::Start(start))?;
            if io::copy(&mut reader.take(size), &mut file)? != size {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
        }
        let duration = *track
            .segment_durations
            .get(index - track.first_segment_index)
            .ok_or_else(|| invalid("fragment count changed during division"))?;
        if duration > 0.0 {
            track.bandwidth = track
                .bandwidth
                .max((self.media_size as f64 * 8.0 / duration) as u64);
        }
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
        mut header: Tfhd,
    ) -> Result<Segment, DivideError> {
        let flags = header.flags();
        let mut base = if flags & TFHD_BASE_DATA_OFFSET_PRESENT != 0 {
            header.base_data_offset
        } else if flags & TFHD_DEFAULT_BASE_IS_MOOF != 0 {
            self.moof.offset()
        } else {
            self.previous_end
        };
        let default_size = if flags & TFHD_DEFAULT_SAMPLE_SIZE_PRESENT != 0 {
            header.default_sample_size
        } else {
            self.defaults
                .get(&header.track_id)
                .copied()
                .unwrap_or_default()
        };
        header.set_flags((flags & !TFHD_BASE_DATA_OFFSET_PRESENT) | TFHD_DEFAULT_BASE_IS_MOOF);
        let mut traf = Vec::new();
        add_typed(&mut traf, &header)?;
        let mut next = base;
        let mut size = 0u64;
        let mut ranges = Vec::new();
        let mut runs = Vec::new();
        for &part in parts {
            match part.box_type() {
                TFHD => {}
                TRUN => {
                    let mut run: Trun = decode(reader, part)?;
                    let length = if run.flags() & TRUN_SAMPLE_SIZE_PRESENT != 0 {
                        run.entries
                            .iter()
                            .map(|sample| u64::from(sample.sample_size))
                            .sum()
                    } else {
                        if run.sample_count > 0 && default_size == 0 {
                            return Err(invalid("missing sample sizes for divided track run"));
                        }
                        u64::from(run.sample_count) * u64::from(default_size)
                    };
                    if run.flags() & TRUN_DATA_OFFSET_PRESENT != 0 {
                        let delta = i64::from(run.data_offset);
                        next = base
                            .checked_add_signed(delta)
                            .ok_or(DivideError::NumericOverflow)?;
                        // Some older files use moof-relative offsets without the base flag.
                        // Trust that interpretation only if inheritance cannot fit and the
                        // alternate run starts exactly where the preceding track ended.
                        if runs.is_empty()
                            && flags & (TFHD_BASE_DATA_OFFSET_PRESENT | TFHD_DEFAULT_BASE_IS_MOOF)
                                == 0
                            && self.moof.offset().checked_add_signed(delta)
                                == Some(self.previous_end)
                            && next.saturating_add(length) > self.mdat.offset() + self.mdat.size()
                        {
                            base = self.moof.offset();
                            next = self.previous_end;
                        }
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
            media_size,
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
                    // Ordinary adjacent, self-relative fragments are already standalone.
                    let segment = if single
                        && header.flags() & TFHD_BASE_DATA_OFFSET_PRESENT == 0
                        && moof.offset() + moof.size() == info.offset()
                    {
                        Segment {
                            track: header.track_id,
                            metadata: Vec::new(),
                            ranges: vec![(moof.offset(), moof.size() + info.size())],
                            media_size: info.size(),
                        }
                    } else {
                        fragment.split(reader, &parts, header)?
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
) -> Result<(), DivideError> {
    visit(reader, |reader, segment| {
        let track = tracks
            .get_mut(&segment.track)
            .ok_or(DivideError::UnknownTrack(segment.track))?;
        segment.emit(reader, track)
    })
}
