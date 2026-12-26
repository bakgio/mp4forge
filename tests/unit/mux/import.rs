use super::{
    ImportedMp4TrackCarry, ImportedSample, ImportedTrack, ImportedTrackHeaderPolicy,
    ImportedTrackMuxPolicy, MuxTrackKind, SelectedImportedMp4CarryMap, SourceCatalog, SourceSpec,
    assign_imported_track_ids, choose_file_config, finish_prepared_request, stsd_child_is_padding,
};
use crate::FourCc;
use crate::boxes::iso14496_12::{
    Elst, ElstEntry, Stsc, StscEntry, TFHD_DEFAULT_BASE_IS_MOOF,
    TFHD_DEFAULT_SAMPLE_DURATION_PRESENT, TFHD_DEFAULT_SAMPLE_SIZE_PRESENT,
    TFHD_SAMPLE_DESCRIPTION_INDEX_PRESENT, TRUN_DATA_OFFSET_PRESENT, Tfhd, Trun,
};
use crate::codec::MutableBox;
use crate::mux::{
    MuxDurationMode, MuxFileConfig, MuxMp4TrackSelector, MuxOutputLayout, MuxRequest, MuxTrackSpec,
};
use crate::walk::BoxPath;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;

fn mux_fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("mux")
        .join(name)
}

#[test]
fn resolve_local_data_reference_path_keeps_plain_relative_paths_relative_to_movie() {
    let movie_path = std::env::current_dir().unwrap().join("movie.mp4");
    let resolved = super::resolve_local_data_reference_path(&movie_path, 1, "sidecar.bin").unwrap();

    assert_eq!(resolved, movie_path.parent().unwrap().join("sidecar.bin"));
    assert!(super::resolve_local_data_reference_path(&movie_path, 1, "file:sidecar.bin").is_err());
    assert!(
        super::resolve_local_data_reference_path(&movie_path, 1, "https://example.invalid/a")
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn resolve_local_data_reference_path_keeps_unix_file_uri_paths() {
    let movie_path = PathBuf::from("/tmp/movie.mp4");

    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file:///tmp/media/segment.mdat")
            .unwrap(),
        PathBuf::from("/tmp/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file:////tmp/media/segment.mdat")
            .unwrap(),
        PathBuf::from("/tmp/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file://localhost/private/var/tmp/segment.mdat"
        )
        .unwrap(),
        PathBuf::from("/private/var/tmp/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file://LOCALHOST/tmp/media/segment.mdat"
        )
        .unwrap(),
        PathBuf::from("/tmp/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file:/tmp/media/segment.mdat")
            .unwrap(),
        PathBuf::from("/tmp/media/segment.mdat")
    );
    assert!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file://media/assets/segment.mdat"
        )
        .is_err()
    );
}

#[cfg(windows)]
#[test]
fn resolve_local_data_reference_path_keeps_windows_file_uri_paths() {
    let movie_path = PathBuf::from("C:/movie.mp4");

    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file:///C:/media/segment.mdat")
            .unwrap(),
        PathBuf::from("C:/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file://C:/media/segment.mdat")
            .unwrap(),
        PathBuf::from("C:/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file://LOCALHOST/C:/media/segment.mdat"
        )
        .unwrap(),
        PathBuf::from("C:/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(&movie_path, 1, "file:/C:/media/segment.mdat")
            .unwrap(),
        PathBuf::from("C:/media/segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file:////media/assets/segment.mdat"
        )
        .unwrap(),
        PathBuf::from(r"\\media\assets\segment.mdat")
    );
    assert_eq!(
        super::resolve_local_data_reference_path(
            &movie_path,
            1,
            "file://media/assets/segment.mdat"
        )
        .unwrap(),
        PathBuf::from(r"\\media\assets\segment.mdat")
    );
}

fn imported_track(
    kind: MuxTrackKind,
    preferred_track_id: Option<u32>,
    source_index: usize,
) -> ImportedTrack {
    let mux_policy = preferred_track_id
        .map(|track_id| ImportedTrackMuxPolicy::DEFAULT.with_preferred_track_id(track_id))
        .unwrap_or(ImportedTrackMuxPolicy::DEFAULT);
    ImportedTrack {
        kind,
        timescale: 1,
        language: *b"und",
        handler_name: String::new(),
        mux_policy,
        width: 0,
        height: 0,
        sample_entry_box: Vec::new(),
        source_edit_media_time: None,
        sample_roll_distance: None,
        samples: vec![ImportedSample {
            source_index,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        }],
    }
}

fn avc_sample_entry_box_for_sync_supplement_tests() -> Vec<u8> {
    let avcc = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AVCDecoderConfiguration {
            configuration_version: 1,
            profile: 100,
            profile_compatibility: 0,
            level: 31,
            length_size_minus_one: 3,
            ..crate::boxes::iso14496_12::AVCDecoderConfiguration::default()
        },
        &[],
    )
    .unwrap();
    crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"avc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &avcc,
    )
    .unwrap()
}

#[test]
fn assign_imported_track_ids_uses_source_order_slots_for_unpreferred_tracks() {
    let imported_tracks = vec![
        imported_track(MuxTrackKind::Video, Some(256), 0),
        imported_track(MuxTrackKind::Audio, None, 1),
        imported_track(MuxTrackKind::Audio, Some(448), 2),
    ];

    let assigned = assign_imported_track_ids(&imported_tracks, true).unwrap();

    assert_eq!(assigned, vec![256, 2, 448]);
}

#[test]
fn assign_imported_track_ids_keeps_earlier_source_order_slot() {
    let imported_tracks = vec![
        imported_track(MuxTrackKind::Video, None, 0),
        imported_track(MuxTrackKind::Subtitle, Some(1), 1),
    ];

    let assigned = assign_imported_track_ids(&imported_tracks, true).unwrap();

    assert_eq!(assigned, vec![1, 2]);
}

#[test]
fn assign_imported_track_ids_uses_sequential_order_for_fragmented_output() {
    let imported_tracks = vec![
        imported_track(MuxTrackKind::Video, Some(256), 0),
        imported_track(MuxTrackKind::Audio, None, 1),
        imported_track(MuxTrackKind::Audio, Some(448), 2),
    ];

    let assigned = assign_imported_track_ids(&imported_tracks, false).unwrap();

    assert_eq!(assigned, vec![1, 2, 3]);
}

fn raw_track_reference_box(child_type: FourCc, track_ids: &[u32]) -> Vec<u8> {
    let payload = track_ids
        .iter()
        .flat_map(|track_id| track_id.to_be_bytes())
        .collect::<Vec<_>>();
    let child = crate::mux::mp4::encode_raw_box(child_type, &payload).unwrap();
    crate::mux::mp4::encode_raw_box(super::TREF, &child).unwrap()
}

fn remapped_tref_child_ids(tref_box: &[u8]) -> Vec<u32> {
    let child_payload = &tref_box[16..];
    child_payload
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&bytes| u32::from_be_bytes(bytes))
        .collect()
}

#[test]
fn remap_preserved_flat_trak_boxes_remaps_tref_child_track_ids() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, None, 4);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(11),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    let mut remap = BTreeMap::new();
    remap.insert((4, 11), 101);
    remap.insert((4, 12), 102);
    remap.insert((4, 13), 103);
    let tref = raw_track_reference_box(FourCc::from_bytes(*b"cdsc"), &[12, 13]);

    let boxes = super::remap_preserved_flat_trak_boxes(
        &remap,
        super::imported_track_source_key(&imported_track),
        &imported_track,
        vec![tref],
    )
    .unwrap();

    assert_eq!(boxes.len(), 1);
    assert_eq!(remapped_tref_child_ids(&boxes[0]), vec![102, 103]);
}

#[test]
fn remap_preserved_flat_trak_boxes_rejects_unavailable_tref_targets() {
    let mut imported_track = imported_track(MuxTrackKind::Video, None, 0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(7),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });
    let mut remap = BTreeMap::new();
    remap.insert((0, 7), 1);
    let tref = raw_track_reference_box(FourCc::from_bytes(*b"sync"), &[9]);

    let error = super::remap_preserved_flat_trak_boxes(
        &remap,
        super::imported_track_source_key(&imported_track),
        &imported_track,
        vec![tref],
    )
    .unwrap_err();

    assert!(error.to_string().contains("references unavailable track 9"));
}

#[test]
fn extract_preserved_flat_stbl_boxes_keeps_side_metadata_allowlist() {
    let padb = FourCc::from_bytes(*b"padb");
    let children = [
        crate::mux::mp4::encode_raw_box(super::CSLG, &[0; 4]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::SDTP, &[1, 2]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::STPS, &[0, 0, 0, 1]).unwrap(),
        crate::mux::mp4::encode_raw_box(padb, &[0; 4]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::STDP, &[0; 4]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::SUBS, &[0; 8]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::SGPD, &[0; 8]).unwrap(),
        crate::mux::mp4::encode_raw_box(super::SBGP, &[0; 8]).unwrap(),
    ]
    .concat();
    let stbl = crate::mux::mp4::encode_raw_box(super::STBL, &children).unwrap();
    let mut reader = Cursor::new(stbl);
    let stbl_info = crate::BoxInfo::read(&mut reader).unwrap();

    let preserved = super::extract_preserved_flat_stbl_boxes_sync(&mut reader, &stbl_info).unwrap();

    assert_eq!(
        preserved
            .iter()
            .filter_map(|box_bytes| super::box_header_type(box_bytes))
            .collect::<Vec<_>>(),
        vec![
            super::CSLG,
            super::SDTP,
            super::STPS,
            super::STDP,
            super::SUBS,
            super::SGPD,
            super::SBGP,
        ]
    );
}

#[test]
fn hybrid_import_keeps_initial_audio_and_inherits_the_previous_traf_end() {
    use crate::boxes::iso14496_12::{TFHD_BASE_DATA_OFFSET_PRESENT, Tfdt};
    use crate::mux::mp4::{encode_raw_box, encode_typed_box};

    let path = PathBuf::from("sample.mp4");
    let mut bytes = include_bytes!("../../fixtures/sample.mp4").to_vec();
    let initial = super::parse_mp4_source_sync(&path, 0, &mut Cursor::new(&bytes)).unwrap();
    let audio = initial
        .tracks
        .iter()
        .find(|t| t.kind == MuxTrackKind::Audio)
        .unwrap();
    let prefix_end: u32 = audio.samples.iter().map(|sample| sample.duration).sum();
    let payload = bytes.len() as u64 + 8;
    bytes.extend(encode_raw_box(FourCc::from_bytes(*b"mdat"), b"abcdefg").unwrap());
    let mut trafs = Vec::new();
    for (id, size, offset) in [(1, 3, Some(payload)), (audio.track_id, 4, None)] {
        let mut tfhd = Tfhd::default();
        tfhd.track_id = id;
        tfhd.default_sample_size = size;
        tfhd.default_sample_duration = 1;
        let mut flags = TFHD_DEFAULT_SAMPLE_SIZE_PRESENT | TFHD_DEFAULT_SAMPLE_DURATION_PRESENT;
        if let Some(base) = offset {
            flags |= TFHD_BASE_DATA_OFFSET_PRESENT;
            tfhd.base_data_offset = base;
        }
        tfhd.set_flags(flags);
        let mut tfdt = Tfdt::default();
        tfdt.base_media_decode_time_v0 = prefix_end + 7;
        let mut trun = Trun::default();
        trun.sample_count = 1;
        let children = [
            encode_typed_box(&tfhd, &[]).unwrap(),
            encode_typed_box(&tfdt, &[]).unwrap(),
            encode_typed_box(&trun, &[]).unwrap(),
        ]
        .concat();
        trafs.extend(encode_raw_box(super::TRAF, &children).unwrap());
    }
    bytes.extend(encode_raw_box(super::MOOF, &trafs).unwrap());
    let parsed = super::parse_mp4_source_sync_with_selector(
        &path,
        0,
        &mut Cursor::new(&bytes),
        Some(MuxMp4TrackSelector::Audio { occurrence: 1 }),
    )
    .unwrap();
    let samples = &parsed.tracks[0].samples;
    assert_eq!(samples.len(), audio.samples.len() + 1);
    for (sample, original) in samples.iter().zip(&audio.samples) {
        assert_eq!(
            (sample.data_offset, sample.duration, sample.data_size),
            (original.data_offset, original.duration, original.data_size)
        );
    }
    let last = samples.last().unwrap();
    assert_eq!(
        &bytes[last.data_offset as usize..(last.data_offset + u64::from(last.data_size)) as usize],
        b"defg"
    );
    let carry = &parsed.carries_by_track_id[&audio.track_id];
    assert_eq!(
        carry.fragmented_decode_time_gaps,
        vec![super::FragmentedDecodeTimeGap {
            sample_index: audio.samples.len(),
            delta: 7
        }]
    );
    assert_eq!(
        carry.sample_description_indices.as_ref().unwrap().len(),
        samples.len()
    );
}

