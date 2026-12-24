use super::*;
use crate::mux::{
    MuxDurationBoundaryKind, MuxInterleavePolicy, MuxStagedMediaItem, TrackCoordinationDirective,
    plan_staged_media_items, plan_staged_media_items_with_coordination,
};

#[test]
fn event_graph_emits_streams_samples_track_drains_and_plan_end() {
    let plan = plan_staged_media_items(
        vec![
            MuxStagedMediaItem::new(0, 2, 10, 4, 13, 2),
            MuxStagedMediaItem::new(1, 1, 0, 5, 4, 4).with_sync_sample(true),
            MuxStagedMediaItem::new(0, 2, 0, 4, 4, 5).with_composition_time_offset(2),
        ],
        MuxInterleavePolicy::DecodeTime,
    )
    .unwrap();

    let events = plan.event_graph().events.as_slice();
    assert!(matches!(
        &events[0],
        MuxEvent::StreamDescription(MuxStreamDescription {
            stream_index: 0,
            track_id: 1,
            item_count: 1,
            first_decode_time: 0,
            end_decode_time: 5,
            first_output_offset: 5,
            end_output_offset: 9,
        })
    ));
    assert!(matches!(
        &events[1],
        MuxEvent::StreamDescription(MuxStreamDescription {
            stream_index: 1,
            track_id: 2,
            item_count: 2,
            first_decode_time: 0,
            end_decode_time: 14,
            first_output_offset: 0,
            end_output_offset: 11,
        })
    ));
    assert!(matches!(
        &events[2],
        MuxEvent::Sample(MuxSampleEvent {
            stream_index: 1,
            sample_index_in_stream: 0,
            planned_item,
        }) if planned_item.output_offset() == 0
    ));
    assert!(matches!(
        &events[3],
        MuxEvent::Sample(MuxSampleEvent {
            stream_index: 0,
            sample_index_in_stream: 0,
            planned_item,
        }) if planned_item.output_offset() == 5
    ));
    assert!(matches!(
        &events[4],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::TrackDrain,
            stream_index: Some(0),
            track_id: Some(1),
            output_offset: 9,
            decode_time: 5,
        })
    ));
    assert!(matches!(
        &events[5],
        MuxEvent::Sample(MuxSampleEvent {
            stream_index: 1,
            sample_index_in_stream: 1,
            planned_item,
        }) if planned_item.output_offset() == 9
    ));
    assert!(matches!(
        &events[6],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::TrackDrain,
            stream_index: Some(1),
            track_id: Some(2),
            output_offset: 11,
            decode_time: 14,
        })
    ));
    assert!(matches!(
        &events[7],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::PlanEnd,
            stream_index: None,
            track_id: None,
            output_offset: 11,
            decode_time: 14,
        })
    ));
}

#[test]
fn event_cursor_skips_non_sample_events_when_asked_for_samples() {
    let plan = plan_staged_media_items(
        vec![
            MuxStagedMediaItem::new(0, 1, 0, 4, 4, 5),
            MuxStagedMediaItem::new(1, 2, 5, 4, 4, 4),
        ],
        MuxInterleavePolicy::DecodeTime,
    )
    .unwrap();

    let mut cursor = plan.event_graph().cursor();

    let first = cursor.next_sample().unwrap();
    assert_eq!(first.stream_index, 0);
    assert_eq!(first.sample_index_in_stream, 0);
    assert_eq!(first.planned_item.output_offset(), 0);

    let second = cursor.next_sample().unwrap();
    assert_eq!(second.stream_index, 1);
    assert_eq!(second.sample_index_in_stream, 0);
    assert_eq!(second.planned_item.output_offset(), 5);

    assert!(cursor.next_sample().is_none());
}

#[test]
fn event_graph_emits_duration_boundaries_from_coordination() {
    let plan = plan_staged_media_items_with_coordination(
        vec![
            MuxStagedMediaItem::new(0, 7, 0, 10, 0, 3),
            MuxStagedMediaItem::new(0, 7, 10, 10, 3, 3),
            MuxStagedMediaItem::new(0, 7, 20, 10, 6, 3),
        ],
        MuxInterleavePolicy::DecodeTime,
        vec![
            TrackCoordinationDirective::new(7, vec![2, 1])
                .with_duration_boundaries(MuxDurationBoundaryKind::Fragment),
        ],
    )
    .unwrap();

    let events = plan.event_graph().events.as_slice();
    assert!(matches!(
        &events[3],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::FragmentBoundary,
            stream_index: Some(0),
            track_id: Some(7),
            output_offset: 6,
            decode_time: 20,
        })
    ));
    assert!(matches!(
        &events[5],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::FragmentBoundary,
            stream_index: Some(0),
            track_id: Some(7),
            output_offset: 9,
            decode_time: 30,
        })
    ));
    assert!(matches!(
        &events[6],
        MuxEvent::Boundary(MuxBoundaryEvent {
            kind: MuxBoundaryEventKind::TrackDrain,
            stream_index: Some(0),
            track_id: Some(7),
            output_offset: 9,
            decode_time: 30,
        })
    ));
}
