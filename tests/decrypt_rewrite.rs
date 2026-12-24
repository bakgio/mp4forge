#![cfg(feature = "decrypt")]

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;

use mp4forge::boxes::iso14496_12::{Schm, Trun};
use mp4forge::boxes::iso23001_7::{SENC_USE_SUBSAMPLE_ENCRYPTION, Senc, Tenc};
use mp4forge::cli::decrypt;
use mp4forge::codec::MutableBox;
#[cfg(feature = "async")]
use mp4forge::decrypt::decrypt_file_async;
use mp4forge::decrypt::{
    DecryptError, DecryptOptions, DecryptRewriteError, decrypt_bytes,
    decrypt_common_encryption_file_bytes, decrypt_common_encryption_init_bytes,
    decrypt_common_encryption_media_segment_bytes, decrypt_file,
};
use mp4forge::extract::{extract_box, extract_box_payload_bytes};
use mp4forge::probe::probe_detailed;
use mp4forge::rewrite::rewrite_box_as_bytes;
use mp4forge::walk::BoxPath;

use support::{
    RetainedDecryptFileFixture, build_decrypt_rewrite_fixture, build_empty_senc_decrypt_fixture,
    build_multi_sample_entry_decrypt_fixture, fourcc, piff_cbc_fixture, piff_cbc_segment_fixture,
    piff_ctr_fixture, piff_ctr_segment_fixture,
};

#[test]
fn decrypt_common_encryption_init_bytes_clears_keyed_sample_entry_protection_state() {
    let fixture = build_decrypt_rewrite_fixture();

    let output =
        decrypt_common_encryption_init_bytes(&fixture.init_segment, &fixture.all_keys).unwrap();

    assert!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("encv")
            ]),
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("avc1")
            ]),
        )
        .unwrap()
        .len(),
        2
    );
    assert!(
        extract_box(
            &mut Cursor::new(output),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("avc1"),
                fourcc("sinf")
            ]),
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn decrypt_common_encryption_init_bytes_supports_multi_sample_entry_tracks() {
    let fixture = build_multi_sample_entry_decrypt_fixture();

    let output =
        decrypt_common_encryption_init_bytes(&fixture.init_segment, &fixture.all_keys).unwrap();

    assert_eq!(output, fixture.decrypted_init_segment);
    assert!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("encv")
            ]),
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        extract_box(
            &mut Cursor::new(output),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("avc1")
            ]),
        )
        .unwrap()
        .len(),
        2
    );
}