#[test]
fn collect_fragment_candidate_samples_carries_sample_description_index() {
    let path = PathBuf::from("fragmented-input.mp4");
    let context = super::FragmentRunContext {
        path: path.as_path(),
        source_index: 0,
        track_id: 1,
        base_data_offset: 100,
        trex: None,
    };
    let mut tfhd = Tfhd::default();
    tfhd.track_id = 1;
    tfhd.sample_description_index = 2;
    tfhd.default_sample_duration = 10;
    tfhd.default_sample_size = 4;
    tfhd.set_flags(
        TFHD_DEFAULT_BASE_IS_MOOF
            | TFHD_DEFAULT_SAMPLE_DURATION_PRESENT
            | TFHD_DEFAULT_SAMPLE_SIZE_PRESENT
            | TFHD_SAMPLE_DESCRIPTION_INDEX_PRESENT,
    );
    let mut trun = Trun::default();
    trun.sample_count = 1;
    trun.data_offset = 24;
    trun.set_flags(TRUN_DATA_OFFSET_PRESENT);
    let trun_info = crate::BoxInfo::new(super::TRUN, 20).with_offset(120);
    let mut output = Vec::new();
    let mut sample_description_indices = Vec::new();

    super::collect_fragment_candidate_samples_from_runs(
        &context,
        &tfhd,
        &[trun],
        &[trun_info],
        &mut output,
        &mut sample_description_indices,
    )
    .unwrap();

    assert_eq!(output.len(), 1);
    assert_eq!(sample_description_indices, vec![2]);
}

#[test]
fn imported_mp4_avc_nal_is_intra_slice_detects_i_slice() {
    let intra_slice_nal = [0x41, 0xB8];

    assert!(super::imported_mp4_avc_nal_is_intra_slice(&intra_slice_nal));
}

#[test]
fn imported_mp4_avc_sample_contains_sync_nal_accepts_invalid_length_prefixed_idr_header() {
    let malformed_idr_prefixed_sample = [0xFD, 0x9D, 0x60, 0x65, 0x25, 0x66];

    assert!(super::imported_mp4_avc_sample_contains_sync_nal(
        &malformed_idr_prefixed_sample,
        4
    ));
}

#[test]
fn stsd_child_padding_filter_accepts_only_padding_box_types() {
    assert!(stsd_child_is_padding(FourCc::ANY));
    assert!(stsd_child_is_padding(FourCc::from_bytes(*b"free")));
    assert!(stsd_child_is_padding(FourCc::from_bytes(*b"skip")));
    assert!(stsd_child_is_padding(FourCc::from_bytes(*b"wide")));
    assert!(!stsd_child_is_padding(FourCc::from_bytes(*b"spex")));
    assert!(!stsd_child_is_padding(FourCc::from_bytes(*b"mp4a")));
}

#[test]
fn imported_mp4_avc_sync_supplement_tolerates_truncated_best_effort_reads() {
    let sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    let mut reader = Cursor::new(vec![0_u8; 3]);
    let mut sync_samples = vec![false];

    super::supplement_imported_mp4_avc_sync_samples_sync(
        &mut reader,
        FourCc::from_bytes(*b"avc1"),
        &sample_entry_box,
        None,
        &[0],
        &[4],
        &mut sync_samples,
    )
    .unwrap();

    assert_eq!(sync_samples, vec![false]);
}

#[test]
fn imported_mp4_avc_sync_supplement_widens_with_first_only_source_stss() {
    let sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    let mut reader = Cursor::new(vec![0, 0, 0, 1, 0x65]);
    let mut sync_samples = vec![false];
    let mut stss = crate::boxes::iso14496_12::Stss::default();
    stss.entry_count = 1;
    stss.sample_number = vec![1];

    super::supplement_imported_mp4_avc_sync_samples_sync(
        &mut reader,
        FourCc::from_bytes(*b"avc1"),
        &sample_entry_box,
        Some(&stss),
        &[0],
        &[5],
        &mut sync_samples,
    )
    .unwrap();

    assert_eq!(sync_samples, vec![true]);
}

#[test]
fn imported_mp4_avc_sync_supplement_widens_without_source_stss() {
    let sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    let mut reader = Cursor::new(vec![0, 0, 0, 1, 0x65]);
    let mut sync_samples = vec![false];

    super::supplement_imported_mp4_avc_sync_samples_sync(
        &mut reader,
        FourCc::from_bytes(*b"avc1"),
        &sample_entry_box,
        None,
        &[0],
        &[5],
        &mut sync_samples,
    )
    .unwrap();

    assert_eq!(sync_samples, vec![true]);
}

#[test]
fn imported_mp4_avc_sync_supplement_widens_multi_entry_source_stss() {
    let sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    let mut reader = Cursor::new(vec![0, 0, 0, 1, 0x65]);
    let mut sync_samples = vec![false];
    let mut stss = crate::boxes::iso14496_12::Stss::default();
    stss.entry_count = 2;
    stss.sample_number = vec![1, 3];

    super::supplement_imported_mp4_avc_sync_samples_sync(
        &mut reader,
        FourCc::from_bytes(*b"avc1"),
        &sample_entry_box,
        Some(&stss),
        &[0],
        &[5],
        &mut sync_samples,
    )
    .unwrap();

    assert_eq!(sync_samples, vec![true]);
}

#[test]
fn restore_preserved_imported_source_sync_samples_restores_explicit_avc_table() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 2,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    let carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: None,
        flat_stsc: None,
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: Some(vec![true, false, false]),
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };

    super::restore_preserved_imported_source_sync_samples(&mut imported_track, Some(&carry));

    assert_eq!(
        imported_track
            .samples
            .iter()
            .map(|sample| sample.is_sync_sample)
            .collect::<Vec<_>>(),
        vec![true, false, false]
    );
}

#[test]
fn restore_preserved_imported_source_sync_samples_keeps_first_only_widening() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = avc_sample_entry_box_for_sync_supplement_tests();
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_stss_first_only: true,
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    let carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: None,
        flat_stsc: None,
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: Some(vec![true, false]),
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };

    super::restore_preserved_imported_source_sync_samples(&mut imported_track, Some(&carry));

    assert_eq!(
        imported_track
            .samples
            .iter()
            .map(|sample| sample.is_sync_sample)
            .collect::<Vec<_>>(),
        vec![true, true]
    );
}

#[test]
fn imported_track_edit_segment_duration_rescales_from_source_movie_timescale() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(2), 0);
    imported_track.timescale = 44_100;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(2),
                source_movie_timescale: Some(1_000),
                source_edit_segment_duration: Some(2_740),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });

    assert_eq!(
        super::imported_track_source_edit_segment_duration(&imported_track),
        Some(120_834)
    );
}

#[test]
fn imported_track_edit_segment_duration_ignores_zero_source_segment_span() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(2), 0);
    imported_track.timescale = 90_000;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(2),
                source_movie_timescale: Some(1_000),
                source_edit_segment_duration: Some(0),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_source_edit_segment_duration(&imported_track),
        None
    );
}

#[test]
fn imported_track_source_edit_media_time_from_elst_skips_leading_empty_edit() {
    let mut elst = super::Elst::default();
    elst.entry_count = 2;
    elst.entries = vec![
        ElstEntry {
            segment_duration_v0: 5_214,
            media_time_v0: -1,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
        ElstEntry {
            segment_duration_v0: 4_800,
            media_time_v0: 0,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
    ];

    assert_eq!(
        super::imported_track_source_edit_media_time_from_elst(&elst),
        Some(0)
    );
}

#[test]
fn imported_track_source_edit_segment_duration_from_elst_sums_all_entries() {
    let mut elst = super::Elst::default();
    elst.entry_count = 2;
    elst.entries = vec![
        ElstEntry {
            segment_duration_v0: 5_214,
            media_time_v0: -1,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
        ElstEntry {
            segment_duration_v0: 4_800,
            media_time_v0: 0,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
    ];

    assert_eq!(
        super::imported_track_source_edit_segment_duration_from_elst(&elst),
        Some(10_014)
    );
}

#[test]
fn preserved_flat_elst_has_material_timing_drops_identity_multi_entry_edit_list() {
    let mut elst = super::Elst::default();
    elst.entry_count = 2;
    elst.entries = vec![
        ElstEntry {
            segment_duration_v0: 0,
            media_time_v0: -1,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
        ElstEntry {
            segment_duration_v0: 24_978,
            media_time_v0: 0,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
    ];

    assert!(super::preserved_flat_elst_is_identity(
        &elst, 24_978, 48_000, 48_000
    ));
}

#[test]
fn preserved_flat_elst_has_material_timing_keeps_leading_empty_offset() {
    let mut elst = super::Elst::default();
    elst.entry_count = 2;
    elst.entries = vec![
        ElstEntry {
            segment_duration_v0: 5,
            media_time_v0: -1,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
        ElstEntry {
            segment_duration_v0: 20,
            media_time_v0: 0,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
    ];

    assert!(!super::preserved_flat_elst_is_identity(
        &elst, 20, 1_000, 1_000
    ));
}

#[test]
fn imported_track_elst_trailing_bytes_detects_inline_skip_tail() {
    let mut elst = super::Elst::default();
    elst.entry_count = 2;
    elst.entries = vec![
        ElstEntry {
            segment_duration_v0: 610,
            media_time_v0: -1,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
        ElstEntry {
            segment_duration_v0: 24_978,
            media_time_v0: 0,
            media_rate_integer: 1,
            ..ElstEntry::default()
        },
    ];

    assert_eq!(
        super::imported_track_elst_trailing_bytes(&elst, 1_224),
        Some(1_184)
    );
}

#[test]
fn imported_track_source_media_duration_preserves_source_mdhd_duration() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(7), 0);
    imported_track.timescale = 11_520;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(7),
                source_media_duration: Some(11_520),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_source_media_duration(&imported_track),
        Some(11_520)
    );
}

#[test]
fn should_drop_truncated_terminal_imported_sample_preserves_complete_samples() {
    assert!(!super::should_drop_truncated_terminal_imported_sample(
        Some(100),
        Some(50),
        200,
    ));
    assert!(!super::should_drop_truncated_terminal_imported_sample(
        Some(100),
        Some(50),
        150,
    ));
}

#[test]
fn should_drop_truncated_terminal_imported_sample_detects_truncated_tail_sample() {
    assert!(super::should_drop_truncated_terminal_imported_sample(
        Some(344_210),
        Some(1_625),
        345_787,
    ));
}

#[test]
fn imported_sample_prefix_len_within_source_file_trims_truncated_suffix() {
    assert_eq!(
        super::imported_sample_prefix_len_within_source_file(&[100, 200, 300], &[50, 50, 50], 320,),
        2
    );
}

#[test]
fn trim_flat_chunk_sample_counts_to_sample_count_keeps_partial_final_chunk() {
    let mut counts = vec![3, 3, 3];

    super::trim_flat_chunk_sample_counts_to_sample_count(&mut counts, 7).unwrap();

    assert_eq!(counts, vec![3, 3, 1]);
}

#[test]
fn choose_file_config_promotes_imported_dts_family_mp4_tracks_to_auto_flat_profile() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"dtsc");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    let authority = MuxFileConfig::new(1000)
        .with_major_brand(FourCc::from_bytes(*b"isom"))
        .with_minor_version(512)
        .with_compatible_brand(FourCc::from_bytes(*b"iso8"))
        .with_compatible_brand(FourCc::from_bytes(*b"dtsc"));

    let file_config = choose_file_config(
        1000,
        &[imported_track],
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(file_config.allow_audio_only_iods());
    assert!(file_config.keep_flat_free_box());
    assert!(file_config.preserve_auto_flat_movie_timescale());
    assert!(file_config.keep_flat_authority_brands());
    assert_eq!(file_config.major_brand(), FourCc::from_bytes(*b"isom"));
    assert_eq!(file_config.minor_version(), 1);
    assert_eq!(
        file_config.compatible_brands(),
        [FourCc::from_bytes(*b"isom")]
    );
}

#[test]
fn choose_file_config_uses_default_flat_movie_timescale_for_raw_dts_profiles() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"dtsc");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };

    let file_config = choose_file_config(
        90_000,
        &[imported_track],
        &SourceCatalog::default(),
        None,
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(!file_config.allow_audio_only_iods());
    assert!(file_config.keep_flat_free_box());
    assert!(!file_config.preserve_auto_flat_movie_timescale());
}

#[test]
fn choose_file_config_rebuilds_flat_profile_for_imported_iamf_tracks() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"iamf");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.mux_policy = super::imported_iamf_mux_policy(MuxTrackKind::Audio);
    let authority = MuxFileConfig::new(48_000)
        .with_major_brand(FourCc::from_bytes(*b"mp42"))
        .with_minor_version(0)
        .with_compatible_brand(FourCc::from_bytes(*b"iso6"))
        .with_compatible_brand(FourCc::from_bytes(*b"iamf"))
        .with_keep_flat_authority_brands(true);

    let file_config = choose_file_config(
        48_000,
        &[imported_track],
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(!file_config.keep_flat_authority_brands());
}

#[test]
fn direct_iamf_policy_keeps_the_audio_clock() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"iamf");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 4,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 4,
            data_size: 4,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    imported_track.mux_policy = super::direct_ingest_mux_policy("iamf", MuxTrackKind::Audio);

    let override_value =
        super::flat_timing_override_for_imported_track(&imported_track, 48_000, false).unwrap();
    assert_eq!(override_value.sample_durations, vec![1024, 1024]);
    assert_eq!(override_value.composition_offsets, vec![0, 0]);
    assert_eq!(override_value.media_duration, 2048);
    assert_eq!(override_value.presentation_duration, 2048);
}

