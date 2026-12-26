use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

#[cfg(feature = "async")]
use tokio::fs::File as TokioFile;
#[cfg(feature = "async")]
use tokio::io::AsyncReadExt;

use crate::FourCc;
use crate::bitio::BitReader;
use crate::boxes::AnyTypeBox;
use crate::boxes::iso14496_12::{
    Btrt, Colr, HEVCDecoderConfiguration, HEVCNalu, HEVCNaluArray, Pasp, SampleEntry,
    VisualSampleEntry,
};

use super::super::MuxError;
use super::super::import::{
    SegmentedMuxSourceSegment, SegmentedMuxSourceSegmentData, SegmentedMuxSourceSpec, StagedSample,
};
use super::annexb_common::{
    AnnexBNal, AnnexBNalScanner, IndexedAnnexBTrack, nal_to_rbsp, push_unique_nal,
    read_bit_labeled, read_bits_u8_labeled, read_bits_u16_labeled, read_ue_labeled,
};
#[cfg(feature = "async")]
use super::container_common::read_segmented_bytes_async;
use super::container_common::read_segmented_bytes_sync;
use crate::hevc::{H265PixelAspectRatio, H265SpsInfo, parse_h265_sps_configuration};

const DVH1: FourCc = FourCc::from_bytes(*b"dvh1");

pub(in crate::mux) fn stage_annex_b_h265_sync(
    path: &Path,
    spec: &str,
) -> Result<IndexedAnnexBTrack, MuxError> {
    let mut file = File::open(path)?;
    let mut scanner = AnnexBNalScanner::default();
    let mut state = H265StageState::new();
    let mut chunk = [0_u8; 16 * 1024];

    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        scanner.push(&chunk[..read], |nal| stage_h265_nal(&mut state, nal))?;
    }
    scanner.finish(|nal| stage_h265_nal(&mut state, nal))?;
    finalize_h265_staged_track(path, state, spec)
}

pub(in crate::mux) fn stage_annex_b_h265_segmented_sync(
    path: &Path,
    file: &mut File,
    segments: &[SegmentedMuxSourceSegment],
    total_size: u64,
    spec: &str,
) -> Result<IndexedAnnexBTrack, MuxError> {
    let mut scanner = AnnexBNalScanner::default();
    let mut state = H265StageState::new();
    let mut offset = 0_u64;

    while offset < total_size {
        let read_len = usize::try_from((total_size - offset).min(16 * 1024))
            .map_err(|_| MuxError::LayoutOverflow("segmented H.265 scan chunk length"))?;
        let mut chunk = vec![0_u8; read_len];
        read_segmented_bytes_sync(
            file,
            segments,
            total_size,
            offset,
            &mut chunk,
            spec,
            "segmented H.265 scan chunk is truncated",
        )?;
        for nal in scanner.collect(&chunk) {
            stage_h265_nal_segmented(&mut state, nal)?;
        }
        offset = offset
            .checked_add(u64::try_from(read_len).unwrap())
            .ok_or(MuxError::LayoutOverflow("segmented H.265 scan offset"))?;
    }
    for nal in scanner.finish_collect() {
        stage_h265_nal_segmented(&mut state, nal)?;
    }
    finalize_h265_staged_track(path, state, spec)
}

#[cfg(feature = "async")]
pub(in crate::mux) async fn stage_annex_b_h265_async(
    path: &Path,
    spec: &str,
) -> Result<IndexedAnnexBTrack, MuxError> {
    let mut file = TokioFile::open(path).await?;
    let mut scanner = AnnexBNalScanner::default();
    let mut state = H265StageState::new();
    let mut chunk = [0_u8; 16 * 1024];

    loop {
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        for nal in scanner.collect(&chunk[..read]) {
            stage_h265_nal(&mut state, nal)?;
        }
    }
    for nal in scanner.finish_collect() {
        stage_h265_nal(&mut state, nal)?;
    }
    finalize_h265_staged_track(path, state, spec)
}