#[test]
fn decrypt_common_encryption_media_segment_bytes_decrypts_samples_and_removes_fragment_boxes() {
    let fixture = build_decrypt_rewrite_fixture();

    let output = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        &fixture.media_segment,
        &fixture.all_keys,
    )
    .unwrap();

    let mdat_payloads = extract_box_payload_bytes(
        &mut Cursor::new(output.clone()),
        None,
        BoxPath::from([fourcc("mdat")]),
    )
    .unwrap();
    assert_eq!(mdat_payloads.len(), 1);
    assert_eq!(
        mdat_payloads[0],
        [
            fixture.first_track_plaintext,
            fixture.second_track_plaintext
        ]
        .concat()
    );

    for path in [
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("senc")]),
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("saiz")]),
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("saio")]),
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("sgpd")]),
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("sbgp")]),
    ] {
        assert!(
            extract_box(&mut Cursor::new(output.clone()), None, path)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn decrypt_common_encryption_media_segment_bytes_supports_sample_description_switching() {
    let fixture = build_multi_sample_entry_decrypt_fixture();

    let output = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        &fixture.media_segment,
        &fixture.all_keys,
    )
    .unwrap();

    assert_eq!(output, fixture.decrypted_media_segment);
}

#[test]
fn decrypt_common_encryption_resolves_empty_senc_in_memory_and_cli_with_multiple_kids() {
    let fixture = build_empty_senc_decrypt_fixture();
    assert_eq!(
        decrypt_common_encryption_file_bytes(&fixture.single_file, &fixture.all_keys).unwrap(),
        fixture.decrypted_single_file
    );
    assert_eq!(
        decrypt_common_encryption_media_segment_bytes(
            &fixture.init_segment,
            &fixture.media_segment,
            &fixture.all_keys,
        )
        .unwrap(),
        fixture.decrypted_media_segment
    );

    let dir = tempfile::tempdir().unwrap();
    let init_path = dir.path().join("init.mp4");
    let input_path = dir.path().join("input.mp4");
    let output_path = dir.path().join("output.mp4");
    fs::write(&init_path, &fixture.init_segment).unwrap();
    for (input, expected, split) in [
        (&fixture.single_file, &fixture.decrypted_single_file, false),
        (
            &fixture.media_segment,
            &fixture.decrypted_media_segment,
            true,
        ),
    ] {
        fs::write(&input_path, input).unwrap();
        let mut args = Vec::new();
        for key in fixture.all_keys.iter().rev() {
            args.extend(["--key".to_owned(), key.to_spec()]);
        }
        if split {
            args.extend([
                "--fragments-info".to_owned(),
                init_path.to_string_lossy().into_owned(),
            ]);
        }
        args.extend([
            input_path.to_string_lossy().into_owned(),
            output_path.to_string_lossy().into_owned(),
        ]);
        let mut stderr = Vec::new();
        assert_eq!(
            decrypt::run(&args, &mut stderr),
            0,
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(&fs::read(&output_path).unwrap(), expected);
    }
}

#[cfg(feature = "async")]
#[tokio::test]
async fn decrypt_common_encryption_resolves_empty_senc_in_async_file_rewrite() {
    let fixture = build_empty_senc_decrypt_fixture();
    let dir = tempfile::tempdir().unwrap();
    let input_path = dir.path().join("input.mp4");
    let output_path = dir.path().join("output.mp4");
    let keys = DecryptOptions::new()
        .with_key(fixture.all_keys[0])
        .with_key(fixture.all_keys[1]);
    for (input, expected, options) in [
        (
            &fixture.single_file,
            &fixture.decrypted_single_file,
            keys.clone(),
        ),
        (
            &fixture.media_segment,
            &fixture.decrypted_media_segment,
            keys.with_fragments_info_bytes(&fixture.init_segment),
        ),
    ] {
        fs::write(&input_path, input).unwrap();
        decrypt_file_async(&input_path, &output_path, &options)
            .await
            .unwrap();
        assert_eq!(&fs::read(&output_path).unwrap(), expected);
    }
}

fn non_cbcs_empty_senc_inputs(scheme: &str) -> [(Vec<u8>, DecryptOptions); 2] {
    // Change only the scheme so that all other CBCS fallback conditions still hold.
    let fixture = build_empty_senc_decrypt_fixture();
    let init = rewrite_box_as_bytes::<Schm, _>(
        &fixture.init_segment,
        BoxPath::from([
            fourcc("moov"),
            fourcc("trak"),
            fourcc("mdia"),
            fourcc("minf"),
            fourcc("stbl"),
            fourcc("stsd"),
            fourcc("encv"),
            fourcc("sinf"),
            fourcc("schm"),
        ]),
        |schm| schm.scheme_type = fourcc(scheme),
    )
    .unwrap();
    let options = fixture
        .all_keys
        .into_iter()
        .fold(DecryptOptions::new(), DecryptOptions::with_key);
    let full = [init.as_slice(), fixture.media_segment.as_slice()].concat();
    [
        (full, options.clone()),
        (
            fixture.media_segment,
            options.with_fragments_info_bytes(init),
        ),
    ]
}

fn assert_empty_senc_count_mismatch(scheme: &str, error: DecryptError) {
    assert!(
        matches!(&error, DecryptError::Rewrite(DecryptRewriteError::InvalidLayout { reason })
            if reason.contains("0 encrypted sample records but 751 sample span")),
        "{scheme}: {error}"
    );
}

#[test]
fn non_cbcs_empty_senc_is_rejected_in_memory_and_sync_files() {
    let dir = tempfile::tempdir().unwrap();
    let input_path = dir.path().join("input.mp4");
    let output_path = dir.path().join("output.mp4");
    for scheme in ["cenc", "cens", "cbc1"] {
        for (input, options) in non_cbcs_empty_senc_inputs(scheme) {
            assert_empty_senc_count_mismatch(scheme, decrypt_bytes(&input, &options).unwrap_err());
            fs::write(&input_path, &input).unwrap();
            let error = decrypt_file(&input_path, &output_path, &options).unwrap_err();
            assert_empty_senc_count_mismatch(scheme, error);
        }
    }
}

#[cfg(feature = "async")]
#[tokio::test]
async fn non_cbcs_empty_senc_is_rejected_in_async_files() {
    let dir = tempfile::tempdir().unwrap();
    let input_path = dir.path().join("input.mp4");
    let output_path = dir.path().join("output.mp4");
    for scheme in ["cenc", "cens", "cbc1"] {
        for (input, options) in non_cbcs_empty_senc_inputs(scheme) {
            fs::write(&input_path, &input).unwrap();
            let error = decrypt_file_async(&input_path, &output_path, &options)
                .await
                .unwrap_err();
            assert_empty_senc_count_mismatch(scheme, error);
        }
    }
}

#[test]
fn decrypt_common_encryption_rejects_empty_senc_without_eligible_constant_iv() {
    let fixture = build_empty_senc_decrypt_fixture();
    let per_sample_init = rewrite_box_as_bytes::<Tenc, _>(
        &fixture.init_segment,
        BoxPath::from([
            fourcc("moov"),
            fourcc("trak"),
            fourcc("mdia"),
            fourcc("minf"),
            fourcc("stbl"),
            fourcc("stsd"),
            fourcc("encv"),
            fourcc("sinf"),
            fourcc("schi"),
            fourcc("tenc"),
        ]),
        |tenc| {
            tenc.default_per_sample_iv_size = 16;
            tenc.default_constant_iv_size = 0;
            tenc.default_constant_iv.clear();
        },
    )
    .unwrap();
    let subsample_segment = rewrite_box_as_bytes::<Senc, _>(
        &fixture.media_segment,
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("senc")]),
        |senc| senc.set_flags(SENC_USE_SUBSAMPLE_ENCRYPTION),
    )
    .unwrap();

    for (init, media) in [
        (&per_sample_init, &fixture.media_segment),
        (&fixture.init_segment, &subsample_segment),
    ] {
        let error = decrypt_common_encryption_media_segment_bytes(init, media, &fixture.all_keys)
            .unwrap_err();
        assert!(
            matches!(&error, DecryptRewriteError::InvalidLayout { reason }
                if reason.contains("empty senc") && reason.contains("constant-IV")),
            "{error}"
        );
    }
}

