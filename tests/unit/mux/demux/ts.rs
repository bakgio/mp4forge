use super::{
    CandidateSample, TRANSPORT_MAX_PCR_90K, TransportTimestampAnchor,
    align_transport_h264_presentation_time,
};

#[test]
fn align_transport_h264_presentation_time_normalizes_pts_wrap_delta() {
    let mut samples = vec![CandidateSample {
        source_index: 0,
        data_offset: 100,
        data_size: 10,
        duration: 3_003,
        composition_time_offset: 0,
        is_sync_sample: true,
    }];
    let mut source_edit_media_time = Some(TRANSPORT_MAX_PCR_90K - 9_009);
    let pts_anchors = vec![TransportTimestampAnchor {
        sample_offset: 100,
        pts_90k: 9_009,
    }];

    align_transport_h264_presentation_time(&mut samples, &mut source_edit_media_time, &pts_anchors)
        .unwrap();

    assert_eq!(samples[0].composition_time_offset, 18_018);
    assert_eq!(source_edit_media_time, Some(9_009));
}

#[test]
fn align_transport_h264_presentation_time_shifts_negative_offsets_positive() {
    let mut samples = vec![CandidateSample {
        source_index: 0,
        data_offset: 100,
        data_size: 10,
        duration: 3_003,
        composition_time_offset: -2_167,
        is_sync_sample: true,
    }];
    let mut source_edit_media_time = Some(1_433);
    let pts_anchors = vec![TransportTimestampAnchor {
        sample_offset: 100,
        pts_90k: 1_433,
    }];

    align_transport_h264_presentation_time(&mut samples, &mut source_edit_media_time, &pts_anchors)
        .unwrap();

    assert_eq!(samples[0].composition_time_offset, 0);
    assert_eq!(source_edit_media_time, Some(3_600));
}

#[test]
fn transport_ac3_keeps_fractional_ticks_across_wrap_and_discontinuity() {
    let samples = (0..80)
        .map(|i| super::StagedSample {
            data_offset: i,
            data_size: 1,
            duration: 1536,
            composition_time_offset: 0,
            is_sync_sample: true,
        })
        .collect();
    let anchors = [
        (0, TRANSPORT_MAX_PCR_90K - 9404),
        (3, 0),
        (6, 9405),
        (9, 300),
        (12, 4_294_817_357),
    ]
    .map(|(sample_offset, pts_90k)| TransportTimestampAnchor {
        sample_offset,
        pts_90k,
    });
    let (_, samples, _) =
        super::build_transport_ac3_packet_anchored_samples("ac3", samples, 44100, &anchors)
            .unwrap();
    assert_eq!(samples.len(), 80);
    assert_eq!(samples.iter().map(|s| s.duration).sum::<u32>(), 250776);
    assert!(samples.iter().all(|s| (3134..=3135).contains(&s.duration)));
}

#[test]
fn transport_wrap_keeps_non_sync_frame_before_keyframe() {
    let mut samples = (0..3)
        .map(|i| CandidateSample {
            source_index: 0,
            data_offset: i,
            data_size: 1,
            duration: 3003,
            composition_time_offset: 0,
            is_sync_sample: i != 1,
        })
        .collect::<Vec<_>>();
    let mut edit = Some(TRANSPORT_MAX_PCR_90K);
    super::normalize_transport_h264_wraparound_samples(&mut samples, &mut edit).unwrap();
    assert_eq!(edit, Some(3003));
    assert_eq!(samples.len(), 3);
    for (index, sample) in samples.iter().enumerate() {
        assert_eq!(sample.data_offset, index as u64);
        assert_eq!(sample.duration, 3003);
        assert_eq!(sample.composition_time_offset, 3003);
    }
}
