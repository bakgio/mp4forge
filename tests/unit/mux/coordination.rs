use super::*;

#[test]
fn duration_chunk_counts_roll_over_at_target_ticks() {
    let counts = build_duration_chunk_sample_counts(7, [10_u32, 10, 10], 15).unwrap();

    assert_eq!(counts, vec![2, 1]);
}

#[test]
fn capped_duration_chunk_counts_split_before_overshoot() {
    let counts =
        build_capped_duration_chunk_sample_counts(7, std::iter::repeat_n(1_024_u32, 45), 22_050)
            .unwrap();

    assert_eq!(counts, vec![21, 21, 3]);
}

#[test]
fn rebalance_small_multi_audio_chunk_counts_only_adjusts_retained_three_chunk_shape() {
    let mut counts = vec![4, 4, 2];

    rebalance_small_multi_audio_chunk_sample_counts(&mut counts);

    assert_eq!(counts, vec![4, 3, 3]);
}

#[test]
fn duration_chunk_counts_honor_negative_start_time_offsets() {
    let counts = build_duration_chunk_sample_counts_with_start_time(
        7,
        std::iter::repeat_n(1_024_u32, 120),
        44_100,
        -1_024,
    )
    .unwrap();

    assert_eq!(counts, vec![45, 43, 32]);
}

#[test]
fn sync_aligned_segment_chunk_counts_use_presentation_starts() {
    let counts = build_sync_aligned_segment_chunk_sample_counts(
        7,
        (0..82).map(|index| {
            let composition_offset = if matches!(index, 0 | 30 | 60) {
                2_002_i64
            } else if index % 2 == 1 {
                3_003_i64
            } else {
                1_001_i64
            };
            (1_001_u32, composition_offset, matches!(index, 0 | 30 | 60))
        }),
        30_000,
        -2_002,
    )
    .unwrap();

    assert_eq!(counts, vec![30, 30, 22]);
}

#[test]
fn coordination_plan_applies_duration_boundaries_to_chunk_ends() {
    let track_plans = [MuxTrackPlan {
        track_id: 7,
        item_count: 3,
        first_decode_time: 0,
        end_decode_time: 30,
    }];
    let plan = MuxCoordinationPlan::from_track_plans(
        &track_plans,
        vec![
            TrackCoordinationDirective::new(7, vec![2, 1])
                .with_duration_boundaries(MuxDurationBoundaryKind::Fragment),
        ],
    )
    .unwrap();

    assert_eq!(plan.chunk_sample_counts(7).unwrap(), &[2, 1]);
    assert_eq!(plan.duration_boundary_after_sample(7, 0), None);
    assert_eq!(
        plan.duration_boundary_after_sample(7, 1),
        Some(MuxDurationBoundaryKind::Fragment)
    );
    assert_eq!(
        plan.duration_boundary_after_sample(7, 2),
        Some(MuxDurationBoundaryKind::Fragment)
    );
}

#[test]
fn fragmented_duration_chunk_counts_emit_fragment_and_segment_groups() {
    let durations = vec![1_536_u32; 375];
    let (fragment_counts, reference_group_fragment_counts) =
        build_fragmented_duration_chunk_sample_counts_with_start_time(
            7, durations, 240_000, 288_000, 0,
        )
        .unwrap();

    assert_eq!(&fragment_counts[..4], &[157, 31, 157, 30]);
    assert_eq!(&reference_group_fragment_counts[..2], &[2, 2]);
    assert_eq!(fragment_counts.iter().copied().sum::<u32>(), 375);
    assert_eq!(
        reference_group_fragment_counts.iter().copied().sum::<u32>() as usize,
        fragment_counts.len()
    );
}

#[test]
fn sync_aligned_fragmented_duration_chunk_counts_wait_for_sync_boundaries() {
    let samples = std::iter::repeat_n((2_048_u32, 0_i64, false), 144)
        .enumerate()
        .map(|(index, (duration, composition_offset, _))| {
            (duration, composition_offset, index % 24 == 0)
        });
    let (fragment_counts, reference_group_fragment_counts) =
        build_sync_aligned_fragmented_duration_chunk_sample_counts(7, samples, 240_000, 288_000, 0)
            .unwrap();

    assert_eq!(fragment_counts, vec![120, 24]);
    assert_eq!(reference_group_fragment_counts, vec![2]);
}

#[test]
fn sync_aligned_fragmented_duration_chunk_counts_honor_negative_start_time() {
    let samples = std::iter::repeat_n((1_024_u32, 0_i64, false), 300)
        .enumerate()
        .map(|(index, (duration, composition_offset, _))| {
            (duration, composition_offset, index % 25 == 0)
        });
    let (fragment_counts, reference_group_fragment_counts) =
        build_sync_aligned_fragmented_duration_chunk_sample_counts(
            7, samples, 240_000, 288_000, -3_072,
        )
        .unwrap();

    assert_eq!(fragment_counts, vec![250, 50]);
    assert_eq!(reference_group_fragment_counts, vec![2]);
}

#[test]
fn fragmented_duration_chunk_counts_honor_negative_start_time_for_segment_rollover() {
    let durations = std::iter::repeat_n(1_024_u32, 303);
    let (fragment_counts, reference_group_fragment_counts) =
        build_fragmented_duration_chunk_sample_counts_with_start_time(
            7, durations, 220_500, 264_600, -2_048,
        )
        .unwrap();

    assert_eq!(&fragment_counts[..3], &[216, 45, 42]);
    assert_eq!(&reference_group_fragment_counts[..2], &[2, 1]);
}