#[test]
fn decrypt_common_encryption_rejects_empty_senc_runs_larger_than_media() {
    let fixture = build_empty_senc_decrypt_fixture();
    let media = rewrite_box_as_bytes::<Trun, _>(
        &fixture.media_segment,
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("trun")]),
        |trun| trun.sample_count = 2_000,
    )
    .unwrap();
    let error = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        &media,
        &fixture.all_keys,
    )
    .unwrap_err();
    assert!(
        matches!(error, DecryptRewriteError::InvalidLayout { reason }
        if reason.contains("exceed the available media data"))
    );
}

#[test]
fn decrypt_common_encryption_rejects_mismatched_nonempty_senc_records() {
    let fixture = build_decrypt_rewrite_fixture();
    let mismatched = rewrite_box_as_bytes::<Trun, _>(
        &fixture.media_segment,
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("trun")]),
        |trun| trun.sample_count = 2,
    )
    .unwrap();
    let error = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        &mismatched,
        &fixture.all_keys,
    )
    .unwrap_err();
    assert!(
        matches!(&error, DecryptRewriteError::InvalidLayout { reason }
            if reason.contains("1 encrypted sample records but 2 sample span")),
        "{error}"
    );
}

#[test]
fn decrypt_common_encryption_media_segment_bytes_supports_piff_uuid_sample_encryption() {
    for fixture in [piff_ctr_segment_fixture(), piff_cbc_segment_fixture()] {
        let init_segment = fs::read(&fixture.fragments_info_path).unwrap();
        let encrypted_media_segment = fs::read(&fixture.encrypted_segment_path).unwrap();
        let clear_media_segment = fixture.expected_segment();
        let output = decrypt_common_encryption_media_segment_bytes(
            &init_segment,
            &encrypted_media_segment,
            &fixture.keys,
        )
        .unwrap();

        assert_eq!(output, clear_media_segment);
        assert_eq!(
            extract_box(
                &mut Cursor::new(output),
                None,
                BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("uuid")]),
            )
            .unwrap()
            .len(),
            1
        );
    }
}