#[cfg(feature = "async")]
pub(in crate::mux) async fn stage_annex_b_h265_segmented_async(
    path: &Path,
    file: &mut TokioFile,
    segments: &[SegmentedMuxSourceSegment],
    total_size: u64,
    spec: &str,
) -> Result<IndexedAnnexBTrack, MuxError> {
    let mut scanner = AnnexBNalScanner::default();
    let mut state = H265StageState::new();
    let mut offset = 0_u64;

    while offset < total_size {
        let read_len = usize::try_from((total_size - offset).min(16 * 1024))
            .map_err(|_| MuxError::LayoutOverflow("segmented H.265 scan chunk length"))?;
        let mut chunk = vec![0_u8; read_len];
        read_segmented_bytes_async(
            file,
            segments,
            total_size,
            offset,
            &mut chunk,
            spec,
            "segmented H.265 scan chunk is truncated",
        )
        .await?;
        for nal in scanner.collect(&chunk) {
            stage_h265_nal_segmented(&mut state, nal)?;
        }
        offset = offset
            .checked_add(u64::try_from(read_len).unwrap())
            .ok_or(MuxError::LayoutOverflow("segmented H.265 scan offset"))?;
    }
    for nal in scanner.finish_collect() {
        stage_h265_nal_segmented(&mut state, nal)?;
    }
    finalize_h265_staged_track(path, state, spec)
}

struct H265StageState {
    vps_list: Vec<Vec<u8>>,
    sps_list: Vec<Vec<u8>>,
    pps_list: Vec<Vec<u8>>,
    samples: Vec<StagedSample>,
    sample_first_vcl_nals: Vec<Vec<u8>>,
    segments: Vec<SegmentedMuxSourceSegment>,
    current_sample_offset: Option<u64>,
    current_sample_first_vcl_nal: Option<Vec<u8>>,
    current_sample_size: u32,
    current_sync: bool,
    current_has_vcl: bool,
    saw_dolby_vision_nal: bool,
    logical_size: u64,
}

impl H265StageState {
    fn new() -> Self {
        Self {
            vps_list: Vec::new(),
            sps_list: Vec::new(),
            pps_list: Vec::new(),
            samples: Vec::new(),
            sample_first_vcl_nals: Vec::new(),
            segments: Vec::new(),
            current_sample_offset: None,
            current_sample_first_vcl_nal: None,
            current_sample_size: 0,
            current_sync: false,
            current_has_vcl: false,
            saw_dolby_vision_nal: false,
            logical_size: 0,
        }
    }

    fn finish_current_sample(&mut self) {
        if let Some(data_offset) = self.current_sample_offset.take() {
            self.samples.push(StagedSample {
                data_offset,
                data_size: self.current_sample_size,
                duration: 0,
                composition_time_offset: 0,
                is_sync_sample: self.current_sync,
            });
            self.sample_first_vcl_nals
                .push(self.current_sample_first_vcl_nal.take().unwrap_or_default());
            self.current_sample_size = 0;
            self.current_sync = false;
            self.current_has_vcl = false;
        }
    }

    fn append_sample_nal(
        &mut self,
        source_offset: u64,
        source_size: u32,
        is_sync_sample: bool,
        is_vcl: bool,
    ) -> Result<(), MuxError> {
        if self.current_sample_offset.is_none() {
            self.current_sample_offset = Some(self.logical_size);
        }
        let prefix = source_size.to_be_bytes();
        self.segments.push(SegmentedMuxSourceSegment {
            logical_offset: self.logical_size,
            data: SegmentedMuxSourceSegmentData::Prefix(prefix),
        });
        self.logical_size = self
            .logical_size
            .checked_add(4)
            .ok_or(MuxError::LayoutOverflow("raw H.265 transformed payload"))?;
        self.segments.push(SegmentedMuxSourceSegment {
            logical_offset: self.logical_size,
            data: SegmentedMuxSourceSegmentData::FileRange {
                source_offset,
                size: source_size,
            },
        });
        self.current_sample_size = self
            .current_sample_size
            .checked_add(
                4_u32
                    .checked_add(source_size)
                    .ok_or(MuxError::LayoutOverflow(
                        "raw H.265 transformed sample size",
                    ))?,
            )
            .ok_or(MuxError::LayoutOverflow("raw H.265 staged sample size"))?;
        self.logical_size = self
            .logical_size
            .checked_add(u64::from(source_size))
            .ok_or(MuxError::LayoutOverflow("raw H.265 transformed payload"))?;
        self.current_sync |= is_sync_sample;
        self.current_has_vcl |= is_vcl;
        Ok(())
    }

