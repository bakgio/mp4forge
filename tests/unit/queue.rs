use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TestWorkItem {
    queue_order_key: u64,
    queue_range_start: u64,
    auxiliary_info_span: Option<QueueAuxiliaryInfoSpan>,
}

impl QueueWorkItem for TestWorkItem {
    fn queue_order_key(&self) -> u64 {
        self.queue_order_key
    }

    fn auxiliary_info_span(&self) -> Option<QueueAuxiliaryInfoSpan> {
        self.auxiliary_info_span
    }
}

impl QueueRangeWorkItem for TestWorkItem {
    fn queue_range_start(&self) -> u64 {
        self.queue_range_start
    }

    fn queue_range_size(&self) -> u64 {
        4
    }
}

#[test]
fn ordered_work_queue_sorts_items_and_preserves_first_auxiliary_stage_order() {
    let queue = OrderedWorkQueue::new(vec![
        TestWorkItem {
            queue_order_key: 44,
            queue_range_start: 44,
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 20,
                size: 8,
            }),
        },
        TestWorkItem {
            queue_order_key: 12,
            queue_range_start: 12,
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 20,
                size: 8,
            }),
        },
        TestWorkItem {
            queue_order_key: 31,
            queue_range_start: 31,
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 8,
                size: 4,
            }),
        },
    ]);

    assert_eq!(
        queue
            .items
            .iter()
            .map(|item| item.queue_order_key)
            .collect::<Vec<_>>(),
        vec![12, 31, 44]
    );
    assert_eq!(
        queue.auxiliary_info_spans,
        vec![
            QueueAuxiliaryInfoSpan {
                absolute_offset: 20,
                size: 8,
            },
            QueueAuxiliaryInfoSpan {
                absolute_offset: 8,
                size: 4,
            },
        ]
    );
}

#[test]
fn decryptor_reuse_cache_reuses_existing_entries_for_the_same_key() {
    let mut cache = DecryptorReuseCache::new();
    let key = DecryptorReuseKey::new(FourCc::from_bytes(*b"cenc"), [0x11; 16]);

    *cache.touch_or_insert_with(key, || 1_u32) += 1;
    *cache.touch_or_insert_with(key, || 9_u32) += 1;

    assert_eq!(cache.entries.len(), 1);
    assert_eq!(cache.entries.get(&key), Some(&3_u32));
}

#[test]
fn range_queue_parser_emits_copy_gaps_work_items_and_tail() {
    let queue = OrderedWorkQueue::new(vec![
        TestWorkItem {
            queue_order_key: 12,
            queue_range_start: 12,
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 4,
                size: 2,
            }),
        },
        TestWorkItem {
            queue_order_key: 24,
            queue_range_start: 24,
            auxiliary_info_span: None,
        },
    ]);
    let mut parser = RangeQueueParser::new(Some(&queue), 8, 32);

    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::AuxiliaryInfo(&[QueueAuxiliaryInfoSpan {
            absolute_offset: 4,
            size: 2,
        }])
    );
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 8, size: 4 }
    );
    match parser.next_stage().unwrap() {
        RangeQueueParserStage::WorkItem(item) => assert_eq!(item.queue_order_key, 12),
        other => panic!("unexpected range queue stage: {other:?}"),
    }
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 16, size: 8 }
    );
    match parser.next_stage().unwrap() {
        RangeQueueParserStage::WorkItem(item) => assert_eq!(item.queue_order_key, 24),
        other => panic!("unexpected range queue stage: {other:?}"),
    }
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 28, size: 4 }
    );
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::Complete
    );
}

#[test]
fn range_queue_parser_rejects_overlapping_work_item_ranges() {
    let queue = OrderedWorkQueue::new(vec![
        TestWorkItem {
            queue_order_key: 12,
            queue_range_start: 12,
            auxiliary_info_span: None,
        },
        TestWorkItem {
            queue_order_key: 14,
            queue_range_start: 14,
            auxiliary_info_span: None,
        },
    ]);
    let mut parser = RangeQueueParser::new(Some(&queue), 8, 24);

    assert!(matches!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::AuxiliaryInfo(_)
    ));
    assert!(matches!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 8, size: 4 }
    ));
    assert!(matches!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::WorkItem(_)
    ));
    assert_eq!(
        parser.next_stage().unwrap_err(),
        RangeQueueParserError::OverlappingWorkItemRange {
            next_start: 14,
            cursor: 16,
        }
    );
}

#[test]
fn range_queue_parser_uses_range_order_even_when_queue_order_differs() {
    let queue = OrderedWorkQueue::new(vec![
        TestWorkItem {
            queue_order_key: 10,
            queue_range_start: 24,
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 6,
                size: 2,
            }),
        },
        TestWorkItem {
            queue_order_key: 20,
            queue_range_start: 12,
            auxiliary_info_span: None,
        },
    ]);
    let mut parser = RangeQueueParser::new(Some(&queue), 8, 32);

    assert!(matches!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::AuxiliaryInfo(_)
    ));
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 8, size: 4 }
    );
    match parser.next_stage().unwrap() {
        RangeQueueParserStage::WorkItem(item) => {
            assert_eq!(item.queue_order_key, 20);
            assert_eq!(item.queue_range_start, 12);
        }
        other => panic!("unexpected range queue stage: {other:?}"),
    }
    assert_eq!(
        parser.next_stage().unwrap(),
        RangeQueueParserStage::CopyRange { start: 16, size: 8 }
    );
    match parser.next_stage().unwrap() {
        RangeQueueParserStage::WorkItem(item) => {
            assert_eq!(item.queue_order_key, 10);
            assert_eq!(item.queue_range_start, 24);
        }
        other => panic!("unexpected range queue stage: {other:?}"),
    }
}

#[test]
fn raw_offset_queue_reads_and_trims_buffered_ranges() {
    let mut queue = RawOffsetQueue::new(100);
    queue.push_bytes(&[1, 2, 3, 4, 5, 6]);

    let copied = queue.with_range_bytes(102, 3, <[u8]>::to_vec).unwrap();
    assert_eq!(copied, vec![3, 4, 5]);
    assert_eq!(queue.head(), 100);
    assert_eq!(queue.tail(), 106);

    queue.trim_to(104).unwrap();
    assert_eq!(queue.head(), 104);
    assert_eq!(queue.tail(), 106);
    assert_eq!(queue.bytes.len(), 2);

    let remaining = queue.with_range_bytes(104, 2, <[u8]>::to_vec).unwrap();
    assert_eq!(remaining, vec![5, 6]);
}

#[test]
fn raw_offset_queue_rejects_cleared_and_unbuffered_ranges() {
    let mut queue = RawOffsetQueue::new(40);
    queue.push_bytes(&[7, 8, 9, 10]);
    queue.trim_to(42).unwrap();

    assert_eq!(
        queue.with_range_bytes(41, 1, <[u8]>::to_vec).unwrap_err(),
        RawOffsetQueueError::RequestedClearedRange {
            start: 41,
            head: 42
        }
    );
    assert_eq!(
        queue.with_range_bytes(44, 2, <[u8]>::to_vec).unwrap_err(),
        RawOffsetQueueError::RequestedUnbufferedRange { end: 46, tail: 44 }
    );
    assert_eq!(
        queue.trim_to(45).unwrap_err(),
        RawOffsetQueueError::TrimBeyondTail {
            target: 45,
            tail: 44
        }
    );
}
