use super::*;
use crate::boxes::iso14496_12::AVCDecoderConfiguration;
use crate::mux::StscRunEncodingMode;
use crate::mux::{
    FlatTimingOverride, MuxInterleavePolicy, MuxStagedMediaItem,
    plan_staged_media_items_with_chunk_sample_counts,
};

#[test]
fn mdat_size_includes_the_encoded_header_width() {
    let mdat = FourCc::from_bytes(*b"mdat");
    let last_small = u64::from(u32::MAX) - 8;
    for (payload, width) in [
        (0, 8),
        (last_small, 8),
        (last_small + 1, 16),
        (u64::MAX - 16, 16),
    ] {
        let bytes = encode_header_only(mdat, payload, "mdat").unwrap();
        let info = BoxInfo::read(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(info.header_size(), width);
        assert_eq!(info.payload_size().unwrap(), payload);
    }
    assert!(matches!(
        encode_header_only(mdat, u64::MAX - 15, "mdat"),
        Err(MuxError::LayoutOverflow("mdat"))
    ));
}

fn test_prepared_sample(
    decode_time_movie: u64,
    duration_movie: u32,
    is_sync_sample: bool,
) -> PreparedSample {
    test_prepared_sample_with_size(decode_time_movie, duration_movie, 0, is_sync_sample)
}

fn test_prepared_sample_with_size(
    decode_time_movie: u64,
    duration_movie: u32,
    sample_size: u64,
    is_sync_sample: bool,
) -> PreparedSample {
    PreparedSample {
        source_index: 0,
        source_data_offset: 0,
        decode_time_media: decode_time_movie,
        output_offset: 0,
        sample_size,
        duration_movie,
        duration_media: duration_movie,
        composition_offset_media: 0,
        is_sync_sample,
        sample_description_index: 1,
    }
}

#[test]
fn build_fragmented_tkhd_uses_default_reference_flags() {
    let config = MuxTrackConfig::new_audio(1, 48_000, Vec::new()).with_tkhd_flags(0x000f);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &[],
        samples: Vec::new(),
        chunk_sample_counts: Vec::new(),
        fragmented_reference_group_fragment_counts: None,
        media_duration: 0,
        presentation_duration_media: 0,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let tkhd = build_fragmented_tkhd(&track, 123).expect("fragmented tkhd");

    assert_eq!(tkhd.flags(), DEFAULT_FRAGMENTED_TKHD_FLAGS);
}

#[test]
fn build_fragmented_tkhd_resets_audio_volume_and_matrix() {
    let config = MuxTrackConfig::new_audio(1, 48_000, Vec::new())
        .with_volume(0)
        .with_matrix([0; 9])
        .with_alternate_group(7);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &[],
        samples: Vec::new(),
        chunk_sample_counts: Vec::new(),
        fragmented_reference_group_fragment_counts: None,
        media_duration: 0,
        presentation_duration_media: 0,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let tkhd = build_fragmented_tkhd(&track, 123).expect("fragmented tkhd");

    assert_eq!(tkhd.alternate_group, 0);
    assert_eq!(tkhd.volume, 0x0100);
    assert_eq!(tkhd.matrix, IDENTITY_MATRIX);
}

#[test]
fn build_sidx_reference_tracks_delayed_first_sap_after_trim() {
    let mut samples = Vec::new();
    for sample_index in 0..26_u64 {
        samples.push(test_prepared_sample(
            sample_index * 1024,
            1024,
            sample_index == 25,
        ));
    }
    let fragment = FragmentLayout {
        segment_type_bytes: Vec::new(),
        metadata_bytes: Vec::new(),
        moof_bytes: Vec::new(),
        mdat_header: Vec::new(),
        samples: samples.clone(),
        sidx_samples: samples,
    };

    let built =
        build_sidx_reference(std::iter::once(&fragment), 3_072, true).expect("sidx reference");

    assert!(!built.reference.starts_with_sap);
    assert_eq!(built.reference.sap_type, 1);
    assert_eq!(built.reference.sap_delta_time, 22_528);
    assert_eq!(built.earliest_presentation_time, 0);
    assert_eq!(built.reference.subsegment_duration, 23_552);
}

#[test]
fn segment_indexes_use_reference_track_ticks_and_clip_every_segment() {
    let config = MuxTrackConfig::new_audio(2, 44_100, Vec::new());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &[],
        samples: Vec::new(),
        chunk_sample_counts: Vec::new(),
        fragmented_reference_group_fragment_counts: None,
        media_duration: 0,
        presentation_duration_media: 0,
        edit_media_time: Some(50_000),
        flat_timing_override: None,
    };
    let fragments: Vec<_> = (0..3)
        .map(|i| {
            let mut sample = test_prepared_sample(i * 44_100, 44_100, true);
            sample.duration_movie = 180_633_600;
            FragmentLayout {
                segment_type_bytes: Vec::new(),
                metadata_bytes: Vec::new(),
                moof_bytes: Vec::new(),
                mdat_header: Vec::new(),
                samples: vec![sample],
                sidx_samples: vec![sample],
            }
        })
        .collect();
    let indexes = build_fragment_segment_index_bytes(&track, &fragments).unwrap();
    let actual: Vec<_> = indexes
        .iter()
        .map(|bytes| {
            let index = decode_typed_box::<Sidx>(bytes).unwrap();
            assert_eq!(index.timescale, 44_100);
            (
                index.earliest_presentation_time_v0,
                index.references[0].subsegment_duration,
            )
        })
        .collect();
    assert_eq!(actual, [(0, 0), (0, 38_200), (38_200, 44_100)]);
    let grouped =
        decode_typed_box::<Sidx>(&build_sidx_bytes(&track, &fragments, true).unwrap()).unwrap();
    assert_eq!(grouped.timescale, 44_100);
    assert_eq!(grouped.references[0].subsegment_duration, 82_300);
}