    fn append_sample_bytes(
        &mut self,
        bytes: Vec<u8>,
        is_sync_sample: bool,
        is_vcl: bool,
    ) -> Result<(), MuxError> {
        let source_size = u32::try_from(bytes.len())
            .map_err(|_| MuxError::LayoutOverflow("segmented H.265 NAL length"))?;
        if self.current_sample_offset.is_none() {
            self.current_sample_offset = Some(self.logical_size);
        }
        let prefix = source_size.to_be_bytes();
        self.segments.push(SegmentedMuxSourceSegment {
            logical_offset: self.logical_size,
            data: SegmentedMuxSourceSegmentData::Prefix(prefix),
        });
        self.logical_size = self
            .logical_size
            .checked_add(4)
            .ok_or(MuxError::LayoutOverflow(
                "segmented H.265 transformed payload",
            ))?;
        self.segments.push(SegmentedMuxSourceSegment {
            logical_offset: self.logical_size,
            data: SegmentedMuxSourceSegmentData::Bytes(bytes.into()),
        });
        self.current_sample_size = self
            .current_sample_size
            .checked_add(
                4_u32
                    .checked_add(source_size)
                    .ok_or(MuxError::LayoutOverflow(
                        "segmented H.265 transformed sample size",
                    ))?,
            )
            .ok_or(MuxError::LayoutOverflow(
                "segmented H.265 staged sample size",
            ))?;
        self.logical_size = self
            .logical_size
            .checked_add(u64::from(source_size))
            .ok_or(MuxError::LayoutOverflow(
                "segmented H.265 transformed payload",
            ))?;
        self.current_sync |= is_sync_sample;
        self.current_has_vcl |= is_vcl;
        Ok(())
    }
}

fn stage_h265_nal(state: &mut H265StageState, nal: AnnexBNal) -> Result<(), MuxError> {
    if nal.bytes.len() < 2 {
        return Err(MuxError::UnsupportedTrackImport {
            spec: "h265".to_string(),
            message: "H.265 NAL units must be at least two bytes long".to_string(),
        });
    }
    let nal_type = hevc_nal_type(&nal.bytes);
    let first_slice_segment = if is_hevc_vcl_nal_type(nal_type) {
        Some(h265_first_slice_segment_in_pic(&nal.bytes, "h265")?)
    } else {
        None
    };
    match nal_type {
        32 => push_unique_nal(&mut state.vps_list, nal.bytes),
        33 => push_unique_nal(&mut state.sps_list, nal.bytes),
        34 => push_unique_nal(&mut state.pps_list, nal.bytes),
        35 => state.finish_current_sample(),
        62 | 63 => {
            state.saw_dolby_vision_nal = true;
            let is_vcl = is_hevc_vcl_nal_type(nal_type);
            if first_slice_segment == Some(true) && state.current_has_vcl {
                state.finish_current_sample();
            }
            if is_vcl && state.current_sample_first_vcl_nal.is_none() {
                state.current_sample_first_vcl_nal = Some(nal.bytes.clone());
            }
            let nal_len = u32::try_from(nal.bytes.len())
                .map_err(|_| MuxError::LayoutOverflow("H.265 NAL length"))?;
            state.append_sample_nal(
                nal.source_offset,
                nal_len,
                is_hevc_sync_nal_type(nal_type),
                is_vcl,
            )?;
        }
        _ => {
            let is_vcl = is_hevc_vcl_nal_type(nal_type);
            if first_slice_segment == Some(true) && state.current_has_vcl {
                state.finish_current_sample();
            }
            if is_vcl && state.current_sample_first_vcl_nal.is_none() {
                state.current_sample_first_vcl_nal = Some(nal.bytes.clone());
            }
            let nal_len = u32::try_from(nal.bytes.len())
                .map_err(|_| MuxError::LayoutOverflow("H.265 NAL length"))?;
            state.append_sample_nal(
                nal.source_offset,
                nal_len,
                is_hevc_sync_nal_type(nal_type),
                is_vcl,
            )?;
        }
    }
    Ok(())
}

