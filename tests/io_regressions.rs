use std::io::{self, Cursor, Seek, Write};

use mp4forge::FourCc;
use mp4forge::bitio::BitWriter;
use mp4forge::boxes::iso14496_12::Ftyp;
use mp4forge::cli::{dispatch, divide, edit};
use mp4forge::probe::{self, probe_bytes};
use mp4forge::rewrite::{rewrite_box_as_bytes, rewrite_boxes_as};
use mp4forge::walk::BoxPath;

const AUDIO: &[u8] = include_bytes!("fixtures/aac_audio.mp4");
const FRAGMENTED: &[u8] = include_bytes!("fixtures/sample_fragmented.mp4");

fn brand_path() -> BoxPath {
    BoxPath::from([FourCc::from_bytes(*b"ftyp")])
}

fn append_brand(ftyp: &mut Ftyp) {
    ftyp.add_compatible_brand(FourCc::from_bytes(*b"iso6"));
}

fn assert_audio_layout(result: &[u8]) {
    let source = probe_bytes(AUDIO).unwrap();
    let output = probe_bytes(result).unwrap();
    let original = source.tracks[0].chunks[0].data_offset;
    let moved = output.tracks[0].chunks[0].data_offset;
    assert_eq!(moved, original + 4);
    assert_eq!(&result[moved as usize..], &AUDIO[original as usize..]);
}

#[test]
fn growing_then_shrinking_a_brand_list_relocates_chunk_offsets() {
    let result = rewrite_box_as_bytes(AUDIO, brand_path(), append_brand).unwrap();
    assert_audio_layout(&result);
    let restored = rewrite_box_as_bytes(&result, brand_path(), |ftyp: &mut Ftyp| {
        ftyp.remove_compatible_brand(FourCc::from_bytes(*b"iso6"));
    })
    .unwrap();
    assert_eq!(restored, AUDIO);
}

#[cfg(feature = "async")]
#[tokio::test]
async fn async_rewrite_relocates_and_restores_end_position() {
    let mut output = Cursor::new(Vec::new());
    let mut input = Cursor::new(AUDIO);
    mp4forge::rewrite::rewrite_box_as_async(&mut input, &mut output, brand_path(), append_brand)
        .await
        .unwrap();
    assert_eq!(output.position(), output.get_ref().len() as u64);
    assert_eq!(input.position(), AUDIO.len() as u64);
    assert_audio_layout(output.get_ref());
}

#[derive(Default)]
struct FailingFlush(Cursor<Vec<u8>>);

impl Write for FailingFlush {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("final flush"))
    }
}
impl Seek for FailingFlush {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

#[test]
fn writer_consuming_helpers_propagate_final_flush_errors() {
    let mut input = Cursor::new(AUDIO);
    assert!(rewrite_boxes_as(&mut input, FailingFlush::default(), &[], append_brand).is_err());
    assert!(
        edit::edit_reader(
            &mut input,
            FailingFlush::default(),
            &edit::EditOptions::default()
        )
        .is_err()
    );
    assert!(mp4forge::codec::marshal(FailingFlush::default(), &Ftyp::default(), None).is_err());
}

#[test]
fn retry_last_bit_after_io_failure() {
    #[derive(Default)]
    struct Once(bool, Vec<u8>);
    impl Write for Once {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if !self.0 {
                self.0 = true;
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.1.write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut writer = BitWriter::new(Once::default());
    writer.write_bits(&[0x55], 7).unwrap();
    assert!(writer.write_bit(true).is_err());
    writer.write_bit(false).unwrap();
    assert_eq!(writer.into_inner().unwrap().1, [0xaa]);
}

#[cfg(feature = "async")]
#[tokio::test]
async fn retry_last_bit_after_cancellation() {
    use mp4forge::bitio::AsyncBitWriter;
    use std::task::Poll;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut sink, mut source) = tokio::io::duplex(1);
    sink.write_all(&[0]).await.unwrap();
    let mut writer = AsyncBitWriter::new(sink);
    writer.write_bits(&[0x55], 7).await.unwrap();
    {
        let mut pending = std::pin::pin!(writer.write_bit(true));
        std::future::poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }
    assert_eq!(source.read_u8().await.unwrap(), 0);
    writer.write_bit(false).await.unwrap();
    assert_eq!(source.read_u8().await.unwrap(), 0xaa);
}

#[test]
fn divide_api_validates_settings_and_loads_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("output");
    let mut options = divide::DivideOutputOptions::default();
    options.dash_manifest_name = Some("wrong.txt".into());
    assert!(
        divide::divide_reader_with_options(&mut Cursor::new(FRAGMENTED), &output, options.clone())
            .is_err()
    );
    options.dash_manifest_name = None;
    options.dash_session_load_path = Some(temp.path().join("missing.session"));
    let error = divide::divide_reader_with_options(&mut Cursor::new(FRAGMENTED), &output, options)
        .unwrap_err();
    assert!(error.to_string().contains("missing") || matches!(error, divide::DivideError::Io(_)));
    assert!(!output.exists());
}

#[test]
fn divide_rejects_late_session_collision_without_publishing() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("movie.mp4");
    let alias = temp.path().join("session");
    let out = temp.path().join("output");
    std::fs::write(&input, FRAGMENTED).unwrap();
    std::fs::hard_link(&input, &alias).unwrap();
    let mut errors = Vec::new();
    let code = dispatch(
        &[
            "divide".into(),
            "-dash-session-save".into(),
            alias.display().to_string(),
            input.display().to_string(),
            out.display().to_string(),
        ],
        &mut Vec::new(),
        &mut errors,
    );
    assert_ne!(code, 0);
    assert!(
        String::from_utf8_lossy(&errors).contains("conflicts with input"),
        "{errors:?}"
    );
    assert_eq!(std::fs::read(input).unwrap(), FRAGMENTED);
    assert_eq!(std::fs::read(alias).unwrap(), FRAGMENTED);
    for dir in [out.clone(), out.join("audio"), out.join("video")] {
        assert!(
            std::fs::read_dir(dir)
                .unwrap()
                .all(|entry| entry.unwrap().path().is_dir())
        );
    }
}

