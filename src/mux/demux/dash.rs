use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[cfg(feature = "async")]
use tokio::fs as tokio_fs;
#[cfg(feature = "async")]
use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};

use super::super::MuxError;
use super::super::import::{
    SegmentedMuxSourceSegment, SegmentedMuxSourceSegmentData, SegmentedMuxSourceSpec,
};

/// Parsed one local MPD source into one or more representation-backed staged sources.
#[derive(Clone)]
pub(in crate::mux) struct ParsedDashSource {
    pub(in crate::mux) periods: Vec<ParsedDashPeriodSource>,
}

#[derive(Clone)]
pub(in crate::mux) struct ParsedDashPeriodSource {
    pub(in crate::mux) start_millis: u64,
    pub(in crate::mux) sources: Vec<DashSource>,
}

#[derive(Clone)]
pub(in crate::mux) struct DashSource {
    pub(in crate::mux) spec: SegmentedMuxSourceSpec,
    pub(in crate::mux) language: Option<String>,
    pub(in crate::mux) window: DashWindow,
}

#[derive(Clone, Copy, Default)]
pub(in crate::mux) struct DashWindow {
    pub(in crate::mux) single_file: bool,
    pub(in crate::mux) offset: u64,
    pub(in crate::mux) timescale: Option<u64>,
    pub(in crate::mux) duration_us: Option<u64>,
    pub(in crate::mux) next_offset: Option<u64>,
}

struct ParsedDashManifest {
    periods: Vec<ParsedDashPeriodPlan>,
}

struct ParsedDashPeriodPlan {
    start_us: Option<u64>,
    duration_us: Option<u64>,
    representations: Vec<DashRepresentationPlan>,
}

struct DashRepresentationPlan {
    manifest_path: PathBuf,
    base_url_parts: Vec<String>,
    language: Option<String>,
    representation_id: Option<String>,
    bandwidth: Option<usize>,
    initialization: Option<DashTemplateExpansion>,
    window: DashWindow,
    media_plan: DashMediaPlan,
}

#[derive(Clone, Copy, Default)]
struct SegmentBase {
    initialization: Option<(u64, u64)>,
    index: Option<(u64, u64)>,
}

impl SegmentBase {
    fn range(
        path: &Path,
        attrs: &BTreeMap<String, String>,
        name: &str,
    ) -> Result<Option<(u64, u64)>, MuxError> {
        let Some(value) = attrs_optional_string(path, attrs, name)? else {
            return Ok(None);
        };
        let parsed = value.split_once('-').and_then(|(a, b)| {
            let start = a.parse::<u64>().ok()?;
            let end = b.parse::<u64>().ok()?;
            (start <= end).then_some((start, end))
        });
        parsed
            .map(Some)
            .ok_or_else(|| invalid_dash_manifest(path, "invalid SegmentBase byte range"))
    }

    fn paths() -> [crate::walk::BoxPath; 2] {
        [*b"moov", *b"sidx"]
            .map(|kind| crate::walk::BoxPath::from([crate::FourCc::from_bytes(kind)]))
    }

    fn resolve(
        self,
        manifest: &Path,
        path: &Path,
        size: u64,
        boxes: &[crate::BoxInfo],
    ) -> Result<ResolvedDashSegmentPath, MuxError> {
        if let (Some((a, b)), Some((c, d))) = (self.initialization, self.index)
            && a <= d
            && c <= b
        {
            return Err(invalid_dash_manifest(
                manifest,
                "overlapping SegmentBase byte ranges",
            ));
        }
        for (range, kind) in [(self.initialization, b"moov"), (self.index, b"sidx")] {
            if let Some((start, end)) = range
                && (end >= size
                    || !boxes.iter().any(|info| {
                        info.box_type().as_bytes() == kind
                            && info.offset() >= start
                            && info
                                .offset()
                                .checked_add(info.size())
                                .is_some_and(|limit| limit <= end + 1)
                    }))
            {
                return Err(invalid_dash_manifest(
                    manifest,
                    "SegmentBase range must contain the declared box within the local file",
                ));
            }
        }
        // Keep file-relative offsets valid by staging the complete file once.
        Ok(ResolvedDashSegmentPath {
            path: path.to_owned(),
            size,
        })
    }
}

enum DashMediaPlan {
    SingleFile {
        path: PathBuf,
        ranges: SegmentBase,
    },
    Explicit(Vec<DashTemplateExpansion>),
    NumberTemplate {
        media_template: String,
        start_number: usize,
    },
}

struct DashTemplateExpansion {
    template: String,
    number: Option<usize>,
    time: Option<u64>,
}

struct ResolvedDashSegmentPath {
    path: PathBuf,
    size: u64,
}

#[derive(Clone, Default)]
struct PendingRepresentationDefaults {
    language: Option<String>,
    template_initialization: Option<String>,
    template_media: Option<String>,
    template_start_number: Option<usize>,
    template_segment_times: Vec<Option<u64>>,
    template_next_time: Option<u64>,
    list_initialization: Option<String>,
    list_media: Vec<String>,
    segment_base: Option<SegmentBase>,
    window: DashWindow,
}

#[derive(Default)]
struct PendingRepresentation {
    language: Option<String>,
    representation_id: Option<String>,
    bandwidth: Option<usize>,
    base_url: Option<String>,
    template_initialization: Option<String>,
    template_media: Option<String>,
    template_start_number: Option<usize>,
    template_segment_times: Vec<Option<u64>>,
    template_next_time: Option<u64>,
    list_initialization: Option<String>,
    list_media: Vec<String>,
    segment_base: Option<SegmentBase>,
    window: DashWindow,
}

impl PendingRepresentation {
    fn from_defaults(defaults: Option<&PendingRepresentationDefaults>) -> Self {
        let mut pending = Self::default();
        if let Some(defaults) = defaults {
            pending.template_initialization = defaults.template_initialization.clone();
            pending.template_media = defaults.template_media.clone();
            pending.template_start_number = defaults.template_start_number;
            pending.template_segment_times = defaults.template_segment_times.clone();
            pending.template_next_time = defaults.template_next_time;
            pending.list_initialization = defaults.list_initialization.clone();
            pending.list_media = defaults.list_media.clone();
            pending.segment_base = defaults.segment_base;
            pending.window = defaults.window;
            pending.language.clone_from(&defaults.language);
        }
        pending
    }
}

#[derive(Clone)]
struct XmlTag {
    name: String,
    attrs: BTreeMap<String, String>,
    self_closing: bool,
    closing: bool,
}

enum DashXmlEvent {
    Tag(XmlTag),
    Text(String),
}

enum DashXmlEventPoll {
    Event(DashXmlEvent),
    NeedMore,
    End,
}

#[derive(Clone, Copy)]
enum PendingBaseUrlTarget {
    Global,
    Period,
    Adaptation,
    Representation,
}