fn stage_h265_nal_segmented(state: &mut H265StageState, nal: AnnexBNal) -> Result<(), MuxError> {
    if nal.bytes.len() < 2 {
        return Err(MuxError::UnsupportedTrackImport {
            spec: "h265".to_string(),
            message: "H.265 NAL units must be at least two bytes long".to_string(),
        });
    }
    let nal_type = hevc_nal_type(&nal.bytes);
    let first_slice_segment = if is_hevc_vcl_nal_type(nal_type) {
        Some(h265_first_slice_segment_in_pic(&nal.bytes, "h265")?)
    } else {
        None
    };
    match nal_type {
        32 => push_unique_nal(&mut state.vps_list, nal.bytes),
        33 => push_unique_nal(&mut state.sps_list, nal.bytes),
        34 => push_unique_nal(&mut state.pps_list, nal.bytes),
        35 => state.finish_current_sample(),
        62 | 63 => {
            state.saw_dolby_vision_nal = true;
            let is_vcl = is_hevc_vcl_nal_type(nal_type);
            if first_slice_segment == Some(true) && state.current_has_vcl {
                state.finish_current_sample();
            }
            if is_vcl && state.current_sample_first_vcl_nal.is_none() {
                state.current_sample_first_vcl_nal = Some(nal.bytes.clone());
            }
            state.append_sample_bytes(nal.bytes, is_hevc_sync_nal_type(nal_type), is_vcl)?;
        }
        _ => {
            let is_vcl = is_hevc_vcl_nal_type(nal_type);
            if first_slice_segment == Some(true) && state.current_has_vcl {
                state.finish_current_sample();
            }
            if is_vcl && state.current_sample_first_vcl_nal.is_none() {
                state.current_sample_first_vcl_nal = Some(nal.bytes.clone());
            }
            state.append_sample_bytes(nal.bytes, is_hevc_sync_nal_type(nal_type), is_vcl)?;
        }
    }
    Ok(())
}

