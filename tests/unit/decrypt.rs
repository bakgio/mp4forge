use super::*;
#[path = "../support/mod.rs"]
mod test_support;

use crate::boxes::iso14496_12::StscEntry;
use std::cmp;
use std::fs;
use std::io::Cursor;
#[cfg(feature = "async")]
use std::pin::Pin;
#[cfg(feature = "async")]
use std::task::{Context, Poll};

use test_support::{
    build_oma_dcf_broader_movie_fixture, common_encryption_fragment_fixture,
    common_encryption_multi_track_fixture,
};
#[cfg(feature = "async")]
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};

struct LimitedReadCursor {
    inner: Cursor<Vec<u8>>,
    readable_limit: u64,
}

impl LimitedReadCursor {
    fn with_unreadable_trailing_box(init_bytes: &[u8]) -> Self {
        let trailing_box = [
            0_u8, 0, 0, 16, b'f', b'r', b'e', b'e', 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut bytes = init_bytes.to_vec();
        bytes.extend_from_slice(&trailing_box);
        Self {
            inner: Cursor::new(bytes),
            readable_limit: u64::try_from(init_bytes.len() + 8).unwrap(),
        }
    }
}

impl Read for LimitedReadCursor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let position = self.inner.position();
        if position >= self.readable_limit {
            return Err(std::io::Error::other(
                "attempted to read unreadable trailing fragments-info bytes",
            ));
        }
        let remaining = usize::try_from(self.readable_limit - position).unwrap();
        let allowed = cmp::min(buf.len(), remaining);
        std::io::Read::read(&mut self.inner, &mut buf[..allowed])
    }
}

impl Seek for LimitedReadCursor {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        std::io::Seek::seek(&mut self.inner, pos)
    }
}

#[cfg(feature = "async")]
impl AsyncRead for LimitedReadCursor {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let position = self.inner.position();
        if position >= self.readable_limit && buf.remaining() > 0 {
            return Poll::Ready(Err(std::io::Error::other(
                "attempted to read unreadable trailing fragments-info bytes",
            )));
        }
        let remaining = usize::try_from(self.readable_limit.saturating_sub(position)).unwrap();
        let allowed = cmp::min(buf.remaining(), remaining);
        let filled_before = buf.filled().len();
        let mut scratch = vec![0_u8; allowed];
        let read = std::io::Read::read(&mut self.inner, &mut scratch)?;
        buf.put_slice(&scratch[..read]);
        debug_assert_eq!(buf.filled().len(), filled_before + read);
        Poll::Ready(Ok(()))
    }
}