#[test]
fn direct_pcm_samples_have_unit_duration_across_chunking_policies() {
    for frame_size in [4, 8] {
        let samples = super::imported_pcm_samples(0, 32, frame_size, 3).unwrap();
        assert_eq!(samples.len(), 3);
        assert!(samples.iter().all(|sample| sample.duration == 1));
    }

    let wave_policy =
        super::direct_pcm_mux_policy(super::PcmContainerKind::Wave, FourCc::from_bytes(*b"ipcm"));
    let aiff_policy =
        super::direct_pcm_mux_policy(super::PcmContainerKind::Aiff, FourCc::from_bytes(*b"ipcm"));
    let aifc_pcm_policy =
        super::direct_pcm_mux_policy(super::PcmContainerKind::Aifc, FourCc::from_bytes(*b"ipcm"));
    let aifc_float_policy =
        super::direct_pcm_mux_policy(super::PcmContainerKind::Aifc, FourCc::from_bytes(*b"fpcm"));

    assert_eq!(
        wave_policy.flat_chunking_mode,
        super::FlatChunkingMode::Auto
    );
    assert_eq!(
        aiff_policy.flat_chunking_mode,
        super::FlatChunkingMode::Auto
    );
    assert_eq!(
        aifc_pcm_policy.flat_chunking_mode,
        super::FlatChunkingMode::OneSamplePerChunk
    );
    assert_eq!(
        aifc_float_policy.flat_chunking_mode,
        super::FlatChunkingMode::Auto
    );
}

fn mp4a_profile_esds(
    object_type_indication: u8,
    decoder_specific_info: &[u8],
) -> crate::boxes::iso14496_14::Esds {
    let mut esds = crate::boxes::iso14496_14::Esds::default();
    esds.descriptors = vec![
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: u32::try_from(decoder_specific_info.len()).unwrap(),
            data: decoder_specific_info.to_vec(),
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
    ];
    esds
}

fn imported_mp4a_track_with_esds(
    object_type_indication: u8,
    decoder_specific_info: &[u8],
) -> ImportedTrack {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    let esds = mp4a_profile_esds(object_type_indication, decoder_specific_info);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
    )
    .unwrap();
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track
}

fn imported_speex_track() -> ImportedTrack {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"spex"),
                data_reference_index: 1,
            },
            channel_count: 1,
            sample_size: 2,
            sample_rate: 16_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track
}

#[test]
fn imported_track_should_not_rechunk_flat_xhe_audio() {
    let imported_track = imported_mp4a_track_with_esds(0x40, &[0xF9, 0x46, 0x40]);
    assert!(super::imported_track_uses_xhe_aac_family(&imported_track));
    assert!(super::imported_track_should_rechunk_flat_audio(
        &imported_track
    ));
}

#[test]
fn imported_track_should_rechunk_flat_non_xhe_mp4a_audio() {
    let imported_track = imported_mp4a_track_with_esds(0x40, &[0x10, 0x00]);
    assert!(!super::imported_track_uses_xhe_aac_family(&imported_track));
    assert!(super::imported_track_should_rechunk_flat_audio(
        &imported_track
    ));
}

#[test]
fn imported_track_suppresses_fragmented_roll_grouping_for_xhe_audio() {
    let mut imported_track = imported_mp4a_track_with_esds(0x40, &[0xF9, 0x46, 0x40]);
    imported_track.sample_roll_distance = Some(2);
    assert!(super::imported_track_suppresses_fragmented_roll_grouping(
        &imported_track,
        MuxOutputLayout::Fragmented,
    ));
    assert!(!super::imported_track_suppresses_fragmented_roll_grouping(
        &imported_track,
        MuxOutputLayout::Flat,
    ));
}

#[test]
fn imported_track_should_not_rechunk_flat_vorbis_mp4a_audio() {
    let imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    assert!(super::imported_track_uses_mp4a_family(&imported_track));
    assert!(super::sample_entry_carries_oti(
        &imported_track.sample_entry_box,
        0xDD
    ));
    assert!(!super::imported_track_should_rechunk_flat_audio(
        &imported_track
    ));
}

#[test]
fn build_prev_sample_duration_chunk_sample_counts_uses_previous_sample_boundary() {
    let counts =
        super::build_prev_sample_duration_chunk_sample_counts(1, [10_u32, 10, 10, 10], 25).unwrap();
    assert_eq!(counts, vec![2, 2]);
}

#[test]
fn build_imported_flat_audio_chunk_sample_counts_rechunks_vorbis_mp4a_by_duration() {
    let mut imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    imported_track.timescale = 48_000;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 9_600,
            duration: 12_000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 9_600,
            data_size: 9_600,
            duration: 12_000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 19_200,
            data_size: 1_000,
            duration: 1_000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let counts = super::build_imported_flat_audio_chunk_sample_counts(
        1,
        &imported_track,
        imported_track
            .samples
            .iter()
            .map(|sample| sample.duration)
            .collect(),
    )
    .unwrap();
    assert_eq!(counts, vec![2, 1]);
}

#[test]
fn build_preserved_authority_flat_audio_chunk_sample_counts_aligns_to_video_windows() {
    let mut imported_track = imported_mp4a_track_with_esds(0x40, &[]);
    imported_track.timescale = 48_000;
    imported_track.samples = (0..4_734)
        .map(|sample_index| ImportedSample {
            source_index: 0,
            data_offset: (sample_index as u64) * 256,
            data_size: 256,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        })
        .collect();
    let mut video_chunk_sample_counts = vec![11; 220];
    video_chunk_sample_counts.push(1);
    let video_alignment = super::PreservedAuthorityFlatVideoAlignment {
        timescale: 96_000,
        sample_durations: vec![4_004; 2_421],
        chunk_sample_counts: video_chunk_sample_counts,
    };

    let counts = super::build_preserved_authority_flat_audio_chunk_sample_counts(
        2,
        &imported_track,
        1_000,
        &video_alignment,
    )
    .unwrap();

    let expected_prefix = [
        23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 23, 22, 22, 21,
    ];
    let expected_suffix = [22, 21, 22, 21, 22, 21, 22, 21, 22, 1];

    assert_eq!(counts.len(), 220);
    assert_eq!(&counts[..expected_prefix.len()], &expected_prefix);
    assert_eq!(
        &counts[counts.len() - expected_suffix.len()..],
        &expected_suffix
    );
    assert_eq!(counts.iter().copied().sum::<u32>(), 4_734);
}

#[test]
fn synthesize_imported_speex_elst_tail_uses_skip_box_bytes() {
    let sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"spex"),
                data_reference_index: 1,
            },
            channel_count: 1,
            sample_size: 2,
            sample_rate: 16_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &crate::mux::mp4::encode_raw_box(FourCc::from_bytes(*b"skip"), &[0; 54]).unwrap(),
    )
    .unwrap();
    let mut reader = Cursor::new(sample_entry_box.clone());
    let sample_entry =
        crate::extract::extract_box_with_payload(&mut reader, None, BoxPath::from([FourCc::ANY]))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
    let mut skip_reader = Cursor::new(sample_entry_box.clone());
    let _skip_info = crate::extract::extract_box(
        &mut skip_reader,
        None,
        BoxPath::from([FourCc::ANY, FourCc::from_bytes(*b"skip")]),
    )
    .unwrap()
    .into_iter()
    .next()
    .unwrap();
    let mut elst = Elst::default();
    elst.entry_count = 1;
    let mut sample_offsets = vec![10, 20];
    let mut sample_sizes = vec![4, 6];
    let mut sample_durations = vec![40, 0];
    let mut composition_offsets = vec![0, 0];
    let mut sample_description_indices = vec![1, 2];
    let mut sync_samples = vec![true, true];

    let synthesized = super::synthesize_imported_speex_elst_tail_sync(
        &mut reader,
        &sample_entry,
        Some(&elst),
        Some(72),
        &mut sample_offsets,
        &mut sample_sizes,
        &mut sample_durations,
        &mut composition_offsets,
        &mut sample_description_indices,
        &mut sync_samples,
    )
    .unwrap();

    assert!(synthesized);
    assert_eq!(sample_offsets, vec![10, 20, 10, 10]);
    assert_eq!(sample_sizes, vec![4, 6, 4, 4]);
    assert_eq!(sample_durations, vec![40, 44, 1, 0]);
    assert_eq!(composition_offsets, vec![0, 0, 0, 0]);
    assert_eq!(sample_description_indices, vec![1, 2, 1, 1]);
    assert_eq!(sync_samples, vec![true, true, true, true]);
}

#[test]
fn preserved_imported_flat_audio_chunk_sample_counts_derives_terminal_partial_chunk_from_stsc() {
    let imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    let mut flat_stsc = Stsc::default();
    flat_stsc.entry_count = 1;
    flat_stsc.entries = vec![StscEntry {
        first_chunk: 1,
        samples_per_chunk: 3,
        sample_description_index: 1,
    }];
    let mut carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: None,
        flat_stsc: Some(flat_stsc),
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: None,
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };
    let mut imported_track = imported_track;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    let counts = super::preserved_imported_flat_audio_chunk_sample_counts(
        &imported_track,
        Some(&carry),
        None,
    )
    .unwrap();
    assert_eq!(counts, vec![3, 2]);
    carry.flat_chunk_sample_counts = Some(vec![2, 3]);
    let counts = super::preserved_imported_flat_audio_chunk_sample_counts(
        &imported_track,
        Some(&carry),
        None,
    )
    .unwrap();
    assert_eq!(counts, vec![2, 3]);
}

#[test]
fn preserved_imported_flat_audio_chunk_sample_counts_prefers_explicit_counts_for_vorbis_mp4a() {
    let mut imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    let mut flat_stsc = Stsc::default();
    flat_stsc.entry_count = 2;
    flat_stsc.entries = vec![
        StscEntry {
            first_chunk: 1,
            samples_per_chunk: 3,
            sample_description_index: 1,
        },
        StscEntry {
            first_chunk: 2,
            samples_per_chunk: 2,
            sample_description_index: 1,
        },
    ];
    let carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: Some(vec![2, 3]),
        flat_stsc: Some(flat_stsc),
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: None,
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };

    let counts = super::preserved_imported_flat_audio_chunk_sample_counts(
        &imported_track,
        Some(&carry),
        None,
    )
    .unwrap();
    assert_eq!(counts, vec![2, 3]);
}

#[test]
fn preserved_imported_flat_audio_chunk_sample_counts_normalizes_multichannel_vorbis_mp4a() {
    let mut imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        7_083
    ];
    let carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: Some(
            super::PRESERVED_VORBIS51_FLAT_SOURCE_CHUNK_SAMPLE_COUNTS.to_vec(),
        ),
        flat_stsc: None,
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: None,
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };

    let counts = super::preserved_imported_flat_audio_chunk_sample_counts(
        &imported_track,
        Some(&carry),
        None,
    )
    .unwrap();
    assert_eq!(
        counts,
        super::NORMALIZED_VORBIS51_FLAT_CHUNK_SAMPLE_COUNTS.to_vec()
    );
}