#[derive(Default)]
struct DashManifestBuilder {
    saw_root: bool,
    presentation_duration: Option<String>,
    period_open: bool,
    current_period_plans: Vec<DashRepresentationPlan>,
    periods: Vec<ParsedDashPeriodPlan>,
    current_period_start_us: Option<u64>,
    current_period_duration_us: Option<u64>,
    global_base_url: Option<String>,
    period_base_url: Option<String>,
    adaptation_base_url: Option<String>,
    adaptation_defaults: Option<PendingRepresentationDefaults>,
    representation: Option<PendingRepresentation>,
    pending_base_url: Option<(PendingBaseUrlTarget, String)>,
}

pub(in crate::mux) fn looks_like_dash_manifest_path(path: &Path, prefix: &[u8]) -> bool {
    let Some(root_name) = extract_xml_root_name(prefix) else {
        return path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("mpd"));
    };
    root_name.eq_ignore_ascii_case("MPD")
        || root_name.eq_ignore_ascii_case("Period")
        || path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("mpd"))
}

pub(in crate::mux) fn parse_dash_source_sync(path: &Path) -> Result<ParsedDashSource, MuxError> {
    let file = fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let manifest = parse_dash_source_reader_sync(path, &mut reader)?;
    let mut periods = Vec::with_capacity(manifest.periods.len());
    for period in manifest.periods {
        let mut representation_sources = Vec::with_capacity(period.representations.len());
        for plan in period.representations {
            let paths = resolve_representation_paths_sync(&plan)?;
            representation_sources.push(plan.into_source(paths, period.duration_us)?);
        }
        periods.push(ParsedDashPeriodSource {
            start_millis: period.start_us.unwrap_or_default().saturating_add(500) / 1000,
            sources: representation_sources,
        });
    }
    Ok(ParsedDashSource { periods })
}

#[cfg(feature = "async")]
pub(in crate::mux) async fn parse_dash_source_async(
    path: &Path,
) -> Result<ParsedDashSource, MuxError> {
    let file = tokio_fs::File::open(path).await?;
    let mut reader = AsyncBufReader::new(file);
    let manifest = parse_dash_source_reader_async(path, &mut reader).await?;
    let mut periods = Vec::with_capacity(manifest.periods.len());
    for period in manifest.periods {
        let mut representation_sources = Vec::with_capacity(period.representations.len());
        for plan in period.representations {
            let paths = resolve_representation_paths_async(&plan).await?;
            representation_sources.push(plan.into_source(paths, period.duration_us)?);
        }
        periods.push(ParsedDashPeriodSource {
            start_millis: period.start_us.unwrap_or_default().saturating_add(500) / 1000,
            sources: representation_sources,
        });
    }
    Ok(ParsedDashSource { periods })
}

fn parse_dash_source_reader_sync<R>(
    path: &Path,
    reader: &mut R,
) -> Result<ParsedDashManifest, MuxError>
where
    R: BufRead,
{
    let mut builder = DashManifestBuilder::default();
    let mut buffer = String::new();
    let mut line = String::new();
    let mut cursor = 0usize;
    let mut first_line = true;
    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .map_err(|_| invalid_dash_manifest(path, "manifest bytes are not valid UTF-8"))?;
        let eof = bytes_read == 0;
        if !line.is_empty() {
            let rendered = if first_line {
                first_line = false;
                line.strip_prefix('\u{FEFF}').unwrap_or(&line)
            } else {
                &line
            };
            buffer.push_str(rendered);
        }
        consume_dash_buffer(path, &mut builder, &mut buffer, &mut cursor, eof)?;
        if eof {
            break;
        }
    }
    builder.finish(path)
}

#[cfg(feature = "async")]
async fn parse_dash_source_reader_async<R>(
    path: &Path,
    reader: &mut R,
) -> Result<ParsedDashManifest, MuxError>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut builder = DashManifestBuilder::default();
    let mut buffer = String::new();
    let mut line = String::new();
    let mut cursor = 0usize;
    let mut first_line = true;
    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .await
            .map_err(|_| invalid_dash_manifest(path, "manifest bytes are not valid UTF-8"))?;
        let eof = bytes_read == 0;
        if !line.is_empty() {
            let rendered = if first_line {
                first_line = false;
                line.strip_prefix('\u{FEFF}').unwrap_or(&line)
            } else {
                &line
            };
            buffer.push_str(rendered);
        }
        consume_dash_buffer(path, &mut builder, &mut buffer, &mut cursor, eof)?;
        if eof {
            break;
        }
    }
    builder.finish(path)
}

fn consume_dash_buffer(
    path: &Path,
    builder: &mut DashManifestBuilder,
    buffer: &mut String,
    cursor: &mut usize,
    eof: bool,
) -> Result<(), MuxError> {
    while let DashXmlEventPoll::Event(event) = poll_next_xml_event(buffer, cursor, eof)
        .map_err(|message| invalid_dash_manifest(path, &message))?
    {
        builder.push_event(path, event)?;
    }
    if *cursor == buffer.len() {
        buffer.clear();
        *cursor = 0;
    } else if *cursor > 8_192 || eof {
        buffer.drain(..*cursor);
        *cursor = 0;
    }
    Ok(())
}