#[cfg(feature = "async")]
impl AsyncSeek for LimitedReadCursor {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> std::io::Result<()> {
        std::io::Seek::seek(&mut self.inner, position)?;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<u64>> {
        Poll::Ready(Ok(self.inner.position()))
    }
}

fn decrypt_stream_to_bytes(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info: Option<&[u8]>,
) -> Result<Vec<u8>, DecryptError> {
    let mut input_reader = Cursor::new(input);
    let mut output_writer = Cursor::new(Vec::new());
    let mut fragments_info_reader = fragments_info.map(Cursor::new);
    let fragments_info_reader = fragments_info_reader
        .as_mut()
        .map(|reader| reader as &mut dyn SyncReadSeek);
    let mut reporter = ProgressReporter::new(None::<fn(DecryptProgress)>);
    decrypt_sync_stream_with_optional_progress(
        &mut input_reader,
        &mut output_writer,
        fragments_info_reader,
        options,
        &mut reporter,
    )?;
    Ok(output_writer.into_inner())
}

fn decrypt_stream_to_bytes_with_fragments_reader(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info_reader: Option<&mut dyn SyncReadSeek>,
) -> Result<Vec<u8>, DecryptError> {
    let mut input_reader = Cursor::new(input);
    let mut output_writer = Cursor::new(Vec::new());
    let mut reporter = ProgressReporter::new(None::<fn(DecryptProgress)>);
    decrypt_sync_stream_with_optional_progress(
        &mut input_reader,
        &mut output_writer,
        fragments_info_reader,
        options,
        &mut reporter,
    )?;
    Ok(output_writer.into_inner())
}

fn build_common_encryption_plan_for_bytes(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info: Option<&[u8]>,
) -> Result<CommonEncryptionStreamPlan, DecryptError> {
    let mut reader = Cursor::new(input);
    let root_boxes = read_root_box_infos_from_reader(&mut reader)?;
    let layout = classify_decrypt_input_from_reader(&mut reader, &root_boxes)?;
    build_common_encryption_stream_plan(
        &mut reader,
        &root_boxes,
        layout,
        options.keys(),
        fragments_info,
    )
}

fn decrypt_stream_to_bytes_non_seekable(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info: Option<&[u8]>,
) -> Result<Vec<u8>, DecryptError> {
    let plan = build_common_encryption_plan_for_bytes(input, options, fragments_info)?;
    let mut input_reader = input;
    let mut output = Vec::new();
    execute_common_encryption_stream_plan_non_seekable(&mut input_reader, &mut output, &plan)?;
    Ok(output)
}

#[cfg(feature = "async")]
async fn decrypt_stream_to_bytes_non_seekable_async(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info: Option<&[u8]>,
) -> Result<Vec<u8>, DecryptError> {
    let plan = build_common_encryption_plan_for_bytes(input, options, fragments_info)?;
    let mut input_reader = Cursor::new(input.to_vec());
    let mut output = Cursor::new(Vec::new());
    execute_common_encryption_stream_plan_non_seekable_async(&mut input_reader, &mut output, &plan)
        .await?;
    Ok(output.into_inner())
}

#[cfg(feature = "async")]
async fn decrypt_stream_to_bytes_with_fragments_reader_async(
    input: &[u8],
    options: &DecryptOptions,
    fragments_info_reader: Option<&mut dyn AsyncReadSeek>,
) -> Result<Vec<u8>, DecryptError> {
    let mut input_reader = Cursor::new(input.to_vec());
    let mut output_writer = Cursor::new(Vec::new());
    let mut reporter = ProgressReporter::new(None::<fn(DecryptProgress)>);
    decrypt_async_stream_with_optional_progress(
        &mut input_reader,
        &mut output_writer,
        fragments_info_reader,
        options,
        &mut reporter,
    )
    .await?;
    Ok(output_writer.into_inner())
}

#[test]
fn compute_track_chunks_preserves_non_default_sample_description_indices() {
    let mut stsc = Stsc::default();
    stsc.entry_count = 2;
    stsc.entries = vec![
        StscEntry {
            first_chunk: 1,
            samples_per_chunk: 2,
            sample_description_index: 1,
        },
        StscEntry {
            first_chunk: 2,
            samples_per_chunk: 1,
            sample_description_index: 2,
        },
    ];

    let mut stco = Stco::default();
    stco.entry_count = 2;
    stco.chunk_offset = vec![100, 200];
    let chunk_offsets = ChunkOffsetBoxState::Stco {
        info: BoxInfo::new(STCO, 16),
        box_value: stco,
    };

    let chunks = compute_track_chunks(7, &stsc, &chunk_offsets, &[11, 12, 13]).unwrap();

    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].offset, 100);
    assert_eq!(chunks[0].sample_sizes, vec![11, 12]);
    assert_eq!(chunks[0].sample_description_index, 1);
    assert_eq!(chunks[1].offset, 200);
    assert_eq!(chunks[1].sample_sizes, vec![13]);
    assert_eq!(chunks[1].sample_description_index, 2);
}

#[test]
fn compute_track_chunks_rejects_zero_sample_description_index() {
    let mut stsc = Stsc::default();
    stsc.entry_count = 1;
    stsc.entries = vec![StscEntry {
        first_chunk: 1,
        samples_per_chunk: 1,
        sample_description_index: 0,
    }];

    let mut stco = Stco::default();
    stco.entry_count = 1;
    stco.chunk_offset = vec![100];
    let chunk_offsets = ChunkOffsetBoxState::Stco {
        info: BoxInfo::new(STCO, 12),
        box_value: stco,
    };

    let error = compute_track_chunks(7, &stsc, &chunk_offsets, &[11]).unwrap_err();

    assert!(
        error.to_string().contains("sample-description index 0"),
        "unexpected error: {error}"
    );
}

