use super::*;

#[test]
fn coordinated_chunk_plans_keep_multi_sample_chunks_contiguous_in_output_order() {
    let plan = plan_staged_media_items_with_coordination(
        vec![
            MuxStagedMediaItem::new(0, 1, 0, 10, 0, 4),
            MuxStagedMediaItem::new(0, 1, 10, 10, 4, 4),
            MuxStagedMediaItem::new(1, 2, 0, 10, 0, 3),
            MuxStagedMediaItem::new(1, 2, 10, 10, 3, 3),
        ],
        MuxInterleavePolicy::DecodeTime,
        vec![
            TrackCoordinationDirective::new(1, vec![2]),
            TrackCoordinationDirective::new(2, vec![2]),
        ],
    )
    .unwrap();

    let planned = plan.planned_items();
    assert_eq!(planned.len(), 4);
    assert_eq!(planned[0].staged().track_id(), 1);
    assert_eq!(planned[1].staged().track_id(), 1);
    assert_eq!(planned[2].staged().track_id(), 2);
    assert_eq!(planned[3].staged().track_id(), 2);
    assert_eq!(planned[0].output_offset(), 0);
    assert_eq!(planned[1].output_offset(), 4);
    assert_eq!(planned[2].output_offset(), 8);
    assert_eq!(planned[3].output_offset(), 11);
}

#[test]
fn chunk_ordinal_interleave_keeps_aligned_chunks_in_source_pair_order() {
    let plan = plan_staged_media_items_with_coordination(
        vec![
            MuxStagedMediaItem::new(0, 1, 0, 10, 0, 4),
            MuxStagedMediaItem::new(0, 1, 10, 10, 4, 4),
            MuxStagedMediaItem::new(0, 1, 20, 10, 8, 4),
            MuxStagedMediaItem::new(0, 1, 30, 10, 12, 4),
            MuxStagedMediaItem::new(1, 2, 0, 10, 0, 3),
            MuxStagedMediaItem::new(1, 2, 15, 10, 3, 3),
            MuxStagedMediaItem::new(1, 2, 31, 10, 6, 3),
        ],
        MuxInterleavePolicy::ChunkOrdinalThenSource,
        vec![
            TrackCoordinationDirective::new(1, vec![1, 1, 1, 1]),
            TrackCoordinationDirective::new(2, vec![1, 1, 1]),
        ],
    )
    .unwrap();

    let track_order = plan
        .planned_items()
        .iter()
        .map(|item| item.staged().track_id())
        .collect::<Vec<_>>();
    assert_eq!(track_order, vec![1, 2, 1, 2, 1, 2, 1]);
}

#[test]
fn buffered_payload_copy_propagates_final_flush_failure() {
    struct FailsOnFlush;
    impl Write for FailsOnFlush {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("late write error"))
        }
    }

    let plan = plan_staged_media_items(
        vec![MuxStagedMediaItem::new(0, 1, 0, 1, 0, 1)],
        MuxInterleavePolicy::DecodeTime,
    )
    .unwrap();
    let mut sources = [std::io::Cursor::new([1])];
    let result = copy_buffered_payloads(&mut sources, FailsOnFlush, &plan);
    assert!(matches!(result, Err(MuxError::Io(error)) if error.to_string() == "late write error"));
}