#[test]
fn probe_detects_disagreeing_timing_and_size_counts() {
    let mut data = AUDIO.to_vec();
    let stts = data.windows(4).position(|w| w == b"stts").unwrap();
    data[stts + 12..stts + 16].copy_from_slice(&46u32.to_be_bytes());
    assert!(
        probe_bytes(&data)
            .unwrap_err()
            .to_string()
            .contains("sample counts differ")
    );
}

#[test]
fn idr_scan_validates_prefix_width_and_sample_boundary() {
    let mut track = probe_bytes(AUDIO).unwrap().tracks.remove(0);
    track.avc = Some(probe::AvcDecoderConfigInfo::default());
    assert!(probe::find_idr_frames(&mut Cursor::new(AUDIO), &track).is_err());
    track.avc.as_mut().unwrap().length_size = 1;
    track.chunks[0].data_offset = 0;
    track.samples[0].size = 2;
    assert!(probe::find_idr_frames(&mut Cursor::new([2, 5]), &track).is_err());
}

#[test]
fn yaml_keeps_empty_pssh_collection() {
    use mp4forge::cli::pssh::{PsshDumpFormat, PsshReport, write_pssh_report};
    let mut yaml = Vec::new();
    write_pssh_report(&mut yaml, &PsshReport::default(), PsshDumpFormat::Yaml).unwrap();
    assert_eq!(yaml, b"entries: []\n");
}

#[cfg(feature = "mux")]
mod mux {
    use super::*;
    use mp4forge::mux::sample_reader::{PlannedSampleReader, ProgressiveSampleReader};
    use mp4forge::mux::{
        MuxInterleavePolicy, MuxRequest, MuxStagedMediaItem, MuxTrackSpec, mux_into_path,
        plan_staged_media_items,
    };
    use std::io::Read;