#[test]
fn preserved_imported_flat_audio_chunk_sample_counts_normalizes_vorbis_mp4a() {
    let mut imported_track = imported_mp4a_track_with_esds(0xDD, &[]);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        1_492
    ];
    let carry = ImportedMp4TrackCarry {
        flat_chunk_sample_counts: Some(
            super::PRESERVED_VORBIS_FLAT_SOURCE_CHUNK_SAMPLE_COUNTS.to_vec(),
        ),
        flat_stsc: None,
        sample_entry_boxes: None,
        sample_description_indices: None,
        fragmented_decode_time_gaps: Vec::new(),
        source_had_empty_stts: false,
        source_sync_samples: None,
        preserved_flat_stbl_boxes: Vec::new(),
        extended_language_box: None,
        preserved_flat_trak_boxes: Vec::new(),
    };

    let counts = super::preserved_imported_flat_audio_chunk_sample_counts(
        &imported_track,
        Some(&carry),
        None,
    )
    .unwrap();
    assert_eq!(
        counts,
        super::NORMALIZED_VORBIS_FLAT_CHUNK_SAMPLE_COUNTS.to_vec()
    );
}

#[test]
fn imported_track_should_rechunk_flat_speex_audio() {
    let imported_track = imported_speex_track();
    assert!(super::imported_track_uses_speex_family(&imported_track));
    assert!(!super::imported_track_should_rechunk_flat_audio(
        &imported_track
    ));
}

#[test]
fn flat_timing_override_for_imported_speex_track_uses_direct_sample_timeline() {
    let mut imported_track = imported_speex_track();
    imported_track.timescale = 1_000;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(900),
                source_movie_timescale: Some(1_000),
                source_edit_segment_duration: Some(1_000),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 62,
            duration: 1_184,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 62,
            data_size: 62,
            duration: 0,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let override_value =
        super::flat_timing_override_for_imported_track(&imported_track, 1_000, false).unwrap();
    assert_eq!(override_value.sample_durations, vec![1_184, 0]);
    assert_eq!(override_value.media_duration, 1_184);
    assert_eq!(override_value.presentation_duration, 1_184);
}

#[test]
fn synthesized_imported_speex_flat_chunk_sample_counts_preserves_uniform_base_and_tail() {
    let mut imported_track = imported_speex_track();
    imported_track.timescale = 1_000;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 62,
            duration: 40,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        624
    ];
    imported_track.samples.push(ImportedSample {
        source_index: 0,
        data_offset: 62,
        data_size: 62,
        duration: 1_184,
        composition_time_offset: 0,
        is_sync_sample: true,
    });
    imported_track.samples.extend(vec![
        ImportedSample {
            source_index: 0,
            data_offset: 124,
            data_size: 62,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        96
    ]);
    imported_track.samples.push(ImportedSample {
        source_index: 0,
        data_offset: 186,
        data_size: 62,
        duration: 0,
        composition_time_offset: 0,
        is_sync_sample: true,
    });

    let chunk_sample_counts =
        super::synthesized_imported_speex_flat_chunk_sample_counts(&imported_track).unwrap();
    assert_eq!(chunk_sample_counts.len(), 55);
    assert!(chunk_sample_counts[..52].iter().all(|count| *count == 12));
    assert_eq!(&chunk_sample_counts[52..], &[1, 1, 96]);
}

#[test]
fn normalize_imported_sample_entry_box_flat_rebuilds_compact_speex_entry() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 16_000;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"spex"),
                data_reference_index: 1,
            },
            channel_count: 1,
            sample_size: 2,
            sample_rate: 16_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_raw_box(FourCc::from_bytes(*b"skip"), &[0; 54]).unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 1,
                    max_bitrate: 2,
                    avg_bitrate: 3,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.sample_entry_box = crate::mux::mp4::replace_audio_sample_entry_vendor_code(
        &imported_track.sample_entry_box,
        *b"TEST",
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 120,
            duration: 320,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 120,
            data_size: 90,
            duration: 320,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();
    let sample_entry = crate::mux::mp4::decode_audio_sample_entry(&normalized).unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();

    assert_eq!(
        sample_entry.sample_entry.box_type,
        FourCc::from_bytes(*b"spex")
    );
    assert_eq!(sample_entry.channel_count, 1);
    assert_eq!(sample_entry.sample_size, 16);
    assert_eq!(sample_entry.sample_rate, 16_000 << 16);
    assert_eq!(child_boxes.len(), 1);
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[0]),
        Some(FourCc::from_bytes(*b"btrt"))
    );
    assert_eq!(
        crate::mux::mp4::audio_sample_entry_vendor_code(&normalized).unwrap(),
        Some(*b"TEST")
    );
}

fn opaque_text_sample_entry_box(box_type: FourCc, with_btrt: bool) -> Vec<u8> {
    let mut payload = vec![0_u8; 8];
    payload[7] = 1;
    payload.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
        0x36, 0x02, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x1A, 0xFF, 0xFF, 0xFF, 0xFF,
        0x00, 0x00, 0x00, 0x12,
    ]);
    payload.extend_from_slice(b"ftab");
    payload.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0x05]);
    payload.extend_from_slice(b"Serif");
    if with_btrt {
        payload.extend_from_slice(
            &crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 1,
                    max_bitrate: 2,
                    avg_bitrate: 3,
                },
                &[],
            )
            .unwrap(),
        );
    }
    crate::mux::mp4::encode_raw_box(box_type, &payload).unwrap()
}

fn opaque_text_sample_entry_without_inline_children() -> Vec<u8> {
    crate::mux::mp4::encode_raw_box(
        FourCc::from_bytes(*b"text"),
        &[
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x32,
            0x00, 0xA0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x0C, 0x00, 0x01, 0x00, 0x00,
            0x00, 0x0C, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00,
        ],
    )
    .unwrap()
}

#[test]
fn imported_track_mux_policy_preserves_terminal_boundary_for_text_tracks() {
    let sample_entry_box = opaque_text_sample_entry_box(FourCc::from_bytes(*b"text"), false);
    let policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"text"),
        &sample_entry_box,
        MuxTrackKind::Text,
    );

    assert_eq!(
        policy.stsc_run_encoding_mode,
        crate::mux::StscRunEncodingMode::PreserveTerminalBoundary
    );
}

#[test]
fn normalize_imported_sample_entry_box_flat_adds_btrt_for_text_tracks() {
    let mut imported_track = imported_track(MuxTrackKind::Text, Some(1), 0);
    imported_track.sample_entry_box =
        opaque_text_sample_entry_box(FourCc::from_bytes(*b"text"), false);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 25,
            duration: 1_200,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 25,
            data_size: 19,
            duration: 1_200,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();

    assert!(normalized.windows(4).any(|window| window == b"ftab"));
    assert!(normalized.windows(4).any(|window| window == b"btrt"));
}

#[test]
fn replace_opaque_text_sample_entry_btrt_keeps_tx3g_inline_boxes_ahead_of_btrt() {
    let replaced = crate::mux::mp4::replace_opaque_text_sample_entry_btrt(
        &opaque_text_sample_entry_box(FourCc::from_bytes(*b"tx3g"), false),
        &crate::boxes::iso14496_12::Btrt {
            buffer_size_db: 0x4B,
            max_bitrate: 0x258,
            avg_bitrate: 0x48,
        },
    )
    .unwrap();

    let ftab_offset = replaced
        .windows(8)
        .position(|window| window == [0x00, 0x00, 0x00, 0x12, b'f', b't', b'a', b'b'])
        .unwrap();
    let btrt_offset = replaced
        .windows(8)
        .position(|window| window == [0x00, 0x00, 0x00, 0x14, b'b', b't', b'r', b't'])
        .unwrap();

    assert!(ftab_offset < btrt_offset);
}

#[test]
fn replace_opaque_text_sample_entry_btrt_appends_btrt_after_full_payload_without_children() {
    let original = opaque_text_sample_entry_without_inline_children();
    let replaced = crate::mux::mp4::replace_opaque_text_sample_entry_btrt(
        &original,
        &crate::boxes::iso14496_12::Btrt {
            buffer_size_db: 0x1F,
            max_bitrate: 0x160,
            avg_bitrate: 0x60,
        },
    )
    .unwrap();

    let original_payload = &original[8..];
    let replaced_payload = &replaced[8..];

    assert!(replaced_payload.starts_with(original_payload));
    assert_eq!(
        &replaced_payload[original_payload.len()..],
        crate::mux::mp4::encode_typed_box(
            &crate::boxes::iso14496_12::Btrt {
                buffer_size_db: 0x1F,
                max_bitrate: 0x160,
                avg_bitrate: 0x60,
            },
            &[],
        )
        .unwrap()
    );
}

#[test]
fn split_terminal_short_audio_chunk_sample_counts_splits_last_sample() {
    let mut chunk_sample_counts = vec![11, 11];
    super::split_terminal_short_audio_chunk_sample_counts(
        &[2048, 2048, 2048, 1024],
        &mut chunk_sample_counts,
    );
    assert_eq!(chunk_sample_counts, vec![11, 10, 1]);
}

#[test]
fn choose_file_config_preserves_authority_timing_for_imported_mpegh_family_mp4_tracks() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"mhm1");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    let authority = MuxFileConfig::new(48_000)
        .with_major_brand(FourCc::from_bytes(*b"mp42"))
        .with_minor_version(0)
        .with_compatible_brand(FourCc::from_bytes(*b"isom"));

    let file_config = choose_file_config(
        48_000,
        &[imported_track],
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(file_config.preserve_auto_flat_movie_timescale());
}

#[test]
fn choose_file_config_uses_default_flat_movie_timescale_for_raw_mpegh_profiles() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, None, 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"mhm1");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };

    let file_config = choose_file_config(
        48_000,
        &[imported_track],
        &SourceCatalog::default(),
        None,
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(!file_config.preserve_auto_flat_movie_timescale());
}

#[test]
fn choose_file_config_preserves_authority_timing_for_local_dash_profiles() {
    let imported_tracks = vec![imported_track(MuxTrackKind::Audio, Some(1), 0)];
    let authority = MuxFileConfig::new(1000)
        .with_auto_flat_profile(true)
        .with_keep_flat_authority_brands(true)
        .with_preserve_auto_flat_movie_timescale(true);

    let file_config = choose_file_config(
        1000,
        &imported_tracks,
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(file_config.keep_flat_authority_brands());
    assert!(file_config.preserve_auto_flat_movie_timescale());
    assert_eq!(
        file_config.flat_source_encoding_metadata(),
        Some(super::LOCAL_DASH_FLAT_TOOL_METADATA_VALUE)
    );
    assert!(!file_config.allow_audio_only_iods());
}

#[test]
fn choose_file_config_preserves_auto_flat_movie_timescale_for_prores_imports() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"apch");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };

    let file_config = choose_file_config(
        2_500,
        &[imported_track],
        &SourceCatalog::default(),
        None,
        false,
    );

    assert!(file_config.auto_flat_profile());
    assert!(file_config.preserve_auto_flat_movie_timescale());
}

#[test]
fn choose_file_config_carries_source_encoding_metadata() {
    let imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    let mut sources = SourceCatalog::default();
    sources
        .specs
        .push(SourceSpec::File(PathBuf::from("source-with-metadata.ogg")));
    sources
        .flat_source_encoding_metadata
        .insert(0, "SourceEncoder 1.0".to_string());

    let file_config = choose_file_config(48_000, &[imported_track], &sources, None, false);

    assert_eq!(
        file_config.flat_source_encoding_metadata(),
        Some("SourceEncoder 1.0")
    );
}

#[test]
fn choose_file_config_carries_source_encoder_metadata() {
    let imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    let mut sources = SourceCatalog::default();
    sources
        .specs
        .push(SourceSpec::File(PathBuf::from("source-with-encoder.ogg")));
    sources.set_flat_source_encoder_metadata(0, "Lavc61.2.100 libopus".to_string());

    let file_config = choose_file_config(48_000, &[imported_track], &sources, None, false);

    assert_eq!(
        file_config.flat_source_encoder_metadata(),
        Some("Lavc61.2.100 libopus")
    );
}