#[test]
fn decrypt_common_encryption_file_bytes_matches_split_outputs() {
    let fixture = build_decrypt_rewrite_fixture();

    let expected = [
        decrypt_common_encryption_init_bytes(&fixture.init_segment, &fixture.all_keys).unwrap(),
        decrypt_common_encryption_media_segment_bytes(
            &fixture.init_segment,
            &fixture.media_segment,
            &fixture.all_keys,
        )
        .unwrap(),
    ]
    .concat();
    let actual =
        decrypt_common_encryption_file_bytes(&fixture.single_file, &fixture.all_keys).unwrap();

    assert_eq!(actual, expected);

    let detailed = probe_detailed(&mut Cursor::new(actual)).unwrap();
    let tracks = detailed
        .tracks
        .into_iter()
        .map(|track| (track.summary.track_id, track))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(tracks.len(), 2);
    for track_id in [fixture.first_track_id, fixture.second_track_id] {
        let track = tracks.get(&track_id).unwrap();
        assert!(!track.summary.encrypted);
        assert_eq!(track.sample_entry_type, Some(fourcc("avc1")));
        assert!(track.original_format.is_none());
        assert!(track.protection_scheme.is_none());
    }
}

#[test]
fn decrypt_common_encryption_file_bytes_supports_sample_description_switching() {
    let fixture = build_multi_sample_entry_decrypt_fixture();

    let output =
        decrypt_common_encryption_file_bytes(&fixture.single_file, &fixture.all_keys).unwrap();

    assert_eq!(output, fixture.decrypted_single_file);

    let detailed = probe_detailed(&mut Cursor::new(output)).unwrap();
    assert_eq!(detailed.tracks.len(), 1);
    let track = &detailed.tracks[0];
    assert!(!track.summary.encrypted);
    assert_eq!(track.sample_entry_type, Some(fourcc("avc1")));
    assert!(track.original_format.is_none());
    assert!(track.protection_scheme.is_none());
}

#[test]
fn decrypt_common_encryption_file_bytes_supports_piff_compatibility_tracks() {
    for fixture in [piff_ctr_fixture(), piff_cbc_fixture()] {
        assert_retained_piff_file_fixture_decrypts(&fixture);
    }
}

#[test]
fn decrypt_common_encryption_file_bytes_keeps_unkeyed_track_encrypted() {
    let fixture = build_decrypt_rewrite_fixture();

    let output =
        decrypt_common_encryption_file_bytes(&fixture.single_file, &fixture.first_track_only_keys)
            .unwrap();

    let detailed = probe_detailed(&mut Cursor::new(output.clone())).unwrap();
    let tracks = detailed
        .tracks
        .into_iter()
        .map(|track| (track.summary.track_id, track))
        .collect::<BTreeMap<_, _>>();

    let first = tracks.get(&fixture.first_track_id).unwrap();
    assert!(!first.summary.encrypted);
    assert_eq!(first.sample_entry_type, Some(fourcc("avc1")));
    assert!(first.protection_scheme.is_none());

    let second = tracks.get(&fixture.second_track_id).unwrap();
    assert!(second.summary.encrypted);
    assert_eq!(second.sample_entry_type, Some(fourcc("encv")));
    assert_eq!(second.original_format, Some(fourcc("avc1")));

    assert_eq!(
        extract_box(
            &mut Cursor::new(output),
            None,
            BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("senc")]),
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn decrypt_common_encryption_media_segment_bytes_rejects_invalid_trun_offsets() {
    let fixture = build_decrypt_rewrite_fixture();
    let broken = rewrite_box_as_bytes::<Trun, _>(
        &fixture.media_segment,
        BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("trun")]),
        |trun| {
            trun.data_offset = i32::MAX;
        },
    )
    .unwrap();

    let error = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        &broken,
        &fixture.all_keys,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        DecryptRewriteError::SampleDataRangeNotFound { .. }
            | DecryptRewriteError::InvalidLayout { .. }
    ));
}

