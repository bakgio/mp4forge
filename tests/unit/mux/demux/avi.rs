use super::avi_video_timing;

#[test]
fn avi_video_timing_matches_expected_import_style_rates() {
    let exact = avi_video_timing(1, 25);
    assert_eq!(exact.timescale, 25_000);
    assert_eq!(exact.sample_duration, 1_000);

    let ntsc = avi_video_timing(1_001, 30_000);
    assert_eq!(ntsc.timescale, 30_000);
    assert_eq!(ntsc.sample_duration, 1_001);

    let film = avi_video_timing(1_001, 24_000);
    assert_eq!(film.timescale, 24_000);
    assert_eq!(film.sample_duration, 1_001);
}