#[test]
fn sync_stream_core_decrypts_retained_common_encryption_file() {
    let fixture = common_encryption_multi_track_fixture();
    let encrypted = fs::read(&fixture.encrypted_path).unwrap();
    let expected = fs::read(&fixture.decrypted_path).unwrap();

    let output = decrypt_stream_to_bytes(
        &encrypted,
        &DecryptOptions::new()
            .with_key(fixture.keys[0])
            .with_key(fixture.keys[1]),
        None,
    )
    .unwrap();

    assert_eq!(output, expected);
}

#[test]
fn sync_stream_core_decrypts_retained_common_encryption_file_from_non_seekable_input() {
    let fixture = common_encryption_multi_track_fixture();
    let encrypted = fs::read(&fixture.encrypted_path).unwrap();
    let expected = fs::read(&fixture.decrypted_path).unwrap();

    let output = decrypt_stream_to_bytes_non_seekable(
        &encrypted,
        &DecryptOptions::new()
            .with_key(fixture.keys[0])
            .with_key(fixture.keys[1]),
        None,
    )
    .unwrap();

    assert_eq!(output, expected);
}

#[test]
fn sync_stream_core_decrypts_retained_standalone_fragment_with_seekable_fragments_info() {
    let fixture = common_encryption_fragment_fixture("cenc-single", "video");
    let encrypted = fs::read(&fixture.encrypted_segment_path).unwrap();
    let expected = fixture.expected_segment();
    let fragments_info = fs::read(&fixture.fragments_info_path).unwrap();

    let output = decrypt_stream_to_bytes(
        &encrypted,
        &DecryptOptions::new().with_key(fixture.keys[0]),
        Some(&fragments_info),
    )
    .unwrap();

    assert_eq!(output, expected);
}

#[test]
fn sync_stream_core_only_reads_init_boxes_from_seekable_fragments_info_reader() {
    let fixture = common_encryption_fragment_fixture("cenc-single", "video");
    let encrypted = fs::read(&fixture.encrypted_segment_path).unwrap();
    let expected = fixture.expected_segment();
    let fragments_info = fs::read(&fixture.fragments_info_path).unwrap();
    let mut fragments_reader = LimitedReadCursor::with_unreadable_trailing_box(&fragments_info);

    let output = decrypt_stream_to_bytes_with_fragments_reader(
        &encrypted,
        &DecryptOptions::new().with_key(fixture.keys[0]),
        Some(&mut fragments_reader),
    )
    .unwrap();

    assert_eq!(output, expected);
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_stream_core_decrypts_retained_standalone_fragment_from_non_seekable_input() {
    let fixture = common_encryption_fragment_fixture("cenc-single", "video");
    let encrypted = fs::read(&fixture.encrypted_segment_path).unwrap();
    let expected = fixture.expected_segment();
    let fragments_info = fs::read(&fixture.fragments_info_path).unwrap();

    let output = decrypt_stream_to_bytes_non_seekable_async(
        &encrypted,
        &DecryptOptions::new().with_key(fixture.keys[0]),
        Some(&fragments_info),
    )
    .await
    .unwrap();

    assert_eq!(output, expected);
}

#[cfg(feature = "async")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_stream_core_only_reads_init_boxes_from_seekable_fragments_info_reader() {
    let fixture = common_encryption_fragment_fixture("cenc-single", "video");
    let encrypted = fs::read(&fixture.encrypted_segment_path).unwrap();
    let expected = fixture.expected_segment();
    let fragments_info = fs::read(&fixture.fragments_info_path).unwrap();
    let mut fragments_reader = LimitedReadCursor::with_unreadable_trailing_box(&fragments_info);

    let output = decrypt_stream_to_bytes_with_fragments_reader_async(
        &encrypted,
        &DecryptOptions::new().with_key(fixture.keys[0]),
        Some(&mut fragments_reader),
    )
    .await
    .unwrap();

    assert_eq!(output, expected);
}

#[test]
fn sync_stream_core_keeps_broader_protected_movie_layout_parity() {
    let fixture = build_oma_dcf_broader_movie_fixture();

    let output = decrypt_stream_to_bytes(
        &fixture.encrypted,
        &DecryptOptions::new().with_key(fixture.keys[0]),
        None,
    )
    .unwrap();

    assert_eq!(output, fixture.decrypted);
}