fn finalize_h265_staged_track(
    path: &Path,
    mut state: H265StageState,
    spec: &str,
) -> Result<IndexedAnnexBTrack, MuxError> {
    state.finish_current_sample();
    if state.vps_list.is_empty() || state.sps_list.is_empty() || state.pps_list.is_empty() {
        return Err(MuxError::UnsupportedTrackImport {
            spec: spec.to_string(),
            message: "H.265 input must include VPS, SPS, and PPS NAL units".to_string(),
        });
    }
    if state.samples.is_empty() {
        return Err(MuxError::UnsupportedTrackImport {
            spec: spec.to_string(),
            message: "H.265 input contained parameter sets but no media samples".to_string(),
        });
    }

    let sps_info = parse_h265_sps_configuration(&state.sps_list[0], spec)?;
    let pps_info = parse_h265_pps_configuration(&state.pps_list[0], spec)?;
    let width = sps_info.width;
    let height = sps_info.height;
    let (timescale, sample_duration) = if let (Some(time_scale), Some(num_units_in_tick)) = (
        sps_info.timing_time_scale,
        sps_info.timing_num_units_in_tick,
    ) {
        (
            time_scale,
            num_units_in_tick
                .checked_mul(sps_info.timing_ticks_per_picture.unwrap_or(1))
                .ok_or(MuxError::LayoutOverflow(
                    "raw H.265 sample duration from SPS timing",
                ))?,
        )
    } else if state.samples.len() == 1 {
        (1, 1)
    } else {
        return Err(MuxError::UnsupportedTrackImport {
            spec: spec.to_string(),
            message:
                "multi-sample H.265 inputs currently require timing info in SPS VUI parameters"
                    .to_string(),
        });
    };
    for sample in &mut state.samples {
        sample.duration = sample_duration;
    }
    let sample_pocs = parse_h265_sample_pocs(
        &state.sample_first_vcl_nals,
        &sps_info,
        &pps_info,
        sample_duration,
        spec,
    );
    let mut source_edit_media_time = None;
    if let Some(sample_pocs) = sample_pocs {
        let mut min_composition_offset = i32::MAX;
        for (index, sample) in state.samples.iter_mut().enumerate() {
            let decode_time = i64::from(sample_duration)
                .checked_mul(
                    i64::try_from(index)
                        .map_err(|_| MuxError::LayoutOverflow("raw H.265 decode-time index"))?,
                )
                .ok_or(MuxError::LayoutOverflow("raw H.265 decode time"))?;
            let presentation_time = i64::from(sample_pocs[index]);
            let composition_offset = presentation_time
                .checked_sub(decode_time)
                .ok_or(MuxError::LayoutOverflow("raw H.265 composition offset"))?;
            sample.composition_time_offset = i32::try_from(composition_offset)
                .map_err(|_| MuxError::LayoutOverflow("raw H.265 composition offset"))?;
            min_composition_offset = min_composition_offset.min(sample.composition_time_offset);
        }
        if min_composition_offset < 0 {
            let shift = min_composition_offset
                .checked_neg()
                .ok_or(MuxError::LayoutOverflow(
                    "raw H.265 composition-offset shift",
                ))?;
            for sample in &mut state.samples {
                sample.composition_time_offset =
                    sample.composition_time_offset.checked_add(shift).ok_or(
                        MuxError::LayoutOverflow("raw H.265 shifted composition offset"),
                    )?;
            }
        }
        let mut min_presentation_time = i64::MAX;
        for (index, sample) in state.samples.iter().enumerate() {
            let decode_time = i64::from(sample_duration)
                .checked_mul(
                    i64::try_from(index)
                        .map_err(|_| MuxError::LayoutOverflow("raw H.265 decode-time index"))?,
                )
                .ok_or(MuxError::LayoutOverflow("raw H.265 decode time"))?;
            let presentation_time = decode_time
                .checked_add(i64::from(sample.composition_time_offset))
                .ok_or(MuxError::LayoutOverflow(
                    "raw H.265 presentation time after composition-offset shift",
                ))?;
            min_presentation_time = min_presentation_time.min(presentation_time);
        }
        if min_presentation_time > 0 {
            source_edit_media_time = Some(
                u64::try_from(min_presentation_time)
                    .map_err(|_| MuxError::LayoutOverflow("raw H.265 edit media time"))?,
            );
        }
    }
    let media_duration = staged_media_duration(&state.samples)
        .ok_or(MuxError::LayoutOverflow("raw H.265 media duration"))?;
    let sample_entry_type = if state.saw_dolby_vision_nal {
        DVH1
    } else {
        FourCc::from_bytes(*b"hvc1")
    };
    let display_width = display_track_width(width, sps_info.pixel_aspect_ratio.as_ref());
    let sample_entry_box = build_h265_sample_entry_box(H265SampleEntryInputs {
        sample_entry_type,
        width,
        height,
        sps_info: &sps_info,
        samples: &state.samples,
        media_duration,
        timescale,
        vps_list: &state.vps_list,
        sps_list: &state.sps_list,
        pps_list: &state.pps_list,
    })?;

    Ok(IndexedAnnexBTrack {
        segmented_source: SegmentedMuxSourceSpec {
            path: path.to_path_buf(),
            segments: state.segments,
            total_size: state.logical_size,
        },
        track_width: display_width,
        track_height: height,
        timescale,
        sample_entry_box,
        source_edit_media_time,
        samples: state.samples,
    })
}

struct H265SampleEntryInputs<'a> {
    sample_entry_type: FourCc,
    width: u16,
    height: u16,
    sps_info: &'a H265SpsInfo,
    samples: &'a [StagedSample],
    media_duration: u64,
    timescale: u32,
    vps_list: &'a [Vec<u8>],
    sps_list: &'a [Vec<u8>],
    pps_list: &'a [Vec<u8>],
}

