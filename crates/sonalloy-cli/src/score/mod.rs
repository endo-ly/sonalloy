mod drums;
pub(crate) mod events;
mod lower;
mod parse;
mod resolve;
mod syntax;
mod time;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use num_traits::ToPrimitive;
use serde::Serialize;
use serde_json::Value;

use events::{MeterChange, MusicalEvent, PerformanceEvents, TempoChange};
use time::q;

type Result<T> = std::result::Result<T, Error>;

/// A known Score extension that Sonalloy ignores for built-in playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Extension {
    Kits,
    Lyrics,
    Mix,
    InstrumentSource,
    InstrumentEffects,
    InstrumentKit,
    InstrumentAudio,
    AudioClips,
    PartLyrics,
    Articulation,
    Cc,
    CcAutomation,
    Breath,
    VoiceDynamics,
    VoiceStyle,
}

impl Extension {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Kits => "kits",
            Self::Lyrics => "lyrics",
            Self::Mix => "mix",
            Self::InstrumentSource => "instrument source",
            Self::InstrumentEffects => "instrument effects",
            Self::InstrumentKit => "instrument kit",
            Self::InstrumentAudio => "instrument audio",
            Self::AudioClips => "section audio clips",
            Self::PartLyrics => "part lyrics",
            Self::Articulation => "articulation event",
            Self::Cc => "cc event",
            Self::CcAutomation => "cc automation event",
            Self::Breath => "breath event",
            Self::VoiceDynamics => "voice dynamics event",
            Self::VoiceStyle => "voice style event",
        }
    }

    fn event(kind: &str) -> Option<Self> {
        match kind {
            "articulation" => Some(Self::Articulation),
            "cc" => Some(Self::Cc),
            "breath" => Some(Self::Breath),
            "voice_dynamics" => Some(Self::VoiceDynamics),
            "voice_style" => Some(Self::VoiceStyle),
            _ => None,
        }
    }
}

pub(super) fn is_extension_event(event: &Value) -> bool {
    event_extension(event).is_some()
}

fn event_extension(event: &Value) -> Option<Extension> {
    let kind = event.get("kind").and_then(Value::as_str)?;
    if let Some(extension) = Extension::event(kind) {
        return Some(extension);
    }
    if kind == "automation"
        && event
            .get("control")
            .and_then(Value::as_str)
            .and_then(cc_number)
            .is_some()
    {
        return Some(Extension::CcAutomation);
    }
    None
}

fn cc_number(control: &str) -> Option<u8> {
    let number = control.strip_prefix("cc:")?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse::<u8>().ok().filter(|number| *number <= 127)
}

/// One extension site that the analysis ignored.
#[derive(Clone, Debug)]
pub(crate) struct ExtensionNotice {
    pub(crate) path: String,
    pub(crate) extension: Extension,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

/// A non-fatal problem found while expanding a Score, such as a clamped velocity.
#[derive(Clone, Debug)]
pub(crate) struct ScoreWarning {
    pub(crate) path: String,
    pub(crate) message: String,
}

#[derive(Debug, Default)]
struct ErrorContext {
    token_location: Option<(usize, String)>,
    score_position: Option<time::Quarter>,
    section: Option<String>,
    occurrence: Option<usize>,
    bar: Option<usize>,
    step: Option<String>,
    source_bar: Option<usize>,
}

/// A score parsing or expansion error with its resolved source details.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {message}")]
pub(crate) struct Error {
    pub(crate) path: String,
    pub(crate) message: String,
    pub(crate) detail: Box<Value>,
    line: usize,
    column: usize,
    actual: Option<Box<Value>>,
    context: Option<Box<ErrorContext>>,
}

impl Error {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            detail: Box::new(Value::Null),
            path: path.into(),
            message: message.into(),
            line: 0,
            column: 0,
            actual: None,
            context: None,
        }
    }
    fn at(mut self, path: &str) -> Self {
        if self.path.is_empty() {
            self.path = path.into();
        }
        self
    }
    fn with_token_location(mut self, path: &str, offset: usize, token: &str) -> Self {
        self = self.at(path);
        self.context.get_or_insert_with(Box::default).token_location =
            Some((offset, token.to_owned()));
        self
    }
    /// Places an error raised while reading one `bar` of the scalar at `path`,
    /// where the bar starts at `offset`.
    fn in_bar(mut self, path: &str, offset: usize, bar: &str) -> Self {
        let context = self.context.get_or_insert_with(Box::default);
        if context.token_location.is_none() {
            // A folded scalar breaks lines between words, so only a word can be
            // found in the source text.
            let word = bar.split_whitespace().next().unwrap_or_default();
            context.token_location = Some((bar.len() - bar.trim_start().len(), word.to_owned()));
            self.actual = Some(Box::new(Value::String(bar.trim().to_owned())));
        }
        if let Some((start, _)) = &mut context.token_location {
            *start += offset;
        }
        self.at(path)
    }
    fn with_score_position(mut self, position: time::Quarter, source_bar: Option<usize>) -> Self {
        let context = self.context.get_or_insert_with(Box::default);
        context.score_position = Some(position);
        context.source_bar = source_bar;
        self
    }
    fn with_score_context(
        mut self,
        section: &str,
        occurrence: usize,
        bar: usize,
        step: String,
    ) -> Self {
        let context = self.context.get_or_insert_with(Box::default);
        context.section = Some(section.to_owned());
        context.occurrence = Some(occurrence);
        context.bar = Some(bar);
        context.step = Some(step);
        context.score_position = None;
        self
    }
    fn take_score_position(&mut self) -> Option<time::Quarter> {
        self.context
            .as_mut()
            .and_then(|context| context.score_position.take())
    }
    fn locate(mut self, source: &Source) -> Self {
        if let Some((offset, token)) = self
            .context
            .as_deref()
            .and_then(|context| context.token_location.as_ref())
            && let Some((line, column)) = source.token_location(&self.path, *offset, token)
        {
            self.line = line;
            self.column = column;
        }
        if self.line == 0 {
            let mut path = self.path.as_str();
            loop {
                if let Some(&(line, column)) = source.positions.get(path) {
                    self.line = line;
                    self.column = column;
                    break;
                }
                let Some(index) = path.rfind(['.', '[']) else {
                    break;
                };
                path = &path[..index];
            }
        }
        let token = self
            .context
            .as_deref()
            .and_then(|context| context.token_location.as_ref())
            .map(|(_, token)| Box::new(Value::String(token.clone())));
        self.actual = self
            .actual
            .or(token)
            .or_else(|| source.values.get(&self.path).cloned().map(Box::new));
        let mut path_context = self.path.as_str();
        let mut bar = self
            .context
            .as_deref()
            .and_then(|context| context.bar)
            .map(Value::from);
        let mut step = self
            .context
            .as_deref()
            .and_then(|context| context.step.clone())
            .map(Value::from);
        loop {
            if bar.is_some() {
                break;
            }
            if let Some(value) = source.values.get(&format!("{path_context}.at.bar")) {
                bar = Some(value.clone());
                step = source
                    .values
                    .get(&format!("{path_context}.at.step"))
                    .cloned();
                break;
            }
            let Some(index) = path_context.rfind(['.', '[']) else {
                break;
            };
            path_context = &path_context[..index];
        }
        let section = self
            .context
            .as_deref()
            .and_then(|context| context.section.clone())
            .or_else(|| {
                self.path
                    .strip_prefix("sections.")
                    .and_then(|s| s.split('.').next())
                    .map(str::to_owned)
            });
        let source_bar = self
            .context
            .as_deref()
            .and_then(|context| context.source_bar);
        let occurrence = self
            .context
            .as_deref()
            .and_then(|context| context.occurrence);
        self.detail = Box::new(
            serde_json::json!({"source_type":"score","source_bar":source_bar,"bar":bar,"step":step,"line":self.line,"column":self.column,"actual":self.actual,"expected":self.message,"section":section,"occurrence":occurrence}),
        );
        self
    }
}

#[derive(Debug, Clone, Default)]
struct Source {
    text: String,
    positions: BTreeMap<String, (usize, usize)>,
    indices: BTreeMap<String, usize>,
    values: BTreeMap<String, Value>,
}