fn immediate_child_types(encoded_box: &[u8]) -> Vec<FourCc> {
    let mut cursor = Cursor::new(encoded_box);
    let parent = BoxInfo::read(&mut cursor).expect("parent header");
    let mut child_types = Vec::new();
    std::io::Seek::seek(&mut cursor, std::io::SeekFrom::Start(parent.header_size())).unwrap();
    while cursor.position() < parent.size() {
        let child = BoxInfo::read(&mut cursor).expect("child header");
        child_types.push(child.box_type());
        child.seek_to_end(&mut cursor).expect("child seek");
    }
    child_types
}

#[test]
fn build_trak_bytes_places_preserved_tref_before_mdia() {
    let sample_entry_box = encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("sample entry");
    let tref_child =
        encode_raw_box(FourCc::from_bytes(*b"sync"), &1_u32.to_be_bytes()).expect("tref child");
    let tref = encode_raw_box(FourCc::from_bytes(*b"tref"), &tref_child).expect("tref");
    let udta = encode_raw_box(FourCc::from_bytes(*b"udta"), b"user").expect("udta");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_preserved_flat_trak_boxes(vec![tref, udta]);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample_with_size(0, 1_024, 4, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let trak =
        build_trak_bytes(&MuxFileConfig::new(48_000), &track, 24, 8, 256, None).expect("trak");

    assert_eq!(
        immediate_child_types(&trak),
        vec![
            FourCc::from_bytes(*b"tkhd"),
            FourCc::from_bytes(*b"tref"),
            FourCc::from_bytes(*b"mdia"),
            FourCc::from_bytes(*b"udta"),
        ]
    );
}

fn test_visual_sample_entry_box(box_type: FourCc) -> Vec<u8> {
    encode_typed_box(
        &VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type,
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..VisualSampleEntry::default()
        },
        &[],
    )
    .expect("visual sample entry")
}

fn test_basic_sample_entry_box(box_type: FourCc) -> Vec<u8> {
    encode_raw_box(box_type, &[0, 0, 0, 0, 0, 0, 0, 1]).expect("sample entry")
}

fn test_prepared_track<'a>(
    config: &'a MuxTrackConfig,
    sample_entry_box: &'a [u8],
    duration: u32,
) -> PreparedTrack<'a> {
    PreparedTrack {
        config,
        sample_entry_box,
        samples: vec![test_prepared_sample(0, duration, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: u64::from(duration),
        presentation_duration_media: u64::from(duration),
        edit_media_time: None,
        flat_timing_override: None,
    }
}

#[test]
fn infer_auto_flat_ftyp_profile_keeps_avc_brand_with_hevc_video() {
    let avc_entry = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let avc_config = MuxTrackConfig::new_video(1, 1_000, 640, 360, avc_entry.clone());
    let avc_track = test_prepared_track(&avc_config, &avc_entry, 1_000);
    let hevc_entry = test_visual_sample_entry_box(FourCc::from_bytes(*b"hvc1"));
    let hevc_config = MuxTrackConfig::new_video(2, 1_000, 640, 360, hevc_entry.clone());
    let hevc_track = test_prepared_track(&hevc_config, &hevc_entry, 1_000);

    let (major_brand, minor_version, compatible_brands) =
        infer_auto_flat_ftyp_profile(&[avc_track, hevc_track]);

    assert_eq!(major_brand, FourCc::from_bytes(*b"iso4"));
    assert_eq!(minor_version, 1);
    assert_eq!(
        compatible_brands,
        vec![FourCc::from_bytes(*b"avc1"), FourCc::from_bytes(*b"iso4")]
    );
}

#[test]
fn infer_auto_flat_ftyp_profile_keeps_avc_brand_with_avs3_video() {
    let avc_entry = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let avc_config = MuxTrackConfig::new_video(1, 1_000, 640, 360, avc_entry.clone());
    let avc_track = test_prepared_track(&avc_config, &avc_entry, 1_000);
    let avs3_entry = test_visual_sample_entry_box(FourCc::from_bytes(*b"avs3"));
    let avs3_config = MuxTrackConfig::new_video(2, 1_000, 640, 360, avs3_entry.clone());
    let avs3_track = test_prepared_track(&avs3_config, &avs3_entry, 1_000);

    let (major_brand, minor_version, compatible_brands) =
        infer_auto_flat_ftyp_profile(&[avc_track, avs3_track]);

    assert_eq!(major_brand, FourCc::from_bytes(*b"iso4"));
    assert_eq!(minor_version, 1);
    assert_eq!(
        compatible_brands,
        vec![
            FourCc::from_bytes(*b"avc1"),
            FourCc::from_bytes(*b"iso4"),
            FourCc::from_bytes(*b"cav3"),
        ]
    );
}

#[test]
fn build_flat_iods_bytes_treats_avc3_as_avc() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc3"));
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0x7f);
}