impl DashManifestBuilder {
    fn push_event(&mut self, path: &Path, event: DashXmlEvent) -> Result<(), MuxError> {
        let DashXmlEvent::Tag(tag) = event else {
            if let DashXmlEvent::Text(value) = event
                && let Some((_, pending_text)) = self.pending_base_url.as_mut()
            {
                pending_text.push_str(&value);
            }
            return Ok(());
        };
        let name = tag.name.as_str();
        if tag.closing {
            if name.eq_ignore_ascii_case("BaseURL") {
                if let Some((target, value)) = self.pending_base_url.take() {
                    let value = value.trim().to_string();
                    match target {
                        PendingBaseUrlTarget::Global => self.global_base_url = Some(value),
                        PendingBaseUrlTarget::Period => self.period_base_url = Some(value),
                        PendingBaseUrlTarget::Adaptation => self.adaptation_base_url = Some(value),
                        PendingBaseUrlTarget::Representation => {
                            if let Some(pending) = self.representation.as_mut() {
                                pending.base_url = Some(value);
                            }
                        }
                    }
                }
                return Ok(());
            }
            if name.eq_ignore_ascii_case("Representation") {
                let Some(pending) = self.representation.take() else {
                    return Err(invalid_dash_manifest(
                        path,
                        "encountered `</Representation>` without `<Representation>`",
                    ));
                };
                self.current_period_plans.push(build_representation_plan(
                    path,
                    &self.global_base_url,
                    &self.period_base_url,
                    &self.adaptation_base_url,
                    pending,
                )?);
                return Ok(());
            }
            if name.eq_ignore_ascii_case("AdaptationSet") {
                self.adaptation_base_url = None;
                self.adaptation_defaults = None;
                return Ok(());
            }
            if name.eq_ignore_ascii_case("Period") {
                if !self.current_period_plans.is_empty() {
                    self.periods.push(ParsedDashPeriodPlan {
                        start_us: self.current_period_start_us,
                        duration_us: self.current_period_duration_us,
                        representations: std::mem::take(&mut self.current_period_plans),
                    });
                }
                self.period_base_url = None;
                self.adaptation_base_url = None;
                self.adaptation_defaults = None;
                self.current_period_start_us = None;
                self.current_period_duration_us = None;
                self.period_open = false;
                return Ok(());
            }
            return Ok(());
        }

        if name.eq_ignore_ascii_case("BaseURL") {
            let target = if self.representation.is_some() {
                PendingBaseUrlTarget::Representation
            } else if self.adaptation_defaults.is_some() {
                PendingBaseUrlTarget::Adaptation
            } else if self.period_open {
                PendingBaseUrlTarget::Period
            } else {
                PendingBaseUrlTarget::Global
            };
            if tag.self_closing {
                match target {
                    PendingBaseUrlTarget::Global => self.global_base_url = Some(String::new()),
                    PendingBaseUrlTarget::Period => self.period_base_url = Some(String::new()),
                    PendingBaseUrlTarget::Adaptation => {
                        self.adaptation_base_url = Some(String::new())
                    }
                    PendingBaseUrlTarget::Representation => {
                        if let Some(pending) = self.representation.as_mut() {
                            pending.base_url = Some(String::new());
                        }
                    }
                }
            } else {
                self.pending_base_url = Some((target, String::new()));
            }
            return Ok(());
        }

        if name.eq_ignore_ascii_case("MPD") {
            self.saw_root = true;
            if tag.attrs.get("type").is_none_or(|kind| kind != "dynamic") {
                self.presentation_duration =
                    attrs_optional_string(path, &tag.attrs, "mediaPresentationDuration")?;
            }
            return Ok(());
        }
        if !self.saw_root {
            if name.eq_ignore_ascii_case("Period") {
                self.saw_root = true;
            } else {
                return Err(invalid_dash_manifest(path, "missing MPD root element"));
            }
        }
        if name.eq_ignore_ascii_case("Period") {
            if self.period_open && !self.current_period_plans.is_empty() {
                self.periods.push(ParsedDashPeriodPlan {
                    start_us: self.current_period_start_us,
                    duration_us: self.current_period_duration_us,
                    representations: std::mem::take(&mut self.current_period_plans),
                });
            }
            self.period_base_url = None;
            self.period_open = true;
            self.adaptation_base_url = None;
            self.adaptation_defaults = None;
            let time = |key| {
                attrs_optional_string(path, &tag.attrs, key)?
                    .map(|value| parse_dash_duration_us(path, &value))
                    .transpose()
            };
            self.current_period_start_us = time("start")?;
            self.current_period_duration_us = time("duration")?;
            return Ok(());
        }
        if name.eq_ignore_ascii_case("AdaptationSet") {
            if !self.period_open {
                return Err(invalid_dash_manifest(
                    path,
                    "encountered `<AdaptationSet>` outside `<Period>`",
                ));
            }
            self.adaptation_defaults = Some(PendingRepresentationDefaults {
                language: attrs_optional_string(path, &tag.attrs, "lang")?,
                ..Default::default()
            });
            return Ok(());
        }
        if name.eq_ignore_ascii_case("Representation") {
            if !self.period_open {
                return Err(invalid_dash_manifest(
                    path,
                    "encountered `<Representation>` outside `<Period>`",
                ));
            }
            if self.representation.is_some() {
                return Err(invalid_dash_manifest(
                    path,
                    "nested `<Representation>` elements are not supported",
                ));
            }
            let mut pending =
                PendingRepresentation::from_defaults(self.adaptation_defaults.as_ref());
            if let Some(tag) = attrs_optional_string(path, &tag.attrs, "lang")? {
                pending.language = Some(tag);
            }
            pending.representation_id = attrs_optional_string(path, &tag.attrs, "id")?;
            pending.bandwidth = attrs_optional_usize(path, &tag.attrs, "bandwidth")?;
            self.representation = Some(pending);
            if tag.self_closing {
                let pending = self.representation.take().unwrap();
                self.current_period_plans.push(build_representation_plan(
                    path,
                    &self.global_base_url,
                    &self.period_base_url,
                    &self.adaptation_base_url,
                    pending,
                )?);
            }
            return Ok(());
        }
        let Some(mut pending) = self
            .representation
            .as_mut()
            .map(PendingDashTarget::Representation)
            .or_else(|| {
                self.adaptation_defaults
                    .as_mut()
                    .map(PendingDashTarget::AdaptationDefaults)
            })
        else {
            return Ok(());
        };
        if name.eq_ignore_ascii_case("SegmentBase")
            || name.eq_ignore_ascii_case("SegmentTemplate")
            || name.eq_ignore_ascii_case("SegmentList")
        {
            let window = pending.window();
            if let Some(scale) = attrs_optional_u64(path, &tag.attrs, "timescale")? {
                if scale == 0 {
                    return Err(invalid_dash_manifest(
                        path,
                        &format!("zero {name} timescale"),
                    ));
                }
                window.timescale = Some(scale);
            }
            if let Some(offset) = attrs_optional_u64(path, &tag.attrs, "presentationTimeOffset")? {
                window.offset = offset;
            }
        }
        if name.eq_ignore_ascii_case("SegmentBase") {
            let base = pending.segment_base().get_or_insert_default();
            if let Some(index) = SegmentBase::range(path, &tag.attrs, "indexRange")? {
                base.index = Some(index);
            }
            return Ok(());
        }
        if name.eq_ignore_ascii_case("SegmentTemplate") {
            // A representation can override just its offset while inheriting
            // the addressing and timeline from its adaptation set.
            if let Some(init) = attrs_optional_string(path, &tag.attrs, "initialization")? {
                pending.set_template_initialization(init);
            }
            if let Some(media) = attrs_optional_string(path, &tag.attrs, "media")? {
                pending.set_template_media(media);
            }
            if let Some(number) = attrs_optional_usize(path, &tag.attrs, "startNumber")? {
                pending.set_template_start_number(number);
            }
            return Ok(());
        }
        if name.eq_ignore_ascii_case("S") {
            let duration = attrs_optional_u64(path, &tag.attrs, "d")?;
            let start_time = attrs_optional_u64(path, &tag.attrs, "t")?;
            let repeat = attrs_optional_usize(path, &tag.attrs, "r")?.unwrap_or(0);
            if repeat != 0 && duration.is_none() {
                return Err(invalid_dash_manifest(
                    path,
                    "SegmentTimeline entries with `r` must also carry one `d` duration attribute",
                ));
            }
            if let Some(start_time) = start_time {
                pending.set_template_next_time(Some(start_time));
            } else if pending.template_next_time().is_none() && duration.is_some() {
                pending.set_template_next_time(Some(0));
            }
            for _ in 0..=repeat {
                pending.push_template_segment_time(pending.template_next_time());
                if let (Some(current_time), Some(duration)) =
                    (pending.template_next_time(), duration)
                {
                    pending.set_template_next_time(Some(
                        current_time
                            .checked_add(duration)
                            .ok_or(MuxError::LayoutOverflow("MPD segment timeline time"))?,
                    ));
                } else {
                    pending.set_template_next_time(None);
                }
            }
            return Ok(());
        }
        if name.eq_ignore_ascii_case("Initialization") {
            let url = attrs_optional_string(path, &tag.attrs, "sourceURL")?;
            if let Some(base) = pending.segment_base() {
                if url.is_some() {
                    return Err(invalid_dash_manifest(
                        path,
                        "SegmentBase requires a self-contained local MP4",
                    ));
                }
                base.initialization = SegmentBase::range(path, &tag.attrs, "range")?;
            } else {
                pending.set_list_initialization(url);
            }
            return Ok(());
        }
        if name.eq_ignore_ascii_case("SegmentURL") {
            let Some(media) = attrs_optional_string(path, &tag.attrs, "media")? else {
                return Err(invalid_dash_manifest(
                    path,
                    "SegmentURL entries must carry one `media` attribute",
                ));
            };
            pending.push_list_media(media);
        }
        Ok(())
    }