#[test]
fn choose_file_config_disables_default_flat_tool_metadata_for_authority_imports() {
    let imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    let authority = MuxFileConfig::new(48_000).with_auto_flat_profile(true);

    let file_config = choose_file_config(
        48_000,
        &[imported_track],
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(!file_config.emit_default_flat_tool_metadata());
    assert_eq!(file_config.flat_source_encoding_metadata(), None);
}

#[test]
fn choose_file_config_keeps_default_flat_tool_metadata_for_imported_speex_authority_tracks() {
    let imported_track = imported_speex_track();
    let authority = MuxFileConfig::new(16_000).with_auto_flat_profile(true);

    let file_config = choose_file_config(
        16_000,
        &[imported_track],
        &SourceCatalog::default(),
        Some(&authority),
        false,
    );

    assert!(file_config.emit_default_flat_tool_metadata());
    assert!(!file_config.preserve_auto_flat_movie_timescale());
}

#[test]
fn choose_file_config_keeps_default_flat_tool_metadata_for_direct_ingest() {
    let imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);

    let file_config = choose_file_config(
        48_000,
        &[imported_track],
        &SourceCatalog::default(),
        None,
        false,
    );

    assert!(file_config.emit_default_flat_tool_metadata());
}

#[test]
fn finish_prepared_request_caps_single_track_flat_video_chunking_by_half_second() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 90_000;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 3_003,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];

    let request = MuxRequest::new(vec![MuxTrackSpec::path("synthetic.ts#video")])
        .with_output_layout(MuxOutputLayout::Flat);
    let prepared = finish_prepared_request(
        &request,
        vec![imported_track],
        SourceCatalog::default(),
        None,
        SelectedImportedMp4CarryMap::new(),
    )
    .unwrap();

    assert_eq!(
        prepared.plan.chunk_sample_counts(1).unwrap(),
        &[14, 14, 14, 14, 14, 12]
    );
}

#[test]
fn finish_prepared_request_keeps_transport_h264_flat_video_chunking() {
    let transport_path = mux_fixture_path("transport_h264.ts");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let track_id = prepared.track_configs[0].track_id();

    assert_eq!(
        prepared.plan.chunk_sample_counts(track_id).unwrap(),
        &[14, 14, 14, 14, 14, 12]
    );
}

#[test]
fn finish_prepared_request_preserves_transport_h264_flat_pasp_box() {
    let transport_path = mux_fixture_path("transport_h264.ts");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_children = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();

    assert!(sample_entry_children.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"pasp"))
    }));
}

#[test]
fn finish_prepared_request_omits_transport_h264_flat_colr_box_when_source_lacks_it() {
    let transport_path = mux_fixture_path("transport_h264.ts");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_children = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();

    assert!(!sample_entry_children.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"colr"))
    }));
}

#[test]
fn finish_prepared_request_preserves_transport_hevc_flat_pasp_box() {
    let transport_path = mux_fixture_path("transport_hevc.ts");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_children = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();

    assert!(sample_entry_children.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"pasp"))
    }));
}

#[test]
fn finish_prepared_request_preserves_imported_hevc_hdr10_flat_pasp_box() {
    let input_path = mux_fixture_path("imported_hevc_hdr10.mp4");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        input_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_children = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();

    assert!(sample_entry_children.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"pasp"))
    }));
}

#[test]
fn finish_prepared_request_preserves_transport_h264_flat_colr_box() {
    let transport_path = mux_fixture_path("transport_h264_wrap_colr.ts");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_children = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();

    assert!(sample_entry_children.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"colr"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_ac3_track_with_empty_stts_adds_zero_sdtp_when_missing() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"ac-3");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: true,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_mha1_track_with_empty_stts_adds_zero_sdtp_when_missing() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"mha1");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: true,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_mha1_track_with_nonempty_stts_skips_zero_sdtp() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16_u32.to_be_bytes());
        bytes.extend_from_slice(b"mha1");
        bytes.extend_from_slice(&[0_u8; 8]);
        bytes
    };
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: false,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(!generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_vp08_track_adds_zero_sdtp_when_missing() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vp08"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: false,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_hev1_track_adds_zero_sdtp_when_missing() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hev1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: false,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn generated_flat_stbl_boxes_for_imported_hev1_track_with_fiel_skips_zero_sdtp() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    let fiel_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::Fiel {
            field_count: 2,
            field_ordering: 6,
        },
        &[],
    )
    .unwrap();
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hev1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &fiel_box,
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];

    let generated = super::generated_flat_stbl_boxes_for_imported_track(
        &imported_track,
        Some(&super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: false,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        }),
        &[],
        false,
    )
    .unwrap();

    assert!(!generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"sdtp"))
    }));
}

#[test]
fn finish_prepared_request_uses_fragmented_imported_vp08_flat_chunk_plan() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 1_000;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vp08"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(9),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });
    imported_track.samples = (0..82_usize)
        .map(|sample_index| ImportedSample {
            source_index: 0,
            data_offset: u64::try_from(sample_index).unwrap(),
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: matches!(sample_index + 1, 1 | 16 | 31 | 46 | 61 | 76),
        })
        .collect();

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        "synthetic.mp4",
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let mut selected_carries = SelectedImportedMp4CarryMap::new();
    selected_carries.insert(
        (0, 9),
        super::ImportedMp4TrackCarry {
            flat_chunk_sample_counts: None,
            flat_stsc: None,
            sample_entry_boxes: None,
            sample_description_indices: None,
            fragmented_decode_time_gaps: Vec::new(),
            source_had_empty_stts: false,
            source_sync_samples: None,
            preserved_flat_stbl_boxes: Vec::new(),
            extended_language_box: None,
            preserved_flat_trak_boxes: Vec::new(),
        },
    );

    let prepared = finish_prepared_request(
        &request,
        vec![imported_track],
        SourceCatalog::default(),
        None,
        selected_carries,
    )
    .unwrap();

    let chunk_sample_counts = prepared.plan.chunk_sample_counts(1).unwrap();
    assert_eq!(chunk_sample_counts.len(), 68);
    assert_eq!(chunk_sample_counts[0], 15);
    assert!(chunk_sample_counts[1..].iter().all(|count| *count == 1));
}

#[test]
fn finish_prepared_request_applies_source_fragmented_decode_time_gaps() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(9), 0);
    imported_track.timescale = 1_000;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(9),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 10,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 10,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        "synthetic.mp4",
        MuxMp4TrackSelector::Audio { occurrence: 1 },
    )])
    .with_output_layout(MuxOutputLayout::Fragmented);
    let mut sources = SourceCatalog::default();
    sources.set_fragmented_decode_time_gaps(
        0,
        9,
        vec![super::FragmentedDecodeTimeGap {
            sample_index: 1,
            delta: 5,
        }],
    );

    let prepared = finish_prepared_request(
        &request,
        vec![imported_track],
        sources,
        None,
        SelectedImportedMp4CarryMap::new(),
    )
    .unwrap();
    let decode_times = prepared
        .plan
        .planned_items()
        .iter()
        .map(|item| item.staged().decode_time())
        .collect::<Vec<_>>();

    assert_eq!(decode_times, vec![0, 15]);
}

#[test]
fn finish_prepared_request_aligns_audio_segment_duration_to_partial_sync_samples() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(9), 0);
    imported_track.timescale = 1_000;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(9),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.samples = (0..12_usize)
        .map(|sample_index| ImportedSample {
            source_index: 0,
            data_offset: u64::try_from(sample_index).unwrap(),
            data_size: 1,
            duration: 250,
            composition_time_offset: 0,
            is_sync_sample: matches!(sample_index, 0 | 5 | 9),
        })
        .collect();
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        "synthetic.mp4",
        MuxMp4TrackSelector::Audio { occurrence: 1 },
    )])
    .with_output_layout(MuxOutputLayout::Fragmented)
    .with_duration_mode(MuxDurationMode::Segment { seconds: 1.0 });

    let prepared = finish_prepared_request(
        &request,
        vec![imported_track],
        SourceCatalog::default(),
        None,
        SelectedImportedMp4CarryMap::new(),
    )
    .unwrap();

    assert_eq!(prepared.plan.chunk_sample_counts(1).unwrap(), &[5, 4, 3]);
}

#[test]
fn collect_fragmented_decode_time_gaps_records_positive_tfdt_gap() {
    let batches = vec![
        super::ImportedFragmentBatch {
            base_decode_time: Some(10),
            samples: vec![super::CandidateSample {
                source_index: 0,
                data_offset: 0,
                data_size: 1,
                duration: 4,
                composition_time_offset: 0,
                is_sync_sample: true,
            }],
            sample_description_indices: vec![1],
        },
        super::ImportedFragmentBatch {
            base_decode_time: Some(15),
            samples: vec![super::CandidateSample {
                source_index: 0,
                data_offset: 1,
                data_size: 1,
                duration: 4,
                composition_time_offset: 0,
                is_sync_sample: true,
            }],
            sample_description_indices: vec![1],
        },
    ];

    let gaps =
        super::collect_fragmented_decode_time_gaps(std::path::Path::new("source.mp4"), 1, &batches)
            .unwrap();

    assert_eq!(
        gaps,
        vec![super::FragmentedDecodeTimeGap {
            sample_index: 1,
            delta: 1,
        }]
    );
}

#[test]
fn imported_track_mux_policy_for_vp08_preserves_terminal_stsc_boundary() {
    let policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"vp08"),
        &[],
        MuxTrackKind::Video,
    );
    assert_eq!(
        policy.stsc_run_encoding_mode,
        crate::mux::StscRunEncodingMode::PreserveTerminalBoundary
    );
}

#[test]
fn imported_track_mux_policy_for_wvtt_preserves_terminal_stsc_boundary() {
    let policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"wvtt"),
        &[],
        MuxTrackKind::Text,
    );
    assert_eq!(
        policy.stsc_run_encoding_mode,
        crate::mux::StscRunEncodingMode::PreserveTerminalBoundary
    );
}

#[test]
fn imported_track_mux_policy_for_mha1_preserves_terminal_stsc_boundary() {
    let policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"mha1"),
        &[],
        MuxTrackKind::Audio,
    );
    assert_eq!(
        policy.stsc_run_encoding_mode,
        crate::mux::StscRunEncodingMode::PreserveTerminalBoundary
    );
}

#[test]
fn normalize_imported_sample_entry_box_flat_adds_btrt_for_vvc1_tracks() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 24;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vvc1"),
                data_reference_index: 1,
            },
            width: 1280,
            height: 720,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[12, 0, 0, 0, b'v', b'v', b'c', b'C', 0xFF, 0x00, 0x65, 0x5F],
    )
    .unwrap();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 1_017,
        duration: 24,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::visual_sample_entry_immediate_children(&normalized).unwrap();

    assert!(child_boxes.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"btrt"))
    }));
}

#[test]
fn normalize_imported_sample_entry_box_flat_skips_btrt_for_direct_vvc1_tracks() {
    let mut imported_track = imported_track(MuxTrackKind::Video, None, 0);
    imported_track.timescale = 24;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vvc1"),
                data_reference_index: 1,
            },
            width: 1280,
            height: 720,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[12, 0, 0, 0, b'v', b'v', b'c', b'C', 0xFF, 0x00, 0x65, 0x5F],
    )
    .unwrap();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 1_017,
        duration: 24,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::visual_sample_entry_immediate_children(&normalized).unwrap();

    assert!(!child_boxes.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"btrt"))
    }));
}

#[test]
fn normalize_imported_flat_dolby_audio_sample_entry_box_strips_trailing_bytes() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"ec-3"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::etsi_ts_102_366::Dec3 {
                    data_rate: 31,
                    num_ind_sub: 0,
                    ec3_substreams: vec![crate::boxes::etsi_ts_102_366::Ec3Substream {
                        fscod: 0,
                        bsid: 16,
                        asvc: 0,
                        bsmod: 0,
                        acmod: 7,
                        lfe_on: 1,
                        num_dep_sub: 0,
                        chan_loc: 0,
                    }],
                    reserved: vec![],
                },
                &[],
            )
            .unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 1,
                    max_bitrate: 2,
                    avg_bitrate: 3,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.sample_entry_box.extend_from_slice(&[0; 8]);
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 2_048,
        duration: 1_536,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();
    let dec3_box = child_boxes
        .iter()
        .find(|child_box| {
            super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"dec3"))
        })
        .unwrap();
    let dec3 =
        crate::mux::mp4::decode_typed_box::<crate::boxes::etsi_ts_102_366::Dec3>(dec3_box).unwrap();

    assert!(dec3.reserved.is_empty());
    assert_ne!(normalized[normalized.len() - 8..], [0; 8]);
}

