#![cfg(all(
    feature = "mux",
    feature = "async",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
))]

use std::path::Path;

use mp4forge::mux::{MuxRequest, MuxTrackSpec, mux_to_path_async};
use mp4forge::probe::probe_bytes;

#[test]
fn async_mp4_import_fits_windows_main_thread_stack() {
    // Rust's test threads normally have more stack than a Windows executable's main thread.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/aac_audio.mp4");
            let request = MuxRequest::new(vec![MuxTrackSpec::path(input)]);
            let dir = tempfile::tempdir().unwrap();
            let output = dir.path().join("audio.mp4");
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(mux_to_path_async(&request, &output))
                .unwrap();

            let bytes = std::fs::read(output).unwrap();
            assert_eq!(probe_bytes(&bytes).unwrap().tracks.len(), 1);
        })
        .unwrap()
        .join()
        .unwrap();
}