#[test]
fn empty_senc_checks_auxiliary_sizes_offsets_and_group_keys() {
    use crate::boxes::iso14496_12::{SbgpEntry, SeigEntry};

    let senc = Senc::default();
    let mut tenc = Tenc::default();
    tenc.default_is_protected = 1;
    tenc.default_constant_iv_size = 16;
    tenc.default_constant_iv = vec![1; 16];
    let mut saiz = Saiz::default();
    saiz.sample_count = 2;
    saiz.sample_info_size = vec![0, 0];
    let context = SampleEncryptionContext {
        tenc: Some(&tenc),
        saiz: Some(&saiz),
        ..Default::default()
    };
    let resolved = resolve_implicit_cbcs_samples(&senc, context, None, 2).unwrap();
    assert_eq!(resolved.samples.len(), 2);
    assert!(senc.samples.is_empty());
    assert_eq!(senc.sample_count, 0);
    assert!(matches!(
        resolve_implicit_cbcs_samples(&senc, context, None, 1),
        Err(DecryptRewriteError::Resolve(
            ResolveSampleEncryptionError::InvalidSaizLayout { .. }
        ))
    ));

    let mut saio = Saio::default();
    saio.entry_count = 1;
    saio.offset_v0 = vec![24];
    assert!(matches!(
        resolve_implicit_cbcs_samples(&senc, context, Some(&saio), 2),
        Err(DecryptRewriteError::InvalidLayout { reason }) if reason.contains("offsets")
    ));

    let mut sgpd = Sgpd::default();
    sgpd.grouping_type = SEIG;
    sgpd.entry_count = 1;
    sgpd.seig_entries = vec![SeigEntry {
        is_protected: 1,
        constant_iv_size: 16,
        constant_iv: vec![2; 16],
        kid: [3; 16],
        ..Default::default()
    }];
    let mut sbgp = Sbgp::default();
    sbgp.grouping_type = u32::from_be_bytes(*b"seig");
    sbgp.entries = vec![SbgpEntry {
        sample_count: 1,
        group_description_index: 65537,
    }];
    let grouped = SampleEncryptionContext {
        sgpd: Some(&sgpd),
        sbgp: Some(&sbgp),
        ..context
    };
    assert!(matches!(
        resolve_implicit_cbcs_samples(&senc, grouped, None, 2),
        Err(DecryptRewriteError::InvalidLayout { reason }) if reason.contains("KID")
    ));
}

#[test]
fn compute_fragment_auxiliary_info_spans_chains_single_saio_entry_across_runs() {
    let mut saio = Saio::default();
    saio.entry_count = 1;
    saio.offset_v0 = vec![24];

    let mut first_trun = Trun::default();
    first_trun.sample_count = 2;
    let mut second_trun = Trun::default();
    second_trun.sample_count = 1;

    let samples = [
        ResolvedSampleEncryptionSample {
            sample_index: 1,
            metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
            is_protected: true,
            crypt_byte_block: 0,
            skip_byte_block: 0,
            per_sample_iv_size: Some(8),
            initialization_vector: &[],
            constant_iv: None,
            kid: [0; 16],
            subsamples: &[],
            auxiliary_info_size: 10,
        },
        ResolvedSampleEncryptionSample {
            sample_index: 2,
            metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
            is_protected: true,
            crypt_byte_block: 0,
            skip_byte_block: 0,
            per_sample_iv_size: Some(8),
            initialization_vector: &[],
            constant_iv: None,
            kid: [0; 16],
            subsamples: &[],
            auxiliary_info_size: 6,
        },
        ResolvedSampleEncryptionSample {
            sample_index: 3,
            metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
            is_protected: true,
            crypt_byte_block: 0,
            skip_byte_block: 0,
            per_sample_iv_size: Some(8),
            initialization_vector: &[],
            constant_iv: None,
            kid: [0; 16],
            subsamples: &[],
            auxiliary_info_size: 12,
        },
    ];

    let spans = compute_fragment_auxiliary_info_spans(
        100,
        Some(&saio),
        &[first_trun, second_trun],
        &samples,
    )
    .unwrap();

    assert_eq!(
        spans,
        vec![
            Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 124,
                size: 16,
            }),
            Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 140,
                size: 12,
            }),
        ]
    );
}

