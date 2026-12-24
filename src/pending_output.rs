use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Stage in the destination directory so finalization is a single rename.
pub(crate) struct PendingOutput {
    temp: PathBuf,
    destination: PathBuf,
}

impl PendingOutput {
    pub(crate) fn create(destination: &Path, inputs: &[&Path]) -> io::Result<(Self, File)> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let destination = std::path::absolute(destination)?;
        match fs::symlink_metadata(&destination) {
            Ok(meta) if !meta.is_file() || meta.permissions().readonly() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "output must be a writable regular file",
                ));
            }
            Ok(_) => {
                let resolved = fs::canonicalize(&destination)?;
                for input in inputs {
                    if fs::canonicalize(input)? == resolved {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "output conflicts with input",
                        ));
                    }
                }
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        for _ in 0..128 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let temp =
                destination.with_file_name(format!(".mp4forge-{}-{id}.tmp", std::process::id()));
            if temp == destination {
                continue;
            }
            match options.open(&temp) {
                Ok(file) => return Ok((Self { temp, destination }, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot reserve a temporary output",
        ))
    }

    pub(crate) fn finish(mut self) -> io::Result<()> {
        fs::rename(&self.temp, &self.destination)?;
        self.temp.clear();
        Ok(())
    }
}

impl Drop for PendingOutput {
    fn drop(&mut self) {
        if !self.temp.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.temp);
        }
    }
}