#[test]
fn build_flat_iods_bytes_uses_simple_visual_profile_for_avc_plus_timed_text() {
    let video_sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let video_config =
        MuxTrackConfig::new_video(1, 1_000, 640, 360, video_sample_entry_box.clone());
    let video_track = test_prepared_track(&video_config, &video_sample_entry_box, 1_000);
    let text_sample_entry_box = test_basic_sample_entry_box(FourCc::from_bytes(*b"stpp"));
    let text_config =
        MuxTrackConfig::new_subtitle(2, 1_000, 640, 360, text_sample_entry_box.clone());
    let text_track = test_prepared_track(&text_config, &text_sample_entry_box, 1_000);
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[video_track, text_track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0x15);
}

#[test]
fn build_flat_iods_bytes_keeps_avc_visual_profile_for_mp4s_subtitle() {
    let video_sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let video_config =
        MuxTrackConfig::new_video(1, 1_000, 640, 360, video_sample_entry_box.clone());
    let video_track = test_prepared_track(&video_config, &video_sample_entry_box, 1_000);
    let subtitle_sample_entry_box = test_basic_sample_entry_box(FourCc::from_bytes(*b"mp4s"));
    let subtitle_config =
        MuxTrackConfig::new_subtitle(2, 1_000, 640, 360, subtitle_sample_entry_box.clone());
    let subtitle_track = test_prepared_track(&subtitle_config, &subtitle_sample_entry_box, 1_000);
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[video_track, subtitle_track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0x7f);
}

#[test]
fn build_flat_iods_bytes_uses_unknown_visual_profile_for_imported_authority_avc_mp4a_tracks() {
    let video_sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let video_config =
        MuxTrackConfig::new_video(1, 1_000, 640, 360, video_sample_entry_box.clone())
            .with_flat_source_track_creation_time(Some(1))
            .with_flat_source_media_creation_time(Some(1));
    let video_track = PreparedTrack {
        config: &video_config,
        sample_entry_box: &video_sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let audio_sample_entry_box = encode_typed_box(
        &AudioSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..AudioSampleEntry::default()
        },
        &[],
    )
    .expect("mp4a sample entry");
    let audio_config = MuxTrackConfig::new_audio(2, 48_000, audio_sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let audio_track = PreparedTrack {
        config: &audio_config,
        sample_entry_box: &audio_sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[video_track, audio_track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0xff);
}

#[test]
fn build_flat_iods_bytes_omits_direct_vvc1_tracks() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"vvc1"));
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    assert!(
        build_flat_iods_bytes(&file_config, &[track])
            .expect("flat iods")
            .is_none()
    );
}

#[test]
fn build_flat_iods_bytes_uses_no_visual_profile_for_vvc_mp4a_tracks() {
    let video_sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"vvc1"));
    let video_config =
        MuxTrackConfig::new_video(1, 90_000, 640, 360, video_sample_entry_box.clone());
    let video_track = test_prepared_track(&video_config, &video_sample_entry_box, 0);
    let audio_sample_entry_box = encode_typed_box(
        &AudioSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..AudioSampleEntry::default()
        },
        &[],
    )
    .expect("mp4a sample entry");
    let audio_config = MuxTrackConfig::new_audio(2, 48_000, audio_sample_entry_box.clone());
    let audio_track = test_prepared_track(&audio_config, &audio_sample_entry_box, 1_024);
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[video_track, audio_track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0xff);
}

#[test]
fn build_flat_iods_bytes_omits_imported_authority_vorbis_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 48_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0xDD,
            stream_type: 5,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..Descriptor::default()
    }];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(48_000).with_auto_flat_profile(true);

    assert!(
        build_flat_iods_bytes(&file_config, &[track])
            .expect("flat iods")
            .is_none()
    );
}

#[test]
fn build_flat_iods_bytes_omits_imported_authority_voice_mp4a_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 8_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0xE1,
            stream_type: 5,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..Descriptor::default()
    }];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 8_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 160, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 160,
        presentation_duration_media: 160,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(8_000)
        .with_auto_flat_profile(true)
        .with_allow_audio_only_iods(true);

    assert!(
        build_flat_iods_bytes(&file_config, &[track])
            .expect("flat iods")
            .is_none()
    );
}