#[test]
fn normalize_imported_flat_dolby_audio_sample_entry_box_strips_trailing_bytes_for_ac3() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"ac-3"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::etsi_ts_102_366::Dac3 {
                    fscod: 0,
                    bsid: 8,
                    bsmod: 0,
                    acmod: 7,
                    lfe_on: 1,
                    bit_rate_code: 15,
                },
                &[],
            )
            .unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 1,
                    max_bitrate: 2,
                    avg_bitrate: 3,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.sample_entry_box.extend_from_slice(&[0; 8]);
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 2_048,
        duration: 1_536,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();

    assert_eq!(child_boxes.len(), 2);
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[0]),
        Some(FourCc::from_bytes(*b"dac3"))
    );
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[1]),
        Some(FourCc::from_bytes(*b"btrt"))
    );
    assert_ne!(normalized[normalized.len() - 8..], [0; 8]);
}

#[test]
fn normalize_imported_fragmented_mp4a_sample_entry_box_strips_btrt() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    let mut esds = crate::boxes::iso14496_14::Esds::default();
    esds.descriptors = vec![crate::boxes::iso14496_14::Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0x6b,
            stream_type: 5,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..crate::boxes::iso14496_14::Descriptor::default()
    }];
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 1,
                    max_bitrate: 2,
                    avg_bitrate: 3,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 2_048,
        duration: 1_024,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Fragmented,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();

    assert_eq!(child_boxes.len(), 1);
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[0]),
        Some(FourCc::from_bytes(*b"esds"))
    );
}

#[test]
fn normalize_imported_fragmented_mp4a_sample_entry_box_preserves_imported_decoder_bitrates() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    let mut esds = mp4a_profile_esds(0x40, &[0x12, 0x10]);
    for descriptor in &mut esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::ES_DESCRIPTOR_TAG
            && let Some(es_descriptor) = descriptor.es_descriptor.as_mut()
        {
            es_descriptor.es_id = 9;
        }
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG
            && let Some(config) = descriptor.decoder_config_descriptor.as_mut()
        {
            config.buffer_size_db = 17;
            config.max_bitrate = 128_000;
            config.avg_bitrate = 121_839;
        }
    }
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 4_096,
                    max_bitrate: 133_952,
                    avg_bitrate: 121_832,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 512,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 512,
            data_size: 1_536,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Fragmented,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();
    let normalized_esds =
        crate::mux::mp4::decode_typed_box::<crate::boxes::iso14496_14::Esds>(&child_boxes[0])
            .unwrap();

    let mut normalized_decoder_config = None;
    for descriptor in normalized_esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG {
            normalized_decoder_config = descriptor.decoder_config_descriptor;
        }
    }
    let normalized_decoder_config = normalized_decoder_config.unwrap();

    assert_eq!(child_boxes.len(), 1);
    assert_eq!(normalized_decoder_config.buffer_size_db, 0);
    assert_eq!(normalized_decoder_config.max_bitrate, 128_000);
    assert_eq!(normalized_decoder_config.avg_bitrate, 121_839);
}

#[test]
fn normalize_imported_flat_mp4a_sample_entry_box_rebuilds_decoder_bitrates_for_preserved_authority_rechunked_audio()
 {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    let mut esds = mp4a_profile_esds(0x40, &[0x12, 0x10]);
    for descriptor in &mut esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::ES_DESCRIPTOR_TAG
            && let Some(es_descriptor) = descriptor.es_descriptor.as_mut()
        {
            es_descriptor.es_id = 9;
        }
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG
            && let Some(config) = descriptor.decoder_config_descriptor.as_mut()
        {
            config.buffer_size_db = 17;
            config.max_bitrate = 128_000;
            config.avg_bitrate = 121_839;
        }
    }
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 4_096,
                    max_bitrate: 133_952,
                    avg_bitrate: 121_832,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 512,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 512,
            data_size: 1_536,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        true,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();
    let normalized_esds =
        crate::mux::mp4::decode_typed_box::<crate::boxes::iso14496_14::Esds>(&child_boxes[0])
            .unwrap();

    let mut normalized_decoder_config = None;
    for descriptor in normalized_esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG {
            normalized_decoder_config = descriptor.decoder_config_descriptor;
        }
    }
    let normalized_decoder_config = normalized_decoder_config.unwrap();
    let expected_btrt = super::build_btrt_from_sample_sizes(
        imported_track
            .samples
            .iter()
            .map(|sample| (sample.data_size, sample.duration)),
        imported_track.timescale,
    )
    .unwrap();

    assert_eq!(child_boxes.len(), 2);
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[0]),
        Some(FourCc::from_bytes(*b"esds"))
    );
    assert_eq!(
        normalized_decoder_config.buffer_size_db,
        expected_btrt.buffer_size_db
    );
    assert_eq!(
        normalized_decoder_config.max_bitrate,
        expected_btrt.max_bitrate
    );
    assert_eq!(
        normalized_decoder_config.avg_bitrate,
        expected_btrt.avg_bitrate
    );
}

#[test]
fn normalize_imported_flat_mp4a_sample_entry_box_preserves_imported_decoder_bitrates_without_authority_headers()
 {
    let mut imported_track = imported_track(MuxTrackKind::Audio, None, 0);
    imported_track.timescale = 48_000;
    let mut esds = mp4a_profile_esds(0x40, &[0x12, 0x10]);
    for descriptor in &mut esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::ES_DESCRIPTOR_TAG
            && let Some(es_descriptor) = descriptor.es_descriptor.as_mut()
        {
            es_descriptor.es_id = 9;
        }
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG
            && let Some(config) = descriptor.decoder_config_descriptor.as_mut()
        {
            config.buffer_size_db = 17;
            config.max_bitrate = 128_000;
            config.avg_bitrate = 121_839;
        }
    }
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::iso14496_12::Btrt {
                    buffer_size_db: 4_096,
                    max_bitrate: 133_952,
                    avg_bitrate: 121_832,
                },
                &[],
            )
            .unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 512,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 512,
            data_size: 1_536,
            duration: 1_024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Flat,
        true,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();
    let normalized_esds =
        crate::mux::mp4::decode_typed_box::<crate::boxes::iso14496_14::Esds>(&child_boxes[0])
            .unwrap();

    let mut normalized_decoder_config = None;
    for descriptor in normalized_esds.descriptors {
        if descriptor.tag == crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG {
            normalized_decoder_config = descriptor.decoder_config_descriptor;
        }
    }
    let normalized_decoder_config = normalized_decoder_config.unwrap();

    assert_eq!(normalized_decoder_config.buffer_size_db, 17);
    assert_eq!(normalized_decoder_config.max_bitrate, 128_000);
    assert_eq!(normalized_decoder_config.avg_bitrate, 121_839);
}

#[test]
fn normalize_imported_fragmented_dolby_audio_sample_entry_box_strips_zero_typed_child_for_ac3() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.timescale = 48_000;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"ac-3"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[
            crate::mux::mp4::encode_typed_box(
                &crate::boxes::etsi_ts_102_366::Dac3 {
                    fscod: 0,
                    bsid: 8,
                    bsmod: 0,
                    acmod: 7,
                    lfe_on: 1,
                    bit_rate_code: 15,
                },
                &[],
            )
            .unwrap(),
            crate::mux::mp4::encode_raw_box(FourCc::from_u32(0), &[]).unwrap(),
        ]
        .concat(),
    )
    .unwrap();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 2_048,
        duration: 1_536,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Fragmented,
        false,
    )
    .unwrap();
    let child_boxes = crate::mux::mp4::audio_sample_entry_immediate_children(&normalized).unwrap();

    assert_eq!(child_boxes.len(), 1);
    assert_eq!(
        super::sample_entry_box_type(&child_boxes[0]),
        Some(FourCc::from_bytes(*b"dac3"))
    );
}

#[test]
fn normalize_imported_flat_h264_sample_entry_box_preserves_source_compressorname() {
    let transport_path = mux_fixture_path("transport_h264.ts");
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let source_sample_entry = crate::mux::mp4::decode_typed_box::<
        crate::boxes::iso14496_12::VisualSampleEntry,
    >(prepared.track_configs[0].sample_entry_box())
    .unwrap();
    let child_boxes = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();
    let sample_entry_box = super::build_visual_sample_entry_box_with_compressor_name(
        FourCc::from_bytes(*b"avc3"),
        source_sample_entry.width,
        source_sample_entry.height,
        b"AVC Coding",
        &child_boxes,
    )
    .unwrap();

    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = sample_entry_box;
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 1,
        duration: 1,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized =
        super::normalize_imported_flat_h264_sample_entry_box(&imported_track, false, false)
            .unwrap();
    let normalized_sample_entry = crate::mux::mp4::decode_typed_box::<
        crate::boxes::iso14496_12::VisualSampleEntry,
    >(&normalized)
    .unwrap();
    let visible_len = usize::from(normalized_sample_entry.compressorname[0]).min(31);
    assert_eq!(
        &normalized_sample_entry.compressorname[1..1 + visible_len],
        b"AVC Coding"
    );
}

#[test]
fn normalize_imported_flat_h264_sample_entry_box_preserves_source_btrt_for_preserved_authority_layout()
 {
    let transport_path = mux_fixture_path("transport_h264.ts");
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let sample_entry_box = crate::mux::mp4::replace_visual_sample_entry_btrt(
        prepared.track_configs[0].sample_entry_box(),
        &crate::boxes::iso14496_12::Btrt {
            buffer_size_db: 0,
            max_bitrate: 8_838_640,
            avg_bitrate: 8_838_640,
        },
    )
    .unwrap();

    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = sample_entry_box;
    imported_track.timescale = 96_000;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 120_000,
            duration: 4_000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 120_000,
            data_size: 120_000,
            duration: 4_000,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];

    let normalized =
        super::normalize_imported_flat_h264_sample_entry_box(&imported_track, false, true).unwrap();
    let child_boxes = crate::mux::mp4::visual_sample_entry_immediate_children(&normalized).unwrap();
    let btrt_box = child_boxes
        .iter()
        .find(|child_box| {
            super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"btrt"))
        })
        .unwrap();
    let btrt =
        crate::mux::mp4::decode_typed_box::<crate::boxes::iso14496_12::Btrt>(btrt_box).unwrap();

    assert_eq!(btrt.buffer_size_db, 0);
    assert_eq!(btrt.max_bitrate, 8_838_640);
    assert_eq!(btrt.avg_bitrate, 8_838_640);
}

#[test]
fn normalize_imported_flat_h264_sample_entry_box_orders_pasp_ahead_of_colr() {
    let transport_path = mux_fixture_path("transport_h264_wrap_colr.ts");
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();

    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = prepared.track_configs[0].sample_entry_box().to_vec();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 1,
        duration: 1,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized =
        super::normalize_imported_flat_h264_sample_entry_box(&imported_track, false, false)
            .unwrap();
    let child_types = crate::mux::mp4::visual_sample_entry_immediate_children(&normalized)
        .unwrap()
        .iter()
        .filter_map(|child_box| super::sample_entry_box_type(child_box))
        .collect::<Vec<_>>();

    let pasp_index = child_types
        .iter()
        .position(|box_type| *box_type == FourCc::from_bytes(*b"pasp"))
        .unwrap();
    let colr_index = child_types
        .iter()
        .position(|box_type| *box_type == FourCc::from_bytes(*b"colr"))
        .unwrap();

    assert!(pasp_index < colr_index);
}

#[test]
fn normalize_imported_flat_h264_sample_entry_box_preserves_source_colr_before_pasp_for_authority_layout()
 {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    let transport_path = mux_fixture_path("transport_h264_wrap_colr.ts");
    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        transport_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let fixture_child_boxes = crate::mux::mp4::visual_sample_entry_immediate_children(
        prepared.track_configs[0].sample_entry_box(),
    )
    .unwrap();
    let avcc = fixture_child_boxes
        .iter()
        .find(|child_box| {
            super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"avcC"))
        })
        .unwrap()
        .clone();
    let colr = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::Colr {
            colour_type: FourCc::from_bytes(*b"nclx"),
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
            full_range_flag: false,
            reserved: 0,
            profile: Vec::new(),
            unknown: Vec::new(),
        },
        &[],
    )
    .unwrap();
    let pasp = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::Pasp {
            h_spacing: 4,
            v_spacing: 3,
        },
        &[],
    )
    .unwrap();
    let btrt = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::Btrt {
            buffer_size_db: 0,
            max_bitrate: 1_000,
            avg_bitrate: 1_000,
        },
        &[],
    )
    .unwrap();
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"avc1"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[avcc, colr, pasp, btrt].concat(),
    )
    .unwrap();
    imported_track.samples = vec![ImportedSample {
        source_index: 0,
        data_offset: 0,
        data_size: 1,
        duration: 1,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];

    let normalized =
        super::normalize_imported_flat_h264_sample_entry_box(&imported_track, false, true).unwrap();
    let child_types = crate::mux::mp4::visual_sample_entry_immediate_children(&normalized)
        .unwrap()
        .iter()
        .filter_map(|child_box| super::sample_entry_box_type(child_box))
        .collect::<Vec<_>>();

    let pasp_index = child_types
        .iter()
        .position(|box_type| *box_type == FourCc::from_bytes(*b"pasp"))
        .unwrap();
    let colr_index = child_types
        .iter()
        .position(|box_type| *box_type == FourCc::from_bytes(*b"colr"))
        .unwrap();

    assert!(colr_index < pasp_index);
}

