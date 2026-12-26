#![cfg(feature = "mux")]

use mp4forge::FourCc;
use mp4forge::probe::probe_detailed;

#[path = "../examples/mux_raw_tracks.rs"]
#[allow(dead_code)] // The test supplies its own output path instead of calling main.
mod example;

#[test]
fn raw_tracks_example_muxes_flac_and_two_av1_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raw.mp4");
    example::mux_raw_tracks(&path).unwrap();

    let mut file = std::fs::File::open(path).unwrap();
    let movie = probe_detailed(&mut file).unwrap();
    assert_eq!(movie.tracks.len(), 2);
    let track = |entry| {
        movie
            .tracks
            .iter()
            .find(|t| t.sample_entry_type == Some(FourCc::from_bytes(entry)))
            .unwrap()
    };
    assert_eq!(track(*b"fLaC").summary.samples.len(), 1);
    let video = track(*b"av01");
    assert_eq!(video.summary.samples.len(), 2);
    assert_eq!(video.display_width, Some(640));
    assert_eq!(video.display_height, Some(360));
}