#[test]
fn build_flat_iods_bytes_omits_imported_authority_direct_voice_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"sqcp"),
            data_reference_index: 1,
        },
        channel_count: 1,
        sample_size: 16,
        sample_rate: 8_000 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box = encode_typed_box(&sample_entry, &[]).expect("sqcp sample entry");
    let config = MuxTrackConfig::new_audio(1, 8_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 160, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 160,
        presentation_duration_media: 160,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(8_000)
        .with_auto_flat_profile(true)
        .with_allow_audio_only_iods(true);

    assert!(
        build_flat_iods_bytes(&file_config, &[track])
            .expect("flat iods")
            .is_none()
    );
}

#[test]
fn build_flat_iods_bytes_omits_imported_authority_speex_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"spex"),
            data_reference_index: 1,
        },
        channel_count: 1,
        sample_size: 16,
        sample_rate: 16_000 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box = encode_typed_box(&sample_entry, &[]).expect("spex sample entry");
    let config = MuxTrackConfig::new_audio(1, 16_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1))
        .with_omit_flat_iods(true);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 320, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 320,
        presentation_duration_media: 320,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(16_000)
        .with_auto_flat_profile(true)
        .with_allow_audio_only_iods(true);

    assert!(
        build_flat_iods_bytes(&file_config, &[track])
            .expect("flat iods")
            .is_none()
    );
}

#[test]
fn build_flat_iods_bytes_authors_direct_speex_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"spex"),
            data_reference_index: 1,
        },
        channel_count: 1,
        sample_size: 16,
        sample_rate: 16_000 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box = encode_typed_box(&sample_entry, &[]).expect("spex sample entry");
    let config = MuxTrackConfig::new_audio(1, 16_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 320, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 320,
        presentation_duration_media: 320,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(16_000)
        .with_auto_flat_profile(true)
        .with_allow_audio_only_iods(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");
    assert_eq!(descriptor.audio_profile_level_indication, 0xfe);
    assert_eq!(descriptor.visual_profile_level_indication, 0xff);
}

#[test]
fn build_flat_udta_bytes_keeps_tool_metadata_for_imported_authority_speex_only_tracks() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"spex"),
            data_reference_index: 1,
        },
        channel_count: 1,
        sample_size: 16,
        sample_rate: 16_000 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box = encode_typed_box(&sample_entry, &[]).expect("spex sample entry");
    let config = MuxTrackConfig::new_audio(1, 16_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 320, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 320,
        presentation_duration_media: 320,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(16_000).with_auto_flat_profile(true);

    assert!(
        build_flat_udta_bytes(&file_config, &[track])
            .expect("flat udta")
            .is_some()
    );
}

#[test]
fn build_flat_iods_bytes_uses_he_aac_v2_audio_profile_level() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 48_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication: 0x40,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..Descriptor::default()
        },
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: 9,
            data: vec![0x10, 0x02, 0xb7, 0x2f, 0xc0, 0x00, 0x00, 0x2a, 0x44],
            ..Descriptor::default()
        },
    ];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(48_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.audio_profile_level_indication, 0x2c);
}

#[test]
fn build_flat_iods_bytes_uses_xhe_aac_audio_profile_level() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 48_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication: 0x40,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..Descriptor::default()
        },
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: 3,
            data: vec![0xF9, 0x46, 0x40],
            ..Descriptor::default()
        },
    ];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 2_048, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 2_048,
        presentation_duration_media: 2_048,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(48_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.audio_profile_level_indication, 0x0f);
}

#[test]
fn build_flat_iods_bytes_uses_he_aac_audio_profile_level_for_low_rate_sbr() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 24_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication: 0x40,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..Descriptor::default()
        },
        Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: 4,
            data: vec![0x2b, 0x92, 0x08, 0x00],
            ..Descriptor::default()
        },
    ];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 24_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(24_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.audio_profile_level_indication, 0x28);
}

#[test]
fn build_flat_iods_bytes_uses_unknown_audio_profile_for_imported_authority_mp3_mp4a() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 48_000 << 16,
        ..AudioSampleEntry::default()
    };
    let mut esds = Esds::default();
    esds.descriptors = vec![Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0x6b,
            stream_type: 5,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..Descriptor::default()
    }];
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_152, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_152,
        presentation_duration_media: 1_152,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(48_000)
        .with_auto_flat_profile(true)
        .with_allow_audio_only_iods(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.audio_profile_level_indication, 0xfe);
}

#[test]
fn build_flat_iods_bytes_uses_configured_mhm1_audio_profile_level() {
    let btrt_bytes = encode_typed_box(&Btrt::default(), &[]).expect("btrt");
    let sample_entry_box = encode_typed_box(
        &AudioSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"mhm1"),
                data_reference_index: 1,
            },
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..AudioSampleEntry::default()
        },
        &btrt_bytes,
    )
    .expect("mhm1 sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_flat_audio_profile_level_indication(0x0e);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(48_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.audio_profile_level_indication, 0x0e);
}