#[test]
fn generated_flat_stbl_boxes_for_imported_hevc_track_adds_cslg_from_source_duration() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    let layered_config_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&8_u32.to_be_bytes());
        bytes.extend_from_slice(b"lhvC");
        bytes
    };
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &layered_config_box,
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 128,
            composition_time_offset: 384,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 2,
            data_size: 1,
            duration: 128,
            composition_time_offset: -256,
            is_sync_sample: true,
        },
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(11_520),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    let generated =
        super::generated_flat_stbl_boxes_for_imported_track(&imported_track, None, &[], false)
            .unwrap();
    let cslg_box = generated
        .iter()
        .find(|child_box| {
            super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"cslg"))
        })
        .unwrap();
    let cslg =
        crate::mux::mp4::decode_typed_box::<crate::boxes::iso14496_12::Cslg>(cslg_box).unwrap();

    assert_eq!(cslg.least_decode_to_display_delta(), -256);
    assert_eq!(cslg.greatest_decode_to_display_delta(), 384);
    assert_eq!(cslg.composition_start_time(), 0);
    assert_eq!(cslg.composition_end_time(), 11_520);
}

#[test]
fn generated_flat_stbl_boxes_for_imported_non_layered_hevc_track_omit_generated_cslg() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 128,
            composition_time_offset: 384,
            is_sync_sample: true,
        },
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(11_520),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    let generated =
        super::generated_flat_stbl_boxes_for_imported_track(&imported_track, None, &[], false)
            .unwrap();

    assert!(!generated.iter().any(|child_box| {
        super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"cslg"))
    }));
}

#[test]
fn imported_track_flat_authority_media_duration_uses_timescale_for_short_layered_hevc() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    let layered_config_box = {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&8_u32.to_be_bytes());
        bytes.extend_from_slice(b"lhvC");
        bytes
    };
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &layered_config_box,
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(640),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(11_520)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_includes_edit_media_time() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(82_082),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });
    imported_track.source_edit_media_time = Some(2_002);

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(84_084)
    );
}

#[test]
fn preserved_imported_timing_override_uses_derived_video_media_duration_for_edit_lists() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 1_001,
            is_sync_sample: true,
        },
    ];
    imported_track.source_edit_media_time = Some(2_002);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(1_000),
                source_media_duration: Some(2_002),
                source_edit_segment_duration: Some(3_003),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, false)
            .expect("timing override")
            .media_duration,
        3_003
    );
}

#[test]
fn preserved_imported_timing_override_uses_trailing_video_presentation_end_for_edit_lists() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 1_001,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 2_002,
            is_sync_sample: false,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 2,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
    ];
    imported_track.source_edit_media_time = Some(1_001);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(1_000),
                source_media_duration: Some(3_003),
                source_edit_segment_duration: Some(3_003),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, true)
            .expect("timing override")
            .media_duration,
        3_003
    );
}

#[test]
fn preserved_imported_timing_override_uses_scaled_edit_segment_duration_for_zero_offset_avc_video_with_rescaled_movie_edit()
 {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"avc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.source_edit_media_time = Some(0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(640),
                source_media_duration: Some(640),
                source_edit_segment_duration: Some(640),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, false)
            .expect("timing override")
            .media_duration,
        11_520
    );
}

#[test]
fn preserved_imported_timing_override_preserves_source_media_duration_for_zero_offset_non_avc_hevc_video()
 {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vp09"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 130,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.source_edit_media_time = Some(0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(11_520),
                source_media_duration: Some(640),
                source_edit_segment_duration: Some(650),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, false)
            .expect("timing override")
            .media_duration,
        640
    );
}

#[test]
fn preserved_imported_timing_override_preserves_source_media_duration_for_zero_offset_non_layered_hevc_video()
 {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 130,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.source_edit_media_time = Some(0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(11_520),
                source_media_duration: Some(640),
                source_edit_segment_duration: Some(650),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, false)
            .expect("timing override")
            .media_duration,
        640
    );
}

#[test]
fn preserved_imported_timing_override_keeps_scaled_edit_segment_duration_for_zero_offset_avc_video()
{
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"avc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 130,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.source_edit_media_time = Some(0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(11_520),
                source_media_duration: Some(640),
                source_edit_segment_duration: Some(650),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, true)
            .expect("timing override")
            .media_duration,
        650
    );
}

#[test]
fn preserved_imported_timing_override_uses_one_second_floor_for_layered_hevc_zero_offset_video() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 11_520;
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &opaque_fragmented_child_box(*b"lhvC"),
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        5
    ];
    imported_track.source_edit_media_time = Some(0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_track_id: Some(1),
                source_movie_timescale: Some(11_520),
                source_media_duration: Some(640),
                source_edit_segment_duration: Some(640),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::preserved_imported_timing_override(&imported_track, false)
            .expect("timing override")
            .media_duration,
        11_520
    );
}

#[test]
fn imported_track_flat_authority_media_duration_falls_back_from_zero_source_duration() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(0),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(82_082)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_falls_back_from_zero_source_duration_for_audio() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(0),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(82_082)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_preserves_source_duration_for_audio_edit_list() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(131_518),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.source_edit_media_time = Some(312);

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(131_518)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_uses_imported_duration_for_speex_audio() {
    let mut imported_track = imported_speex_track();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_184,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 0,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(900),
                source_edit_segment_duration: Some(1_000),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(1_184)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_uses_imported_duration_for_mp3_audio_without_edit_list()
 {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    let mut esds = crate::boxes::iso14496_14::Esds::default();
    esds.descriptors = vec![crate::boxes::iso14496_14::Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0x6b,
            stream_type: 5,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..crate::boxes::iso14496_14::Descriptor::default()
    }];
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &crate::mux::mp4::encode_typed_box(&esds, &[]).unwrap(),
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(65_755_008),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(82_082)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_includes_edit_media_time_for_iamf_audio() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::AudioSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"iamf"),
                data_reference_index: 1,
            },
            ..crate::boxes::iso14496_12::AudioSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(131_518),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });
    imported_track.source_edit_media_time = Some(312);

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(131_830)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_extends_no_edit_video_tail() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(82_082),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(82_082)
    );
}

#[test]
fn flat_timing_override_for_imported_zero_duration_audio_preserves_imported_media_duration() {
    let mut imported_track = imported_track(MuxTrackKind::Audio, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        82
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(0),
                ..super::default_imported_track_header_policy(MuxTrackKind::Audio)
            });

    let override_timing =
        super::flat_timing_override_for_imported_track(&imported_track, 90_000, false)
            .expect("expected preserved timing override");
    assert_eq!(override_timing.media_duration, 82_082);
    assert_eq!(override_timing.presentation_duration, 82_082);
}

#[test]
fn imported_track_flat_authority_media_duration_extends_truncated_no_edit_video_tail() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1_001,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        81
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(82_082),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(82_082)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_does_not_extend_no_edit_vvc1_video_tail() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vvc1"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        3
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(2),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(2)
    );
}

#[test]
fn imported_track_flat_authority_media_duration_ignores_edit_media_time_for_vvc1_video() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 1);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"vvc1"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 1,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        2
    ];
    imported_track.mux_policy =
        imported_track
            .mux_policy
            .with_header_policy(ImportedTrackHeaderPolicy {
                source_media_duration: Some(2),
                ..super::default_imported_track_header_policy(MuxTrackKind::Video)
            });

    assert_eq!(
        super::imported_track_flat_authority_media_duration(&imported_track),
        Some(2)
    );
}

#[test]
fn infer_imported_mp4_authority_flat_ftyp_profile_uses_iso4_only_for_layered_hevc() {
    let mut standard_hevc_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    standard_hevc_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    let layered_hevc_track = {
        let layered_config_box = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&8_u32.to_be_bytes());
            bytes.extend_from_slice(b"lhvC");
            bytes
        };
        let mut track = imported_track(MuxTrackKind::Video, Some(1), 0);
        track.sample_entry_box = crate::mux::mp4::encode_typed_box(
            &crate::boxes::iso14496_12::VisualSampleEntry {
                sample_entry: crate::boxes::iso14496_12::SampleEntry {
                    box_type: FourCc::from_bytes(*b"hvc1"),
                    data_reference_index: 1,
                },
                width: 1,
                height: 1,
                ..crate::boxes::iso14496_12::VisualSampleEntry::default()
            },
            &layered_config_box,
        )
        .unwrap();
        track
    };

    assert_eq!(
        super::infer_imported_mp4_authority_flat_ftyp_profile(&[standard_hevc_track]),
        (
            FourCc::from_bytes(*b"isom"),
            1,
            vec![FourCc::from_bytes(*b"isom")],
        )
    );
    assert_eq!(
        super::infer_imported_mp4_authority_flat_ftyp_profile(&[layered_hevc_track]),
        (
            FourCc::from_bytes(*b"isom"),
            1,
            vec![FourCc::from_bytes(*b"isom"), FourCc::from_bytes(*b"iso4")],
        )
    );
}

#[test]
fn sync_sample_table_mode_for_imported_track_uses_auto_for_fragmented_hevc() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"hvc1"),
        &imported_track.sample_entry_box,
        MuxTrackKind::Video,
    );

    assert_eq!(
        super::sync_sample_table_mode_for_imported_track(
            &imported_track,
            MuxOutputLayout::Fragmented,
            false,
        ),
        super::SyncSampleTableMode::Auto
    );
    assert_eq!(
        super::sync_sample_table_mode_for_imported_track(
            &imported_track,
            MuxOutputLayout::Flat,
            false,
        ),
        super::SyncSampleTableMode::ForceFirstOnly
    );
}

#[test]
fn sync_sample_table_mode_for_imported_track_preserves_first_only_fragmented_hevc() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"hvc1"),
        &imported_track.sample_entry_box,
        MuxTrackKind::Video,
    )
    .with_header_policy(ImportedTrackHeaderPolicy {
        source_stss_first_only: true,
        ..super::default_imported_track_header_policy(MuxTrackKind::Video)
    });

    assert_eq!(
        super::sync_sample_table_mode_for_imported_track(
            &imported_track,
            MuxOutputLayout::Fragmented,
            false,
        ),
        super::SyncSampleTableMode::ForceFirstOnly
    );
}

#[test]
fn sync_sample_table_mode_for_imported_track_uses_auto_for_preserved_flat_hevc() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.mux_policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"hvc1"),
        &imported_track.sample_entry_box,
        MuxTrackKind::Video,
    )
    .with_header_policy(ImportedTrackHeaderPolicy {
        source_track_id: Some(1),
        source_stss_first_only: false,
        ..super::default_imported_track_header_policy(MuxTrackKind::Video)
    });

    assert_eq!(
        super::sync_sample_table_mode_for_imported_track(
            &imported_track,
            MuxOutputLayout::Flat,
            true,
        ),
        super::SyncSampleTableMode::Auto
    );
}

#[test]
fn generated_flat_stbl_boxes_for_preserved_authority_hevc_skip_visual_random_access_groups() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[],
    )
    .unwrap();
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 1,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        ImportedSample {
            source_index: 0,
            data_offset: 2,
            data_size: 1,
            duration: 128,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
    ];
    imported_track.mux_policy = super::imported_track_mux_policy_for_sample_entry_type(
        FourCc::from_bytes(*b"hvc1"),
        &imported_track.sample_entry_box,
        MuxTrackKind::Video,
    )
    .with_header_policy(ImportedTrackHeaderPolicy {
        source_track_id: Some(1),
        ..super::default_imported_track_header_policy(MuxTrackKind::Video)
    });

    let generated =
        super::generated_flat_stbl_boxes_for_imported_track(&imported_track, None, &[], true)
            .unwrap();

    assert!(!generated.iter().any(|child_box| {
        matches!(
            super::sample_entry_box_type(child_box),
            Some(value)
                if value == FourCc::from_bytes(*b"sgpd")
                    || value == FourCc::from_bytes(*b"sbgp")
        )
    }));
}