    fn finish(mut self, path: &Path) -> Result<ParsedDashManifest, MuxError> {
        if !self.saw_root {
            return Err(invalid_dash_manifest(path, "missing MPD root element"));
        }
        if let Some(pending) = self.representation.take() {
            self.current_period_plans.push(build_representation_plan(
                path,
                &self.global_base_url,
                &self.period_base_url,
                &self.adaptation_base_url,
                pending,
            )?);
        }
        if !self.current_period_plans.is_empty() {
            self.periods.push(ParsedDashPeriodPlan {
                start_us: self.current_period_start_us,
                duration_us: self.current_period_duration_us,
                representations: self.current_period_plans,
            });
        }
        if self.periods.is_empty() {
            return Err(invalid_dash_manifest(
                path,
                "MPD did not describe any local representation-backed sources",
            ));
        }
        if self
            .periods
            .iter()
            .any(|period| period.representations.is_empty())
        {
            return Err(invalid_dash_manifest(
                path,
                "one MPD Period did not describe any local representation-backed sources",
            ));
        }
        // Period starts can be implicit. Preserve sub-millisecond precision until
        // converting the presentation window to the individual media clock.
        let mut implicit_start = Some(0);
        for period in &mut self.periods {
            period.start_us = period.start_us.or(implicit_start);
            implicit_start = match (period.start_us, period.duration_us) {
                (Some(start), Some(duration)) => Some(
                    start
                        .checked_add(duration)
                        .ok_or(MuxError::LayoutOverflow("DASH period end"))?,
                ),
                _ => None,
            };
        }
        // The overall presentation can end before the last coded audio
        // packet. Use it as a fallback only for segmented text windows.
        if let Some(last) = self.periods.last_mut()
            && last.duration_us.is_none()
            && let (Some(start), Some(duration)) = (last.start_us, self.presentation_duration)
        {
            for plan in &mut last.representations {
                if !matches!(plan.media_plan, DashMediaPlan::SingleFile { .. }) {
                    let end = parse_dash_duration_us(path, &duration)?;
                    plan.window.duration_us = Some(end.checked_sub(start).ok_or_else(|| {
                        invalid_dash_manifest(
                            path,
                            "final DASH period starts after the presentation ends",
                        )
                    })?);
                }
            }
        }
        for i in 1..self.periods.len() {
            let (before, after) = self.periods.split_at_mut(i);
            let earlier = &mut before[i - 1];
            let later = &after[0];
            if earlier.duration_us.is_none()
                && let (Some(a), Some(b)) = (earlier.start_us, later.start_us)
            {
                earlier.duration_us =
                    Some(b.checked_sub(a).ok_or_else(|| {
                        invalid_dash_manifest(path, "decreasing DASH period starts")
                    })?);
            }
            for (prev, next) in earlier
                .representations
                .iter_mut()
                .zip(&later.representations)
            {
                let adjacent = match (&prev.media_plan, &next.media_plan) {
                    (
                        DashMediaPlan::SingleFile { path: a, .. },
                        DashMediaPlan::SingleFile { path: b, .. },
                    ) => a == b,
                    (DashMediaPlan::SingleFile { .. }, _)
                    | (_, DashMediaPlan::SingleFile { .. }) => false,
                    // Segments already select the media. Use the next offset
                    // only to reconcile a rounded, known period boundary.
                    _ => earlier.duration_us.is_some(),
                };
                if adjacent
                    && prev.window.timescale.unwrap_or(1) == next.window.timescale.unwrap_or(1)
                    && next.window.offset > prev.window.offset
                {
                    prev.window.next_offset = Some(next.window.offset);
                }
            }
        }
        Ok(ParsedDashManifest {
            periods: self.periods,
        })
    }
}

fn parse_dash_duration_us(path: &Path, value: &str) -> Result<u64, MuxError> {
    let Some(mut remainder) = value.strip_prefix("PT") else {
        return Err(invalid_dash_manifest(
            path,
            "only `PT...` DASH duration strings are supported on the local path-only ingest surface",
        ));
    };
    if remainder.is_empty() {
        return Err(invalid_dash_manifest(path, "empty DASH duration string"));
    }

    let mut total_seconds = 0_f64;
    let mut saw_component = false;
    while !remainder.is_empty() {
        let component_len = remainder
            .find(|ch: char| !matches!(ch, '0'..='9' | '.'))
            .ok_or_else(|| {
                invalid_dash_manifest(path, "DASH duration component is missing a unit suffix")
            })?;
        let (number, rest) = remainder.split_at(component_len);
        let Some(unit) = rest.chars().next() else {
            return Err(invalid_dash_manifest(
                path,
                "DASH duration component is missing a unit suffix",
            ));
        };
        let magnitude = number.parse::<f64>().map_err(|_| {
            invalid_dash_manifest(path, "DASH duration component is not a valid number")
        })?;
        if !magnitude.is_finite() || magnitude < 0.0 {
            return Err(invalid_dash_manifest(
                path,
                "DASH duration component must be a finite non-negative value",
            ));
        }
        match unit {
            'H' => total_seconds += magnitude * 3600.0,
            'M' => total_seconds += magnitude * 60.0,
            'S' => total_seconds += magnitude,
            _ => {
                return Err(invalid_dash_manifest(
                    path,
                    "unsupported DASH duration unit on the local path-only ingest surface",
                ));
            }
        }
        saw_component = true;
        remainder = &rest[unit.len_utf8()..];
    }

    if !saw_component {
        return Err(invalid_dash_manifest(path, "empty DASH duration string"));
    }

    let micros = (total_seconds * 1_000_000.0).round();
    if !micros.is_finite() || micros < 0.0 || micros > u64::MAX as f64 {
        return Err(invalid_dash_manifest(
            path,
            "DASH duration is too large for the current local ingest surface",
        ));
    }
    Ok(micros as u64)
}