#[test]
fn build_flat_iods_bytes_uses_unknown_visual_profile_for_imported_authority_mpeg2_mp4v() {
    let mut esds = Esds::default();
    esds.descriptors = vec![Descriptor {
        tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
        decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
            object_type_indication: 0x60,
            stream_type: 4,
            reserved: true,
            ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
        }),
        ..Descriptor::default()
    }];
    let sample_entry_box = encode_typed_box(
        &VisualSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4v"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..VisualSampleEntry::default()
        },
        &encode_typed_box(&esds, &[]).expect("esds"),
    )
    .expect("mp4v sample entry");
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1))
        .with_flat_source_media_creation_time(Some(1));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let iods_bytes = build_flat_iods_bytes(&file_config, &[track])
        .expect("flat iods")
        .expect("present iods");
    let iods = decode_typed_box::<Iods>(&iods_bytes).expect("decode iods");
    let descriptor = iods
        .initial_object_descriptor()
        .expect("initial descriptor");

    assert_eq!(descriptor.visual_profile_level_indication, 0xfe);
}

#[test]
fn fragmented_visual_tkhd_dimensions_fixed_16_16_preserves_non_square_pasp_width() {
    let avcc = encode_typed_box(
        &AVCDecoderConfiguration {
            configuration_version: 1,
            profile: 100,
            profile_compatibility: 0,
            level: 31,
            length_size_minus_one: 3,
            ..AVCDecoderConfiguration::default()
        },
        &[],
    )
    .expect("avcc");
    let pasp = encode_typed_box(
        &Pasp {
            h_spacing: 8,
            v_spacing: 9,
        },
        &[],
    )
    .expect("pasp");
    let sample_entry = encode_typed_box(
        &VisualSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"avc1"),
                data_reference_index: 1,
            },
            width: 706,
            height: 472,
            ..VisualSampleEntry::default()
        },
        &[avcc, pasp].concat(),
    )
    .expect("sample entry");

    let dimensions =
        fragmented_visual_tkhd_dimensions_fixed_16_16(&sample_entry).expect("dimensions");

    assert_eq!(dimensions, Some((41_127_481, 30_932_992)));
}

#[test]
fn build_mdhd_preserves_imported_authority_video_media_modification_time() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(0))
        .with_flat_source_media_creation_time(Some(0))
        .with_flat_source_media_modification_time(Some(0));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let mdhd = build_mdhd(&track, Some(123)).expect("mdhd");

    assert_eq!(mdhd.creation_time(), 0);
    assert_eq!(mdhd.modification_time(), 0);
}

#[test]
fn build_tkhd_uses_generated_modification_time_for_imported_authority_video_when_source_value_is_zero()
 {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc1"));
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(0))
        .with_flat_source_track_modification_time(Some(0))
        .with_flat_source_media_creation_time(Some(0));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };
    let file_config = MuxFileConfig::new(1_000).with_auto_flat_profile(true);

    let tkhd = build_tkhd(&file_config, &track, Some(123)).expect("tkhd");

    assert_eq!(tkhd.creation_time(), 0);
    assert_eq!(tkhd.modification_time(), 123);
}

#[test]
fn build_mdhd_keeps_generated_media_modification_time_for_imported_authority_audio() {
    let sample_entry_box = encode_typed_box(
        &AudioSampleEntry {
            sample_entry: SampleEntry {
                box_type: FourCc::from_bytes(*b"mp4a"),
                data_reference_index: 1,
            },
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000 << 16,
            ..AudioSampleEntry::default()
        },
        &[],
    )
    .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(0))
        .with_flat_source_media_creation_time(Some(0))
        .with_flat_source_media_modification_time(Some(0));
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_024, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_024,
        presentation_duration_media: 1_024,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let mdhd = build_mdhd(&track, Some(123)).expect("mdhd");

    assert_eq!(mdhd.creation_time(), 0);
    assert_eq!(mdhd.modification_time(), 123);
}

#[test]
fn build_fragmented_ftyp_bytes_uses_avc3_brand_without_cmfc() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc3"));
    let config = MuxTrackConfig::new_video(1, 1_000, 640, 360, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 1_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_000,
        presentation_duration_media: 1_000,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let ftyp = build_fragmented_ftyp(&[track]).expect("fragmented ftyp");
    let ftyp_bytes = encode_typed_box(&ftyp, &[]).expect("fragmented ftyp bytes");
    let ftyp = decode_typed_box::<Ftyp>(&ftyp_bytes).expect("decode ftyp");

    assert_eq!(ftyp.major_brand, FourCc::from_bytes(*b"mp41"));
    assert_eq!(
        ftyp.compatible_brands,
        vec![
            FourCc::from_bytes(*b"iso8"),
            FourCc::from_bytes(*b"isom"),
            FourCc::from_bytes(*b"mp41"),
            FourCc::from_bytes(*b"dash"),
            FourCc::from_bytes(*b"avc3"),
        ]
    );
}

