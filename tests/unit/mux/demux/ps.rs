use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;

use super::{
    PADDING_STREAM_START_CODE, PRIVATE_STREAM_1_START_CODE, PRIVATE_STREAM_2_START_CODE,
    PROGRAM_STREAM_MAP_START_CODE, PROGRAM_STREAM_MEDIA_TIMESCALE, ProgramStreamTrackBuilder,
    ProgramStreamTrackKind, SYSTEM_HEADER_START_CODE, append_file_range_segment,
    normalize_program_stream_mpeg2v_samples, parse_pes_packet_sync,
    read_program_stream_start_code_sync, scan_mpeg2v_segmented_sync, scan_program_stream_sync,
    skip_length_delimited_ps_packet_sync, validate_program_stream_header_sync,
};
use crate::mux::MuxTrackKind;
use crate::mux::import::SegmentedMuxSourceSegment;
use crate::mux::import::StagedSample;

#[test]
fn normalize_program_stream_mpeg2v_samples_maps_timed_pes_offsets_to_picture_samples() {
    let samples = vec![
        StagedSample {
            data_offset: 0,
            data_size: 7032,
            duration: 1000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        StagedSample {
            data_offset: 7032,
            data_size: 3242,
            duration: 1000,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        StagedSample {
            data_offset: 10274,
            data_size: 1283,
            duration: 1000,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        StagedSample {
            data_offset: 11557,
            data_size: 1259,
            duration: 1000,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        StagedSample {
            data_offset: 12816,
            data_size: 1261,
            duration: 1000,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
    ];

    let (timescale, source_edit_media_time, normalized) = normalize_program_stream_mpeg2v_samples(
        "test",
        25_000,
        samples,
        &[0, 6059, 10097, 12111],
        &[48_600, 52_200, 55_800, 63_000],
        &[45_000, 48_600, 52_200, 59_400],
    )
    .unwrap();

    assert_eq!(timescale, PROGRAM_STREAM_MEDIA_TIMESCALE);
    assert_eq!(source_edit_media_time, Some(3600));
    assert_eq!(
        normalized
            .iter()
            .map(|sample| (sample.data_offset, sample.data_size, sample.duration))
            .collect::<Vec<_>>(),
        vec![
            (0, 7032, 3600),
            (7032, 3242, 3600),
            (10274, 1283, 3600),
            (11557, 1259, 1000),
        ]
    );
    assert_eq!(
        normalized
            .iter()
            .map(|sample| sample.composition_time_offset)
            .collect::<Vec<_>>(),
        vec![3600, 3600, 3600, 3600]
    );
    assert!(normalized[0].is_sync_sample);
}

#[test]
fn program_stream_mpeg2v_fixture_maps_expected_flat_sampleization() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("mux")
        .join("program_stream_video.mpeg");
    let spec = format!("{}#video", path.display());
    let mut file = File::open(&path).unwrap();
    let file_size = file.metadata().unwrap().len();
    validate_program_stream_header_sync(&mut file, file_size, &spec).unwrap();
    let mut builders = BTreeMap::<u8, ProgramStreamTrackBuilder>::new();
    let mut offset = 0_u64;
    while offset < file_size {
        let start_code =
            read_program_stream_start_code_sync(&mut file, file_size, offset, &spec).unwrap();
        match start_code[3] {
            0xBA => {
                offset =
                    super::parse_pack_header_sync(&mut file, file_size, offset, &spec).unwrap();
            }
            SYSTEM_HEADER_START_CODE
            | PROGRAM_STREAM_MAP_START_CODE
            | PADDING_STREAM_START_CODE
            | PRIVATE_STREAM_2_START_CODE => {
                offset = skip_length_delimited_ps_packet_sync(
                    &mut file,
                    file_size,
                    offset,
                    &spec,
                    start_code[3],
                )
                .unwrap();
            }
            PRIVATE_STREAM_1_START_CODE => {
                offset = super::parse_private_stream_1_pes_packet_sync(
                    &mut file,
                    file_size,
                    offset,
                    &spec,
                    start_code[3],
                )
                .unwrap()
                .packet_end;
            }
            0xC0..=0xDF => {
                let parsed =
                    parse_pes_packet_sync(&mut file, file_size, offset, &spec, start_code[3])
                        .unwrap();
                let builder =
                    builders
                        .entry(start_code[3])
                        .or_insert_with(|| ProgramStreamTrackBuilder {
                            stream_id: start_code[3],
                            kind: ProgramStreamTrackKind::Mp3,
                            lpcm_format: None,
                            segments: Vec::<SegmentedMuxSourceSegment>::new(),
                            total_size: 0,
                            sample_offsets: Vec::new(),
                            sample_pts: Vec::new(),
                            sample_dts: Vec::new(),
                        });
                append_file_range_segment(
                    &mut builder.segments,
                    &mut builder.total_size,
                    parsed.payload_offset,
                    parsed.payload_size,
                );
                offset = parsed.packet_end;
            }
            0xE0..=0xEF => {
                let parsed =
                    parse_pes_packet_sync(&mut file, file_size, offset, &spec, start_code[3])
                        .unwrap();
                let builder =
                    builders
                        .entry(start_code[3])
                        .or_insert_with(|| ProgramStreamTrackBuilder {
                            stream_id: start_code[3],
                            kind: ProgramStreamTrackKind::Video,
                            lpcm_format: None,
                            segments: Vec::<SegmentedMuxSourceSegment>::new(),
                            total_size: 0,
                            sample_offsets: Vec::new(),
                            sample_pts: Vec::new(),
                            sample_dts: Vec::new(),
                        });
                if let Some(presentation_time) = parsed.presentation_time {
                    builder.sample_offsets.push(builder.total_size);
                    builder.sample_pts.push(presentation_time);
                    builder
                        .sample_dts
                        .push(parsed.decode_time.unwrap_or(presentation_time));
                }
                append_file_range_segment(
                    &mut builder.segments,
                    &mut builder.total_size,
                    parsed.payload_offset,
                    parsed.payload_size,
                );
                offset = parsed.packet_end;
            }
            0xB9 => break,
            other => panic!("unexpected start code 0x{other:02X}"),
        }
    }
    let builder = builders.remove(&0xE0).unwrap();
    let _parsed =
        scan_mpeg2v_segmented_sync(&mut file, &builder.segments, builder.total_size, &spec)
            .unwrap();
    let tracks = scan_program_stream_sync(&path, &spec).unwrap();
    let video = tracks
        .into_iter()
        .find(|candidate| candidate.track.kind == MuxTrackKind::Video)
        .unwrap();
    let samples = video.track.samples;
    assert_eq!(video.track.timescale, PROGRAM_STREAM_MEDIA_TIMESCALE);
    assert_eq!(video.track.source_edit_media_time, Some(3003));
    assert_eq!(samples.len(), 29);
    assert_eq!(
        samples
            .iter()
            .filter(|sample| sample.is_sync_sample)
            .count(),
        3
    );
    assert_eq!(
        samples
            .iter()
            .map(|sample| sample.duration)
            .collect::<Vec<_>>(),
        {
            let mut durations = vec![3003; 28];
            durations.push(1001);
            durations
        }
    );
}
