use std::io;
use std::path::Path;

use super::format_post_run_diagnostics_unavailable;

#[test]
fn post_run_diagnostics_unavailable_formatter_is_stable() {
    let error = io::Error::other("permission denied");
    let message = format_post_run_diagnostics_unavailable(
        "fragmented output diagnostics",
        Path::new("out.mp4"),
        &error,
    );

    assert_eq!(
        message,
        "fragmented output diagnostics unavailable for out.mp4: permission denied"
    );
}