impl Source {
    fn token_location(&self, path: &str, offset: usize, token: &str) -> Option<(usize, usize)> {
        let value = self.values.get(path)?.as_str()?;
        let start = *self.indices.get(path)?;
        let end = self
            .indices
            .values()
            .copied()
            .filter(|index| *index > start)
            .min()
            .unwrap_or(self.text.len());
        let prefix = value.get(..offset)?;
        let occurrence = prefix.match_indices(token).count();
        let raw = self.text.get(start..end)?;
        let raw_offset = raw.match_indices(token).nth(occurrence)?.0;
        let source_prefix = self.text.get(..start + raw_offset)?;
        let line = source_prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let column = source_prefix
            .rsplit('\n')
            .next()?
            .trim_end_matches('\r')
            .chars()
            .count()
            + 1;
        Some((line, column))
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Occurrence {
    pub(crate) section: String,
    pub(crate) bars: usize,
    pub(crate) tonic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) scale: Option<String>,
    pub(crate) start_tick: u64,
    pub(crate) end_tick: u64,
    pub(crate) bpm: f64,
    pub(crate) meter: String,
    pub(crate) chords: Vec<ChordChange>,
    pub(crate) bar_start_ticks: Vec<u64>,
    pub(crate) bar_end_ticks: Vec<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ChordChange {
    pub(crate) tick: u64,
    pub(crate) chord: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ScoreLane {
    pub(crate) id: String,
    pub(crate) gain_db: f64,
    pub(crate) pattern: PerformanceEvents,
    pub(crate) sources: Vec<EventSource>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct EventSource {
    pub(crate) path: String,
    pub(crate) spelling: Option<String>,
    #[serde(skip_serializing)]
    pub(crate) token_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_bar: Option<usize>,
    pub(crate) tick: u64,
    pub(crate) position_quarters: String,
    pub(crate) duration_quarters: String,
    pub(crate) line: usize,
    pub(crate) column: usize,
    pub(crate) section: String,
    pub(crate) bar: usize,
    pub(crate) step: String,
    pub(crate) occurrence: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct ScorePlan {
    source: Source,
    pub(crate) title: String,
    pub(crate) instruments: serde_json::Map<String, Value>,
    pub(crate) lanes: Vec<ScoreLane>,
    pub(crate) sections: Vec<Occurrence>,
    pub(crate) length_ticks: u64,
    pub(crate) ticks_per_beat: u16,
    pub(crate) master: Option<Value>,
    pub(crate) fade_out_seconds: f64,
    pub(crate) timeline: PerformanceEvents,
    pub(crate) warnings: Vec<ScoreWarning>,
    /// Known extensions ignored while expanding this Score.
    pub(crate) extension_notices: Vec<ExtensionNotice>,
    /// Instruments without a built-in source that built-in playback skips.
    pub(crate) excluded_instruments: BTreeSet<String>,
}

impl ScorePlan {
    /// Resolve source metadata for a diagnostic at a score field path.
    pub(crate) fn source_detail(&self, path: &str, message: &str) -> Value {
        *Error::new(path, message).locate(&self.source).detail
    }
}

/// Distinguishes file access failures from errors in the score itself.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReadError {
    #[error("could not read score: {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Parse(#[from] Error),
}

/// Read and expand a Score YAML file.
///
/// # Errors
/// Returns a file access error or a source-located score error.
pub(crate) fn read(path: &Path) -> std::result::Result<ScorePlan, ReadError> {
    let text = std::fs::read_to_string(path).map_err(|source| ReadError::Io {
        path: path.to_owned(),
        source,
    })?;
    Ok(compile(&text)?)
}

/// Parse, validate, and expand Score YAML into a musical plan.
///
/// # Errors
/// Returns a source-located error for invalid syntax, structure, or musical content.
pub(crate) fn compile(text: &str) -> Result<ScorePlan> {
    let mut source = Source::default();
    let result = parse::parse(text, &mut source).and_then(|mut document| {
        let source_less = source_less_instruments(&document);
        let extension_notices = ignore_extensions(&mut document, &source);
        resolve::validate_structure(&document, &source_less)?;
        lower::lower(&document).map(|mut plan| {
            plan.extension_notices = extension_notices;
            plan
        })
    });
    result
        .map_err(|error| error.locate(&source))
        .map(|mut plan| {
            for lane in &mut plan.lanes {
                for origin in &mut lane.sources {
                    if let Some((section, occurrence, bar, step)) =
                        tick_position(origin.tick, &plan.sections, plan.ticks_per_beat)
                    {
                        origin.section = section;
                        origin.occurrence = occurrence;
                        origin.bar = bar;
                        origin.step = step;
                    }
                    let token_location = origin
                        .token_offset
                        .zip(origin.spelling.as_deref())
                        .and_then(|(offset, token)| {
                            source.token_location(&origin.path, offset, token)
                        });
                    if let Some((line, column)) = token_location {
                        origin.line = line;
                        origin.column = column;
                        continue;
                    }
                    let mut path = origin.path.as_str();
                    loop {
                        if let Some(&(line, column)) = source.positions.get(path) {
                            origin.line = line;
                            origin.column = column;
                            break;
                        }
                        let Some(i) = path.rfind(['.', '[']) else {
                            break;
                        };
                        path = &path[..i];
                    }
                }
            }
            plan.source = source;
            plan.excluded_instruments = plan
                .instruments
                .iter()
                .filter(|(_, spec)| {
                    !["preset", "definition", "external"]
                        .iter()
                        .any(|key| spec.get(*key).is_some())
                })
                .map(|(id, _)| id.clone())
                .collect();
            exclude_audio_dependents(&mut plan);
            plan
        })
}

/// Returns the one-based count of `sections[index]` among sections with
/// the same name up to and including `index`.
pub(crate) fn section_occurrence(sections: &[Occurrence], index: usize) -> usize {
    sections[..=index]
        .iter()
        .filter(|candidate| candidate.section == sections[index].section)
        .count()
}

/// Returns the form section, occurrence, bar, and step of a tick.
fn tick_position(
    tick: u64,
    sections: &[Occurrence],
    ticks_per_beat: u16,
) -> Option<(String, usize, usize, String)> {
    let (index, section) = sections
        .iter()
        .enumerate()
        .find(|(_, section)| tick >= section.start_tick && tick < section.end_tick)
        .or_else(|| {
            sections
                .iter()
                .enumerate()
                .next_back()
                .filter(|(_, section)| tick == section.end_tick)
        })?;
    let (numerator, denominator) = syntax::meter(&section.meter).expect("resolved meter");
    let elapsed = q(
        i64::try_from(tick - section.start_tick).expect("resolved musical time"),
        i64::from(ticks_per_beat),
    );
    let bar_length = q(i64::from(numerator) * 4, i64::from(denominator));
    let index_in_section = (&elapsed / &bar_length)
        .to_integer()
        .to_usize()
        .expect("resolved bar")
        .min(section.bars - 1);
    let step = ((elapsed
        - bar_length * q(i64::try_from(index_in_section).expect("resolved bar"), 1))
        * q(4, 1)
        + q(1, 1))
    .to_string();
    let occurrence = section_occurrence(sections, index);
    Some((
        section.section.clone(),
        occurrence,
        index_in_section + 1,
        step,
    ))
}

/// Excludes instruments whose external audio input has no played source.
fn exclude_audio_dependents(plan: &mut ScorePlan) {
    loop {
        let mut changed = false;
        for (id, spec) in &plan.instruments {
            if plan.excluded_instruments.contains(id) {
                continue;
            }
            let missing = spec
                .get("audio_input")
                .and_then(Value::as_str)
                .is_some_and(|input| plan.excluded_instruments.contains(input));
            if missing {
                changed |= plan.excluded_instruments.insert(id.clone());
            }
        }
        if !changed {
            break;
        }
    }
}

/// An extension notice site: the extension kind and its display path.
type ExtensionNoticeSite = (Extension, String);

/// An extension key to remove, as a chain of object keys from the document
/// root. Events are never removed (see `ignore_extensions`), so removal
/// paths are object keys only.
type ExtensionRemoval = Vec<String>;

/// Collects extension notice and removal sites from the document.
fn collect_extension_sites(document: &Value) -> (Vec<ExtensionNoticeSite>, Vec<ExtensionRemoval>) {
    let mut notices = Vec::new();
    let mut removals = Vec::new();
    collect_top_level_sites(document, &mut notices, &mut removals);
    collect_instrument_sites(document, &mut notices, &mut removals);
    collect_section_media_sites(document, &mut notices, &mut removals);
    collect_event_sites(document, &mut notices);
    (notices, removals)
}

fn collect_event_sites(document: &Value, notices: &mut Vec<ExtensionNoticeSite>) {
    let Some(sections) = document.get("sections").and_then(Value::as_object) else {
        return;
    };
    for (name, section) in sections {
        let Some(events) = section.get("events").and_then(Value::as_array) else {
            continue;
        };
        for (index, event) in events.iter().enumerate() {
            if let Some(extension) = event_extension(event) {
                notices.push((extension, format!("sections.{name}.events[{index}]")));
            }
        }
    }
}

fn collect_top_level_sites(
    document: &Value,
    notices: &mut Vec<ExtensionNoticeSite>,
    removals: &mut Vec<ExtensionRemoval>,
) {
    for (key, extension) in [
        ("kits", Extension::Kits),
        ("lyrics", Extension::Lyrics),
        ("mix", Extension::Mix),
    ] {
        if document.get(key).is_some() {
            notices.push((extension, key.to_owned()));
            removals.push(vec![key.to_owned()]);
        }
    }
}

fn collect_instrument_sites(
    document: &Value,
    notices: &mut Vec<ExtensionNoticeSite>,
    removals: &mut Vec<ExtensionRemoval>,
) {
    let Some(instruments) = document.get("instruments").and_then(Value::as_object) else {
        return;
    };
    for (id, spec) in instruments {
        for (key, extension) in [
            ("source", Extension::InstrumentSource),
            ("effects", Extension::InstrumentEffects),
            ("kit", Extension::InstrumentKit),
            ("audio", Extension::InstrumentAudio),
        ] {
            if spec.get(key).is_some() {
                notices.push((extension, format!("instruments.{id}.{key}")));
                removals.push(vec!["instruments".to_owned(), id.clone(), key.to_owned()]);
            }
        }
    }
}

fn collect_section_media_sites(
    document: &Value,
    notices: &mut Vec<ExtensionNoticeSite>,
    removals: &mut Vec<ExtensionRemoval>,
) {
    let Some(sections) = document.get("sections").and_then(Value::as_object) else {
        return;
    };
    for (name, section) in sections {
        if section.get("audio_clips").is_some() {
            notices.push((
                Extension::AudioClips,
                format!("sections.{name}.audio_clips"),
            ));
            removals.push(vec![
                "sections".to_owned(),
                name.clone(),
                "audio_clips".to_owned(),
            ]);
        }
        if let Some(parts) = section.get("parts").and_then(Value::as_object) {
            for (part, value) in parts {
                if value.get("lyrics").is_some() {
                    notices.push((
                        Extension::PartLyrics,
                        format!("sections.{name}.parts.{part}.lyrics"),
                    ));
                    removals.push(vec![
                        "sections".to_owned(),
                        name.clone(),
                        "parts".to_owned(),
                        part.clone(),
                        "lyrics".to_owned(),
                    ]);
                }
            }
        }
    }
}

/// Returns the instruments whose built-in source is supplied by an extension.
fn source_less_instruments(document: &Value) -> BTreeSet<String> {
    document
        .get("instruments")
        .and_then(Value::as_object)
        .map(|instruments| {
            instruments
                .iter()
                .filter(|(_, spec)| {
                    spec.get("source").is_some()
                        || spec.get("audio").is_some()
                        || spec.get("kit").is_some()
                })
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Removes every extension key and reports each ignored extension kind once.
/// Extension events stay in place so following events keep their array
/// indices, diagnostic paths, and source positions; validation and expansion
/// skip them via `is_extension_event`.
fn ignore_extensions(document: &mut Value, source: &Source) -> Vec<ExtensionNotice> {
    let (sites, removals) = collect_extension_sites(document);
    let mut seen = BTreeSet::new();
    let mut notices = Vec::new();
    for (extension, path) in &sites {
        if seen.insert(*extension) {
            let (line, column) = source.positions.get(path).copied().unwrap_or_default();
            notices.push(ExtensionNotice {
                path: path.clone(),
                extension: *extension,
                line,
                column,
            });
        }
    }
    for removal in removals.into_iter().rev() {
        remove_key_site(document, &removal);
    }
    notices
}

fn remove_key_site(document: &mut Value, path: &[String]) {
    let Some((last, parent_path)) = path.split_last() else {
        return;
    };
    let Some(parent) = parent_path
        .iter()
        .try_fold(document, |value, key| value.get_mut(key))
    else {
        return;
    };
    if let Some(map) = parent.as_object_mut() {
        map.remove(last);
    }
}

/// Convert finite decibels to a finite linear gain, returning `None` on overflow.
pub(crate) fn gain_linear(gain_db: f64) -> Option<f64> {
    if !gain_db.is_finite() {
        return None;
    }
    let gain = 10.0_f64.powf(gain_db / 20.0);
    gain.is_finite().then_some(gain)
}

/// The value of a linear ramp at `ratio` between its endpoints.
#[allow(clippy::cast_possible_truncation)]
fn ramp_value(from: f32, to: f32, ratio: f64) -> f32 {
    (f64::from(from) + (f64::from(to) - f64::from(from)) * ratio) as f32
}

/// Checks that a decibel gain stays inside the audio engine range.
pub(super) fn validate_gain_db(value: f64, path: &str) -> Result<f64> {
    if gain_linear(value).is_none_or(|gain| gain > f64::from(f32::MAX)) {
        return Err(Error::new(path, "gain exceeds the audio engine range"));
    }
    Ok(value)
}

fn object<'a>(v: &'a Value, path: &str) -> Result<&'a serde_json::Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| Error::new(path, "expected a mapping"))
}
fn array<'a>(v: &'a Value, path: &str) -> Result<&'a Vec<Value>> {
    v.as_array()
        .ok_or_else(|| Error::new(path, "expected a sequence"))
}
fn string<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    v.as_str()
        .ok_or_else(|| Error::new(path, "expected a string"))
}
fn integer(v: &Value, path: &str) -> Result<i64> {
    v.as_i64()
        .ok_or_else(|| Error::new(path, "expected an integer"))
}
fn number(v: &Value, path: &str) -> Result<f64> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| Error::new(path, "expected a finite number"))
}
fn required<'a>(v: &'a Value, key: &str, path: &str) -> Result<&'a Value> {
    v.get(key).ok_or_else(|| {
        Error::new(
            format!("{path}.{key}").trim_start_matches('.'),
            "required field is missing",
        )
    })
}
fn text_field<'a>(v: &'a Value, key: &str, path: &str) -> Result<&'a str> {
    string(required(v, key, path)?, &format!("{path}.{key}"))
}
fn optional_number(v: &Value, key: &str, default: f64, path: &str) -> Result<f64> {
    v.get(key)
        .map_or(Ok(default), |v| number(v, &format!("{path}.{key}")))
}
fn optional_int(v: &Value, key: &str, default: i64, path: &str) -> Result<i64> {
    v.get(key)
        .map_or(Ok(default), |v| integer(v, &format!("{path}.{key}")))
}
fn fields(v: &Value, allowed: &[&str], path: &str) -> Result<()> {
    for key in object(v, path)?.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(Error::new(
                format!("{path}.{key}").trim_start_matches('.'),
                format!("unknown field; expected {}", allowed.join(", ")),
            ));
        }
    }
    Ok(())
}

/// Resolve a tonic spelling to its pitch class.
///
/// # Errors
/// Returns a score error when the tonic spelling is invalid.
pub(crate) fn tonic_pitch(text: &str) -> Result<i32> {
    syntax::tonic(text).map_err(|e| e.locate(&Source::default()))
}

