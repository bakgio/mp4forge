//! Box-edit command support.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::FourCc;
use crate::boxes::iso14496_12::Tfdt;
use crate::codec::{CodecError, ImmutableBox};
use crate::extract::{ExtractError, extract_boxes_as};
use crate::header::{BoxInfo, HeaderError};
use crate::sidx::relocation::{self, Edit};
use crate::walk::{BoxPath, WalkControl, WalkError, walk_structure};
use crate::writer::WriterError;

/// Mutation controls for the edit command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditOptions {
    /// Replacement `tfdt` base media decode time, when provided.
    pub base_media_decode_time: Option<u64>,
    /// Box types that should be removed from the output.
    pub drop_boxes: BTreeSet<FourCc>,
}

/// Runs the edit subcommand with `args`, writing the rewritten file to `OUTPUT.mp4`.
pub fn run<E>(args: &[String], stderr: &mut E) -> i32
where
    E: Write,
{
    match run_inner(args) {
        Ok(()) => 0,
        Err(EditCliError::UsageRequested) => {
            let _ = write_usage(stderr);
            1
        }
        Err(error) => {
            let _ = writeln!(stderr, "Error: {error}");
            1
        }
    }
}

/// Writes the edit subcommand usage text.
pub fn write_usage<W>(writer: &mut W) -> io::Result<()>
where
    W: Write,
{
    writeln!(
        writer,
        "USAGE: mp4forge edit [OPTIONS] INPUT.mp4 OUTPUT.mp4"
    )?;
    writeln!(writer)?;
    writeln!(writer, "OPTIONS:")?;
    writeln!(
        writer,
        "  -base_media_decode_time <value>    Replace tfdt base media decode times"
    )?;
    writeln!(
        writer,
        "  -path <box/path>                   Limit supported typed rewrites to parsed slash-delimited box paths"
    )?;
    writeln!(
        writer,
        "  -drop <type,type>                  Drop boxes by fourcc"
    )?;
    Ok(())
}

/// Rewrites one MP4 stream according to `options`.
pub fn edit_reader<R, W>(reader: &mut R, writer: W, options: &EditOptions) -> Result<(), EditError>
where
    R: Read + Seek,
    W: Write + Seek,
{
    reader.seek(SeekFrom::Start(0))?;
    if options.is_noop() {
        let mut writer = writer;
        io::copy(reader, &mut writer)?;
        writer.flush()?;
        return Ok(());
    }

    edit_selected(reader, writer, options, &[])
}

fn run_inner(args: &[String]) -> Result<(), EditCliError> {
    let parsed = parse_args(args)?;
    let mut input = File::open(parsed.input_path)?;
    let (pending, mut output) = crate::pending_output::PendingOutput::create(
        parsed.output_path.as_ref(),
        &[parsed.input_path.as_ref()],
    )?;
    if parsed.paths.is_empty() {
        edit_reader(&mut input, &mut output, &parsed.options).map_err(EditCliError::Edit)?;
    } else {
        edit_reader_scoped_paths(&mut input, &mut output, &parsed.options, &parsed.paths)?;
    }
    output.flush()?;
    drop(output);
    pending.finish()?;
    Ok(())
}

#[derive(Debug)]
struct ParsedEditArgs<'a> {
    options: EditOptions,
    paths: Vec<BoxPath>,
    input_path: &'a str,
    output_path: &'a str,
}