enum PendingDashTarget<'a> {
    Representation(&'a mut PendingRepresentation),
    AdaptationDefaults(&'a mut PendingRepresentationDefaults),
}

impl PendingDashTarget<'_> {
    fn window(&mut self) -> &mut DashWindow {
        match self {
            Self::Representation(pending) => &mut pending.window,
            Self::AdaptationDefaults(pending) => &mut pending.window,
        }
    }

    fn segment_base(&mut self) -> &mut Option<SegmentBase> {
        match self {
            Self::Representation(pending) => &mut pending.segment_base,
            Self::AdaptationDefaults(pending) => &mut pending.segment_base,
        }
    }

    fn set_template_initialization(&mut self, value: String) {
        match self {
            Self::Representation(pending) => pending.template_initialization = Some(value),
            Self::AdaptationDefaults(pending) => pending.template_initialization = Some(value),
        }
    }

    fn set_template_media(&mut self, value: String) {
        match self {
            Self::Representation(pending) => pending.template_media = Some(value),
            Self::AdaptationDefaults(pending) => pending.template_media = Some(value),
        }
    }

    fn set_template_start_number(&mut self, value: usize) {
        match self {
            Self::Representation(pending) => pending.template_start_number = Some(value),
            Self::AdaptationDefaults(pending) => pending.template_start_number = Some(value),
        }
    }

    fn template_next_time(&self) -> Option<u64> {
        match self {
            Self::Representation(pending) => pending.template_next_time,
            Self::AdaptationDefaults(pending) => pending.template_next_time,
        }
    }

    fn set_template_next_time(&mut self, value: Option<u64>) {
        match self {
            Self::Representation(pending) => pending.template_next_time = value,
            Self::AdaptationDefaults(pending) => pending.template_next_time = value,
        }
    }

    fn push_template_segment_time(&mut self, value: Option<u64>) {
        match self {
            Self::Representation(pending) => pending.template_segment_times.push(value),
            Self::AdaptationDefaults(pending) => pending.template_segment_times.push(value),
        }
    }

    fn set_list_initialization(&mut self, value: Option<String>) {
        match self {
            Self::Representation(pending) => pending.list_initialization = value,
            Self::AdaptationDefaults(pending) => pending.list_initialization = value,
        }
    }

    fn push_list_media(&mut self, value: String) {
        match self {
            Self::Representation(pending) => pending.list_media.push(value),
            Self::AdaptationDefaults(pending) => pending.list_media.push(value),
        }
    }
}

fn build_representation_plan(
    manifest_path: &Path,
    global_base_url: &Option<String>,
    period_base_url: &Option<String>,
    adaptation_base_url: &Option<String>,
    representation: PendingRepresentation,
) -> Result<DashRepresentationPlan, MuxError> {
    let mut base_url_parts = Vec::new();
    if let Some(base_url) = global_base_url.as_ref().filter(|value| !value.is_empty()) {
        base_url_parts.push(base_url.clone());
    }
    if let Some(base_url) = period_base_url.as_ref().filter(|value| !value.is_empty()) {
        base_url_parts.push(base_url.clone());
    }
    if let Some(base_url) = adaptation_base_url
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        base_url_parts.push(base_url.clone());
    }
    if let Some(base_url) = representation
        .base_url
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        base_url_parts.push(base_url.clone());
    }
    let initialization = representation
        .list_initialization
        .or(representation.template_initialization)
        .map(|template| DashTemplateExpansion {
            template,
            number: None,
            time: None,
        });
    let media_plan = if let Some(ranges) = representation.segment_base {
        if initialization.is_some()
            || !representation.list_media.is_empty()
            || representation.template_media.is_some()
        {
            return Err(invalid_dash_manifest(
                manifest_path,
                "SegmentBase cannot be mixed with other segment addressing",
            ));
        }
        let file = base_url_parts.pop().ok_or_else(|| {
            invalid_dash_manifest(manifest_path, "SegmentBase requires a local BaseURL")
        })?;
        let path = resolve_dash_path(manifest_path, &base_url_parts, &file)?;
        DashMediaPlan::SingleFile { path, ranges }
    } else if !representation.list_media.is_empty() {
        DashMediaPlan::Explicit(
            representation
                .list_media
                .into_iter()
                .map(|template| DashTemplateExpansion {
                    template,
                    number: None,
                    time: None,
                })
                .collect(),
        )
    } else if let Some(media_template) = representation.template_media {
        if representation.template_segment_times.is_empty() {
            if dash_template_uses_token(&media_template, "Time") {
                return Err(invalid_dash_manifest(
                    manifest_path,
                    "SegmentTemplate used `$Time$` without one SegmentTimeline",
                ));
            }
            if !dash_template_uses_token(&media_template, "Number") {
                return Err(invalid_dash_manifest(
                    manifest_path,
                    "SegmentTemplate without one SegmentTimeline must use `$Number$` so the local path-only importer can enumerate segment files",
                ));
            }
            DashMediaPlan::NumberTemplate {
                media_template,
                start_number: representation.template_start_number.unwrap_or(1),
            }
        } else {
            DashMediaPlan::Explicit(
                representation
                    .template_segment_times
                    .into_iter()
                    .enumerate()
                    .map(|(index, time)| {
                        let number = representation
                            .template_start_number
                            .unwrap_or(1)
                            .checked_add(index)
                            .ok_or(MuxError::LayoutOverflow("MPD segment number"))?;
                        Ok(DashTemplateExpansion {
                            template: media_template.clone(),
                            number: Some(number),
                            time,
                        })
                    })
                    .collect::<Result<Vec<_>, MuxError>>()?,
            )
        }
    } else {
        DashMediaPlan::Explicit(Vec::new())
    };
    Ok(DashRepresentationPlan {
        manifest_path: manifest_path.to_path_buf(),
        base_url_parts,
        language: representation.language,
        representation_id: representation.representation_id,
        bandwidth: representation.bandwidth,
        initialization,
        window: representation.window,
        media_plan,
    })
}

impl DashRepresentationPlan {
    fn into_source(
        self,
        paths: Vec<ResolvedDashSegmentPath>,
        duration_us: Option<u64>,
    ) -> Result<DashSource, MuxError> {
        let window = DashWindow {
            single_file: matches!(self.media_plan, DashMediaPlan::SingleFile { .. }),
            duration_us: duration_us.or(self.window.duration_us),
            ..self.window
        };
        Ok(DashSource {
            spec: build_segmented_source_spec(&self.manifest_path, paths)?,
            language: self.language,
            window,
        })
    }
}

fn resolve_representation_paths_sync(
    plan: &DashRepresentationPlan,
) -> Result<Vec<ResolvedDashSegmentPath>, MuxError> {
    let mut source_paths = Vec::new();
    if let Some(initialization) = &plan.initialization {
        source_paths.push(resolve_dash_segment_path_sync(plan, initialization)?);
    }
    match &plan.media_plan {
        DashMediaPlan::SingleFile { path, ranges } => {
            let mut reader = fs::File::open(path)?;
            let size = reader.metadata()?.len();
            let boxes = crate::extract::extract_boxes(&mut reader, None, &SegmentBase::paths())?;
            source_paths.push(ranges.resolve(&plan.manifest_path, path, size, &boxes)?);
        }
        DashMediaPlan::Explicit(media_entries) => {
            for media in media_entries {
                source_paths.push(resolve_dash_segment_path_sync(plan, media)?);
            }
        }
        DashMediaPlan::NumberTemplate {
            media_template,
            start_number,
        } => {
            source_paths.extend(resolve_dash_number_template_paths_sync(
                plan,
                media_template,
                *start_number,
            )?);
        }
    }
    if source_paths.is_empty() {
        return Err(invalid_dash_manifest(
            &plan.manifest_path,
            "Representation did not resolve to any initialization or segment file paths",
        ));
    }
    Ok(source_paths)
}

