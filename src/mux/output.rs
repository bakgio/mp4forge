//! File-backed mux writes are published only after the writer has been flushed.
use std::fs::{self, File};
use std::io;
use std::path::Path;
#[cfg(feature = "async")]
use std::path::PathBuf;

use super::MuxError;
use crate::pending_output::PendingOutput;

pub(super) fn stage<P: AsRef<Path>>(
    path: &Path,
    inputs: &[P],
) -> Result<(PendingOutput, File), MuxError> {
    let output = std::path::absolute(path)?;
    let permissions = match fs::symlink_metadata(&output) {
        Ok(meta) => {
            if !meta.is_file() || meta.permissions().readonly() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "mux destination must be a writable regular file: {}",
                        path.display()
                    ),
                )
                .into());
            }
            let target = same_file::Handle::from_path(&output)?;
            for input in inputs {
                if same_file::Handle::from_path(input)? == target {
                    return Err(MuxError::OutputPathConflict {
                        output,
                        input: std::path::absolute(input)?,
                    });
                }
            }
            Some(meta.permissions())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let (pending, file) = PendingOutput::reserve(output)
        .map_err(|error| super::import::mux_io_at_path("create mux output", path, error))?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    Ok((pending, file))
}

#[cfg(feature = "async")]
pub(super) async fn stage_async(
    path: &Path,
    inputs: Vec<PathBuf>,
) -> Result<(PendingOutput, tokio::fs::File), MuxError> {
    let path = path.to_owned();
    PendingOutput::stage_async(move || stage(&path, &inputs)).await
}

#[cfg(feature = "async")]
pub(super) fn paths<P: AsRef<Path>>(inputs: &[P]) -> Vec<PathBuf> {
    inputs.iter().map(|p| p.as_ref().to_owned()).collect()
}

#[cfg(feature = "async")]
pub(super) async fn complete(
    pending: PendingOutput,
    result: Result<(), MuxError>,
) -> Result<(), MuxError> {
    if let Err(error) = result {
        pending.discard_async().await;
        return Err(error);
    }
    pending.finish_async().await?;
    Ok(())
}