fn assert_retained_piff_file_fixture_decrypts(fixture: &RetainedDecryptFileFixture) {
    let input = fs::read(&fixture.encrypted_path).unwrap();
    let expected = fs::read(&fixture.decrypted_path).unwrap();

    let output = decrypt_common_encryption_file_bytes(&input, &fixture.keys).unwrap();

    assert_eq!(output, expected);
    assert!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("avc1"),
            ]),
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("encv"),
            ]),
        )
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        extract_box(
            &mut Cursor::new(output.clone()),
            None,
            BoxPath::from([
                fourcc("moov"),
                fourcc("trak"),
                fourcc("mdia"),
                fourcc("minf"),
                fourcc("stbl"),
                fourcc("stsd"),
                fourcc("encv"),
                fourcc("sinf"),
            ]),
        )
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        extract_box(
            &mut Cursor::new(output),
            None,
            BoxPath::from([fourcc("moof"), fourcc("traf"), fourcc("uuid")]),
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn segment_rewrite_updates_only_index_ranges_across_runs() {
    use mp4forge::boxes::iso14496_12::{Sidx, SidxReference};
    let fixture = build_decrypt_rewrite_fixture();
    let media = &fixture.media_segment;
    let clear = decrypt_common_encryption_media_segment_bytes(
        &fixture.init_segment,
        media,
        &fixture.all_keys,
    )
    .unwrap();
    assert!(clear.len() < media.len());
    let gap = support::encode_raw_box(fourcc("free"), b"gap");
    for version in [0, 1] {
        let mut index = Sidx::default();
        index.set_version(version);
        index.reference_id = 2;
        index.timescale = 48000;
        index.earliest_presentation_time_v0 = 7654;
        index.earliest_presentation_time_v1 = 1 << 35;
        index.first_offset_v0 = gap.len() as u32;
        index.first_offset_v1 = gap.len() as u64;
        index.reference_count = 2;
        index.references = vec![
            SidxReference {
                referenced_size: media.len() as u32,
                subsegment_duration: 1024,
                sap_type: 2,
                sap_delta_time: 33,
                ..Default::default()
            };
            2
        ];
        let input = [
            support::encode_supported_box(&index, &[]),
            gap.clone(),
            media.clone(),
            media.clone(),
        ]
        .concat();
        for r in &mut index.references {
            r.referenced_size = clear.len() as u32;
        }
        let expected = [
            support::encode_supported_box(&index, &[]),
            gap.clone(),
            clear.clone(),
            clear.clone(),
        ]
        .concat();
        let mut options = DecryptOptions::new().with_fragments_info_bytes(&fixture.init_segment);
        for key in &fixture.all_keys {
            options = options.with_key(*key);
        }
        assert_eq!(decrypt_bytes(&input, &options).unwrap(), expected);
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("input.m4s");
        let dst = dir.path().join("output.m4s");
        fs::write(&src, &input).unwrap();
        decrypt_file(&src, &dst, &options).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), expected);
        #[cfg(feature = "async")]
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                decrypt_file_async(&src, &dst, &options).await.unwrap();
                assert_eq!(fs::read(&dst).unwrap(), expected);
            });
        let file = [fixture.init_segment.clone(), input].concat();
        let clear_init =
            decrypt_common_encryption_init_bytes(&fixture.init_segment, &fixture.all_keys).unwrap();
        assert_eq!(
            decrypt_common_encryption_file_bytes(&file, &fixture.all_keys).unwrap(),
            [clear_init, expected].concat()
        );
    }
}