#[cfg(feature = "async")]
async fn resolve_representation_paths_async(
    plan: &DashRepresentationPlan,
) -> Result<Vec<ResolvedDashSegmentPath>, MuxError> {
    let mut source_paths = Vec::new();
    if let Some(initialization) = &plan.initialization {
        source_paths.push(resolve_dash_segment_path_async(plan, initialization).await?);
    }
    match &plan.media_plan {
        DashMediaPlan::SingleFile { path, ranges } => {
            let mut reader = tokio_fs::File::open(path).await?;
            let size = reader.metadata().await?.len();
            let boxes =
                crate::extract::extract_boxes_async(&mut reader, None, &SegmentBase::paths())
                    .await?;
            source_paths.push(ranges.resolve(&plan.manifest_path, path, size, &boxes)?);
        }
        DashMediaPlan::Explicit(media_entries) => {
            for media in media_entries {
                source_paths.push(resolve_dash_segment_path_async(plan, media).await?);
            }
        }
        DashMediaPlan::NumberTemplate {
            media_template,
            start_number,
        } => {
            source_paths.extend(
                resolve_dash_number_template_paths_async(plan, media_template, *start_number)
                    .await?,
            );
        }
    }
    if source_paths.is_empty() {
        return Err(invalid_dash_manifest(
            &plan.manifest_path,
            "Representation did not resolve to any initialization or segment file paths",
        ));
    }
    Ok(source_paths)
}

fn resolve_dash_segment_path_sync(
    plan: &DashRepresentationPlan,
    expansion: &DashTemplateExpansion,
) -> Result<ResolvedDashSegmentPath, MuxError> {
    let media = expand_dash_template(
        &plan.manifest_path,
        &expansion.template,
        plan.representation_id.as_deref(),
        plan.bandwidth,
        expansion.number,
        expansion.time,
    )?;
    let path = resolve_dash_path(&plan.manifest_path, &plan.base_url_parts, &media)?;
    let size = fs::metadata(&path)
        .map_err(|error| {
            MuxError::Io(std::io::Error::new(
                error.kind(),
                format!("failed to stat DASH segment `{}`: {error}", path.display()),
            ))
        })?
        .len();
    Ok(ResolvedDashSegmentPath { path, size })
}

#[cfg(feature = "async")]
async fn resolve_dash_segment_path_async(
    plan: &DashRepresentationPlan,
    expansion: &DashTemplateExpansion,
) -> Result<ResolvedDashSegmentPath, MuxError> {
    let media = expand_dash_template(
        &plan.manifest_path,
        &expansion.template,
        plan.representation_id.as_deref(),
        plan.bandwidth,
        expansion.number,
        expansion.time,
    )?;
    let path = resolve_dash_path(&plan.manifest_path, &plan.base_url_parts, &media)?;
    let size = tokio_fs::metadata(&path)
        .await
        .map_err(|error| {
            MuxError::Io(std::io::Error::new(
                error.kind(),
                format!("failed to stat DASH segment `{}`: {error}", path.display()),
            ))
        })?
        .len();
    Ok(ResolvedDashSegmentPath { path, size })
}