fn build_h265_sample_entry_box(inputs: H265SampleEntryInputs<'_>) -> Result<Vec<u8>, MuxError> {
    let H265SampleEntryInputs {
        sample_entry_type,
        width,
        height,
        sps_info,
        samples,
        media_duration,
        timescale,
        vps_list,
        sps_list,
        pps_list,
    } = inputs;
    let mut sample_entry = VisualSampleEntry::default();
    sample_entry.set_box_type(sample_entry_type);
    sample_entry.sample_entry = SampleEntry {
        box_type: sample_entry_type,
        data_reference_index: 1,
    };
    sample_entry.width = width;
    sample_entry.height = height;
    sample_entry.horizresolution = 72_u32 << 16;
    sample_entry.vertresolution = 72_u32 << 16;
    sample_entry.frame_count = 1;
    sample_entry.depth = 0x0018;
    sample_entry.pre_defined3 = -1;

    let nalu_arrays = [(&vps_list, 32_u8), (&sps_list, 33_u8), (&pps_list, 34_u8)]
        .into_iter()
        .map(|(group, nalu_type)| -> Result<HEVCNaluArray, MuxError> {
            Ok(HEVCNaluArray {
                completeness: true,
                reserved: false,
                nalu_type,
                num_nalus: u16::try_from(group.len())
                    .map_err(|_| MuxError::LayoutOverflow("HEVC NAL count"))?,
                nalus: group
                    .iter()
                    .map(|nal| -> Result<HEVCNalu, MuxError> {
                        Ok(HEVCNalu {
                            length: u16::try_from(nal.len())
                                .map_err(|_| MuxError::LayoutOverflow("HEVC NAL length"))?,
                            nal_unit: nal.clone(),
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut child_boxes = vec![super::super::mp4::encode_typed_box(
        &HEVCDecoderConfiguration {
            configuration_version: 1,
            general_profile_space: sps_info.general_profile_space,
            general_tier_flag: sps_info.general_tier_flag,
            general_profile_idc: sps_info.general_profile_idc,
            general_profile_compatibility: sps_info.general_profile_compatibility,
            general_constraint_indicator: sps_info.general_constraint_indicator,
            general_level_idc: sps_info.general_level_idc,
            min_spatial_segmentation_idc: 0,
            parallelism_type: 3,
            chroma_format_idc: sps_info.chroma_format_idc,
            bit_depth_luma_minus8: sps_info.bit_depth_luma_minus8,
            bit_depth_chroma_minus8: sps_info.bit_depth_chroma_minus8,
            avg_frame_rate: 0,
            constant_frame_rate: 0,
            num_temporal_layers: sps_info.num_temporal_layers,
            temporal_id_nested: sps_info.temporal_id_nested,
            length_size_minus_one: 3,
            num_of_nalu_arrays: u8::try_from(nalu_arrays.len())
                .map_err(|_| MuxError::LayoutOverflow("HEVC NAL array count"))?,
            nalu_arrays,
        },
        &[],
    )?];
    let pixel_aspect_ratio = sps_info.pixel_aspect_ratio.as_ref().map_or(
        Pasp {
            h_spacing: 1,
            v_spacing: 1,
        },
        |pixel_aspect_ratio| Pasp {
            h_spacing: pixel_aspect_ratio.h_spacing,
            v_spacing: pixel_aspect_ratio.v_spacing,
        },
    );
    child_boxes.push(super::super::mp4::encode_typed_box(
        &pixel_aspect_ratio,
        &[],
    )?);
    if let Some(color_info) = sps_info.color_info.as_ref() {
        child_boxes.push(super::super::mp4::encode_typed_box(
            &Colr {
                colour_type: FourCc::from_bytes(*b"nclx"),
                colour_primaries: color_info.colour_primaries,
                transfer_characteristics: color_info.transfer_characteristics,
                matrix_coefficients: color_info.matrix_coefficients,
                full_range_flag: color_info.full_range_flag,
                reserved: 0,
                profile: Vec::new(),
                unknown: Vec::new(),
            },
            &[],
        )?);
    }
    child_boxes.push(super::super::mp4::encode_typed_box(
        &build_btrt(samples, media_duration, timescale)?,
        &[],
    )?);

    super::super::mp4::encode_typed_box(&sample_entry, &child_boxes.concat())
}

fn build_btrt(
    samples: &[StagedSample],
    media_duration: u64,
    timescale: u32,
) -> Result<Btrt, MuxError> {
    if samples.is_empty() || media_duration == 0 || timescale == 0 {
        return Ok(Btrt::default());
    }

    let buffer_size_db = samples
        .iter()
        .map(|sample| sample.data_size)
        .max()
        .unwrap_or(0);
    let total_bytes = samples.iter().try_fold(0_u64, |sum, sample| {
        sum.checked_add(u64::from(sample.data_size))
            .ok_or(MuxError::LayoutOverflow("raw H.265 total sample bytes"))
    })?;
    let avg_bitrate = total_bytes
        .checked_mul(8)
        .and_then(|value| value.checked_mul(u64::from(timescale)))
        .ok_or(MuxError::LayoutOverflow("raw H.265 average bitrate"))?
        / media_duration;
    let avg_bitrate = avg_bitrate & !7;

    Ok(Btrt {
        buffer_size_db,
        max_bitrate: u32::try_from(avg_bitrate)
            .map_err(|_| MuxError::LayoutOverflow("raw H.265 maximum bitrate"))?,
        avg_bitrate: u32::try_from(avg_bitrate)
            .map_err(|_| MuxError::LayoutOverflow("raw H.265 average bitrate"))?,
    })
}

fn staged_media_duration(samples: &[StagedSample]) -> Option<u64> {
    let mut decode_time = 0_i64;
    let mut decode_end = 0_i64;
    let mut presentation_end = 0_i64;
    for sample in samples {
        let duration = i64::from(sample.duration);
        let sample_decode_end = decode_time.checked_add(duration)?;
        let sample_presentation_end = decode_time
            .checked_add(i64::from(sample.composition_time_offset))?
            .checked_add(duration)?;
        decode_end = decode_end.max(sample_decode_end);
        presentation_end = presentation_end.max(sample_presentation_end);
        decode_time = sample_decode_end;
    }
    u64::try_from(decode_end.max(presentation_end)).ok()
}

fn display_track_width(width: u16, pixel_aspect_ratio: Option<&H265PixelAspectRatio>) -> u16 {
    let Some(pixel_aspect_ratio) = pixel_aspect_ratio else {
        return width;
    };
    let numerator = u64::from(width)
        .saturating_mul(u64::from(pixel_aspect_ratio.h_spacing))
        .saturating_add(u64::from(pixel_aspect_ratio.v_spacing / 2));
    let display_width = numerator / u64::from(pixel_aspect_ratio.v_spacing);
    u16::try_from(display_width).unwrap_or(width)
}

fn parse_h265_pps_configuration(nal: &[u8], spec: &str) -> Result<H265PpsInfo, MuxError> {
    if nal.len() < 3 {
        return Err(MuxError::UnsupportedTrackImport {
            spec: spec.to_string(),
            message: "H.265 PPS NAL is too short".to_string(),
        });
    }
    let rbsp = nal_to_rbsp(&nal[2..]);
    let mut reader = BitReader::new(Cursor::new(rbsp));
    let _pps_pic_parameter_set_id = read_ue_labeled(&mut reader, spec, "H.265")?;
    let _pps_seq_parameter_set_id = read_ue_labeled(&mut reader, spec, "H.265")?;
    Ok(H265PpsInfo {
        dependent_slice_segments_enabled_flag: read_bit_labeled(&mut reader, spec, "H.265")?,
        output_flag_present_flag: read_bit_labeled(&mut reader, spec, "H.265")?,
        num_extra_slice_header_bits: read_bits_u8_labeled(&mut reader, 3, spec, "H.265")?,
    })
}

fn parse_h265_sample_pocs(
    first_vcl_nals: &[Vec<u8>],
    sps_info: &H265SpsInfo,
    pps_info: &H265PpsInfo,
    sample_duration: u32,
    spec: &str,
) -> Option<Vec<i32>> {
    let mut pocs = Vec::with_capacity(first_vcl_nals.len());
    let mut prev_poc_lsb = 0_u32;
    let mut prev_poc_msb = 0_i32;

    for nal in first_vcl_nals {
        let parsed =
            parse_h265_slice_poc(nal, sps_info, pps_info, prev_poc_lsb, prev_poc_msb, spec)?;
        pocs.push(
            i32::try_from(parsed.poc)
                .ok()?
                .checked_mul(i32::try_from(sample_duration).ok()?)?,
        );
        prev_poc_lsb = parsed.poc_lsb;
        prev_poc_msb = parsed.poc_msb;
    }

    Some(pocs)
}

struct ParsedH265Poc {
    poc_lsb: u32,
    poc_msb: i32,
    poc: u32,
}

fn parse_h265_slice_poc(
    nal: &[u8],
    sps_info: &H265SpsInfo,
    pps_info: &H265PpsInfo,
    prev_poc_lsb: u32,
    prev_poc_msb: i32,
    spec: &str,
) -> Option<ParsedH265Poc> {
    if nal.len() < 3 {
        return None;
    }
    let nal_type = hevc_nal_type(nal);
    let idr_pic_flag = matches!(nal_type, 19 | 20);
    let rbsp = nal_to_rbsp(&nal[2..]);
    let mut reader = BitReader::new(Cursor::new(rbsp));
    let first_slice_segment_in_pic = read_bit_labeled(&mut reader, spec, "H.265").ok()?;
    if matches!(nal_type, 16..=23) {
        let _no_output_of_prior_pics_flag = read_bit_labeled(&mut reader, spec, "H.265").ok()?;
    }
    let _slice_pic_parameter_set_id = read_ue_labeled(&mut reader, spec, "H.265").ok()?;
    let dependent_slice_segment_flag =
        if !first_slice_segment_in_pic && pps_info.dependent_slice_segments_enabled_flag {
            read_bit_labeled(&mut reader, spec, "H.265").ok()?
        } else {
            false
        };
    if dependent_slice_segment_flag {
        return None;
    }
    if !first_slice_segment_in_pic {
        return None;
    }
    if pps_info.num_extra_slice_header_bits > 0 {
        let _ = read_bits_u8_labeled(
            &mut reader,
            usize::from(pps_info.num_extra_slice_header_bits),
            spec,
            "H.265",
        )
        .ok()?;
    }
    let _slice_type = read_ue_labeled(&mut reader, spec, "H.265").ok()?;
    if pps_info.output_flag_present_flag {
        let _pic_output_flag = read_bit_labeled(&mut reader, spec, "H.265").ok()?;
    }
    if sps_info.separate_colour_plane_flag {
        let _colour_plane_id = read_bits_u8_labeled(&mut reader, 2, spec, "H.265").ok()?;
    }
    if idr_pic_flag {
        return Some(ParsedH265Poc {
            poc_lsb: 0,
            poc_msb: 0,
            poc: 0,
        });
    }
    let poc_lsb = u32::from(
        read_bits_u16_labeled(
            &mut reader,
            usize::from(sps_info.log2_max_pic_order_cnt_lsb),
            spec,
            "H.265",
        )
        .ok()?,
    );
    let max_poc_lsb = 1_u32.checked_shl(u32::from(sps_info.log2_max_pic_order_cnt_lsb))?;
    let poc_msb = if poc_lsb < prev_poc_lsb && prev_poc_lsb - poc_lsb >= max_poc_lsb / 2 {
        prev_poc_msb.checked_add(i32::try_from(max_poc_lsb).ok()?)?
    } else if poc_lsb > prev_poc_lsb && poc_lsb - prev_poc_lsb > max_poc_lsb / 2 {
        prev_poc_msb.checked_sub(i32::try_from(max_poc_lsb).ok()?)?
    } else {
        prev_poc_msb
    };
    let poc = u32::try_from(i64::from(poc_msb) + i64::from(poc_lsb)).ok()?;
    Some(ParsedH265Poc {
        poc_lsb,
        poc_msb,
        poc,
    })
}

const fn hevc_nal_type(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3F
}

const fn is_hevc_vcl_nal_type(nal_type: u8) -> bool {
    nal_type <= 31
}

const fn is_hevc_sync_nal_type(nal_type: u8) -> bool {
    matches!(nal_type, 16..=21)
}

fn h265_first_slice_segment_in_pic(nal: &[u8], spec: &str) -> Result<bool, MuxError> {
    if nal.len() < 3 {
        return Err(MuxError::UnsupportedTrackImport {
            spec: spec.to_string(),
            message: "H.265 VCL NAL is too short".to_string(),
        });
    }
    let rbsp = nal_to_rbsp(&nal[2..]);
    let mut reader = BitReader::new(Cursor::new(rbsp));
    read_bit_labeled(&mut reader, spec, "H.265").map_err(Into::into)
}

struct H265PpsInfo {
    dependent_slice_segments_enabled_flag: bool,
    output_flag_present_flag: bool,
    num_extra_slice_header_bits: u8,
}