#[test]
fn canonicalize_fragmented_sample_entry_box_sets_avc3_compressor_name() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"avc3"));

    let normalized =
        canonicalize_fragmented_sample_entry_box(&sample_entry_box).expect("normalize avc3");
    let (sample_entry, _, _) =
        decode_visual_sample_entry_parts(&normalized).expect("decode visual sample entry");
    let visible_len = usize::from(sample_entry.compressorname[0]).min(31);

    assert_eq!(
        &sample_entry.compressorname[1..1 + visible_len],
        b"AVC Coding"
    );
}

#[test]
fn canonicalize_fragmented_sample_entry_box_reorders_extended_av1_children() {
    let child_payload = [
        encode_raw_box(FourCc::from_bytes(*b"av1C"), &[0]).expect("av1C"),
        encode_raw_box(FourCc::from_bytes(*b"colr"), &[0]).expect("colr"),
        encode_raw_box(FourCc::from_bytes(*b"btrt"), &[0]).expect("btrt"),
        encode_raw_box(FourCc::from_bytes(*b"dvvC"), &[0]).expect("dvvC"),
    ]
    .concat();
    let sample_entry_box = encode_typed_box(
        &VisualSampleEntry {
            sample_entry: crate::boxes::iso14496_12::SampleEntry {
                box_type: FourCc::from_bytes(*b"av01"),
                data_reference_index: 1,
            },
            width: 640,
            height: 360,
            ..VisualSampleEntry::default()
        },
        &child_payload,
    )
    .expect("av01 sample entry");

    let normalized =
        canonicalize_fragmented_sample_entry_box(&sample_entry_box).expect("normalize av01");
    let child_types = visual_sample_entry_immediate_children(&normalized)
        .expect("visual children")
        .into_iter()
        .map(|child_box| sample_entry_box_type(&child_box).expect("child type"))
        .collect::<Vec<_>>();

    assert_eq!(
        child_types,
        vec![
            FourCc::from_bytes(*b"av1C"),
            FourCc::from_bytes(*b"dvvC"),
            FourCc::from_bytes(*b"colr"),
        ]
    );
}

#[test]
fn fragmented_mehd_duration_trims_vp08_presentation_span_by_one_tick() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"vp08"));
    let config = MuxTrackConfig::new_video(1, 30_000, 640, 360, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 259_999, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 259_999,
        presentation_duration_media: 260_000,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(30_000, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 259_998);
}

#[test]
fn fragmented_mehd_duration_preserves_full_imported_vp08_presentation_span() {
    let sample_entry_box = test_visual_sample_entry_box(FourCc::from_bytes(*b"vp08"));
    let config = MuxTrackConfig::new_video(1, 1_000_000, 640, 360, sample_entry_box.clone())
        .with_stsc_run_encoding_mode(StscRunEncodingMode::PreserveTerminalBoundary);
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![test_prepared_sample(0, 2_736_000, true)],
        chunk_sample_counts: vec![1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 2_736_000,
        presentation_duration_media: 2_736_000,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(1_000_000, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 2_736_000);
}

#[test]
fn preserved_flat_stsc_override_keeps_explicit_duplicate_boundaries() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let mut preserved_stsc = Stsc::default();
    preserved_stsc.entry_count = 3;
    preserved_stsc.entries = vec![
        StscEntry {
            first_chunk: 1,
            samples_per_chunk: 2,
            sample_description_index: 1,
        },
        StscEntry {
            first_chunk: 2,
            samples_per_chunk: 2,
            sample_description_index: 1,
        },
        StscEntry {
            first_chunk: 3,
            samples_per_chunk: 1,
            sample_description_index: 1,
        },
    ];
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone())
        .with_flat_stsc_override(preserved_stsc.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_024, true),
            test_prepared_sample(1_024, 1_024, true),
            test_prepared_sample(2_048, 1_024, true),
            test_prepared_sample(3_072, 1_024, true),
            test_prepared_sample(4_096, 1_024, true),
        ],
        chunk_sample_counts: vec![2, 2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 5_120,
        presentation_duration_media: 5_120,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let stsc = preserved_flat_stsc_or_built(&track).expect("preserved stsc");

    assert_eq!(stsc, preserved_stsc);
}

#[test]
fn fragmented_mehd_duration_uses_audio_sample_span_when_media_duration_rounds_up() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 264_192, true),
            test_prepared_sample(264_192, 264_192, true),
            test_prepared_sample(528_384, 120_832, true),
        ],
        chunk_sample_counts: vec![2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 649_217,
        presentation_duration_media: 649_217,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 649_216);
}

#[test]
fn limit_sidx_references_caps_to_encoded_field_capacity() {
    let references = (0..=MAX_SIDX_REFERENCES)
        .map(|index| BuiltSidxReference {
            reference: SidxReference {
                referenced_size: 1,
                subsegment_duration: 1,
                starts_with_sap: true,
                ..SidxReference::default()
            },
            earliest_presentation_time: u64::try_from(index).unwrap(),
        })
        .collect::<Vec<_>>();

    let limited = limit_sidx_references(references);

    assert_eq!(limited.len(), MAX_SIDX_REFERENCES);
    assert_eq!(
        limited.last().unwrap().earliest_presentation_time,
        u64::from(u16::MAX - 1)
    );
}

