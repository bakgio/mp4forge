use super::super::MuxError;
#[cfg(feature = "async")]
use super::super::import::read_exact_at_async;
use super::super::import::read_exact_at_sync;

pub(super) fn tag_size(header: &[u8]) -> Option<usize> {
    if !header.starts_with(b"ID3") {
        return None;
    }
    let size = header.get(6..10)?.iter().try_fold(0usize, |size, &byte| {
        (byte < 128).then_some((size << 7) | usize::from(byte))
    })?;
    let footer = header[3] == 4 && header[5] & 0x10 != 0;
    Some(10 + size + if footer { 10 } else { 0 })
}

fn invalid(spec: &str, message: &str) -> MuxError {
    MuxError::UnsupportedTrackImport {
        spec: spec.to_owned(),
        message: message.to_owned(),
    }
}

// HLS packed audio uses a private timestamp frame. Treating the segment
// as standalone elementary audio would discard timing and playlist context.
const TIMESTAMP_OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";

const FRAME_PREFIX_LEN: usize = 10 + TIMESTAMP_OWNER.len();

fn check_tag(bytes: &[u8], spec: &str) -> Result<(), MuxError> {
    if bytes
        .windows(FRAME_PREFIX_LEN)
        .any(|frame| frame.starts_with(b"PRIV") && &frame[10..] == TIMESTAMP_OWNER)
    {
        return Err(invalid(
            spec,
            "HLS packed audio with an ID3 timestamp requires playlist context and is unsupported as raw input",
        ));
    }
    Ok(())
}

pub(in crate::mux) fn audio_start_sync(
    file: &mut std::fs::File,
    file_size: u64,
    spec: &str,
) -> Result<u64, MuxError> {
    let mut offset = 0;
    while let Some(end) = skip_tag_sync(file, file_size, offset, spec)? {
        offset = end;
    }
    Ok(offset)
}

pub(super) fn skip_tag_sync(
    file: &mut std::fs::File,
    file_size: u64,
    offset: u64,
    spec: &str,
) -> Result<Option<u64>, MuxError> {
    if file_size - offset < 10 {
        return Ok(None);
    }
    let mut header = [0; 10];
    read_exact_at_sync(file, offset, &mut header, spec, "truncated ID3v2 header")?;
    if !header.starts_with(b"ID3") {
        return Ok(None);
    }
    let size = tag_size(&header)
        .ok_or_else(|| invalid(spec, "ID3v2 tag uses a non-synchsafe size field"))?;
    if size as u64 > file_size - offset {
        return Err(invalid(spec, "truncated ID3v2 tag"));
    }
    let mut buffer = [0; 4096];
    let mut pos = 10;
    while pos < size {
        let len = (size - pos).min(buffer.len());
        read_exact_at_sync(
            file,
            offset + pos as u64,
            &mut buffer[..len],
            spec,
            "truncated ID3v2 tag",
        )?;
        check_tag(&buffer[..len], spec)?;
        if pos + len == size {
            break;
        }
        pos += len - (FRAME_PREFIX_LEN - 1);
    }
    Ok(Some(offset + size as u64))
}

#[cfg(feature = "async")]
pub(in crate::mux) async fn audio_start_async(
    file: &mut tokio::fs::File,
    file_size: u64,
    spec: &str,
) -> Result<u64, MuxError> {
    let mut offset = 0;
    while let Some(end) = skip_tag_async(file, file_size, offset, spec).await? {
        offset = end;
    }
    Ok(offset)
}

#[cfg(feature = "async")]
pub(super) async fn skip_tag_async(
    file: &mut tokio::fs::File,
    file_size: u64,
    offset: u64,
    spec: &str,
) -> Result<Option<u64>, MuxError> {
    if file_size - offset < 10 {
        return Ok(None);
    }
    let mut header = [0; 10];
    read_exact_at_async(file, offset, &mut header, spec, "truncated ID3v2 header").await?;
    if !header.starts_with(b"ID3") {
        return Ok(None);
    }
    let size = tag_size(&header)
        .ok_or_else(|| invalid(spec, "ID3v2 tag uses a non-synchsafe size field"))?;
    if size as u64 > file_size - offset {
        return Err(invalid(spec, "truncated ID3v2 tag"));
    }
    let mut buffer = [0; 4096];
    let mut pos = 10;
    while pos < size {
        let len = (size - pos).min(buffer.len());
        read_exact_at_async(
            file,
            offset + pos as u64,
            &mut buffer[..len],
            spec,
            "truncated ID3v2 tag",
        )
        .await?;
        check_tag(&buffer[..len], spec)?;
        if pos + len == size {
            break;
        }
        pos += len - (FRAME_PREFIX_LEN - 1);
    }
    Ok(Some(offset + size as u64))
}