fn resolve_dash_number_template_paths_sync(
    plan: &DashRepresentationPlan,
    media_template: &str,
    start_number: usize,
) -> Result<Vec<ResolvedDashSegmentPath>, MuxError> {
    let mut source_paths = Vec::new();
    let mut next_number = start_number;
    loop {
        let expansion = DashTemplateExpansion {
            template: media_template.to_string(),
            number: Some(next_number),
            time: None,
        };
        match resolve_dash_segment_path_sync(plan, &expansion) {
            Ok(resolved) => {
                source_paths.push(resolved);
                next_number = next_number
                    .checked_add(1)
                    .ok_or(MuxError::LayoutOverflow("MPD segment number"))?;
            }
            Err(MuxError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                if source_paths.is_empty() {
                    return Err(invalid_dash_manifest(
                        &plan.manifest_path,
                        "SegmentTemplate did not resolve any local numbered segment file paths",
                    ));
                }
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(source_paths)
}

#[cfg(feature = "async")]
async fn resolve_dash_number_template_paths_async(
    plan: &DashRepresentationPlan,
    media_template: &str,
    start_number: usize,
) -> Result<Vec<ResolvedDashSegmentPath>, MuxError> {
    let mut source_paths = Vec::new();
    let mut next_number = start_number;
    loop {
        let expansion = DashTemplateExpansion {
            template: media_template.to_string(),
            number: Some(next_number),
            time: None,
        };
        match resolve_dash_segment_path_async(plan, &expansion).await {
            Ok(resolved) => {
                source_paths.push(resolved);
                next_number = next_number
                    .checked_add(1)
                    .ok_or(MuxError::LayoutOverflow("MPD segment number"))?;
            }
            Err(MuxError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                if source_paths.is_empty() {
                    return Err(invalid_dash_manifest(
                        &plan.manifest_path,
                        "SegmentTemplate did not resolve any local numbered segment file paths",
                    ));
                }
                break;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(source_paths)
}

fn build_segmented_source_spec(
    manifest_path: &Path,
    source_paths: Vec<ResolvedDashSegmentPath>,
) -> Result<SegmentedMuxSourceSpec, MuxError> {
    let mut logical_offset = 0_u64;
    let mut segments = Vec::with_capacity(source_paths.len());
    for resolved in source_paths {
        let mut source_offset = 0;
        while source_offset < resolved.size {
            let size = (resolved.size - source_offset).min(u64::from(u32::MAX)) as u32;
            segments.push(SegmentedMuxSourceSegment {
                logical_offset,
                data: SegmentedMuxSourceSegmentData::ExternalFileRange {
                    path: resolved.path.clone(),
                    source_offset,
                    size,
                },
            });
            source_offset += u64::from(size);
            logical_offset = logical_offset
                .checked_add(u64::from(size))
                .ok_or(MuxError::LayoutOverflow("MPD segmented source size"))?;
        }
    }
    Ok(SegmentedMuxSourceSpec {
        path: manifest_path.to_path_buf(),
        segments,
        total_size: logical_offset,
    })
}

fn expand_dash_template(
    manifest_path: &Path,
    template: &str,
    representation_id: Option<&str>,
    bandwidth: Option<usize>,
    number: Option<usize>,
    time: Option<u64>,
) -> Result<String, MuxError> {
    let mut expanded = String::with_capacity(template.len());
    let mut cursor = 0usize;
    while let Some(token_start_rel) = template[cursor..].find('$') {
        let token_start = cursor + token_start_rel;
        expanded.push_str(&template[cursor..token_start]);
        if template[token_start..].starts_with("$$") {
            expanded.push('$');
            cursor = token_start + 2;
            continue;
        }
        let token_end_rel = template[token_start + 1..].find('$').ok_or_else(|| {
            invalid_dash_manifest(
                manifest_path,
                &format!("unterminated SegmentTemplate token in `{template}`"),
            )
        })?;
        let token_end = token_start + 1 + token_end_rel;
        expanded.push_str(&expand_dash_template_token(
            manifest_path,
            &template[token_start + 1..token_end],
            representation_id,
            bandwidth,
            number,
            time,
        )?);
        cursor = token_end + 1;
    }
    expanded.push_str(&template[cursor..]);
    Ok(expanded)
}

fn dash_template_uses_token(template: &str, token_name: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(token_start_rel) = template[cursor..].find('$') {
        let token_start = cursor + token_start_rel;
        if template[token_start..].starts_with("$$") {
            cursor = token_start + 2;
            continue;
        }
        let Some(token_end_rel) = template[token_start + 1..].find('$') else {
            return false;
        };
        let token_end = token_start + 1 + token_end_rel;
        let token = &template[token_start + 1..token_end];
        let name = token.split('%').next().unwrap_or(token);
        if name == token_name {
            return true;
        }
        cursor = token_end + 1;
    }
    false
}

fn expand_dash_template_token(
    manifest_path: &Path,
    token: &str,
    representation_id: Option<&str>,
    bandwidth: Option<usize>,
    number: Option<usize>,
    time: Option<u64>,
) -> Result<String, MuxError> {
    let (name, width, zero_pad) = parse_dash_token_format(manifest_path, token)?;
    match name {
        "RepresentationID" => {
            if width.is_some() || zero_pad {
                return Err(invalid_dash_manifest(
                    manifest_path,
                    "`$RepresentationID$` does not support integer-width formatting",
                ));
            }
            Ok(representation_id
                .ok_or_else(|| {
                    invalid_dash_manifest(
                        manifest_path,
                        "SegmentTemplate used `$RepresentationID$` without one Representation `id` attribute",
                    )
                })?
                .to_string())
        }
        "Bandwidth" => format_dash_template_number(
            manifest_path,
            bandwidth.map(|value| value as u64),
            width,
            zero_pad,
            "SegmentTemplate used `$Bandwidth$` without one Representation `bandwidth` attribute",
        ),
        "Number" => format_dash_template_number(
            manifest_path,
            number.map(|value| value as u64),
            width,
            zero_pad,
            "SegmentTemplate used `$Number$` outside one numbered media-template expansion",
        ),
        "Time" => format_dash_template_number(
            manifest_path,
            time,
            width,
            zero_pad,
            "SegmentTemplate used `$Time$` outside one timeline-backed media-template expansion",
        ),
        _ => Err(invalid_dash_manifest(
            manifest_path,
            &format!("unsupported SegmentTemplate token `${token}$`"),
        )),
    }
}

fn parse_dash_token_format<'a>(
    manifest_path: &Path,
    token: &'a str,
) -> Result<(&'a str, Option<usize>, bool), MuxError> {
    let Some(format_start) = token.find('%') else {
        return Ok((token, None, false));
    };
    let name = &token[..format_start];
    let format = &token[format_start + 1..];
    let Some(format_body) = format.strip_suffix('d') else {
        return Err(invalid_dash_manifest(
            manifest_path,
            &format!("unsupported SegmentTemplate integer formatter `%{format}` in `${token}$`"),
        ));
    };
    let (zero_pad, digits) = if let Some(rest) = format_body.strip_prefix('0') {
        (true, rest)
    } else {
        (false, format_body)
    };
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(invalid_dash_manifest(
            manifest_path,
            &format!("unsupported SegmentTemplate integer formatter `%{format}` in `${token}$`"),
        ));
    }
    let width = digits.parse::<usize>().map_err(|_| {
        invalid_dash_manifest(
            manifest_path,
            &format!("unsupported SegmentTemplate integer formatter `%{format}` in `${token}$`"),
        )
    })?;
    Ok((name, Some(width), zero_pad))
}

fn format_dash_template_number(
    manifest_path: &Path,
    value: Option<u64>,
    width: Option<usize>,
    zero_pad: bool,
    missing_message: &'static str,
) -> Result<String, MuxError> {
    let value = value.ok_or_else(|| invalid_dash_manifest(manifest_path, missing_message))?;
    match width {
        Some(width) if zero_pad => Ok(format!("{value:0width$}")),
        Some(width) => Ok(format!("{value:width$}")),
        None => Ok(value.to_string()),
    }
}

fn resolve_dash_path(
    manifest_path: &Path,
    base_urls: &[String],
    url: &str,
) -> Result<PathBuf, MuxError> {
    let mut joined = manifest_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default();
    for base_url in base_urls {
        if let Some(local_path) = resolve_dash_local_file_uri(base_url) {
            joined = if local_path.is_absolute() {
                local_path
            } else {
                joined.join(local_path)
            };
            continue;
        }
        if is_unsupported_dash_url(base_url) {
            return Err(invalid_dash_manifest(
                manifest_path,
                "remote MPD URLs are not supported on the current path-only ingest surface; only local paths and file:// URIs are supported",
            ));
        }
        joined = joined.join(PathBuf::from(base_url));
    }
    if let Some(local_path) = resolve_dash_local_file_uri(url) {
        return Ok(if local_path.is_absolute() {
            local_path
        } else {
            joined.join(local_path)
        });
    }
    if is_unsupported_dash_url(url) {
        return Err(invalid_dash_manifest(
            manifest_path,
            "remote MPD URLs are not supported on the current path-only ingest surface; only local paths and file:// URIs are supported",
        ));
    }
    let candidate = PathBuf::from(url);
    if candidate.is_absolute() {
        Ok(candidate)
    } else {
        Ok(joined.join(candidate))
    }
}

fn resolve_dash_local_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:")?;
    if let Some(path) = rest.strip_prefix("///") {
        return resolve_dash_local_absolute_file_uri_path(path);
    }
    if let Some(authority_path) = rest.strip_prefix("//") {
        let (authority, path) = authority_path.split_once('/')?;
        if authority.eq_ignore_ascii_case("localhost") {
            return resolve_dash_local_absolute_file_uri_path(path);
        }
        return resolve_dash_local_authority_file_uri_path(authority, path);
    }
    if let Some(path) = rest.strip_prefix('/') {
        return resolve_dash_local_single_slash_file_uri_path(path);
    }
    None
}

fn is_unsupported_dash_url(value: &str) -> bool {
    value.starts_with("file:") || value.contains("://")
}

#[cfg(windows)]
fn resolve_dash_local_single_slash_file_uri_path(path: &str) -> Option<PathBuf> {
    if path.len() >= 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() {
        Some(PathBuf::from(path))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn resolve_dash_local_single_slash_file_uri_path(path: &str) -> Option<PathBuf> {
    resolve_dash_local_absolute_file_uri_path(path)
}

#[cfg(windows)]
fn resolve_dash_local_absolute_file_uri_path(path: &str) -> Option<PathBuf> {
    if path.len() >= 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() {
        Some(PathBuf::from(path))
    } else if path.starts_with('/') {
        Some(PathBuf::from(format!(
            r"\\{}",
            path.trim_start_matches('/').replace('/', "\\")
        )))
    } else if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

#[cfg(windows)]
fn resolve_dash_local_authority_file_uri_path(authority: &str, path: &str) -> Option<PathBuf> {
    if authority.is_empty() || path.is_empty() {
        None
    } else if authority.len() == 2
        && authority.as_bytes()[1] == b':'
        && authority.as_bytes()[0].is_ascii_alphabetic()
    {
        Some(PathBuf::from(format!("{authority}/{path}")))
    } else {
        Some(PathBuf::from(format!(
            r"\\{}\{}",
            authority,
            path.replace('/', "\\")
        )))
    }
}

#[cfg(not(windows))]
fn resolve_dash_local_absolute_file_uri_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(format!("/{}", path.trim_start_matches('/'))))
    }
}

#[cfg(not(windows))]
fn resolve_dash_local_authority_file_uri_path(_authority: &str, _path: &str) -> Option<PathBuf> {
    None
}

fn poll_next_xml_event(
    input: &str,
    cursor: &mut usize,
    eof: bool,
) -> Result<DashXmlEventPoll, String> {
    while *cursor < input.len() {
        let rest = &input[*cursor..];
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                return if eof {
                    Err("unterminated XML declaration in DASH manifest".to_string())
                } else {
                    Ok(DashXmlEventPoll::NeedMore)
                };
            };
            *cursor += end + 2;
            continue;
        }
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                return if eof {
                    Err("unterminated XML comment in DASH manifest".to_string())
                } else {
                    Ok(DashXmlEventPoll::NeedMore)
                };
            };
            *cursor += end + 3;
            continue;
        }
        if rest.starts_with('<') {
            let tag_end = match find_xml_tag_end(rest) {
                Ok(tag_end) => tag_end,
                Err(message) => {
                    return if eof {
                        Err(message)
                    } else {
                        Ok(DashXmlEventPoll::NeedMore)
                    };
                }
            };
            let tag = parse_xml_tag(&rest[..=tag_end])?;
            *cursor += tag_end + 1;
            return Ok(DashXmlEventPoll::Event(DashXmlEvent::Tag(tag)));
        }
        let Some(next_tag) = rest.find('<') else {
            if eof {
                let text = xml_unescape_attr(rest)?;
                *cursor = input.len();
                if text.trim().is_empty() {
                    continue;
                }
                return Ok(DashXmlEventPoll::Event(DashXmlEvent::Text(text)));
            }
            return Ok(DashXmlEventPoll::NeedMore);
        };
        let text = xml_unescape_attr(&rest[..next_tag])?;
        *cursor += next_tag;
        if text.trim().is_empty() {
            continue;
        }
        return Ok(DashXmlEventPoll::Event(DashXmlEvent::Text(text)));
    }
    Ok(DashXmlEventPoll::End)
}