#[test]
fn prepare_track_uses_flat_timing_override_decode_times_for_rounded_movie_ticks() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(2, 44_100, sample_entry_box).with_flat_timing_override(
        FlatTimingOverride {
            sample_durations: vec![1_024, 1_024],
            composition_offsets: vec![0, 0],
            media_duration: 2_048,
            presentation_duration: 2_048,
        },
    );
    let plan = plan_staged_media_items_with_chunk_sample_counts(
        vec![
            MuxStagedMediaItem::new(0, 2, 0, 23, 0, 4),
            MuxStagedMediaItem::new(0, 2, 23, 23, 4, 4),
        ],
        MuxInterleavePolicy::DecodeTime,
        [(2, vec![2])],
    )
    .expect("plan");

    let prepared = prepare_track(
        &MuxFileConfig::new(1_000),
        &plan,
        &config,
        plan.planned_items().iter().collect(),
        true,
    )
    .expect("prepared track");

    assert_eq!(
        prepared
            .samples
            .iter()
            .map(|sample| sample.decode_time_media)
            .collect::<Vec<_>>(),
        vec![0, 1_024]
    );
}

#[test]
fn fragmented_mehd_duration_floors_imported_audio_authority_duration_when_movie_timescale_differs()
{
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 10, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1));
    let override_value = FlatTimingOverride {
        sample_durations: vec![3, 3, 3],
        composition_offsets: vec![0, 0, 0],
        media_duration: 9,
        presentation_duration: 9,
    };
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1, true),
            test_prepared_sample(1, 1, true),
            test_prepared_sample(2, 1, true),
        ],
        chunk_sample_counts: vec![2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 9,
        presentation_duration_media: 9,
        edit_media_time: None,
        flat_timing_override: Some(&override_value),
    };

    let duration = fragmented_mehd_duration(4, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 3);
}

#[test]
fn fragmented_mehd_duration_preserves_imported_audio_authority_media_duration_at_same_timescale() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1));
    let override_value = FlatTimingOverride {
        sample_durations: vec![1_024, 1_024, 1_024],
        composition_offsets: vec![0, 0, 0],
        media_duration: 3_072,
        presentation_duration: 3_071,
    };
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_024, true),
            test_prepared_sample(1_024, 1_024, true),
            test_prepared_sample(2_048, 1_024, true),
        ],
        chunk_sample_counts: vec![2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 3_072,
        presentation_duration_media: 3_071,
        edit_media_time: None,
        flat_timing_override: Some(&override_value),
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 3_072);
}

#[test]
fn fragmented_mehd_duration_uses_imported_audio_sample_span_when_authority_media_duration_is_one_tick_larger()
 {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1));
    let override_value = FlatTimingOverride {
        sample_durations: vec![1_024, 1_024, 1_024],
        composition_offsets: vec![0, 0, 0],
        media_duration: 3_072,
        presentation_duration: 3_071,
    };
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_024, true),
            test_prepared_sample(1_024, 1_024, true),
            test_prepared_sample(2_048, 1_023, true),
        ],
        chunk_sample_counts: vec![2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 3_072,
        presentation_duration_media: 3_071,
        edit_media_time: None,
        flat_timing_override: Some(&override_value),
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 3_071);
}

#[test]
fn fragmented_mehd_duration_scales_imported_audio_authority_media_duration_when_movie_timescale_differs()
 {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 10, sample_entry_box.clone())
        .with_flat_source_track_creation_time(Some(1));
    let override_value = FlatTimingOverride {
        sample_durations: vec![3, 3, 3],
        composition_offsets: vec![0, 0, 0],
        media_duration: 8,
        presentation_duration: 9,
    };
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1, true),
            test_prepared_sample(1, 1, true),
            test_prepared_sample(2, 1, true),
        ],
        chunk_sample_counts: vec![2, 1],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 8,
        presentation_duration_media: 9,
        edit_media_time: None,
        flat_timing_override: Some(&override_value),
    };

    let duration = fragmented_mehd_duration(4, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 3);
}

#[test]
fn fragmented_mehd_duration_trims_even_full_frame_mp4a_by_one_tick() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_024, true),
            test_prepared_sample(1_024, 1_024, true),
        ],
        chunk_sample_counts: vec![2],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 2_048,
        presentation_duration_media: 2_048,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 2_047);
}

#[test]
fn fragmented_mehd_duration_preserves_terminal_short_frame_mp4a() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"mp4a"), &[]).expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_024, true),
            test_prepared_sample(1_024, 720, true),
        ],
        chunk_sample_counts: vec![2],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 1_744,
        presentation_duration_media: 1_744,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 1_744);
}