fn parse_args(args: &[String]) -> Result<ParsedEditArgs<'_>, EditCliError> {
    let mut options = EditOptions::default();
    let mut paths = Vec::new();
    let mut positional = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-base_media_decode_time" | "--base_media_decode_time" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(EditCliError::InvalidArgument(
                        "missing value for -base_media_decode_time".to_string(),
                    ));
                };
                let value = value.parse::<u64>().map_err(|_| {
                    EditCliError::InvalidArgument(format!(
                        "invalid base media decode time: {value}"
                    ))
                })?;
                options.base_media_decode_time = Some(value);
                index += 2;
            }
            "-path" | "--path" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(EditCliError::InvalidArgument(
                        "missing value for -path".to_string(),
                    ));
                };
                let path = BoxPath::parse(value).map_err(|error| {
                    EditCliError::InvalidArgument(format!("invalid box path: {error}"))
                })?;
                paths.push(path);
                index += 2;
            }
            "-drop" | "--drop" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(EditCliError::InvalidArgument(
                        "missing value for -drop".to_string(),
                    ));
                };
                for name in value.split(',').filter(|entry| !entry.is_empty()) {
                    options
                        .drop_boxes
                        .insert(FourCc::try_from(name).map_err(|_| {
                            EditCliError::InvalidArgument(format!(
                                "box types passed to -drop must be 4 bytes: {name}"
                            ))
                        })?);
                }
                index += 2;
            }
            "-h" | "--help" => return Err(EditCliError::UsageRequested),
            value if value.starts_with('-') => {
                return Err(EditCliError::InvalidArgument(format!(
                    "unknown edit option: {value}"
                )));
            }
            value => {
                positional.push(value);
                index += 1;
            }
        }
    }

    if positional.len() != 2 {
        return Err(EditCliError::UsageRequested);
    }

    if !paths.is_empty() && options.base_media_decode_time.is_none() {
        return Err(EditCliError::InvalidArgument(
            "edit -path currently supports only -base_media_decode_time rewrites".to_string(),
        ));
    }

    Ok(ParsedEditArgs {
        options,
        paths,
        input_path: positional[0],
        output_path: positional[1],
    })
}

fn edit_reader_scoped_paths<R, W>(
    reader: &mut R,
    writer: W,
    options: &EditOptions,
    paths: &[BoxPath],
) -> Result<(), EditCliError>
where
    R: Read + Seek,
    W: Write + Seek,
{
    let Some(base_media_decode_time) = options.base_media_decode_time else {
        return Err(EditCliError::InvalidArgument(
            "edit -path currently supports only -base_media_decode_time rewrites".to_string(),
        ));
    };

    let matched_tfdt =
        extract_boxes_as::<_, Tfdt>(reader, None, paths).map_err(map_scoped_extract_error)?;
    if base_media_decode_time > u64::from(u32::MAX)
        && matched_tfdt.iter().any(|tfdt| tfdt.version() == 0)
    {
        return Err(EditCliError::Edit(EditError::NumericOverflow {
            field_name: "base media decode time",
        }));
    }

    edit_selected(reader, writer, options, paths).map_err(EditCliError::Edit)
}

fn map_scoped_extract_error(error: ExtractError) -> EditCliError {
    match error {
        ExtractError::Io(error) => EditCliError::Edit(EditError::Io(error)),
        ExtractError::Header(error) => EditCliError::Edit(EditError::Header(error)),
        ExtractError::Codec(error) => EditCliError::Edit(EditError::Codec(error)),
        ExtractError::Walk(error) => EditCliError::Edit(map_walk_error(error)),
        ExtractError::EmptyPath => {
            EditCliError::InvalidArgument("box path must not be empty".to_string())
        }
        ExtractError::PayloadDecode { source, .. } => EditCliError::Edit(EditError::Codec(source)),
        ExtractError::UnexpectedPayloadType {
            path,
            box_type,
            offset,
            ..
        } => EditCliError::InvalidArgument(format!(
            "path-based -base_media_decode_time rewrites require tfdt boxes: matched {path} (type={box_type}, offset={offset})"
        )),
    }
}

fn map_walk_error(error: WalkError) -> EditError {
    match error {
        WalkError::Io(error) => EditError::Io(error),
        WalkError::Header(error) => EditError::Header(error),
        WalkError::Codec(error) => EditError::Codec(error),
        WalkError::TooLargeBoxSize {
            box_type,
            size,
            available_size,
        } => EditError::TooLargeBoxSize {
            box_type,
            size,
            available_size,
        },
        WalkError::UnexpectedEof => EditError::UnexpectedEof,
    }
}