pub(crate) fn to_yaml(
    document: &Value,
) -> std::result::Result<String, yaml_rust2::emitter::EmitError> {
    fn node(value: &Value) -> yaml_rust2::Yaml {
        use yaml_rust2::Yaml;
        match value {
            Value::Null => Yaml::Null,
            Value::Bool(value) => Yaml::Boolean(*value),
            Value::String(value) => Yaml::String(value.clone()),
            Value::Number(value) => value
                .as_i64()
                .map_or_else(|| Yaml::Real(value.to_string()), Yaml::Integer),
            Value::Array(values) => Yaml::Array(values.iter().map(node).collect()),
            Value::Object(values) => Yaml::Hash(
                values
                    .iter()
                    .map(|(key, value)| (Yaml::String(key.clone()), node(value)))
                    .collect(),
            ),
        }
    }
    let mut output = String::new();
    yaml_rust2::YamlEmitter::new(&mut output).dump(&node(document))?;
    output.push('\n');
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::time::{Quarter, q};
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn document() -> serde_json::Value {
        serde_json::json!({"meta":{"title":"Timing","bpm":120,"meter":"4/4","tuning":"12edo","reference_octave":4,"gate":1},"form":[{"section":"phrase","bars":1,"tonic":"C","scale":"ionian"}],"sections":{"phrase":{"parts":{"main":{"instrument":"part","phrase":"phrase"}}}},"phrases":{"phrase":["1 - - - | 3 - - - | 5 - - - | 1' - - -"]},"instruments":{"part":{"external":true}}})
    }

    #[test]
    fn exact_phrase_events_preserve_enharmonic_spelling_and_ignore_swing() {
        let mut doc = document();
        doc["meta"]["gate"] = serde_json::json!(0.5);
        doc["meta"]["swing"] = serde_json::json!({"subdivision": 16, "ratio": "2/3"});
        doc["form"][0]["tonic"] = serde_json::json!("A");
        doc["form"][0]["scale"] = serde_json::json!("aeolian");
        doc["phrases"] = serde_json::json!({"sharp": ["#1:4/3"], "flat": ["b2:4/3"]});
        doc["sections"]["phrase"] = serde_json::json!({"events": [
            {"kind": "phrase", "instrument": "part", "phrase": "sharp", "at": {"bar": 1, "offset_quarters": "1/7"}},
            {"kind": "phrase", "instrument": "part", "phrase": "flat", "at": {"bar": 1, "offset_quarters": "1/3"}}
        ]});
        let plan = super::compile(&doc.to_string()).expect("exact phrase events");
        assert_eq!(plan.ticks_per_beat, 3360);
        let events = &plan.lanes[0].pattern.events;
        assert!(matches!(
            events[0],
            super::MusicalEvent::Note {
                tick: 480,
                duration_ticks: 560,
                note: 70,
                ..
            }
        ));
        assert!(matches!(
            events[1],
            super::MusicalEvent::Note {
                tick: 1120,
                duration_ticks: 560,
                note: 70,
                ..
            }
        ));
        assert_eq!(
            plan.lanes[0]
                .sources
                .iter()
                .map(|s| s.spelling.as_deref())
                .collect::<Vec<_>>(),
            [Some("#1"), Some("b2")]
        );
        doc["sections"]["phrase"]["events"][0]["at"]["offset_quarters"] =
            serde_json::json!("1/32767");
        assert!(
            super::compile(&doc.to_string()).is_err(),
            "unrepresentable PPQ must not quantize"
        );
    }

    #[test]
    fn meter_tuplets_ties_and_partial_bars_share_one_exact_timeline() {
        let mut doc = document();
        doc["meta"]["meter"] = serde_json::json!("6/8");
        doc["meta"]["gate"] = serde_json::json!(0.5);
        doc["phrases"]["phrase"] = serde_json::json!(["[1 2 b3] | - - | . . | 4 - | 5 - | 1' -"]);
        doc["time_changes"] =
            serde_json::json!([{"at":{"bar":1,"offset_quarters":"1/3"},"bpm":90}]);
        let plan = super::compile(&doc.to_string()).expect("6/8 tuplets");
        let events = &plan.lanes[0].pattern.events;
        assert_eq!(plan.length_ticks, 1440);
        assert_eq!(events.len(), 6);
        assert!(matches!(
            events[2],
            super::MusicalEvent::Note {
                tick: 160,
                duration_ticks: 160,
                note: 63,
                ..
            }
        ));
        assert_eq!(plan.timeline.tempo_changes[1].tick, 160);
        doc["meta"]["meter"] = serde_json::json!("3/4");
        doc["phrases"]["phrase"] = serde_json::json!(["1 - - - | - - - - | . . . ."]);
        let plan = super::compile(&doc.to_string()).expect("3/4 tie");
        assert!(matches!(
            plan.lanes[0].pattern.events[0],
            super::MusicalEvent::Note {
                duration_ticks: 480,
                ..
            }
        ));
        doc["form"][0]["last_bar_quarters"] = serde_json::json!("2");
        doc["phrases"]["phrase"] = serde_json::json!(["1 - - - | - - - -"]);
        assert_eq!(
            super::compile(&doc.to_string())
                .expect("partial bar")
                .length_ticks,
            960
        );
    }

    #[test]
    fn invalid_scores_identify_the_source_instead_of_guessing() {
        let good = document();
        let mut unknown = good.clone();
        unknown["meta"]["key"] = serde_json::json!("C");
        let mut cycle = good.clone();
        cycle["sections"]["unused"] = serde_json::json!({"from":"unused"});
        let mut conflict = good.clone();
        conflict["sections"]["phrase"]["events"] = serde_json::json!([{"kind":"mod_wheel","instrument":"part","value":0,"at":{"bar":1,"step":1}},{"kind":"mod_wheel","instrument":"part","value":1,"at":{"bar":1,"step":1}}]);
        let mut malformed = good.clone();
        malformed["sections"]["phrase"]["events"] = serde_json::json!([{"kind":"hit","instrument":"part","down":true,"at":{"bar":1,"step":1}}]);
        let mut numbered = good.clone();
        numbered["sections"]["phrase#2"] = serde_json::json!({});
        let cases = [
            (unknown.to_string(), "meta.key"),
            (cycle.to_string(), "sections.unused"),
            (conflict.to_string(), "sections.phrase.events[1]"),
            (malformed.to_string(), "sections.phrase.events[0].down"),
            (numbered.to_string(), "sections.phrase#2"),
            ("meta: {title: A, title: B}".into(), "meta.title"),
            ("meta: &a {title: A}\nform: *a".into(), "meta"),
        ];
        for (text, path) in cases {
            let error = super::compile(&text).expect_err("invalid score");
            assert_eq!(error.path, path);
            let detail = &error.detail;
            assert!(detail["line"].as_u64().expect("line") > 0);
            assert!(detail["column"].as_u64().expect("column") > 0);
        }
    }

    #[test]
    fn phrase_diagnostics_follow_from_replace_and_use_source_tokens() {
        let diagnostic = |doc: &serde_json::Value, phrase_name: &str, source_path: &str| {
            let mut doc = doc.clone();
            doc["meta"]["title"] = serde_json::json!("青い夜");
            doc["sections"]["phrase"]["parts"]["main"] = serde_json::json!({
                "instrument": "part",
                "phrase": phrase_name
            });
            let yaml = super::to_yaml(&doc).expect("Score YAML");
            let text = format!("# 日本語のコメント\n{yaml}");
            let expected_token = text.find(". - - -").expect("quoted tie token") + 2;
            let error = super::compile(&text).expect_err("unmatched tie fails");
            assert_eq!(error.path, source_path);
            let detail = &error.detail;
            let before = &text[..expected_token];
            assert_eq!(
                detail["line"],
                before.bytes().filter(|byte| *byte == b'\n').count() + 1
            );
            assert_eq!(
                detail["column"],
                before
                    .rsplit('\n')
                    .next()
                    .expect("line prefix")
                    .chars()
                    .count()
                    + 1
            );
            assert_eq!(detail["actual"], "-");
            assert_eq!(detail["section"], "phrase");
            assert_eq!(detail["occurrence"], 1);
            assert_eq!(detail["bar"], 1);
            assert_eq!(detail["step"], "2");
            assert_eq!(detail["source_bar"], 1);
        };

        let mut inherited = document();
        inherited["phrases"]["source"] =
            serde_json::json!([". - - - | - - - - | - - - - | - - - -"]);
        inherited["phrases"]["from_copy"] = serde_json::json!({"from":"source"});
        diagnostic(&inherited, "from_copy", "phrases.source[0]");

        let mut replaced = document();
        replaced["phrases"]["base"] = serde_json::json!(["1 - - - | 3 - - - | 5 - - - | 1' - - -"]);
        replaced["phrases"]["replace_copy"] = serde_json::json!({
            "from":"base",
            "replace":{"1":". - - - | - - - - | - - - - | - - - -"}
        });
        diagnostic(&replaced, "replace_copy", "phrases.replace_copy.replace.1");

        let mut used = document();
        used["phrases"]["source"] = serde_json::json!([". - - - | - - - - | - - - - | - - - -"]);
        used["phrases"]["use_copy"] = serde_json::json!([{"use":"source","items":[1,1]}]);
        diagnostic(&used, "use_copy", "phrases.source[0]");
    }

    #[test]
    fn triggers_require_an_explicit_note() {
        let mut missing_note = document();
        missing_note["sections"]["phrase"] = serde_json::json!({"events":[{"kind":"hit","instrument":"part","at":{"bar":1,"step":1}}]});
        let error = super::compile(&missing_note.to_string()).expect_err("trigger note required");
        assert_eq!(error.path, "sections.phrase.events[0].instrument");
        assert!(error.message.contains("instruments.part.trigger_note_midi"));

        let mut missing_drum_note = document();
        missing_drum_note["drums"] = serde_json::json!({"beat": {"part": "x...|....|....|...."}});
        missing_drum_note["sections"]["phrase"]["drums"] = serde_json::json!("beat");
        let error =
            super::compile(&missing_drum_note.to_string()).expect_err("drum trigger required");
        assert_eq!(error.path, "drums.beat.part");

        let mut doc = document();
        doc["instruments"]["part"]["trigger_note_midi"] = serde_json::json!(36);
        doc["drums"] = serde_json::json!({"beat":{"part":"x...|....|....|...."}});
        doc["sections"]["phrase"]["drums"] = serde_json::json!("beat");
        let plan = super::compile(&doc.to_string()).expect("explicit trigger note");
        let notes = plan.lanes[0]
            .pattern
            .events
            .iter()
            .filter_map(|event| match event {
                super::MusicalEvent::Note { note, velocity, .. } => Some((*note, *velocity)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(notes.len(), 5);
        assert!(notes.contains(&(36, 100)), "drums use the trigger note");
        assert!(
            notes.contains(&(60, 100)),
            "the part phrase remains layered"
        );
    }

    #[test]
    fn audition_scores_preserve_the_complete_event_sequences() {
        use super::events::MusicalEvent;
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        let snapshots: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../../testdata/expected/score-auditions.sha256.json"
        ))
        .expect("event fingerprints");
        assert_eq!(snapshots.len(), 139);
        assert_eq!(
            snapshots
                .iter()
                .filter(|snapshot| snapshot["score"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("/showcase.score.yaml")))
                .count(),
            10
        );
        for snapshot in snapshots {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(snapshot["score"].as_str().expect("score path"));
            let plan = super::read(&path).expect("audition score compiles");
            assert_eq!(plan.lanes.len(), 1, "{}", path.display());
            let events = &plan.lanes[0].pattern;
            let mut ordered = events.events.clone();
            let position = |e: &MusicalEvent| match e {
                MusicalEvent::Note { tick, .. } => (*tick, 2),
                MusicalEvent::SustainPedal { tick, .. }
                | MusicalEvent::PitchBend { tick, .. }
                | MusicalEvent::ModWheel { tick, .. }
                | MusicalEvent::Aftertouch { tick, .. }
                | MusicalEvent::ParameterChange { tick, .. }
                | MusicalEvent::ParameterRamp { tick, .. } => (*tick, 1),
            };
            ordered.sort_by_key(position);
            let mut lines = vec![format!(
                "time|{}|{}|{}|{}|{}",
                events.length_ticks,
                events.ticks_per_beat,
                events.tempo_changes[0].bpm.to_bits(),
                events.time_signature_changes[0].numerator,
                events.time_signature_changes[0].denominator
            )];
            for e in ordered {
                lines.push(match e {
                    MusicalEvent::Note {
                        tick,
                        duration_ticks,
                        note,
                        velocity,
                    } => format!("n|{tick}|{duration_ticks}|{note}|{velocity}"),
                    MusicalEvent::SustainPedal { tick, down } => {
                        format!("s|{tick}|{}", u8::from(down))
                    }
                    MusicalEvent::PitchBend { tick, value } => {
                        format!("b|{tick}|{}", value.to_bits())
                    }
                    MusicalEvent::ModWheel { tick, value } => {
                        format!("w|{tick}|{}", value.to_bits())
                    }
                    MusicalEvent::Aftertouch { tick, value } => {
                        format!("a|{tick}|{}", value.to_bits())
                    }
                    MusicalEvent::ParameterChange {
                        tick,
                        parameter,
                        native_value,
                    } => format!("p|{tick}|{parameter}|{}", native_value.to_bits()),
                    MusicalEvent::ParameterRamp { .. } => panic!("unexpected audition ramp"),
                });
            }
            assert_eq!(
                Sha256::digest(lines.join("\n").as_bytes()).iter().fold(
                    String::new(),
                    |mut text, byte| {
                        write!(&mut text, "{byte:02x}").expect("string write");
                        text
                    }
                ),
                snapshot["sha256"].as_str().expect("digest"),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn instrument_pan_is_validated_and_defaults_to_center() {
        let mut doc = document();
        doc["instruments"]["part"]["pan"] = serde_json::json!(2);
        let error = super::compile(&doc.to_string()).expect_err("pan out of range");
        assert_eq!(error.path, "instruments.part.pan");
        doc["instruments"]["part"]["pan"] = serde_json::json!("left");
        assert!(super::compile(&doc.to_string()).is_err());
        doc["instruments"]["part"]["pan"] = serde_json::json!(-1);
        assert!(super::compile(&doc.to_string()).is_ok());
    }

    #[test]
    fn parts_and_drums_merge_by_key_across_inheritance_levels() {
        let mut doc = document();
        doc["phrases"] = serde_json::json!({"a": ["1:16"], "b": ["3:16"], "c": ["5:16"]});
        doc["instruments"]["kick"] =
            serde_json::json!({"preset": "DRUM/001-hard-punch-kick", "trigger_note_midi": 36});
        doc["instruments"]["hat"] =
            serde_json::json!({"preset": "DRUM/003-tone-snare", "trigger_note_midi": 38});
        doc["sections"] = serde_json::json!({
            "phrase": {
                "parts": {"main": {"instrument": "part", "phrase": "a"}, "extra": {"instrument": "part", "phrase": "b"}},
                "drums": {"kick": "X..............."}
            },
            "bridge": {"from": "phrase", "parts": {"main": {"instrument": "part", "phrase": "c"}}, "drums": {"hat": "....X..........."}},
            "final": {"from": "bridge", "parts": {"extra": null}}
        });
        let pitches = |name: &str| {
            let mut doc = doc.clone();
            doc["form"][0]["section"] = serde_json::json!(name);
            let plan = super::compile(&doc.to_string()).expect(name);
            plan.lanes
                .iter()
                .flat_map(|lane| lane.pattern.events.iter())
                .filter_map(|event| match event {
                    super::MusicalEvent::Note { note, .. } => Some(*note),
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(pitches("phrase"), [36, 60, 64].into_iter().collect());
        assert_eq!(pitches("bridge"), [36, 38, 64, 67].into_iter().collect());
        assert_eq!(pitches("final"), [36, 38, 67].into_iter().collect());
    }

    #[test]
    fn form_scale_is_optional_and_does_not_change_notes() {
        let mut doc = document();
        doc["form"][0]
            .as_object_mut()
            .expect("form entry")
            .remove("scale");
        let plan = super::compile(&doc.to_string()).expect("scale-less score compiles");
        assert!(plan.sections[0].scale.is_none());
        let occurrence = serde_json::to_value(&plan.sections[0]).expect("occurrence serializes");
        assert!(occurrence.get("scale").is_none());
        let events = serde_json::to_value(&plan.lanes[0].pattern.events).expect("events");
        doc["form"][0]["scale"] = serde_json::json!("aeolian");
        let plan = super::compile(&doc.to_string()).expect("scaled score compiles");
        assert_eq!(plan.sections[0].scale.as_deref(), Some("aeolian"));
        assert_eq!(
            serde_json::to_value(&plan.lanes[0].pattern.events).expect("events"),
            events
        );
        doc["form"][0]["scale"] = serde_json::json!("mystery");
        let error = super::compile(&doc.to_string()).expect_err("unknown scale");
        assert_eq!(error.path, "form[0].scale");
    }

    #[test]
    fn chord_tokens_and_pedal_expand_together() {
        let mut doc = document();
        doc["sections"]["phrase"] = serde_json::json!({
            "parts": {"main": {
                "instrument": "part",
                "phrase": ["(1 3 5)@90:4 (1 3 5):4 (5 5)@80:4 7:4"],
                "pedal": ["p--- ---- p--- ----"]
            }}
        });
        let plan = super::compile(&doc.to_string()).expect("chord tokens and pedal compile");
        let events = &plan.lanes[0].pattern.events;
        let notes: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                super::MusicalEvent::Note {
                    tick,
                    duration_ticks,
                    note,
                    velocity,
                } => Some((*tick, *duration_ticks, *note, *velocity)),
                _ => None,
            })
            .collect();
        assert_eq!(
            notes,
            [
                (0, 480, 60, 90),
                (0, 480, 64, 90),
                (0, 480, 67, 90),
                (480, 480, 60, 100),
                (480, 480, 64, 100),
                (480, 480, 67, 100),
                (960, 480, 67, 80),
                (1440, 480, 71, 100),
            ]
        );
        let pedal: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                super::MusicalEvent::SustainPedal { tick, down } => Some((*tick, *down)),
                _ => None,
            })
            .collect();
        assert_eq!(pedal, [(0, true), (945, false), (960, true), (1905, false)]);
    }

    #[test]
    fn reference_composition_expands_all_sections() {
        let text = include_str!("../../../../testdata/scores/dopamine_overload.score.yaml");
        let plan = super::compile(text).expect("reference score compiles");
        assert_eq!(plan.sections.len(), 14);
        assert_eq!(plan.sections.iter().map(|s| s.bars).sum::<usize>(), 70);
        assert_eq!(plan.instruments.len(), 41);
        assert_eq!(plan.length_ticks, u64::from(plan.ticks_per_beat) * 280);
        assert!(
            plan.lanes
                .iter()
                .all(|lane| !lane.pattern.events.is_empty())
        );
    }

    #[test]
    fn unknown_keys_and_unknown_event_kinds_remain_errors() {
        let unknown_key = r#"meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse, bars: 1, tonic: C}]
sections: {verse: {parts: {main: {instrument: lead, phrase: theme}}}}
phrases: {theme: ["1 - - - | 3 - - - | 5 - - - | 1' - - -"]}
instruments: {lead: {preset: LEAD/001-analog-saw-lead, voices: 8}}
"#;
        assert!(
            compile(unknown_key)
                .expect_err("unknown instrument keys must fail")
                .path
                .starts_with("instruments."),
            "unknown keys report their field path"
        );

        let unknown_event = r"meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse, bars: 1, tonic: C}]
sections: {verse: {events: [{kind: glissando, instrument: lead, at: {bar: 1, step: 1}}]}}
instruments: {lead: {preset: LEAD/001-analog-saw-lead}}
";
        assert_eq!(
            compile(unknown_event)
                .expect_err("unknown event kinds must fail")
                .path,
            "sections.verse.events[0].kind"
        );
    }

    #[test]
    fn source_only_instruments_are_accepted_but_a_missing_source_is_not() {
        let source_only = r#"meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse, bars: 1, tonic: C}]
sections: {verse: {parts: {main: {instrument: lead, phrase: theme}}}}
phrases: {theme: ["1 - - - | 3 - - - | 5 - - - | 1' - - -"]}
instruments: {lead: {source: {vst3: {plugin: Surge XT}}}}
"#;
        let plan = compile(source_only).expect("a source-only instrument is accepted");

        assert_eq!(
            plan.excluded_instruments,
            BTreeSet::from(["lead".to_owned()])
        );
        assert!(plan.instruments.contains_key("lead"));
        assert!(plan.lanes.iter().any(|lane| lane.id == "lead"));

        let missing_source =
            source_only.replace("{source: {vst3: {plugin: Surge XT}}}", "{gain_db: -3}");
        assert_eq!(
            compile(&missing_source)
                .expect_err("an instrument without a source is rejected")
                .path,
            "instruments.lead"
        );
    }

    #[test]
    fn audio_inputs_whose_source_is_excluded_are_excluded_too() {
        let yaml = r#"meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse, bars: 1, tonic: C}]
sections: {verse: {parts: {main: {instrument: room, phrase: theme}}}}
phrases: {theme: ["1 - - - | 3 - - - | 5 - - - | 1' - - -"]}
instruments:
  take: {audio: true}
  room: {preset: ROOM/001-plate, audio_input: take}
"#;
        let plan = compile(yaml).expect("routing to an excluded source is diagnosed by exclusion");

        assert!(
            plan.excluded_instruments.contains("room"),
            "an instrument without a played source is excluded from playback"
        );
    }

    #[test]
    fn cc_automation_extension_keeps_notes_and_existing_controls() {
        let yaml = r#"meta: {title: Controls, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse, bars: 1, tonic: C}]
sections:
  verse:
    parts:
      main: {instrument: lead, phrase: theme}
    events:
      - {kind: automation, instrument: lead, control: "cc:74", from_value: 0, to_value: 127, at: {bar: 1, step: 1}, duration_steps: 1}
      - {kind: automation, instrument: lead, control: mod_wheel, from_value: 0, to_value: 1, at: {bar: 1, step: 5}, duration_steps: 1}
phrases: {theme: ["1 - - - | 3 - - - | 5 - - - | 1' - - -"]}
instruments: {lead: {preset: LEAD/001-analog-saw-lead}}
"#;
        let plan = compile(yaml).expect("cc automation is a known extension");

        assert_eq!(
            plan.extension_notices
                .iter()
                .map(|notice| notice.extension.label())
                .collect::<Vec<_>>(),
            ["cc automation event"]
        );
        let events = &plan.lanes[0].pattern.events;
        assert!(
            events
                .iter()
                .any(|event| matches!(event, MusicalEvent::ModWheel { .. }))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, MusicalEvent::Note { .. }))
        );
    }

    #[test]
    fn extension_events_do_not_shift_following_event_diagnostics() {
        let yaml = "meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}\n\
            form: [{section: verse, bars: 1, tonic: C}]\n\
            sections:\n\
            \x20 verse:\n\
            \x20   parts: {main: {instrument: lead, phrase: theme}}\n\
            \x20   events:\n\
            \x20     - {kind: cc, instrument: lead, number: 11, value: 64, at: {bar: 1, step: 1}}\n\
            \x20     - {kind: mod_wheel, instrument: lead, value: 3, at: {bar: 1, step: 2}}\n\
            phrases: {theme: [\"1 - - - | 3 - - - | 5 - - - | 1' - - -\"]}\n\
            instruments: {lead: {preset: LEAD/001-analog-saw-lead}}\n";
        let error = compile(yaml).expect_err("the event after the extension is invalid");
        assert_eq!(error.path, "sections.verse.events[1].value");
        assert_eq!(error.detail["actual"], 3);
        let expected_line = yaml
            .lines()
            .position(|line| line.contains("value: 3"))
            .expect("invalid event line")
            + 1;
        assert_eq!(error.detail["line"], expected_line);
    }

    #[test]
    fn known_extensions_are_ignored_once_without_touching_dotted_identifiers() {
        let yaml = r#"meta: {title: Test, bpm: 120, meter: 4/4, tuning: 12edo}
form: [{section: verse.1, bars: 1, tonic: C}]
kits: {drums: {source: {vst3: {plugin: Addictive Drums 2}}}}
lyrics: {verse1: "la la la"}
mix: {tracks: {lead: {output: rhythm}}}
sections:
  verse.1:
    audio_clips: [{instrument: take, file: audio/take.wav, at: {bar: 1, step: 1}}]
    parts:
      main.1: {instrument: lead.v1, phrase: theme, lyrics: [la]}
    events:
      - {kind: cc, instrument: lead.v1, number: 11, value: 64, at: {bar: 1, step: 1}}
      - {kind: automation, instrument: lead.v1, control: "cc:74", from_value: 0, to_value: 127, at: {bar: 1, step: 2}, duration_steps: 1}
      - {kind: automation, instrument: lead.v1, control: mod_wheel, from_value: 0, to_value: 1, at: {bar: 1, step: 3}, duration_steps: 1}
      # Extension payloads belong to the consuming tool; dummy values suffice.
      - {kind: articulation, instrument: lead.v1, value: staccato, at: {bar: 1, step: 4}}
      - {kind: voice_dynamics, instrument: lead.v1, value: 80, at: {bar: 1, step: 5}}
      - {kind: voice_style, instrument: lead.v1, value: whisper, at: {bar: 1, step: 6}}
phrases: {theme: ["1 - - - | 3 - - - | 5 - - - | 1' - - -"]}
instruments:
  lead.v1: {preset: LEAD/001-analog-saw-lead, source: {vst3: {plugin: Surge XT}}, effects: [{use: delay}], kit: drums}
  take: {audio: true}
"#;
        let plan = compile(yaml).expect("dotted identifiers keep their own fields");

        assert_eq!(
            plan.instruments["lead.v1"]["preset"],
            Value::String("LEAD/001-analog-saw-lead".into())
        );
        let paths = plan
            .extension_notices
            .iter()
            .map(|notice| notice.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                "kits",
                "lyrics",
                "mix",
                "instruments.lead.v1.source",
                "instruments.lead.v1.effects",
                "instruments.lead.v1.kit",
                "instruments.take.audio",
                "sections.verse.1.audio_clips",
                "sections.verse.1.parts.main.1.lyrics",
                "sections.verse.1.events[0]",
                "sections.verse.1.events[1]",
                "sections.verse.1.events[3]",
                "sections.verse.1.events[4]",
                "sections.verse.1.events[5]",
            ]
        );
        let labels = plan
            .extension_notices
            .iter()
            .map(|notice| notice.extension.label())
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "kits",
                "lyrics",
                "mix",
                "instrument source",
                "instrument effects",
                "instrument kit",
                "instrument audio",
                "section audio clips",
                "part lyrics",
                "cc event",
                "cc automation event",
                "articulation event",
                "voice dynamics event",
                "voice style event",
            ]
        );
    }

    fn yaml(value: &serde_json::Value) -> String {
        super::to_yaml(value).expect("Score YAML")
    }

    fn expression_document() -> Value {
        json!({
            "meta":{"title":"Expression", "bpm":120, "meter":"4/4", "tuning":"12edo", "gate":"1/2"},
            "form":[{"section":"a", "bars":1, "tonic":"C"}],
            "sections":{"a":{"parts":{"main":{"instrument":"lead", "phrase":"line"}}}},
            "phrases":{"line":["1@80~ 3@115~ 5 - | 6 - . . | . . . . | . . . ."]},
            "instruments":{"lead":{"external":true, "gate":"3/4"}}
        })
    }

    fn notes(plan: &ScorePlan, id: &str) -> Vec<(Quarter, Quarter, u8, u8)> {
        plan.lanes
            .iter()
            .filter(|lane| lane.id == id)
            .flat_map(|lane| &lane.pattern.events)
            .filter_map(|event| match event {
                MusicalEvent::Note {
                    tick,
                    duration_ticks,
                    note,
                    velocity,
                } => Some((
                    q(
                        i64::try_from(*tick).unwrap(),
                        i64::from(plan.ticks_per_beat),
                    ),
                    q(
                        i64::try_from(*duration_ticks).unwrap(),
                        i64::from(plan.ticks_per_beat),
                    ),
                    *note,
                    *velocity,
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sections_from_merges_parts_and_drums_key_by_key() {
        let mut doc = document();
        doc["instruments"]["kick"] = json!({"external":true,"trigger_note_midi":36});
        doc["instruments"]["hat"] = json!({"external":true,"trigger_note_midi":42});
        doc["phrases"]["other"] = json!(["5 - - - | 3 - - - | 1 - - - | 7 - - -"]);
        doc["sections"] = json!({
            "phrase": {"velocity":100,
                "parts":{"main":{"instrument":"part","phrase":"phrase"},"gone":{"instrument":"part","phrase":"other"}},
                "drums":{"kick":"x...|....|....|....","velocity":90}},
            "child": {"from":"phrase",
                "parts":{"main":{"instrument":"part","phrase":"other"},"gone":null},
                "drums":{"hat":format!("X{}", ".".repeat(15)),"velocity":100,"kick":null}}
        });
        doc["form"][0]["section"] = json!("child");
        let plan = compile(&yaml(&doc)).unwrap();
        assert_eq!(
            notes(&plan, "part")
                .iter()
                .map(|note| note.2)
                .collect::<Vec<_>>(),
            [67, 64, 60, 71],
            "the child part replaces main and null deletes gone"
        );
        assert!(
            plan.lanes.iter().all(|lane| lane.id != "kick"),
            "null deletes the parent kick pattern"
        );
        assert_eq!(
            notes(&plan, "hat"),
            [(q(0, 1), q(1, 4), 42, 120)],
            "hat merges in and velocity 100 overrides the parent 90"
        );
    }

    #[test]
    fn child_section_velocity_null_clears_the_parent_velocity() {
        let mut doc = document();
        doc["sections"] = json!({
            "phrase": {"velocity":90, "parts":{"main":{"instrument":"part","phrase":"phrase"}}},
            "child": {"from":"phrase", "velocity":null}
        });
        doc["form"][0]["section"] = json!("child");
        let plan = compile(&yaml(&doc)).unwrap();
        assert!(
            notes(&plan, "part").iter().all(|note| note.3 == 100),
            "velocity null clears the parent 90 back to the default 100: {:?}",
            notes(&plan, "part")
        );
    }

    #[test]
    fn negative_relative_velocity_advises_quoting_it() {
        let mut doc = document();
        doc["sections"]["phrase"]["parts"]["main"]["velocity"] = json!(-18);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.phrase.parts.main.velocity");
        assert_eq!(error.message, "quote relative velocity as \"-18\"");

        let mut doc = document();
        doc["sections"]["phrase"]["drums"] = json!({"velocity":-18,"part":"x"});
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.phrase.drums.velocity");
        assert_eq!(error.message, "quote relative velocity as \"-18\"");
    }

    #[test]
    fn note_attributes_gate_and_legato_resolve_on_the_exact_timeline() {
        let doc = expression_document();
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "lead"),
            [
                (q(0, 1), q(17, 64), 60, 80),
                (q(1, 4), q(17, 64), 64, 115),
                (q(1, 2), q(3, 8), 67, 100),
                (q(1, 1), q(3, 8), 69, 100),
            ]
        );
        for line in [
            "1~ . . . | . . . . | . . . . | . . . .",
            ". . . . | . . . . | . . . . | . . . 1~",
        ] {
            let mut invalid = doc.clone();
            invalid["phrases"]["line"] = json!([line]);
            assert!(compile(&invalid.to_string()).is_err());
        }
        let mut short_gate = doc;
        short_gate["instruments"]["lead"]["gate"] = json!("1/100");
        short_gate["phrases"]["line"] = json!(["1~ 3 . . | . . . . | . . . . | . . . ."]);
        let connected = notes(&compile(&short_gate.to_string()).unwrap(), "lead");
        assert!(connected[0].0.clone() + &connected[0].1 > connected[1].0);
        assert!(connected[0].0.clone() + &connected[0].1 < &connected[1].0 + &connected[1].1);
    }

    #[test]
    fn bass_chord_tone_tokens_follow_the_active_chord() {
        let mut doc = expression_document();
        doc["sections"]["a"] = json!({
            "chords": ["1:maj7"],
            "parts": {"main":{"instrument":"lead","phrase":"line","register":"bass"}}
        });
        doc["phrases"]["line"] = json!(["c1 c3 c5 c7 | . . . . | . . . . | . . . ."]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|note| note.2)
                .collect::<Vec<_>>(),
            [36, 40, 43, 47]
        );

        doc["sections"]["a"]["chords"] = json!(["1:m7"]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|note| note.2)
                .collect::<Vec<_>>(),
            [36, 39, 43, 46]
        );

        doc["sections"]["a"]["chords"] = json!(["5:maj7/3"]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|note| note.2)
                .collect::<Vec<_>>(),
            [31, 35, 38, 42]
        );

        doc["sections"]["a"]["chords"] = json!(["1:maj"]);
        assert!(compile(&doc.to_string()).is_err());
    }

    #[test]
    fn phrase_events_accept_chord_tone_pitch_tokens() {
        let mut doc = expression_document();
        doc["sections"]["a"] = json!({
            "chords": ["1:maj"],
            "events": [{"kind":"phrase","instrument":"lead","phrase":"line","at":{"bar":1,"step":1}}]
        });
        doc["phrases"]["line"] = json!(["c3:16"]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|note| note.2)
                .collect::<Vec<_>>(),
            [64]
        );
    }

    #[test]
    fn bass_chord_tone_root_must_fit_the_instrument_range() {
        let mut doc = expression_document();
        doc["sections"]["a"] = json!({
            "chords": ["1:maj"],
            "parts": {"main":{"instrument":"lead","phrase":"line","register":"bass"}}
        });
        doc["phrases"]["line"] = json!(["c1 . . . | . . . . | . . . . | . . . ."]);
        doc["instruments"]["lead"]["bass_floor_midi"] = json!(28);
        doc["instruments"]["lead"]["bass_ceiling_midi"] = json!(34);

        let error = compile(&doc.to_string()).expect_err("C2 exceeds the bass ceiling");

        assert_eq!(error.message, "bass range contains no matching pitch");
        assert_eq!(error.path, "phrases.line[0]");
    }

    #[test]
    fn swing_warps_all_grid_generators_but_keeps_explicit_events_and_tuplets() {
        let mut doc = expression_document();
        doc["meta"]["swing"] = json!({"subdivision":8,"ratio":"2/3"});
        doc["meta"]["gate"] = json!(1);
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["instruments"]["drum"] = json!({"external":true,"trigger_note_midi":36,"gate":"1/2"});
        doc["sections"]["a"]["drums"] = json!({"drum":"xxxx | .... | .... | ...."});
        doc["phrases"]["line"] = json!(["1 - 3 - | [1 2 3] | . . . . | . . . ."]);
        doc["phrases"]["fifth"] = json!(["5:2"]);
        doc["sections"]["a"]["events"] = json!([{"kind":"phrase","instrument":"lead","phrase":"fifth","at":{"bar":1,"offset_quarters":"1/2"}}]);
        let plan = compile(&doc.to_string()).unwrap();
        let lead = notes(&plan, "lead");
        assert!(lead.contains(&(q(0, 1), q(2, 3), 60, 100)));
        assert!(lead.contains(&(q(2, 3), q(1, 3), 64, 100)));
        assert!(lead.contains(&(q(1, 2), q(1, 2), 67, 100)));
        let tuplets: Vec<_> = lead
            .iter()
            .filter(|n| n.0 >= q(1, 1) && n.0 < q(2, 1))
            .map(|n| (n.0.clone(), n.1.clone()))
            .collect();
        assert_eq!(
            tuplets,
            [(q(1, 1), q(1, 3)), (q(4, 3), q(1, 3)), (q(5, 3), q(1, 3))]
        );
        assert_eq!(
            notes(&plan, "drum")
                .iter()
                .map(|n| (n.0.clone(), n.1.clone()))
                .collect::<Vec<_>>(),
            [
                (q(0, 1), q(1, 6)),
                (q(1, 3), q(1, 6)),
                (q(2, 3), q(1, 12)),
                (q(5, 6), q(1, 12))
            ]
        );
        assert_eq!(plan.length_ticks, 4 * u64::from(plan.ticks_per_beat));
    }

    #[test]
    fn swing_preserves_meters_and_form_overrides_without_affecting_equal_timing() {
        for (meter, beats, slots) in [("3/4", 3, 4), ("6/8", 6, 2), ("5/8", 5, 2), ("7/16", 7, 1)] {
            let mut doc = expression_document();
            doc["meta"]["meter"] = json!(meter);
            let pattern = (0..beats)
                .map(|_| vec!["1"; slots].join(" "))
                .collect::<Vec<_>>()
                .join(" | ");
            doc["phrases"]["line"] = json!([pattern]);
            let straight = compile(&doc.to_string()).unwrap();
            for subdivision in [8, 16] {
                doc["meta"]["swing"] = json!({"subdivision":subdivision,"ratio":"1/2"});
                assert_eq!(
                    notes(&compile(&doc.to_string()).unwrap(), "lead"),
                    notes(&straight, "lead")
                );
                doc["meta"]["swing"]["ratio"] = json!("2/3");
                let swung = compile(&doc.to_string()).unwrap();
                assert_eq!(
                    q(
                        i64::try_from(swung.length_ticks).unwrap(),
                        i64::from(swung.ticks_per_beat)
                    ),
                    q(
                        i64::try_from(straight.length_ticks).unwrap(),
                        i64::from(straight.ticks_per_beat)
                    )
                );
                let end = q(
                    i64::try_from(swung.length_ticks).unwrap(),
                    i64::from(swung.ticks_per_beat),
                );
                assert!(
                    notes(&swung, "lead")
                        .iter()
                        .all(|(at, duration, ..)| at + duration <= end)
                );
            }
        }
        let mut doc = expression_document();
        doc["phrases"]["line"] = json!(["1 - 3 - | . . . . | . . . . | . . . ."]);
        doc["meta"]["swing"] = json!({"subdivision":8,"ratio":"2/3"});
        doc["form"] = json!([
            {"section":"a","bars":1,"tonic":"C"},
            {"section":"a","bars":1,"tonic":"C","swing":{"subdivision":8,"ratio":"1/2"}},
            {"section":"a","bars":1,"tonic":"C"}
        ]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|n| n.0.clone())
                .collect::<Vec<_>>(),
            [q(0, 1), q(2, 3), q(4, 1), q(9, 2), q(8, 1), q(26, 3)]
        );
        for invalid in [
            json!({"subdivision":4,"ratio":"2/3"}),
            json!({"subdivision":8,"ratio":0}),
            json!({"subdivision":8,"ratio":1}),
        ] {
            doc["meta"]["swing"] = invalid;
            assert!(compile(&doc.to_string()).is_err());
        }
    }

    #[test]
    fn swing_warps_the_pedal_grid() {
        let mut doc = expression_document();
        doc["meta"]["swing"] = json!({"subdivision":16,"ratio":"2/3"});
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["sections"]["a"]["parts"]["main"]["pedal"] = json!(["pp-- ---- ---- ----"]);
        let plan = compile(&doc.to_string()).unwrap();
        let pedals: Vec<(Quarter, bool)> = plan.lanes[0]
            .pattern
            .events
            .iter()
            .filter_map(|event| match event {
                MusicalEvent::SustainPedal { tick, down } => Some((
                    q(
                        i64::try_from(*tick).unwrap(),
                        i64::from(plan.ticks_per_beat),
                    ),
                    *down,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            pedals,
            [
                (q(0, 1), true),
                (q(29, 96), false),
                (q(1, 3), true),
                (q(127, 32), false)
            ],
            "the second press warps to 1/3, its repedal release precedes it by 1/32, and the part-end release precedes the end by 1/32"
        );
    }

    #[test]
    fn bar_conditions_select_drum_overrides() {
        let mut doc = expression_document();
        doc["form"] = json!([{"section":"a","bars":4,"tonic":"C"}]);
        doc["sections"]["a"] = json!({
        "chords":["1:maj","1:maj","1:maj","1:maj"],
        "drums":"beat"});
        doc["instruments"]["drum"] = json!({"external":true,"trigger_note_midi":36});
        doc["drums"] = json!({"beat":{"drum":"x...|....|....|....",
        "overrides":[{"when":{"even":true},"drum":"X...|....|....|...."}]}});
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "drum")
                .iter()
                .map(|n| (n.0.clone(), n.2, n.3))
                .collect::<Vec<_>>(),
            [
                (q(0, 1), 36, 100),
                (q(4, 1), 36, 120),
                (q(8, 1), 36, 100),
                (q(12, 1), 36, 120)
            ]
        );
    }

    #[test]
    fn pattern_lengths_assertions_and_swing_share_the_section_timeline() {
        let mut doc = expression_document();
        let expected = notes(&compile(&doc.to_string()).unwrap(), "lead");
        doc["phrases"]["line"] = json!(["1@80~ 3@115~ 5:2 | 6:2 .:10"]);
        assert_eq!(notes(&compile(&doc.to_string()).unwrap(), "lead"), expected);

        doc["phrases"]["line"] = json!(["1 | .:15"]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "phrases.line[0]");
        assert_eq!(
            error.message,
            "boundary assertion is not at the requested boundary"
        );
        let detail = &error.detail;
        assert_eq!(detail["actual"], "|");
        assert!(detail["column"].as_u64().unwrap() > 0);

        doc["form"][0]["bars"] = json!(2);
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["meta"]["swing"] = json!({"subdivision":8,"ratio":"2/3"});
        doc["phrases"]["line"] = json!(["1:18 3:14"]);
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "lead"),
            [(q(0, 1), q(14, 3), 60, 100), (q(14, 3), q(10, 3), 64, 100)]
        );

        doc["meta"]["meter"] = json!("3/4");
        doc["form"][0]["bars"] = json!(1);
        doc["sections"]["a"]["parts"]["main"]["loop"] = json!(true);
        doc["phrases"]["line"] = json!(["[1 3]:6"]);
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "lead")
                .iter()
                .map(|n| n.0.clone())
                .collect::<Vec<_>>(),
            [q(0, 1), q(5, 6), q(5, 3), q(7, 3)]
        );
        doc["phrases"]["line"] = json!(["[1 3] .:2"]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "phrases.line[0]");
        assert_eq!(error.message, "tuplet must start at an interval boundary");
        doc["phrases"]["line"] = json!(["1:5"]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.a.parts.main");
        assert_eq!(
            error.message,
            "phrase length must match part length or divide it with loop"
        );
    }

    #[test]
    fn phrase_items_preserve_references_replacement_lengths_and_pickups() {
        let mut doc = expression_document();
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["phrases"] = json!({"base":["1:8","3:8"],"changed":{"from":"base","replace":{"2":"5:8"}},"line":[{"use":"changed","items":[2,2]},{"use":"changed","items":[2,2]}]});
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [(q(0, 1), q(2, 1), 67, 100), (q(2, 1), q(2, 1), 67, 100)]
        );
        doc["phrases"]["changed"]["replace"]["2"] = json!("5:7");
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "phrases.changed.replace.2");
        assert_eq!(
            error.message,
            "replacement item length must equal source length"
        );

        doc["phrases"]["changed"]["replace"]["2"] = json!("5:8");
        doc["phrases"]["line"] = json!([{"use":"changed","items":[2,2],"shift_steps":-2},".:8"]);
        doc["sections"]["a"]["events"] = json!([{ "kind":"phrase","instrument":"lead","phrase":"line","at":{"bar":1,"step":5} }]);
        doc["sections"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("parts");
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [(q(1, 2), q(2, 1), 67, 100)]
        );
        doc["sections"]["a"]
            .as_object_mut()
            .unwrap()
            .remove("events");
        doc["sections"]["a"]["parts"] = json!({"main":{"instrument":"lead","phrase":"line"}});

        doc["form"] =
            json!([{"section":"intro","bars":1,"tonic":"C"},{"section":"a","bars":2,"tonic":"C"}]);
        doc["sections"]["intro"] = json!({});
        doc["sections"]["a"]["parts"]["main"]["loop"] = json!(true);
        doc["phrases"] = json!({"line":{"pickup_steps":3,"items":["5 6 7 || 1:16"]}});
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [
                (q(13, 4), q(1, 4), 67, 100),
                (q(7, 2), q(1, 4), 69, 100),
                (q(15, 4), q(1, 4), 71, 100),
                (q(4, 1), q(4, 1), 60, 100),
                (q(8, 1), q(4, 1), 60, 100)
            ]
        );
        doc["form"] = json!([{"section":"a","bars":1,"tonic":"C"}]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "phrases.line.items[0]");
        assert_eq!(error.message, "phrase note begins before score");

        doc["phrases"]["line"]["items"] = json!(["5 6 7 || 1:16", "3:16"]);
        doc["sections"]["a"]["parts"]["main"]["slice_items"] = json!([2, 2]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [(q(0, 1), q(4, 1), 64, 100)]
        );
    }

    #[test]
    fn phrase_registers_tonic_overrides_and_chord_tones_resolve_pitch() {
        let mut doc = expression_document();
        doc["sections"]["a"]["chords"] = json!(["1:m7/5"]);
        doc["sections"]["a"]["parts"]["main"]["register"] = json!("bass");
        doc["phrases"]["line"] = json!({"relative_to":"chord_bass","items":["1:4 b3:4 c3:4 c7:4"]});
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|n| n.2)
                .collect::<Vec<_>>(),
            [31, 34, 39, 46]
        );
        doc["sections"]["a"]["parts"]["main"]["tonic"] = json!("D");
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.a.parts.main");
        assert_eq!(error.message, "tonic cannot override chord_bass material");
        doc["phrases"]["line"]["relative_to"] = json!("tonic");
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead")
                .iter()
                .map(|n| n.2)
                .collect::<Vec<_>>(),
            [38, 41, 39, 46]
        );
    }

    #[test]
    fn articulation_and_dynamics_combine_before_velocity_validation() {
        let mut doc = expression_document();
        doc["phrases"]["line"] = json!(["1^!@110:4 3_:4 5:8"]);
        doc["instruments"]["lead"]["articulations"] =
            json!({"staccato":{"gate":"1/3"},"tenuto":{"velocity":-4}});
        doc["sections"]["a"]["events"] = json!([{"kind":"dynamics","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":4,"from":-20,"to":-10}]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [
                (q(0, 1), q(1, 3), 60, 106),
                (q(1, 1), q(1, 1), 64, 78),
                (q(2, 1), q(3, 2), 67, 85)
            ]
        );
        let mut intermediate = expression_document();
        intermediate["phrases"]["line"] = json!(["1:4 3:4 5:4 7:4"]);
        intermediate["sections"]["a"]["parts"]["main"]["velocity"] = json!("+40");
        intermediate["sections"]["a"]["events"] = json!([{"kind":"dynamics","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":4,"from":-20,"to":-20}]);
        let plan = compile(&intermediate.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "lead")
                .iter()
                .map(|note| note.3)
                .collect::<Vec<_>>(),
            [120, 120, 120, 120],
            "100 + 40 - 20 combines before the single final clamp"
        );
        assert!(
            plan.warnings.is_empty(),
            "an intermediate over-127 sum brought back in range warns nothing: {:?}",
            plan.warnings
        );

        doc["sections"]["a"]["events"][0]["from"] = json!(10);
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "lead")
                .iter()
                .map(|note| note.3)
                .collect::<Vec<_>>(),
            [127, 101, 100],
            "the synthesized sum clamps to 127 instead of failing"
        );
        assert_eq!(
            plan.warnings
                .iter()
                .map(|warning| (warning.path.as_str(), warning.message.as_str()))
                .collect::<Vec<_>>(),
            [("phrases.line[0]", "velocity 136 clamped to 127")]
        );

        let mut synthesized = document();
        synthesized["sections"]["phrase"]["parts"]["main"]["velocity"] = json!("+40");
        synthesized["instruments"]["part"]["trigger_note_midi"] = json!(36);
        synthesized["sections"]["phrase"]["drums"] =
            json!({"velocity": 30, "part": format!("g{}", ".".repeat(15))});
        let plan = compile(&synthesized.to_string()).unwrap();
        assert!(
            notes(&plan, "part")
                .iter()
                .filter(|note| note.2 != 36)
                .all(|note| note.3 == 127),
            "relative part velocity 100 + 40 clamps to 127"
        );
        assert!(
            notes(&plan, "part")
                .iter()
                .any(|note| note.2 == 36 && note.3 == 1),
            "ghost hit at 30 - 55 clamps to 1"
        );
        assert_eq!(
            plan.warnings
                .iter()
                .map(|warning| (warning.path.as_str(), warning.message.as_str()))
                .collect::<Vec<_>>(),
            [
                ("phrases.phrase[0]", "velocity 140 clamped to 127"),
                ("phrases.phrase[0]", "velocity 140 clamped to 127"),
                ("phrases.phrase[0]", "velocity 140 clamped to 127"),
                ("phrases.phrase[0]", "velocity 140 clamped to 127"),
                ("sections.phrase.drums.part", "velocity -25 clamped to 1"),
            ]
        );
        doc["sections"]["a"]["events"][0]["from"] = json!(-20);
        let duplicate = doc["sections"]["a"]["events"][0].clone();
        doc["sections"]["a"]["events"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.a.events[0]");
        assert_eq!(error.message, "overlapping dynamics for instrument");
    }

    #[test]
    fn ramps_beyond_the_event_limit_are_rejected() {
        let mut doc = expression_document();
        doc["form"][0]["bars"] = 4_000.into();
        doc["sections"]["a"] = json!({"events":[{"kind":"automation","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":16_000,"control":"pitch_bend","from_value":-1,"to_value":1}]});
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.message, "expanded score exceeds one million events");
    }

    #[test]
    fn control_automation_samples_exact_positions_and_detects_conflicts() {
        let mut doc = expression_document();
        doc["sections"]["a"]["events"] = json!([{"kind":"automation","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":"1/32","control":"pitch_bend","from_value":-1,"to_value":1}]);
        let plan = compile(&doc.to_string()).unwrap();
        let controls = plan.lanes[0]
            .pattern
            .events
            .iter()
            .filter_map(|e| {
                if let MusicalEvent::PitchBend { tick, value } = e {
                    Some((
                        q(
                            i64::try_from(*tick).unwrap(),
                            i64::from(plan.ticks_per_beat),
                        ),
                        *value,
                    ))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(
            controls,
            [(q(0, 1), -1.0), (q(1, 64), 0.0), (q(1, 32), 1.0)]
        );
        doc["sections"]["a"]["events"].as_array_mut().unwrap().push(json!({"kind":"pitch_bend","instrument":"lead","at":{"bar":1,"offset_quarters":"1/128"},"value":0}));
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.a.events[1]");
        assert_eq!(
            error.message,
            "conflicting controls target the same instrument and parameter"
        );

        let pitch_bends_at = |plan: &ScorePlan, tick: u64| -> Vec<f32> {
            plan.lanes[0]
                .pattern
                .events
                .iter()
                .filter_map(|event| match event {
                    MusicalEvent::PitchBend {
                        tick: event_tick,
                        value,
                    } if *event_tick == tick => Some(*value),
                    _ => None,
                })
                .collect()
        };
        let mut adjacent = expression_document();
        adjacent["sections"]["a"]["events"] = json!([
            {"kind":"automation","instrument":"lead","at":{"bar":1,"offset_quarters":"1/32"},"duration_quarters":"1/32","control":"pitch_bend","from_value":-0.5,"to_value":1},
            {"kind":"automation","instrument":"lead","at":{"bar":1,"offset_quarters":0},"duration_quarters":"1/32","control":"pitch_bend","from_value":-1,"to_value":0.5}
        ]);
        let plan = compile(&adjacent.to_string()).expect("adjacent ramps are valid");
        let boundary = u64::from(plan.ticks_per_beat) / 32;
        assert_eq!(pitch_bends_at(&plan, boundary), [0.5, -0.5]);

        let mut across_sections = expression_document();
        across_sections["form"] = json!([
            {"section":"a","bars":1,"tonic":"C"},
            {"section":"b","bars":1,"tonic":"C"}
        ]);
        across_sections["sections"] = json!({
            "a": {
                "parts": {"main": {"instrument": "lead", "phrase": "line"}},
                "events": [{"kind":"automation","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":4,"control":"pitch_bend","from_value":-1,"to_value":0.5}]
            },
            "b": {
                "parts": {"main": {"instrument": "lead", "phrase": "line"}},
                "events": [{"kind":"automation","instrument":"lead","at":{"bar":1,"step":1},"duration_quarters":4,"control":"pitch_bend","from_value":-0.5,"to_value":1}]
            }
        });
        let plan =
            compile(&across_sections.to_string()).expect("ramps may meet at a section boundary");
        let boundary = u64::from(plan.ticks_per_beat) * 4;
        assert_eq!(pitch_bends_at(&plan, boundary), [0.5, -0.5]);
    }

    #[test]
    fn instrument_swing_and_offsets_apply_after_notated_expressions() {
        let mut doc = expression_document();
        doc["meta"]["swing"] = json!({"subdivision":8,"ratio":"2/3"});
        doc["form"][0]["swing"] = json!({"subdivision":8,"ratio":"3/4"});
        doc["instruments"]["lead"]["swing"] = json!({"subdivision":8,"ratio":"1/2"});
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["instruments"]["lead"]["timing_offset_steps"] = json!("1/2");
        doc["phrases"]["line"] = json!(["1:2 3:14"]);
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "lead"),
            [(q(1, 8), q(1, 2), 60, 100), (q(5, 8), q(27, 8), 64, 100)]
        );
        doc["instruments"]["lead"]["timing_offset_steps"] = json!("-1/2");
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "phrases.line[0]");
        assert_eq!(error.message, "timing offset places event outside score");
    }

    #[test]
    fn drum_phrases_repeat_and_bar_lists_select_overrides() {
        let mut doc = expression_document();
        doc["form"][0]["bars"] = json!(4);
        doc["sections"]["a"] = json!({"drums":"beat"});
        doc["instruments"]["drum"] = json!({"external":true,"trigger_note_midi":36});
        doc["drums"] = json!({"beat":{"drum":"x... .... .... .... || .... x... .... ....","overrides":[{"when":{"bars":[3,"last"]},"drum":".... .... X... ...."}]}});
        assert_eq!(
            notes(&compile(&doc.to_string()).unwrap(), "drum")
                .iter()
                .map(|n| (n.0.clone(), n.3))
                .collect::<Vec<_>>(),
            [
                (q(0, 1), 100),
                (q(5, 1), 100),
                (q(10, 1), 120),
                (q(14, 1), 120)
            ]
        );
        doc["form"][0]["bars"] = json!(3);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "drums.beat.drum");
        assert_eq!(
            error.message,
            "a 2-bar drum pattern cannot repeat evenly over 3 bars"
        );
    }

    #[test]
    fn drum_notes_point_at_their_token_and_fit_a_short_last_bar() {
        let score = "\
meta: {title: Drums, bpm: 120, meter: 4/4, gate: 1}
form:
  - {section: a, bars: 2, tonic: C, last_bar_quarters: 2}
sections:
  a: {drums: beat}
drums:
  beat:
    items:
      - kick: 'x... .... | .... x... || x... ...X'
instruments:
  kick: {external: true, trigger_note_midi: 36}
";
        let plan = compile(score).unwrap();
        assert_eq!(
            plan.lanes[0]
                .sources
                .iter()
                .map(|source| (source.bar, source.step.as_str(), source.line, source.column))
                .collect::<Vec<_>>(),
            [
                (1, "1", 9, 16),
                (1, "13", 9, 33),
                (2, "1", 9, 41),
                (2, "8", 9, 49)
            ]
        );
        assert_eq!(plan.lanes[0].sources[3].path, "drums.beat.items[0].kick");

        let error = compile(
            &score
                .replace("...X'", "....'")
                .replace("|| x...", "|| x..z"),
        )
        .unwrap_err();
        assert_eq!((error.line, error.column), (9, 44));
        let error = compile(&score.replace("...X'", "... .... ....'")).unwrap_err();
        assert_eq!((error.line, error.column), (9, 41));

        let folded = score.replace(
            "  a: {drums: beat}\n",
            "  a:\n    drums: beat\n    chords:\n    - >-\n      1:maj ||\n      4:maj:8\n      5:7:8\n",
        );
        let error = compile(&folded).unwrap_err();
        assert_eq!((error.line, error.column), (10, 7));
        assert_eq!(error.detail["actual"], "4:maj:8 5:7:8");
    }

    #[test]
    fn anticipated_harmony_guides_bass_references() {
        let mut doc = expression_document();
        doc["form"][0]["bars"] = json!(2);
        doc["sections"]["a"] = json!({"chords":["1:maj","<4:maj"],"parts":{"main":{"instrument":"lead","phrase":"line","register":"bass"}}});
        doc["instruments"]["lead"]["gate"] = json!(1);
        doc["phrases"]["line"] = json!({"relative_to":"chord_bass","items":[".:15 1:17"]});
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(notes(&plan, "lead"), [(q(15, 4), q(17, 4), 29, 100)]);
        assert_eq!(
            plan.sections[0].chords[1].tick,
            15 * u64::from(plan.ticks_per_beat) / 4
        );
        let mut crossing = document();
        crossing["form"] = json!([{"section":"before","bars":1,"tonic":"C"},{"section":"after","bars":1,"tonic":"C"}]);
        crossing["sections"] = json!({"before":{"chords":["1:maj"]},"after":{"chords":["<4:maj"],"parts":{"main":{"instrument":"part","phrase":"line","register":"bass"}}}});
        crossing["phrases"]["line"] = json!({"relative_to":"chord_bass","items":["1:16"]});
        let crossing = compile(&yaml(&crossing)).unwrap();
        assert_eq!(
            crossing.sections[1].chords[0].tick,
            15 * u64::from(crossing.ticks_per_beat) / 4
        );
        assert_eq!(notes(&crossing, "part"), [(q(4, 1), q(4, 1), 29, 100)]);
        doc["sections"]["a"]["chords"] = json!(["1:maj", "<<<<<<<<<<<<<<<<4:maj"]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections");
        assert_eq!(
            error.message,
            "chord anticipation must follow previous chord change and remain within score"
        );
    }

    #[test]
    fn tempo_ramps_expand_to_steps_and_reject_intervening_changes() {
        let mut doc = expression_document();
        doc["time_changes"] = json!([{"at":{"bar":1,"step":5},"bpm":60,"over_quarters":1},{"at":{"bar":1,"step":9},"bpm":120,"over_quarters":"1/2"}]);
        let plan = compile(&doc.to_string()).unwrap();
        let tempos = plan
            .timeline
            .tempo_changes
            .iter()
            .map(|t| {
                (
                    q(
                        i64::try_from(t.tick).unwrap(),
                        i64::from(plan.ticks_per_beat),
                    ),
                    t.bpm,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            tempos,
            [
                (q(0, 1), 120.0),
                (q(1, 1), 105.0),
                (q(5, 4), 90.0),
                (q(3, 2), 75.0),
                (q(7, 4), 60.0),
                (q(2, 1), 90.0),
                (q(9, 4), 120.0)
            ]
        );
        doc["time_changes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"at":{"bar":1,"offset_quarters":"3/2"},"bpm":100}));
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "time_changes[0]");
        assert_eq!(error.message, "tempo change overlaps tempo ramp");
    }

    #[test]
    fn sound_and_section_notes_are_display_metadata() {
        let mut doc = document();
        doc["instruments"]["part"] = json!({"external": true, "sound": "Round finger bass"});
        doc["sections"]["phrase"]["notes"] = json!("The phrase introduces the bass.");
        let with_metadata = compile(&doc.to_string()).expect("display metadata compiles");
        doc["instruments"]["part"] = json!({"external": true});
        doc["sections"]["phrase"]
            .as_object_mut()
            .expect("section")
            .remove("notes");
        let without_metadata = compile(&doc.to_string()).expect("Score compiles");

        assert_eq!(
            serde_json::to_value(&with_metadata.lanes[0].pattern.events).unwrap(),
            serde_json::to_value(&without_metadata.lanes[0].pattern.events).unwrap()
        );
        assert_eq!(with_metadata.length_ticks, without_metadata.length_ticks);

        doc["instruments"]["part"]["sound"] = json!(7);
        assert_eq!(
            compile(&doc.to_string()).unwrap_err().path,
            "instruments.part.sound"
        );
        doc["instruments"]["part"]["sound"] = json!("bass");
        doc["sections"]["phrase"]["notes"] = json!(["not", "text"]);
        assert_eq!(
            compile(&doc.to_string()).unwrap_err().path,
            "sections.phrase.notes"
        );
    }

    #[test]
    fn inline_chords_deduplicate_and_carry_tone_velocities() {
        let mut doc = document();
        doc["form"][0]["bars"] = json!(2);
        doc["sections"]["phrase"]["parts"]["main"] = json!({
            "instrument": "part",
            "phrase": ["(#1 b2 5)^:4 .:12 | (3 5)^@80:2 - - .:12"]
        });
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            notes(&plan, "part"),
            [
                (q(0, 1), q(1, 1), 61, 116),
                (q(0, 1), q(1, 1), 67, 116),
                (q(4, 1), q(1, 1), 64, 96),
                (q(4, 1), q(1, 1), 67, 96)
            ],
            "#1 and b2 resolve to the same MIDI note and merge; the tie extends the chord"
        );
    }

    #[test]
    fn pedal_repedals_releases_at_part_end_and_rejects_conflicts() {
        fn pedals(plan: &ScorePlan) -> Vec<(Quarter, bool)> {
            plan.lanes[0]
                .pattern
                .events
                .iter()
                .filter_map(|event| match event {
                    MusicalEvent::SustainPedal { tick, down } => Some((
                        q(
                            i64::try_from(*tick).unwrap(),
                            i64::from(plan.ticks_per_beat),
                        ),
                        *down,
                    )),
                    _ => None,
                })
                .collect()
        }

        let mut doc = document();
        doc["sections"]["phrase"]["parts"]["main"]["pedal"] = json!(["p---p---p---p---"]);
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            pedals(&plan),
            [
                (q(0, 1), true),
                (q(31, 32), false),
                (q(1, 1), true),
                (q(63, 32), false),
                (q(2, 1), true),
                (q(95, 32), false),
                (q(3, 1), true),
                (q(127, 32), false)
            ]
        );

        doc["form"]
            .as_array_mut()
            .unwrap()
            .push(json!({"section":"phrase","bars":1,"tonic":"C","scale":"ionian"}));
        let plan = compile(&doc.to_string()).unwrap();
        assert_eq!(
            pedals(&plan),
            [
                (q(0, 1), true),
                (q(31, 32), false),
                (q(1, 1), true),
                (q(63, 32), false),
                (q(2, 1), true),
                (q(95, 32), false),
                (q(3, 1), true),
                (q(127, 32), false),
                (q(4, 1), true),
                (q(159, 32), false),
                (q(5, 1), true),
                (q(191, 32), false),
                (q(6, 1), true),
                (q(223, 32), false),
                (q(7, 1), true),
                (q(255, 32), false)
            ],
            "consecutive occurrences release before the next press instead of colliding at the boundary"
        );
        doc["form"].as_array_mut().unwrap().pop();

        doc["form"][0]["bars"] = json!(6);
        doc["sections"]["phrase"]["parts"]["main"]["loop"] = json!(true);
        doc["sections"]["phrase"]["parts"]["main"]["pedal"] =
            json!(["p--------------- || ---------------.", "................"]);
        assert_eq!(
            pedals(&compile(&doc.to_string()).unwrap()),
            [
                (q(0, 1), true),
                (q(31, 4), false),
                (q(12, 1), true),
                (q(79, 4), false)
            ],
            "the three bars of the list repeat over the part"
        );
        doc["form"][0]["bars"] = json!(4);
        let error = compile(&doc.to_string()).unwrap_err();
        assert_eq!(error.path, "sections.phrase.parts.main.pedal");
        doc["form"][0]["bars"] = json!(1);

        doc["sections"]["phrase"]["parts"]["main"]["pedal"] = json!(["-p-- ---- ---- ----"]);
        let error = compile(&doc.to_string()).unwrap_err();
        assert!(error.message.contains("without a preceding pedal press"));

        doc["sections"]["phrase"]["parts"]["main"]["pedal"] = json!(["p---------------"]);
        doc["sections"]["phrase"]["parts"]["second"] = json!({
            "instrument": "part", "phrase": "phrase", "pedal": "p---------------"
        });
        let error = compile(&doc.to_string()).unwrap_err();
        assert!(error.message.contains("multiple parts with pedal"));
    }

    #[test]
    fn events_cover_hit_arrays_phrase_slices_and_unified_controls() {
        let mut doc = document();
        doc["instruments"]["part"]["trigger_note_midi"] = json!(36);
        doc["instruments"]["other"] = json!({"external":true,"trigger_note_midi":38});
        doc["instruments"]["keys"] = json!({"source":{"vst3":{"plugin":"Synth"}}});
        doc["phrases"]["line"] = json!(["1:4 3:4 5:4 7:4"]);
        doc["sections"]["phrase"]
            .as_object_mut()
            .unwrap()
            .remove("parts");
        doc["sections"]["phrase"]["events"] = json!([
            {"kind":"hit","instrument":["part","other"],"velocity":90,"at":{"bar":1,"step":1}},
            {"kind":"phrase","instrument":"part","phrase":"line","slice_steps":{"start":5,"count":4},"at":{"bar":1,"step":9}},
            {"kind":"sustain","instrument":"keys","down":true,"at":{"bar":1,"step":1}},
        ]);
        let plan = compile(&yaml(&doc)).unwrap();
        assert_eq!(
            notes(&plan, "part"),
            [(q(0, 1), q(1, 4), 36, 90), (q(2, 1), q(1, 1), 64, 100)]
        );
        assert_eq!(notes(&plan, "other"), [(q(0, 1), q(1, 4), 38, 90)]);
        assert!(plan.lanes.iter().any(|lane| {
            lane.id == "keys"
                && lane
                    .pattern
                    .events
                    .iter()
                    .any(|event| matches!(event, MusicalEvent::SustainPedal { down: true, .. }))
        }));
    }

    #[test]
    fn time_changes_use_musical_coordinates() {
        let mut doc = document();
        doc["form"] = json!([
            {"section":"phrase","bars":1,"tonic":"C"},
            {"section":"phrase","bars":1,"tonic":"C"}
        ]);
        let tempos = |doc: &Value| {
            let plan = compile(&yaml(doc)).unwrap();
            plan.timeline
                .tempo_changes
                .iter()
                .map(|change| {
                    (
                        q(
                            i64::try_from(change.tick).unwrap(),
                            i64::from(plan.ticks_per_beat),
                        ),
                        change.bpm,
                    )
                })
                .collect::<Vec<_>>()
        };
        doc["time_changes"] =
            json!([{"at":{"section":"phrase","occurrence":2,"bar":1,"step":9},"bpm":60}]);
        assert_eq!(tempos(&doc), [(q(0, 1), 120.0), (q(6, 1), 60.0)]);
        doc["time_changes"] = json!([{"at":{"bar":2,"step":9},"bpm":60}]);
        assert_eq!(tempos(&doc), [(q(0, 1), 120.0), (q(6, 1), 60.0)]);
        doc["time_changes"] = json!([{"at":{"bar":3,"step":1},"bpm":60}]);
        assert!(compile(&yaml(&doc)).is_err(), "bar past the score end");
        doc["time_changes"] = json!([
            {"at":{"section":"phrase","occurrence":2,"bar":1,"step":9},"bpm":60},
            {"at":{"bar":2,"step":9},"bpm":90}
        ]);
        assert!(compile(&yaml(&doc)).is_err(), "duplicate tempo position");
    }

    #[test]
    fn chords_bars_lower_equal_explicit_and_anticipated_changes() {
        let mut doc = document();
        doc["form"][0]["bars"] = json!(2);
        doc["sections"]["phrase"]
            .as_object_mut()
            .unwrap()
            .remove("parts");
        doc["sections"]["phrase"]["chords"] = json!("1:maj:8 4:maj:8 || <5:maj");
        let plan = compile(&doc.to_string()).unwrap();
        let ppq = u64::from(plan.ticks_per_beat);
        assert_eq!(
            plan.sections[0]
                .chords
                .iter()
                .map(|change| (change.tick, change.chord.clone()))
                .collect::<Vec<_>>(),
            [
                (0, "1:maj".to_owned()),
                (2 * ppq, "4:maj".to_owned()),
                (15 * ppq / 4, "5:maj".to_owned())
            ]
        );
        for (chords, path, actual) in [
            (
                json!(["1:maj || 1:maj:8 4:maj:4"]),
                "sections.phrase.chords[0]",
                json!("1:maj:8 4:maj:4"),
            ),
            (
                json!(["1:maj", "1:maj 4:what"]),
                "sections.phrase.chords[1]",
                json!("4:what"),
            ),
            (
                json!(["1:maj || 4:maj", "5:maj"]),
                "sections.phrase.chords",
                Value::Null,
            ),
        ] {
            doc["sections"]["phrase"]["chords"] = chords;
            let error = compile(&doc.to_string()).unwrap_err();
            assert_eq!(error.path, path);
            assert_eq!(error.detail["actual"], actual);
        }
    }

    #[test]
    fn register_and_octave_resolve_from_part_then_instrument() {
        let mut doc = document();
        doc["phrases"]["phrase"] = json!(["1:16"]);
        doc["instruments"]["part"]["register"] = json!("bass");
        let pitches = |doc: &Value| {
            notes(&compile(&yaml(doc)).unwrap(), "part")
                .into_iter()
                .map(|note| note.2)
                .collect::<Vec<_>>()
        };
        assert_eq!(pitches(&doc), [36], "instrument register bass");
        doc["sections"]["phrase"]["parts"]["main"]["register"] = json!("standard");
        doc["sections"]["phrase"]["parts"]["main"]["octave"] = json!(5);
        assert_eq!(pitches(&doc), [72], "part register and octave win");
        doc["sections"]["phrase"]["parts"]["main"]
            .as_object_mut()
            .unwrap()
            .remove("register");
        doc["sections"]["phrase"]["parts"]["main"]
            .as_object_mut()
            .unwrap()
            .remove("octave");
        doc["instruments"]["part"]
            .as_object_mut()
            .unwrap()
            .remove("register");
        doc["instruments"]["part"]["octave"] = json!(3);
        assert_eq!(pitches(&doc), [48], "instrument octave is the fallback");
    }

    const EXTENSION_SCORE: &str = include_str!("../../../../testdata/scores/score-extensions.yaml");

    #[test]
    fn shared_extension_fixture_expands_to_the_same_music_without_extensions() {
        let plan = compile(EXTENSION_SCORE).expect("extension fixture compiles");
        let notes: Vec<_> = plan
            .lanes
            .iter()
            .filter(|lane| lane.id == "lead")
            .flat_map(|lane| &lane.pattern.events)
            .filter_map(|event| match event {
                MusicalEvent::Note {
                    tick,
                    duration_ticks,
                    note,
                    velocity,
                } => Some((*tick, *duration_ticks, *note, *velocity)),
                _ => None,
            })
            .collect();
        assert_eq!(
            notes,
            [
                (0, 480, 60, 100),
                (480, 480, 64, 100),
                (960, 480, 67, 100),
                (1440, 480, 72, 100)
            ]
        );
        assert_eq!(plan.length_ticks, 1920);
    }
}