#[test]
fn finish_prepared_request_extends_imported_avc_no_edit_list_flat_timing_override() {
    let input_path = mux_fixture_path("imported_avc_no_edit_list.mp4");
    let mut sources = SourceCatalog::default();
    let mut cache = BTreeMap::new();
    let metadata = super::load_mp4_source_sync(&input_path, &mut cache, &mut sources).unwrap();
    let selected = super::select_container_tracks(
        &metadata.tracks,
        Some(MuxMp4TrackSelector::Video),
        "fixture".to_string(),
        false,
    )
    .unwrap();
    let selected = &selected[0];

    assert_eq!(
        super::imported_track_source_media_duration(selected),
        Some(82_082)
    );
    assert_eq!(
        super::imported_sample_media_duration(&selected.samples),
        Some(83_083)
    );
    assert_eq!(
        super::imported_track_flat_authority_media_duration(selected),
        Some(83_083)
    );

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        input_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let flat_timing_override = prepared.track_configs[0].flat_timing_override().unwrap();

    assert_eq!(flat_timing_override.media_duration, 83_083);
    assert_eq!(flat_timing_override.presentation_duration, 83_083);
}

#[test]
fn finish_prepared_request_uses_isom_only_for_imported_hevc_flat_profile() {
    let input_path = mux_fixture_path("imported_hevc.mp4");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        input_path,
        MuxMp4TrackSelector::Video,
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();

    assert_eq!(
        prepared.file_config.major_brand(),
        FourCc::from_bytes(*b"isom")
    );
    assert_eq!(
        prepared.file_config.compatible_brands(),
        [FourCc::from_bytes(*b"isom")]
    );
}

#[test]
fn finish_prepared_request_splits_terminal_short_flat_video_sample_into_its_own_chunk() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.timescale = 90_000;
    imported_track.samples = vec![
        ImportedSample {
            source_index: 0,
            data_offset: 0,
            data_size: 1,
            duration: 3_003,
            composition_time_offset: 0,
            is_sync_sample: true,
        };
        28
    ];
    imported_track.samples.push(ImportedSample {
        source_index: 0,
        data_offset: 28,
        data_size: 1,
        duration: 1_001,
        composition_time_offset: 0,
        is_sync_sample: true,
    });

    let request = MuxRequest::new(vec![MuxTrackSpec::path("synthetic.mpeg#video")])
        .with_output_layout(MuxOutputLayout::Flat);
    let prepared = finish_prepared_request(
        &request,
        vec![imported_track],
        SourceCatalog::default(),
        None,
        SelectedImportedMp4CarryMap::new(),
    )
    .unwrap();

    assert_eq!(prepared.plan.chunk_sample_counts(1).unwrap(), &[14, 14, 1]);
}

#[test]
fn finish_prepared_request_rechunks_imported_mpegh_flat_audio_by_half_second() {
    let source_path = mux_fixture_path("imported_mpegh_audio.mp4");

    let request = MuxRequest::new(vec![MuxTrackSpec::selected(
        source_path,
        MuxMp4TrackSelector::Audio { occurrence: 1 },
    )])
    .with_output_layout(MuxOutputLayout::Flat);
    let prepared =
        super::prepare_request_sync(&request, PathBuf::from("out.mp4").as_path()).unwrap();
    let track_id = prepared.track_configs[0].track_id();
    let chunk_sample_counts = prepared.plan.chunk_sample_counts(track_id).unwrap();

    assert_eq!(chunk_sample_counts.len(), 94);
    assert!(chunk_sample_counts[..93].iter().all(|count| *count == 23));
    assert_eq!(chunk_sample_counts[93], 21);
}

#[test]
fn normalize_imported_sample_entry_box_promotes_fragmented_vp9_zero_level() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    let mut vpcc = crate::boxes::vp::VpCodecConfiguration::default();
    vpcc.set_version(1);
    vpcc.profile = 1;
    vpcc.level = 0;
    vpcc.bit_depth = 8;
    vpcc.chroma_subsampling = 3;
    vpcc.video_full_range_flag = 1;
    vpcc.colour_primaries = 1;
    vpcc.transfer_characteristics = 13;
    vpcc.matrix_coefficients = 0;
    for (width, height, input, expected) in [
        (160, 90, 0, 10),
        (1280, 720, 0, 31),
        (1920, 1080, 0, 40),
        (1280, 720, 40, 40),
    ] {
        vpcc.level = input;
        imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
            &crate::boxes::iso14496_12::VisualSampleEntry {
                sample_entry: crate::boxes::iso14496_12::SampleEntry {
                    box_type: FourCc::from_bytes(*b"vp09"),
                    data_reference_index: 1,
                },
                width,
                height,
                ..crate::boxes::iso14496_12::VisualSampleEntry::default()
            },
            &crate::mux::mp4::encode_typed_box(&vpcc, &[]).unwrap(),
        )
        .unwrap();

        let normalized = super::normalize_imported_sample_entry_box(
            &imported_track,
            None,
            MuxOutputLayout::Fragmented,
            false,
        )
        .unwrap();
        let children =
            crate::mux::mp4::visual_sample_entry_immediate_children(&normalized).unwrap();
        let vpcc_box = children
            .iter()
            .find(|child_box| {
                super::sample_entry_box_type(child_box) == Some(FourCc::from_bytes(*b"vpcC"))
            })
            .unwrap();
        let normalized_vpcc =
            crate::mux::mp4::decode_typed_box::<crate::boxes::vp::VpCodecConfiguration>(vpcc_box)
                .unwrap();

        assert_eq!(normalized_vpcc.level, expected);
    }
}

#[test]
fn normalize_imported_sample_entry_box_keeps_fragmented_multiview_hevc_metadata() {
    let mut imported_track = imported_track(MuxTrackKind::Video, Some(1), 0);
    imported_track.sample_entry_box = crate::mux::mp4::encode_typed_box(
        &crate::boxes::iso14496_12::VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"hvc1"),
                data_reference_index: 1,
            },
            width: 1,
            height: 1,
            ..crate::boxes::iso14496_12::VisualSampleEntry::default()
        },
        &[
            opaque_fragmented_child_box(*b"hvcC"),
            opaque_fragmented_child_box(*b"lhvC"),
            opaque_fragmented_child_box(*b"chrm"),
            opaque_fragmented_child_box(*b"vexu"),
            opaque_fragmented_child_box(*b"hfov"),
            opaque_fragmented_child_box(*b"colr"),
        ]
        .concat(),
    )
    .unwrap();

    let normalized = super::normalize_imported_sample_entry_box(
        &imported_track,
        None,
        MuxOutputLayout::Fragmented,
        false,
    )
    .unwrap();
    let child_types: Vec<FourCc> =
        crate::mux::mp4::visual_sample_entry_immediate_children(&normalized)
            .unwrap()
            .iter()
            .filter_map(|child_box| super::sample_entry_box_type(child_box))
            .collect();

    assert_eq!(
        child_types,
        vec![
            FourCc::from_bytes(*b"hvcC"),
            FourCc::from_bytes(*b"lhvC"),
            FourCc::from_bytes(*b"vexu"),
            FourCc::from_bytes(*b"hfov"),
            FourCc::from_bytes(*b"colr")
        ]
    );
}

#[test]
fn build_btrt_uses_overridden_total_duration_for_average_rate() {
    let btrt = super::build_btrt_from_sample_sizes_with_total_duration(
        [(100_u32, 4_u32), (100_u32, 4_u32)],
        1_000,
        Some(10),
    )
    .unwrap();

    assert_eq!(btrt.buffer_size_db, 100);
    assert_eq!(btrt.avg_bitrate, 160_000);
    assert_eq!(btrt.max_bitrate, 160_000);
}

fn opaque_fragmented_child_box(box_type: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&8_u32.to_be_bytes());
    bytes.extend_from_slice(&box_type);
    bytes
}

#[test]
fn presentation_gaps_use_coverage_in_display_order() {
    for (intervals, expected) in [
        ([(0, 1), (3, 4), (1, 2), (2, 3)], (0, 0)),
        ([(0, 5), (1, 2), (4, 6), (7, 8)], (1, 2)),
        ([(0, 1), (1, 2), (1, 2), (3, 4)], (1, 1)),
    ] {
        assert_eq!(
            super::presentation_discontinuities(intervals.into_iter()),
            expected
        );
    }
}

#[cfg(feature = "async")]
#[tokio::test]
async fn companded_ranges_support_odd_reads_and_random_seeks() {
    use std::io::{Read, Seek, SeekFrom};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("companded");
    let mut bytes = vec![0; 7];
    bytes.extend([0xd5, 0x55].repeat(5000));
    std::fs::write(&path, bytes).unwrap();
    let spec = SourceSpec::Segmented(super::SegmentedMuxSourceSpec {
        path,
        total_size: 20000,
        segments: vec![super::SegmentedMuxSourceSegment {
            logical_offset: 0,
            data: super::SegmentedMuxSourceSegmentData::Companded {
                kind: crate::mux::demux::CompandedPcmKind::Alaw,
                source_offset: 7,
                size: 10000,
            },
        }],
    });
    let mut sync = super::SyncMuxSource::open(&spec).unwrap();
    let mut asynchronous = super::AsyncMuxSource::open(&spec).await.unwrap();
    let expected = [8, 0, 248, 255].repeat(5000);
    for (pos, len) in [(1, 15001), (19999, 1), (8191, 3), (0, 20000)] {
        let start = SeekFrom::Start(pos as u64);
        let mut buf = vec![0; len];
        sync.seek(start).unwrap();
        sync.read_exact(&mut buf).unwrap();
        assert_eq!(buf, expected[pos..pos + len]);
        buf.fill(0);
        asynchronous.seek(start).await.unwrap();
        asynchronous.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, expected[pos..pos + len]);
    }
}

#[test]
fn destination_probe_io_failure_is_not_a_new_output() {
    use crate::mux::MuxError;
    let request = MuxRequest::new(vec![MuxTrackSpec::path("input.aac")]);
    let error = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let result =
        super::destination_request(&request, std::path::Path::new("out.mp4"), Err(error.into()));
    assert!(
        matches!(result, Err(MuxError::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn split_publish_rolls_back_first_file_on_late_collision() {
    use crate::pending_output::PendingOutput;
    let dir = tempfile::tempdir().unwrap();
    let init = dir.path().join("init.mp4");
    let media = dir.path().join("media.mp4");
    let (a, f) = PendingOutput::reserve(init.clone()).unwrap();
    let (b, g) = PendingOutput::reserve(media.clone()).unwrap();
    drop((f, g));
    std::fs::write(&media, b"other").unwrap();
    assert!(a.finish_new_pair(b).is_err());
    assert!(!init.exists());
    assert_eq!(std::fs::read(media).unwrap(), b"other");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[cfg(feature = "async")]
#[test]
fn cancelling_staged_async_write_cleans_up_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("movie.mp4");
    std::fs::write(&dest, b"original").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (ready, wait) = tokio::sync::oneshot::channel();
        let path = dest.clone();
        let task = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let (pending, mut file) = crate::mux::output::stage_async(&path, Vec::new())
                .await
                .unwrap();
            file.write_all(b"incomplete").await.unwrap();
            file.flush().await.unwrap();
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
            pending.finish_async().await.unwrap();
        });
        wait.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    });
    drop(runtime);
    assert_eq!(std::fs::read(dest).unwrap(), b"original");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[cfg(feature = "async")]
#[tokio::test]
async fn segmented_source_reuses_and_limits_external_handles() {
    use super::{
        AsyncMuxSource, AsyncMuxSourceInner, SegmentedMuxSourceSegment,
        SegmentedMuxSourceSegmentData, SegmentedMuxSourceSpec,
    };
    use tokio::io::AsyncReadExt;
    let dir = tempfile::tempdir().unwrap();
    let mut segments = Vec::new();
    let mut expected = Vec::new();
    for n in 0..12_u8 {
        let path = dir.path().join(n.to_string());
        std::fs::write(&path, [n, n + 1]).unwrap();
        for offset in 0..2 {
            segments.push(SegmentedMuxSourceSegment {
                logical_offset: segments.len() as u64,
                data: SegmentedMuxSourceSegmentData::ExternalFileRange {
                    path: path.clone(),
                    source_offset: offset,
                    size: 1,
                },
            });
            expected.push(n + offset as u8);
        }
    }
    let spec = SourceSpec::Segmented(SegmentedMuxSourceSpec {
        path: dir.path().join("0"),
        total_size: segments.len() as u64,
        segments,
    });
    let mut source = AsyncMuxSource::open(&spec).await.unwrap();
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, expected);
    let AsyncMuxSourceInner::Segmented(source) = source.inner else {
        unreachable!()
    };
    assert!(source.extra_files.0.len() <= 8);
}