#[derive(Debug)]
enum EditCliError {
    Edit(EditError),
    InvalidArgument(String),
    UsageRequested,
}

impl fmt::Display for EditCliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Edit(error) => error.fmt(f),
            Self::InvalidArgument(message) => f.write_str(message),
            Self::UsageRequested => f.write_str("usage requested"),
        }
    }
}

impl Error for EditCliError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Edit(error) => Some(error),
            Self::InvalidArgument(..) | Self::UsageRequested => None,
        }
    }
}

impl From<io::Error> for EditCliError {
    fn from(value: io::Error) -> Self {
        Self::Edit(EditError::Io(value))
    }
}

// Only change the selected fields, sizes and affected offsets. Re-encoding
// unrelated descriptors can shorten their length prefixes and move later media.
fn edit_selected<R: Read + Seek, W: Write>(
    reader: &mut R,
    mut writer: W,
    options: &EditOptions,
    paths: &[BoxPath],
) -> Result<(), EditError> {
    let end = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut edits = Vec::new();
    let mut removed = Vec::new();
    let mut parents = Vec::<BoxInfo>::new();
    let mut reduced = BTreeMap::<u64, (BoxInfo, u64)>::new();
    let mut offsets = Vec::new();
    let mut footers = Vec::new();
    let mut times = Vec::new();

    walk_structure(reader, |handle| {
        let info = *handle.info();
        let kind = info.box_type();
        let path = handle.path();
        parents.truncate(path.len() - 1);
        if options.drop_boxes.contains(&kind) {
            for ancestor in &parents {
                reduced.entry(ancestor.offset()).or_insert((*ancestor, 0)).1 += info.size();
            }
            removed.push(info);
            return Ok(WalkControl::Continue);
        }
        if !options.drop_boxes.is_empty() {
            match kind.as_bytes() {
                b"moof" | b"moov" | b"tfhd" | b"trun" | b"trex" | b"tfra" | b"stco" | b"co64"
                | b"saio" | b"sidx" => offsets.push(info),
                b"mfro" => {
                    if let Some(parent) = parents.last() {
                        footers.push((parent.offset(), info));
                    }
                }
                _ => {}
            }
        }
        let selected = kind.as_bytes() == b"tfdt"
            && options.base_media_decode_time.is_some()
            && (paths.is_empty()
                || paths
                    .iter()
                    .any(|pattern| path.compare_with(pattern).exact_match));
        // Leave opaque payloads untouched. Offset tables are decoded in the relocation pass only.
        if !handle.is_supported_type()
            || matches!(
                kind.as_bytes(),
                b"mdat"
                    | b"free"
                    | b"skip"
                    | b"senc"
                    | b"uuid"
                    | b"stco"
                    | b"co64"
                    | b"saio"
                    | b"tfra"
                    | b"trun"
                    | b"tfhd"
                    | b"trex"
                    | b"sidx"
                    | b"stsz"
                    | b"stts"
                    | b"stsc"
                    | b"stss"
                    | b"ctts"
            )
        {
            return Ok(WalkControl::Continue);
        }
        if !selected
            && options.drop_boxes.is_empty()
            && !paths.is_empty()
            && !paths
                .iter()
                .any(|pattern| path.compare_with(pattern).forward_match)
        {
            return Ok(WalkControl::Continue);
        }
        match handle.read_payload() {
            Ok((payload, _)) => {
                if selected {
                    times.push((info, payload.version()));
                    return Ok(WalkControl::Continue);
                }
                parents.push(info);
                Ok(WalkControl::Descend)
            }
            Err(WalkError::Codec(CodecError::UnsupportedVersion { .. })) => {
                Ok(WalkControl::Continue)
            }
            Err(error) => Err(error),
        }
    })
    .map_err(map_walk_error)?;

    if let Some(time) = options.base_media_decode_time {
        for (info, version) in times {
            let bytes = if version == 0 {
                u32::try_from(time)
                    .map_err(|_| EditError::NumericOverflow {
                        field_name: "base media decode time",
                    })?
                    .to_be_bytes()
                    .to_vec()
            } else {
                time.to_be_bytes().to_vec()
            };
            let offset = info.offset() + info.header_size() + 4;
            edits.push(Edit {
                offset,
                end: offset + bytes.len() as u64,
                bytes,
            });
        }
    }
    if !removed.is_empty() {
        edits
            .extend(relocation::for_removals(reader, offsets, &removed).map_err(io::Error::other)?);
        for info in removed {
            edits.push(Edit {
                offset: info.offset(),
                end: info.offset() + info.size(),
                bytes: Vec::new(),
            });
        }
        for (&offset, (info, reduction)) in &reduced {
            let bytes = BoxInfo::new(info.box_type(), info.size() - reduction)
                .with_header_size(info.header_size())
                .with_extend_to_eof(info.extend_to_eof())
                .encode();
            edits.push(Edit {
                offset,
                end: offset + info.header_size(),
                bytes,
            });
        }
        for (parent, footer) in footers {
            if let Some((info, reduction)) = reduced.get(&parent) {
                let size = u32::try_from(info.size() - reduction).map_err(|_| {
                    EditError::NumericOverflow {
                        field_name: "mfra size",
                    }
                })?;
                let offset = footer.offset() + footer.header_size() + 4;
                edits.push(Edit {
                    offset,
                    end: offset + 4,
                    bytes: size.to_be_bytes().to_vec(),
                });
            }
        }
    }
    relocation::apply(reader, &mut writer, edits, end).map_err(io::Error::other)?;
    writer.flush()?;
    Ok(())
}

