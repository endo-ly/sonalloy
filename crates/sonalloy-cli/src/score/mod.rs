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
        {
            if let Some((line, column)) = source.token_location(&self.path, *offset, token) {
                self.line = line;
                self.column = column;
            }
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
                    if let Some((section_index, section)) = plan
                        .sections
                        .iter()
                        .enumerate()
                        .find(|(_, section)| {
                            origin.tick >= section.start_tick && origin.tick < section.end_tick
                        })
                        .or_else(|| {
                            plan.sections
                                .iter()
                                .enumerate()
                                .next_back()
                                .filter(|(_, section)| origin.tick == section.end_tick)
                        })
                    {
                        let (numerator, denominator) =
                            syntax::meter(&section.meter).expect("resolved meter");
                        let elapsed = q(
                            i64::try_from(origin.tick - section.start_tick)
                                .expect("resolved musical time"),
                            i64::from(plan.ticks_per_beat),
                        );
                        let bar_length = q(i64::from(numerator) * 4, i64::from(denominator));
                        let index = (&elapsed / &bar_length)
                            .to_integer()
                            .to_usize()
                            .expect("resolved bar")
                            .min(section.bars - 1);
                        origin.section = section.section.clone();
                        origin.occurrence = section_index + 1;
                        origin.bar = index + 1;
                        origin.step = ((elapsed
                            - bar_length * q(i64::try_from(index).expect("resolved bar"), 1))
                            * q(4, 1)
                            + q(1, 1))
                        .to_string();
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

/// One key or array index in a Score field path.
enum PathPart {
    Key(String),
    Index(usize),
}

/// An extension site with its display path and removal path.
type ExtensionSite = (Extension, String, Vec<PathPart>);

/// Collects extension sites from the document and its section events.
fn collect_extension_sites(document: &mut Value, sites: &mut Vec<ExtensionSite>) {
    collect_top_level_sites(document, sites);
    collect_instrument_sites(document, sites);
    collect_section_media_sites(document, sites);
    collect_event_sites(document, sites);
}

fn collect_event_sites(document: &Value, sites: &mut Vec<ExtensionSite>) {
    let Some(sections) = document.get("sections").and_then(Value::as_object) else {
        return;
    };
    for (name, section) in sections {
        let Some(events) = section.get("events").and_then(Value::as_array) else {
            continue;
        };
        for (index, event) in events.iter().enumerate() {
            if let Some(extension) = event_extension(event) {
                push_site(
                    sites,
                    extension,
                    vec![
                        PathPart::Key("sections".into()),
                        PathPart::Key(name.clone()),
                        PathPart::Key("events".into()),
                        PathPart::Index(index),
                    ],
                );
            }
        }
    }
}

fn push_site(sites: &mut Vec<ExtensionSite>, extension: Extension, parts: Vec<PathPart>) {
    let mut path = String::new();
    for part in &parts {
        match part {
            PathPart::Key(key) => {
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(key);
            }
            PathPart::Index(index) => {
                path.push('[');
                path.push_str(&index.to_string());
                path.push(']');
            }
        }
    }
    sites.push((extension, path, parts));
}

fn collect_top_level_sites(document: &Value, sites: &mut Vec<ExtensionSite>) {
    for (key, extension) in [
        ("kits", Extension::Kits),
        ("lyrics", Extension::Lyrics),
        ("mix", Extension::Mix),
    ] {
        if document.get(key).is_some() {
            push_site(sites, extension, vec![PathPart::Key(key.to_owned())]);
        }
    }
}

fn collect_instrument_sites(document: &Value, sites: &mut Vec<ExtensionSite>) {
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
                push_site(
                    sites,
                    extension,
                    vec![
                        PathPart::Key("instruments".into()),
                        PathPart::Key(id.clone()),
                        PathPart::Key(key.into()),
                    ],
                );
            }
        }
    }
}

fn collect_section_media_sites(document: &Value, sites: &mut Vec<ExtensionSite>) {
    let Some(sections) = document.get("sections").and_then(Value::as_object) else {
        return;
    };
    for (name, section) in sections {
        if section.get("audio_clips").is_some() {
            push_site(
                sites,
                Extension::AudioClips,
                vec![
                    PathPart::Key("sections".into()),
                    PathPart::Key(name.clone()),
                    PathPart::Key("audio_clips".into()),
                ],
            );
        }
        if let Some(parts) = section.get("parts").and_then(Value::as_object) {
            for (part, value) in parts {
                if value.get("lyrics").is_some() {
                    push_site(
                        sites,
                        Extension::PartLyrics,
                        vec![
                            PathPart::Key("sections".into()),
                            PathPart::Key(name.clone()),
                            PathPart::Key("parts".into()),
                            PathPart::Key(part.clone()),
                            PathPart::Key("lyrics".into()),
                        ],
                    );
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
                .filter(|(_, spec)| spec.get("source").is_some() || spec.get("audio").is_some())
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Removes every extension site and reports each kind once.
fn ignore_extensions(document: &mut Value, source: &Source) -> Vec<ExtensionNotice> {
    let mut sites = Vec::new();
    collect_extension_sites(document, &mut sites);
    let mut seen = BTreeSet::new();
    let mut notices = Vec::new();
    for (extension, path, _) in &sites {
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
    for (_, _, path) in sites.into_iter().rev() {
        remove_site(document, &path);
    }
    notices
}

fn remove_site(document: &mut Value, path: &[PathPart]) {
    let Some((last, parent)) = path.split_last() else {
        return;
    };
    let Some(parent) = value_at_mut(document, parent) else {
        return;
    };
    match last {
        PathPart::Key(key) => {
            if let Some(map) = parent.as_object_mut() {
                map.remove(key);
            }
        }
        PathPart::Index(index) => {
            if let Some(list) = parent.as_array_mut()
                && *index < list.len()
            {
                list.remove(*index);
            }
        }
    }
}

fn value_at_mut<'a>(document: &'a mut Value, path: &[PathPart]) -> Option<&'a mut Value> {
    path.iter().try_fold(document, |value, part| match part {
        PathPart::Key(key) => value.get_mut(key),
        PathPart::Index(index) => value.get_mut(*index),
    })
}

/// Convert finite decibels to a finite linear gain, returning `None` on overflow.
pub(crate) fn gain_linear(gain_db: f64) -> Option<f64> {
    if !gain_db.is_finite() {
        return None;
    }
    let gain = 10.0_f64.powf(gain_db / 20.0);
    gain.is_finite().then_some(gain)
}

/// Checks that a decibel gain stays inside the audio engine range.
/// The value of a linear ramp at `ratio` between its endpoints.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn ramp_value(from: f32, to: f32, ratio: f64) -> f32 {
    (f64::from(from) + (f64::from(to) - f64::from(from)) * ratio) as f32
}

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
    use super::*;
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
        let cases = [
            (unknown.to_string(), "meta.key"),
            (cycle.to_string(), "sections.unused"),
            (conflict.to_string(), "sections.phrase.events[1]"),
            (malformed.to_string(), "sections.phrase.events[0].down"),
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
        let message = &error.message;
        assert!(message.contains("instruments.part.trigger_note_midi"));
        assert!(message.contains("score quarter 0"));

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
}
