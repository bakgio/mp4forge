use super::*;

#[cfg(unix)]
#[test]
fn resolve_dash_file_uri_paths_keep_unix_absolute_paths() {
    assert_eq!(
        resolve_dash_local_file_uri("file:///tmp/media/segment.mp4").unwrap(),
        PathBuf::from("/tmp/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file:////tmp/media/segment.mp4").unwrap(),
        PathBuf::from("/tmp/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file://localhost/tmp/media/segment.mp4").unwrap(),
        PathBuf::from("/tmp/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file://LOCALHOST/private/var/tmp/segment.mp4").unwrap(),
        PathBuf::from("/private/var/tmp/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file:/tmp/media/segment.mp4").unwrap(),
        PathBuf::from("/tmp/media/segment.mp4")
    );
    assert!(resolve_dash_local_file_uri("file://media/assets/segment.mp4").is_none());
    assert!(is_unsupported_dash_url("file:relative/segment.mp4"));
}

#[cfg(windows)]
#[test]
fn resolve_dash_file_uri_paths_keep_windows_absolute_paths() {
    assert_eq!(
        resolve_dash_local_file_uri("file:///C:/media/segment.mp4").unwrap(),
        PathBuf::from("C:/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file://C:/media/segment.mp4").unwrap(),
        PathBuf::from("C:/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file:////media/assets/segment.mp4").unwrap(),
        PathBuf::from(r"\\media\assets\segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file://media/assets/segment.mp4").unwrap(),
        PathBuf::from(r"\\media\assets\segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file://LOCALHOST/C:/media/segment.mp4").unwrap(),
        PathBuf::from("C:/media/segment.mp4")
    );
    assert_eq!(
        resolve_dash_local_file_uri("file:/C:/media/segment.mp4").unwrap(),
        PathBuf::from("C:/media/segment.mp4")
    );
    assert!(is_unsupported_dash_url("file:relative/segment.mp4"));
}
