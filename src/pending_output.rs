use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Resolve directory aliases even for outputs that do not exist yet.
#[derive(Default)]
pub(crate) struct OutputNames {
    parents: std::collections::BTreeMap<PathBuf, PathBuf>,
    keys: std::collections::BTreeSet<PathBuf>,
}

impl OutputNames {
    pub(crate) fn insert(&mut self, absolute: &Path) -> io::Result<bool> {
        let name = absolute
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing output name"))?;
        let parent = absolute.parent().expect("file name has parent");
        let dir = match self.parents.get(parent) {
            Some(dir) => dir,
            None => self
                .parents
                .entry(parent.to_owned())
                .or_insert(fs::canonicalize(parent)?),
        };
        let key = dir.join(name);
        #[cfg(windows)]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        Ok(self.keys.insert(key))
    }
}

/// Stage in the destination directory so finalization is a single rename.
pub(crate) struct PendingOutput {
    temp: PathBuf,
    destination: PathBuf,
    #[cfg(feature = "async")]
    cleanup: Option<tokio::runtime::Handle>,
}

impl PendingOutput {
    pub(crate) fn create(destination: &Path, inputs: &[&Path]) -> io::Result<(Self, File)> {
        let destination = std::path::absolute(destination)?;
        match fs::symlink_metadata(&destination) {
            Ok(meta) if !meta.is_file() || meta.permissions().readonly() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "output must be a writable regular file",
                ));
            }
            Ok(_) => {
                for input in inputs {
                    if same_file::is_same_file(input, &destination)? {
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
        Self::reserve_with_mode(destination, true)
    }

    pub(crate) fn reserve(destination: PathBuf) -> io::Result<(Self, File)> {
        Self::reserve_with_mode(destination, false)
    }

    fn reserve_with_mode(destination: PathBuf, private: bool) -> io::Result<(Self, File)> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        if private {
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
        }
        for _ in 0..128 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let temp =
                destination.with_file_name(format!(".mp4forge-{}-{id}.tmp", std::process::id()));
            if temp == destination {
                continue;
            }
            match options.open(&temp) {
                Ok(file) => {
                    return Ok((
                        Self {
                            temp,
                            destination,
                            #[cfg(feature = "async")]
                            cleanup: None,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot reserve a temporary output",
        ))
    }

    #[cfg(all(feature = "async", any(feature = "mux", feature = "decrypt")))]
    pub(crate) async fn stage_async<E>(
        create: impl FnOnce() -> Result<(Self, File), E> + Send + 'static,
    ) -> Result<(Self, tokio::fs::File), E>
    where
        E: From<io::Error> + Send + 'static,
    {
        let handle = tokio::runtime::Handle::current();
        let (pending, file) = tokio::task::spawn_blocking(move || {
            // Arm cleanup before returning the guard. Cancellation can also
            // discard the join result before the caller gets to poll it.
            create().map(|(mut pending, file)| {
                pending.cleanup = Some(handle);
                (pending, file)
            })
        })
        .await
        .map_err(io::Error::other)??;
        Ok((pending, tokio::fs::File::from_std(file)))
    }

    #[cfg(all(feature = "async", any(feature = "mux", feature = "decrypt")))]
    pub(crate) async fn discard_async(mut self) {
        // Ordinary errors wait for removal. If this await is cancelled, Drop
        // still owns the path and will schedule a second cleanup attempt.
        if tokio::fs::remove_file(&self.temp).await.is_ok() {
            self.temp.clear();
        }
    }

    #[cfg(all(feature = "async", any(feature = "mux", feature = "decrypt")))]
    pub(crate) async fn finish_async(self) -> io::Result<()> {
        tokio::task::spawn_blocking(move || self.on_blocking_thread().finish())
            .await
            .map_err(io::Error::other)?
    }

    #[cfg(all(feature = "async", any(feature = "mux", feature = "decrypt")))]
    pub(crate) fn on_blocking_thread(mut self) -> Self {
        self.cleanup = None;
        self
    }

    // Publish without overwriting an existing file, even if it appeared during muxing.
    // Keep both temporary links until the pair has been published or rolled back.
    #[cfg(feature = "mux")]
    pub(crate) fn finish_new_pair(self, media: Self) -> io::Result<()> {
        fs::hard_link(&self.temp, &self.destination)?;
        if let Err(error) = fs::hard_link(&media.temp, &media.destination) {
            if same_file::is_same_file(&self.destination, &self.temp)? {
                fs::remove_file(&self.destination)?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<()> {
        fs::rename(&self.temp, &self.destination)?;
        self.temp.clear();
        Ok(())
    }
}

impl Drop for PendingOutput {
    fn drop(&mut self) {
        if self.temp.as_os_str().is_empty() {
            return;
        }
        #[cfg(feature = "async")]
        if let Some(handle) = self.cleanup.take() {
            // The owned guard still cleans up if shutdown discards a queued task.
            let cleanup = Self {
                temp: std::mem::take(&mut self.temp),
                destination: std::mem::take(&mut self.destination),
                cleanup: None,
            };
            handle.spawn_blocking(move || drop(cleanup));
            return;
        }
        let _ = fs::remove_file(&self.temp);
    }
}