#[test]
fn fragmented_mehd_duration_trims_odd_ec3_sample_count_by_one_tick() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"ec-3"), &[]).expect("ec-3 sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_536, true),
            test_prepared_sample(1_536, 1_536, true),
            test_prepared_sample(3_072, 1_536, true),
        ],
        chunk_sample_counts: vec![3],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 4_608,
        presentation_duration_media: 4_608,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(48_000, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 4_607);
}

#[test]
fn fragmented_mehd_duration_preserves_even_ec3_sample_count() {
    let sample_entry_box =
        encode_raw_box(FourCc::from_bytes(*b"ec-3"), &[]).expect("ec-3 sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_536, true),
            test_prepared_sample(1_536, 1_536, true),
        ],
        chunk_sample_counts: vec![2],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 3_072,
        presentation_duration_media: 3_072,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(48_000, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 3_072);
}

#[test]
fn fragmented_mehd_duration_preserves_odd_44100_ec3_sample_count() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"ec-3"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 44_100 << 16,
        ..AudioSampleEntry::default()
    };
    let dec3 = Dec3 {
        data_rate: 192,
        num_ind_sub: 0,
        ec3_substreams: vec![crate::boxes::etsi_ts_102_366::Ec3Substream::default()],
        reserved: Vec::new(),
    };
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&dec3, &[]).expect("dec3"))
            .expect("ec-3 sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_536, true),
            test_prepared_sample(1_536, 1_536, true),
            test_prepared_sample(3_072, 1_536, true),
        ],
        chunk_sample_counts: vec![3],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 4_608,
        presentation_duration_media: 4_608,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 4_608);
}

#[test]
fn fragmented_mehd_duration_preserves_odd_640k_ec3_sample_count() {
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"ec-3"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 48_000 << 16,
        ..AudioSampleEntry::default()
    };
    let dec3 = Dec3 {
        data_rate: 640,
        num_ind_sub: 0,
        ec3_substreams: vec![crate::boxes::etsi_ts_102_366::Ec3Substream::default()],
        reserved: Vec::new(),
    };
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&dec3, &[]).expect("dec3"))
            .expect("ec-3 sample entry");
    let config = MuxTrackConfig::new_audio(1, 48_000, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample(0, 1_536, true),
            test_prepared_sample(1_536, 1_536, true),
            test_prepared_sample(3_072, 1_536, true),
        ],
        chunk_sample_counts: vec![3],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 4_608,
        presentation_duration_media: 4_608,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(48_000, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 4_608);
}

#[test]
fn fragmented_mehd_duration_preserves_even_full_frame_192k_mp4a() {
    let mut esds = crate::boxes::iso14496_14::Esds::default();
    esds.descriptors = vec![
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication: 0x40,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: 2,
            data: vec![0x12, 0x10],
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
    ];
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 44_100 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");
    let config = MuxTrackConfig::new_audio(1, 44_100, sample_entry_box.clone());
    let track = PreparedTrack {
        config: &config,
        sample_entry_box: &sample_entry_box,
        samples: vec![
            test_prepared_sample_with_size(0, 1_024, 548, true),
            test_prepared_sample_with_size(1_024, 1_024, 548, true),
        ],
        chunk_sample_counts: vec![2],
        fragmented_reference_group_fragment_counts: None,
        media_duration: 2_048,
        presentation_duration_media: 2_048,
        edit_media_time: None,
        flat_timing_override: None,
    };

    let duration = fragmented_mehd_duration(44_100, &track).expect("fragmented mehd duration");

    assert_eq!(duration, 2_048);
}

#[test]
fn fragmented_mp4a_sample_entry_sample_rate_falls_back_to_sample_entry_header() {
    let mut esds = Esds::default();
    esds.descriptors = vec![
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_CONFIG_DESCRIPTOR_TAG,
            decoder_config_descriptor: Some(crate::boxes::iso14496_14::DecoderConfigDescriptor {
                object_type_indication: 0x40,
                stream_type: 5,
                reserved: true,
                ..crate::boxes::iso14496_14::DecoderConfigDescriptor::default()
            }),
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
        crate::boxes::iso14496_14::Descriptor {
            tag: crate::boxes::iso14496_14::DECODER_SPECIFIC_INFO_TAG,
            size: 1,
            data: vec![0xff],
            ..crate::boxes::iso14496_14::Descriptor::default()
        },
    ];
    let sample_entry = AudioSampleEntry {
        sample_entry: SampleEntry {
            box_type: FourCc::from_bytes(*b"mp4a"),
            data_reference_index: 1,
        },
        channel_count: 2,
        sample_size: 16,
        sample_rate: 44_100 << 16,
        ..AudioSampleEntry::default()
    };
    let sample_entry_box =
        encode_typed_box(&sample_entry, &encode_typed_box(&esds, &[]).expect("esds"))
            .expect("mp4a sample entry");

    let normalized =
        canonicalize_fragmented_audio_sample_entry_box(&sample_entry_box, false, &[]).unwrap();
    let (entry, _, _) = decode_audio_sample_entry_parts(&normalized).unwrap();
    assert_eq!(entry.sample_rate, 44_100 << 16);
}