    struct Retry(Cursor<&'static [u8]>, bool);
    impl Read for Retry {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0.position() == 2 && !self.1 {
                self.1 = true;
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = out.len().min(2);
            self.0.read(&mut out[..n])
        }
    }
    impl Seek for Retry {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }

    #[test]
    fn both_sync_readers_retry_the_same_partial_sample() {
        let plan = plan_staged_media_items(
            vec![MuxStagedMediaItem::new(0, 1, 0, 1, 0, 5)],
            MuxInterleavePolicy::DecodeTime,
        )
        .unwrap();
        let mut sources = [Retry(Cursor::new(b"hello"), false)];
        let mut reader = PlannedSampleReader::new(&mut sources, &plan);
        assert!(reader.next_sample().is_err());
        assert_eq!(reader.next_sample().unwrap().unwrap().bytes(), b"hello");
        let mut sources = [Retry(Cursor::new(b"hello"), false)];
        let mut reader = ProgressiveSampleReader::new(&mut sources, &plan);
        assert!(reader.next_sample().is_err());
        assert_eq!(reader.next_sample().unwrap().unwrap().bytes(), b"hello");
    }

    fn padded_file() -> Vec<u8> {
        let mut data = vec![0; 4096];
        data[..4].copy_from_slice(&4096u32.to_be_bytes());
        data[4..8].copy_from_slice(b"free");
        data.extend_from_slice(AUDIO);
        let pos = data.windows(4).position(|w| w == b"stco").unwrap() + 12;
        data[pos..pos + 4].copy_from_slice(&(4096u32 + 1018).to_be_bytes());
        data
    }

    #[test]
    fn destination_scan_passes_large_padding_and_preserves_input_movie() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("out.mp4");
        let input = temp.path().join("in.mp4");
        std::fs::write(&dest, padded_file()).unwrap();
        std::fs::write(&input, AUDIO).unwrap();
        let request = MuxRequest::new(vec![MuxTrackSpec::path(&input)]);
        mux_into_path(&request, &dest).unwrap();
        let summary = probe_bytes(&std::fs::read(dest).unwrap()).unwrap();
        assert_eq!(
            summary
                .tracks
                .iter()
                .map(|t| t.samples.len())
                .sum::<usize>(),
            96
        );
    }
}

#[test]
fn yaml_quotes_ambiguous_brands_and_escapes_control_characters() {
    use mp4forge::cli::probe::{ProbeFormat, build_report, write_report};
    let mut report = build_report(&mut Cursor::new(AUDIO)).unwrap();
    report.major_brand = "0001".into();
    report.compatible_brands = vec!["true".into(), "".into(), "a\nbc".into(), "isom".into()];
    report.tracks.clear();
    let mut buf = Vec::new();
    write_report(&mut buf, &report, ProbeFormat::Yaml).unwrap();
    let yaml = String::from_utf8(buf).unwrap();
    assert!(yaml.contains("major_brand: '0001'\n"));
    assert!(yaml.contains("- 'true'\n- ''\n- \"a\\nbc\"\n- isom\n"));
    assert!(yaml.contains("tracks: []\n"));
}

#[test]
fn walker_measures_stream_once_for_multiple_payloads() {
    use mp4forge::walk::{WalkControl, walk_structure};
    struct CountEnds(Cursor<Vec<u8>>, usize);
    impl io::Read for CountEnds {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            io::Read::read(&mut self.0, buf)
        }
    }
    impl Seek for CountEnds {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            if matches!(pos, io::SeekFrom::End(_)) {
                self.1 += 1;
            }
            self.0.seek(pos)
        }
    }
    let mut input = CountEnds(Cursor::new(b"\0\0\0\x0cfreeabcd".repeat(12)), 0);
    let mut buf = Vec::new();
    walk_structure(&mut input, |handle| {
        handle.read_data(&mut buf)?;
        Ok(WalkControl::Continue)
    })
    .unwrap();
    assert_eq!(input.1, 1);
    assert_eq!(buf, b"abcd".repeat(12));
}

#[test]
fn resize_rejects_external_media_references() {
    let mut movie = AUDIO.to_vec();
    let pos = movie.windows(4).position(|w| w == b"url ").unwrap();
    movie[pos + 7] = 0;
    assert!(rewrite_box_as_bytes(&movie, brand_path(), append_brand).is_err());
}

#[test]
fn cli_preserves_metadata_when_the_optional_idr_count_is_unavailable() {
    let mut movie = include_bytes!("fixtures/sample.mp4").to_vec();
    let video = &probe_bytes(&movie).unwrap().tracks[0];
    assert!(video.avc.is_some());
    let start = video.chunks[0].data_offset as usize;
    movie[start..start + 4].fill(0xff);
    assert!(probe::find_idr_frames(&mut Cursor::new(&movie), video).is_err());
    let report = mp4forge::cli::probe::build_report(&mut Cursor::new(&movie)).unwrap();
    assert_eq!(report.tracks[0].track_id, video.track_id);
    assert_eq!(report.tracks[0].idr_frame_num, None);
}
