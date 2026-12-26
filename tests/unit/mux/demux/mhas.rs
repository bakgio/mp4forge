use super::collapse_consecutive_mhas_sync_runs;
use crate::mux::import::StagedSample;

#[test]
fn collapse_consecutive_mhas_sync_runs_keeps_only_last_sample_in_each_run() {
    let mut samples = vec![
        StagedSample {
            data_offset: 0,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        StagedSample {
            data_offset: 1,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
        StagedSample {
            data_offset: 2,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        StagedSample {
            data_offset: 3,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        StagedSample {
            data_offset: 4,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: true,
        },
        StagedSample {
            data_offset: 5,
            data_size: 1,
            duration: 1024,
            composition_time_offset: 0,
            is_sync_sample: false,
        },
    ];

    collapse_consecutive_mhas_sync_runs(&mut samples);

    assert!(samples[0].is_sync_sample);
    assert!(!samples[2].is_sync_sample);
    assert!(!samples[3].is_sync_sample);
    assert!(samples[4].is_sync_sample);
}