/// Errors raised while parsing edit arguments or rewriting files.
#[derive(Debug)]
pub enum EditError {
    Io(io::Error),
    Header(HeaderError),
    Codec(CodecError),
    Writer(WriterError),
    InvalidArgument(String),
    TooLargeBoxSize {
        box_type: FourCc,
        size: u64,
        available_size: u64,
    },
    NumericOverflow {
        field_name: &'static str,
    },
    UnexpectedEof,
    UsageRequested,
}

impl EditOptions {
    fn is_noop(&self) -> bool {
        self.base_media_decode_time.is_none() && self.drop_boxes.is_empty()
    }
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Header(error) => error.fmt(f),
            Self::Codec(error) => error.fmt(f),
            Self::Writer(error) => error.fmt(f),
            Self::InvalidArgument(message) => f.write_str(message),
            Self::TooLargeBoxSize {
                box_type,
                size,
                available_size,
            } => write!(
                f,
                "too large box size: type={box_type}, size={size}, actualBufSize={available_size}"
            ),
            Self::NumericOverflow { field_name } => {
                write!(f, "numeric value does not fit while writing {field_name}")
            }
            Self::UnexpectedEof => f.write_str("unexpected EOF"),
            Self::UsageRequested => f.write_str("usage requested"),
        }
    }
}

impl Error for EditError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Header(error) => Some(error),
            Self::Codec(error) => Some(error),
            Self::Writer(error) => Some(error),
            Self::InvalidArgument(..)
            | Self::TooLargeBoxSize { .. }
            | Self::NumericOverflow { .. }
            | Self::UnexpectedEof
            | Self::UsageRequested => None,
        }
    }
}

impl From<io::Error> for EditError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<HeaderError> for EditError {
    fn from(value: HeaderError) -> Self {
        Self::Header(value)
    }
}

impl From<CodecError> for EditError {
    fn from(value: CodecError) -> Self {
        Self::Codec(value)
    }
}

impl From<WriterError> for EditError {
    fn from(value: WriterError) -> Self {
        Self::Writer(value)
    }
}