fn find_xml_tag_end(text: &str) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let mut in_quotes = false;
    let mut index = 1usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => in_quotes = !in_quotes,
            b'>' if !in_quotes => return Ok(index),
            _ => {}
        }
        index += 1;
    }
    Err("unterminated XML tag in DASH manifest".to_string())
}

fn parse_xml_tag(tag_text: &str) -> Result<XmlTag, String> {
    let trimmed = tag_text.trim();
    if let Some(content) = trimmed
        .strip_prefix("</")
        .and_then(|value| value.strip_suffix('>'))
    {
        return Ok(XmlTag {
            name: content.trim().to_string(),
            attrs: BTreeMap::new(),
            self_closing: false,
            closing: true,
        });
    }
    let mut inner = trimmed
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
        .ok_or_else(|| format!("unsupported MPD tag `{trimmed}`"))?
        .trim();
    let self_closing = inner.ends_with('/');
    if self_closing {
        inner = inner[..inner.len() - 1].trim_end();
    }
    let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
    let name = inner[..name_end].to_string();
    let mut attrs = BTreeMap::new();
    let mut cursor = inner[name_end..].trim_start();
    while !cursor.is_empty() {
        let Some(eq_pos) = cursor.find('=') else {
            return Err(format!("malformed MPD attribute list in `{trimmed}`"));
        };
        let key = cursor[..eq_pos].trim();
        if key.is_empty() {
            return Err(format!("malformed MPD attribute list in `{trimmed}`"));
        }
        let rest = cursor[eq_pos + 1..].trim_start();
        let Some(rest) = rest.strip_prefix('"') else {
            return Err(format!(
                "MPD attribute `{key}` in `{trimmed}` must use double quotes"
            ));
        };
        let Some(value_end) = rest.find('"') else {
            return Err(format!("unterminated MPD attribute `{key}` in `{trimmed}`"));
        };
        attrs.insert(key.to_string(), xml_unescape_attr(&rest[..value_end])?);
        cursor = rest[value_end + 1..].trim_start();
    }
    Ok(XmlTag {
        name,
        attrs,
        self_closing,
        closing: false,
    })
}

fn extract_xml_root_name(prefix: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(prefix).ok()?;
    let text = text.trim_start_matches('\u{FEFF}').trim_start();
    let text = if text.starts_with("<?xml") {
        let end = text.find("?>")?;
        text[end + 2..].trim_start()
    } else {
        text
    };
    let body = text.strip_prefix('<')?;
    let name_end = body
        .find(|ch: char| ch.is_whitespace() || ch == '>' || ch == '/')
        .unwrap_or(body.len());
    if name_end == 0 {
        None
    } else {
        Some(body[..name_end].to_string())
    }
}

fn xml_unescape_attr(value: &str) -> Result<String, String> {
    let mut rendered = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '&' {
            rendered.push(ch);
            continue;
        }
        let mut entity = String::new();
        for next in chars.by_ref() {
            if next == ';' {
                break;
            }
            entity.push(next);
        }
        match entity.as_str() {
            "amp" => rendered.push('&'),
            "lt" => rendered.push('<'),
            "gt" => rendered.push('>'),
            "quot" => rendered.push('"'),
            "#39" => rendered.push('\''),
            _ => return Err(format!("unsupported XML entity `&{entity};`")),
        }
    }
    Ok(rendered)
}

fn attrs_optional_string(
    path: &Path,
    attrs: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<String>, MuxError> {
    let Some(value) = attrs.get(key) else {
        return Ok(None);
    };
    if value.is_empty() {
        return Err(invalid_dash_manifest(
            path,
            &format!("attribute `{key}` must not be empty"),
        ));
    }
    Ok(Some(value.clone()))
}

fn attrs_optional_usize(
    path: &Path,
    attrs: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<usize>, MuxError> {
    let Some(value) = attrs.get(key) else {
        return Ok(None);
    };
    value.parse::<usize>().map(Some).map_err(|_| {
        invalid_dash_manifest(
            path,
            &format!("attribute `{key}` must be one platform-sized unsigned integer"),
        )
    })
}

fn attrs_optional_u64(
    path: &Path,
    attrs: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<u64>, MuxError> {
    let Some(value) = attrs.get(key) else {
        return Ok(None);
    };
    value.parse::<u64>().map(Some).map_err(|_| {
        invalid_dash_manifest(
            path,
            &format!("attribute `{key}` must be one unsigned 64-bit integer"),
        )
    })
}

fn invalid_dash_manifest(path: &Path, message: &str) -> MuxError {
    MuxError::UnsupportedTrackImport {
        spec: path.display().to_string(),
        message: format!("invalid DASH manifest: {message}"),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/mux/demux/dash.rs"]
mod tests;