#[test]
fn queue_common_encryption_mdat_edits_use_earliest_relevant_offsets_without_reordering_sample_writes()
 {
    let edits = vec![
        CommonEncryptionSampleEdit {
            absolute_offset: 400,
            sample_size: 16,
            track_id: 1,
            scheme_type: CENC,
            content_key: [0x11; 16],
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 300,
                size: 24,
            }),
            sample: OwnedResolvedSampleEncryptionSample {
                sample_index: 1,
                metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
                is_protected: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: Some(8),
                initialization_vector: Vec::new(),
                constant_iv: None,
                kid: [0; 16],
                subsamples: Vec::new(),
                auxiliary_info_size: 16,
            },
        },
        CommonEncryptionSampleEdit {
            absolute_offset: 350,
            sample_size: 16,
            track_id: 1,
            scheme_type: CENC,
            content_key: [0x11; 16],
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 600,
                size: 24,
            }),
            sample: OwnedResolvedSampleEncryptionSample {
                sample_index: 2,
                metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
                is_protected: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: Some(8),
                initialization_vector: Vec::new(),
                constant_iv: None,
                kid: [0; 16],
                subsamples: Vec::new(),
                auxiliary_info_size: 8,
            },
        },
    ];

    let queued = queue_common_encryption_mdat_edits(BTreeMap::from([(200_u64, edits)]));
    let queue = queued.get(&200).unwrap();

    assert_eq!(
        queue
            .items()
            .iter()
            .map(|edit| edit.absolute_offset)
            .collect::<Vec<_>>(),
        vec![400, 350]
    );
    assert_eq!(
        queue.auxiliary_info_spans(),
        &[
            QueueAuxiliaryInfoSpan {
                absolute_offset: 300,
                size: 24,
            },
            QueueAuxiliaryInfoSpan {
                absolute_offset: 600,
                size: 24,
            },
        ]
    );

    let payload_start = 320;
    let payload_end = 420;
    let mut parser = RangeQueueParser::new(Some(queue), payload_start, payload_end);
    let mut work_item_offsets = Vec::new();
    loop {
        match parser.next_stage().unwrap() {
            RangeQueueParserStage::AuxiliaryInfo(..) | RangeQueueParserStage::CopyRange { .. } => {}
            RangeQueueParserStage::WorkItem(item) => work_item_offsets.push(item.absolute_offset),
            RangeQueueParserStage::Complete => break,
        }
    }
    assert_eq!(work_item_offsets, vec![350, 400]);
}

#[test]
fn auxiliary_info_stage_builds_live_sample_state_cache_for_fragmented_decrypt() {
    let edits = vec![
        CommonEncryptionSampleEdit {
            absolute_offset: 400,
            sample_size: 16,
            track_id: 7,
            scheme_type: CENC,
            content_key: [0x11; 16],
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 300,
                size: 24,
            }),
            sample: OwnedResolvedSampleEncryptionSample {
                sample_index: 1,
                metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
                is_protected: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: Some(8),
                initialization_vector: Vec::new(),
                constant_iv: None,
                kid: [0; 16],
                subsamples: Vec::new(),
                auxiliary_info_size: 16,
            },
        },
        CommonEncryptionSampleEdit {
            absolute_offset: 500,
            sample_size: 16,
            track_id: 7,
            scheme_type: CENC,
            content_key: [0x11; 16],
            auxiliary_info_span: Some(QueueAuxiliaryInfoSpan {
                absolute_offset: 300,
                size: 24,
            }),
            sample: OwnedResolvedSampleEncryptionSample {
                sample_index: 2,
                metadata_source: ResolvedSampleEncryptionSource::TrackEncryptionBox,
                is_protected: true,
                crypt_byte_block: 0,
                skip_byte_block: 0,
                per_sample_iv_size: Some(8),
                initialization_vector: Vec::new(),
                constant_iv: None,
                kid: [0; 16],
                subsamples: Vec::new(),
                auxiliary_info_size: 8,
            },
        },
    ];

    let queue = OrderedWorkQueue::new(edits);
    let mut cache =
        ActiveAuxiliaryInfoCache::stage(Some(&queue), queue.auxiliary_info_spans()).unwrap();
    let edits = queue.items();

    let first = cache.resolved_sample_for_edit(&edits[0]).unwrap();
    assert_eq!(first.sample_index, 1);
    let second = cache.resolved_sample_for_edit(&edits[1]).unwrap();
    assert_eq!(second.sample_index, 2);
    cache.finish().unwrap();
}
