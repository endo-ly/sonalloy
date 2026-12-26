use num_traits::ToPrimitive;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::time::{Quarter, ppq, rational, tick};
use super::{
    Error, MeterChange, MusicalEvent, Occurrence, PerformanceEvents, Result, ScoreLane, ScorePlan,
    TempoChange, array, integer, number, object, optional_int, optional_number, q, required,
    string, text_field,
};
use super::{resolve, syntax};

#[derive(Clone)]
struct Section {
    name: String,
    occurrence: usize,
    value: Value,
    start: Quarter,
    length: Quarter,
    bars: Vec<Quarter>,
    meter: (u8, u8),
    tonic: i32,
    scale: Option<String>,
    tonic_name: String,
    swing: Option<super::time::Swing>,
}

#[derive(Clone)]
enum EventKind {
    Ready(MusicalEvent),
    Ramp(ControlTarget, f32, f32),
}

#[derive(Clone)]
struct Event {
    id: String,
    at: Quarter,
    duration: Quarter,
    kind: EventKind,
    source: String,
    trigger: bool,
    spelling: Option<String>,
    token_offset: Option<usize>,
    source_bar: Option<usize>,
    velocity: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlTarget {
    PitchBend,
    ModWheel,
    Aftertouch,
}

impl ControlTarget {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "pitch_bend" => Some(Self::PitchBend),
            "mod_wheel" => Some(Self::ModWheel),
            "aftertouch" => Some(Self::Aftertouch),
            _ => None,
        }
    }

    fn event(self, value: f32) -> MusicalEvent {
        match self {
            Self::PitchBend => MusicalEvent::PitchBend { tick: 0, value },
            Self::ModWheel => MusicalEvent::ModWheel { tick: 0, value },
            Self::Aftertouch => MusicalEvent::Aftertouch { tick: 0, value },
        }
    }
}

struct PitchSettings {
    register: String,
    octave: i32,
    tonic: Option<i32>,
    chord_bass: bool,
}

struct Builder<'a> {
    doc: &'a Value,
    events: Vec<Event>,
    harmony: Vec<(Quarter, Option<syntax::Chord>, i32, Quarter)>,
    gate: Quarter,
    octave: i32,
    transforms: Vec<(Quarter, Value, String)>,
    dynamics: Vec<(String, Quarter, Quarter, i64, i64, String)>,
    warnings: Vec<super::ScoreWarning>,
    pedal_instruments: BTreeSet<String>,
}

pub(super) fn lower(doc: &Value) -> Result<ScorePlan> {
    let meta = &doc["meta"];
    let bpm = number(required(meta, "bpm", "meta")?, "meta.bpm")?;
    if bpm <= 0.0 {
        return Err(Error::new("meta.bpm", "expected positive BPM"));
    }
    let meter =
        syntax::meter(text_field(meta, "meter", "meta")?).map_err(|e| e.at("meta.meter"))?;
    let gate = meta
        .get("gate")
        .map_or(Ok(q(1, 1)), |v| rational(v, "meta.gate"))?;
    if gate <= q(0, 1) || gate > q(1, 1) {
        return Err(Error::new(
            "meta.gate",
            "gate must be greater than zero and at most one",
        ));
    }
    let octave = i32::try_from(optional_int(meta, "reference_octave", 4, "meta")?)
        .map_err(|_| Error::new("meta.reference_octave", "octave is out of range"))?;
    if !(-1..=9).contains(&octave) {
        return Err(Error::new("meta.reference_octave", "octave must be -1..9"));
    }
    let (sections, start, mut tempos, meters) = resolve_form(doc, bpm, meter)?;
    expand_tempos(doc, &sections, &mut tempos, &start)?;
    let mut builder = Builder {
        doc,
        events: Vec::new(),
        harmony: Vec::new(),
        gate,
        octave,
        transforms: Vec::new(),
        dynamics: Vec::new(),
        warnings: Vec::new(),
        pedal_instruments: BTreeSet::new(),
    };
    expand_declared_events(doc, &mut builder)?;
    for section in &sections {
        builder.chords(section)?;
    }
    builder.harmony.sort_by(|a, b| a.3.cmp(&b.3));
    for (index, change) in builder.harmony.iter().enumerate() {
        if change.0 < q(0, 1) || (index > 0 && change.0 <= builder.harmony[index - 1].0) {
            return Err(Error::new(
                "sections",
                "chord anticipation must follow previous chord change and remain within score",
            ));
        }
    }
    builder.harmony.sort_by(|a, b| a.0.cmp(&b.0));
    for section in &sections {
        builder.section(section)?;
    }
    for (start, value, path) in std::mem::take(&mut builder.transforms) {
        let section = sections
            .iter()
            .find(|s| s.start == start)
            .expect("resolved occurrence");
        builder.transform(section, &value, &path)?;
    }
    builder.apply_dynamics()?;
    builder.offset_timing(&start)?;
    builder.validate_controls()?;
    let timeline = compile_timeline(meta, &builder, &sections, &start, &tempos, &meters)?;
    let warnings = std::mem::take(&mut builder.warnings);
    let lanes = compile_lanes(&builder.events, &timeline, &start, doc)?;
    let occurrences = inspect_sections(&sections, &builder.harmony, &timeline)?;
    Ok(ScorePlan {
        source: super::Source::default(),
        title: text_field(meta, "title", "meta")?.into(),
        instruments: object(&doc["instruments"], "instruments")?.clone(),
        lanes,
        sections: occurrences,
        length_ticks: timeline.length_ticks,
        ticks_per_beat: timeline.ticks_per_beat,
        master: meta.get("master").cloned(),
        fade_out_seconds: optional_number(meta, "fade_out_seconds", 0.0, "meta")?,
        timeline,
        warnings,
        extension_notices: Vec::new(),
        excluded_instruments: std::collections::BTreeSet::new(),
    })
}

fn expand_declared_events(doc: &Value, builder: &mut Builder<'_>) -> Result<()> {
    for (name, _) in object(&doc["sections"], "sections")? {
        let section = resolve::inherit(
            &doc["sections"],
            name,
            false,
            &format!("sections.{name}"),
            doc.get("drums"),
        )?;
        if let Some(events) = section.get("events") {
            for (i, event) in array(events, name)?.iter().enumerate() {
                if super::is_extension_event(event) {
                    continue;
                }
                let path = format!("sections.{name}.events[{i}]");
                resolve::event_kind(event, &path)?;
                builder.event_targets(event, &path)?;
            }
        }
    }
    Ok(())
}

impl Builder<'_> {
    fn gate(&self, id: &str, path: &str) -> Result<Quarter> {
        self.instrument(id)?
            .get("gate")
            .map_or_else(|| Ok(self.gate.clone()), |v| rational(v, path))
    }

    fn swing(&self, s: &Section, id: &str, path: &str) -> Result<Option<super::time::Swing>> {
        self.instrument(id)?.get("swing").map_or_else(
            || Ok(s.swing.clone()),
            |v| super::time::Swing::parse(v, path).map(Some),
        )
    }

    fn grid(
        &self,
        s: &Section,
        text: &str,
        length: &Quarter,
        drums: bool,
        id: &str,
    ) -> Result<Vec<(Quarter, Quarter, String)>> {
        Ok(time_cells(
            syntax::grid(text, s.meter, length, drums)?,
            self.swing(s, id, "instruments")?.as_ref(),
            length,
        ))
    }

    fn event_targets(&self, event: &Value, path: &str) -> Result<()> {
        let exists = |id: &str| self.doc["instruments"].get(id).is_some();
        if let Some(value) = event.get("instrument") {
            match value {
                Value::String(id) => {
                    if !exists(id) {
                        return Err(Error::new(
                            format!("{path}.instrument"),
                            format!("undefined instrument {id}"),
                        ));
                    }
                }
                Value::Array(ids) => {
                    for (index, id) in ids.iter().enumerate() {
                        let id = string(id, path)?;
                        if !exists(id) {
                            return Err(Error::new(
                                format!("{path}.instrument[{index}]"),
                                format!("undefined instrument {id}"),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(list) = event.get("except_instruments") {
            for (index, value) in array(list, path)?.iter().enumerate() {
                let id = string(value, path)?;
                if !exists(id) {
                    return Err(Error::new(
                        format!("{path}.except_instruments[{index}]"),
                        format!("undefined instrument {id}"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn relative_velocity(value: &Value, base: i64, path: &str) -> Result<i64> {
        if let Some(text) = value.as_str() {
            let delta: i64 = text
                .parse()
                .map_err(|_| Error::new(path, "expected \"+N\" or \"-N\" velocity"))?;
            return Ok(base + delta);
        }
        let velocity = integer(value, path)?;
        if !(1..=127).contains(&velocity) {
            return Err(Error::new(path, "expected velocity 1..127"));
        }
        Ok(velocity)
    }

    fn push_event(
        &mut self,
        id: &str,
        at: Quarter,
        duration: Quarter,
        kind: EventKind,
        path: &str,
    ) -> Result<()> {
        if self.events.len() >= 1_000_000 {
            return Err(Error::new(
                path,
                "expanded score exceeds one million events",
            ));
        }
        self.events.push(Event {
            id: id.into(),
            at,
            duration,
            kind,
            source: path.into(),
            trigger: false,
            spelling: None,
            token_offset: None,
            source_bar: None,
            velocity: 0,
        });
        Ok(())
    }

    fn push_control(
        &mut self,
        id: &str,
        at: Quarter,
        duration: Quarter,
        kind: MusicalEvent,
        path: &str,
    ) -> Result<()> {
        self.push_event(id, at, duration, EventKind::Ready(kind), path)
    }

    fn pitch_settings(
        &self,
        id: &str,
        value: &Value,
        chord_bass: bool,
        path: &str,
    ) -> Result<PitchSettings> {
        let instrument = self.instrument(id)?;
        let register = value
            .get("register")
            .or_else(|| instrument.get("register"))
            .map_or(Ok("standard"), |v| string(v, path))?
            .to_owned();
        if !["standard", "bass"].contains(&register.as_str()) {
            return Err(Error::new(
                format!("{path}.register"),
                "register must be standard or bass",
            ));
        }
        let octave_raw = if let Some(v) = value.get("octave") {
            integer(v, path)?
        } else if let Some(v) = instrument.get("octave") {
            integer(v, path)?
        } else {
            i64::from(self.octave)
        };
        let octave =
            i32::try_from(octave_raw).map_err(|_| Error::new(path, "octave is out of range"))?;
        if !(-1..=9).contains(&octave) {
            return Err(Error::new(path, "octave must be -1..9"));
        }
        let tonic = value.get("tonic").map_or(Ok(None), |v| {
            Ok(Some(
                syntax::tonic(string(v, path)?).map_err(|e| e.at(path))?,
            ))
        })?;
        if chord_bass && tonic.is_some() {
            return Err(Error::new(
                path,
                "tonic cannot override chord_bass material",
            ));
        }
        Ok(PitchSettings {
            register,
            octave,
            tonic,
            chord_bass,
        })
    }

    fn validate_controls(&self) -> Result<()> {
        let mut controls: std::collections::BTreeMap<(&str, String), Vec<&Event>> =
            std::collections::BTreeMap::new();
        for event in &self.events {
            let key = match &event.kind {
                EventKind::Ready(MusicalEvent::Note { .. }) => continue,
                EventKind::Ready(MusicalEvent::SustainPedal { .. }) => "sustain".into(),
                EventKind::Ready(MusicalEvent::PitchBend { .. })
                | EventKind::Ramp(ControlTarget::PitchBend, ..) => "bend".into(),
                EventKind::Ready(MusicalEvent::ModWheel { .. })
                | EventKind::Ramp(ControlTarget::ModWheel, ..) => "wheel".into(),
                EventKind::Ready(MusicalEvent::Aftertouch { .. })
                | EventKind::Ramp(ControlTarget::Aftertouch, ..) => "aftertouch".into(),
                EventKind::Ready(
                    MusicalEvent::ParameterChange { parameter, .. }
                    | MusicalEvent::ParameterRamp { parameter, .. },
                ) => format!("parameter.{parameter}"),
            };
            controls.entry((&event.id, key)).or_default().push(event);
        }
        for events in controls.values_mut() {
            events.sort_by(|a, b| a.at.cmp(&b.at));
            for pair in events.windows(2) {
                let first_end = &pair[0].at + &pair[0].duration;
                let second_end = &pair[1].at + &pair[1].duration;
                if overlaps(&pair[0].at, &first_end, &pair[1].at, &second_end) {
                    return Err(Error::new(
                        &pair[1].source,
                        "conflicting controls target the same instrument and parameter",
                    ));
                }
            }
        }
        Ok(())
    }

    fn instrument(&self, id: &str) -> Result<&Value> {
        self.doc["instruments"]
            .get(id)
            .ok_or_else(|| Error::new(format!("instruments.{id}"), "undefined instrument"))
    }

    fn note(
        &mut self,
        id: &str,
        at: Quarter,
        duration: Quarter,
        note: i32,
        velocity: i64,
        path: &str,
    ) -> Result<()> {
        if self.events.len() >= 1_000_000 {
            return Err(Error::new(
                path,
                "expanded score exceeds one million events",
            ));
        }
        if !(0..=127).contains(&note) || duration <= q(0, 1) {
            return Err(Error::new(
                path,
                "expected MIDI note 0..127 and positive duration",
            ));
        }
        self.events.push(Event {
            id: id.into(),
            at,
            duration,
            kind: EventKind::Ready(MusicalEvent::Note {
                tick: 0,
                duration_ticks: 0,
                note: u8::try_from(note).expect("range checked"),
                velocity: 1,
            }),
            source: path.into(),
            trigger: false,
            spelling: None,
            token_offset: None,
            source_bar: None,
            velocity,
        });
        Ok(())
    }

    fn trigger(
        &mut self,
        id: &str,
        at: Quarter,
        duration: Quarter,
        velocity: i64,
        path: &str,
    ) -> Result<()> {
        let instrument_path = format!("instruments.{id}.trigger_note_midi");
        let instrument = self.instrument(id)?;
        // Resolve requires trigger_note_midi in 0..=127 for drums/hit
        // instruments; lower only consumes the validated value.
        let note = integer(
            instrument
                .get("trigger_note_midi")
                .expect("validated trigger_note_midi"),
            &instrument_path,
        )
        .expect("validated trigger_note_midi");
        self.note(
            id,
            at,
            duration,
            i32::try_from(note).expect("validated trigger_note_midi range"),
            velocity,
            path,
        )?;
        self.events
            .last_mut()
            .expect("trigger note was inserted")
            .trigger = true;
        Ok(())
    }

    fn position(s: &Section, v: &Value, path: &str, allow_end: bool) -> Result<Quarter> {
        let bar = if v["bar"] == "last" {
            s.bars.len()
        } else {
            usize::try_from(integer(required(v, "bar", path)?, path)?)
                .map_err(|_| Error::new(path, "bar must be positive"))?
        };
        if bar == 0 || bar > s.bars.len() {
            return Err(Error::new(path, "bar is outside the section"));
        }
        let offset = position_offset(v, path)?;
        if offset < q(0, 1)
            || (offset > s.bars[bar - 1]
                || (offset == s.bars[bar - 1] && !(allow_end && bar == s.bars.len())))
        {
            return Err(Error::new(
                path,
                "step or offset must be within the selected bar",
            ));
        }
        Ok(s.bars[..bar - 1].iter().cloned().sum::<Quarter>() + offset)
    }

    fn duration(v: &Value, path: &str) -> Result<Quarter> {
        if v.get("duration_steps").is_some() && v.get("duration_quarters").is_some() {
            return Err(Error::new(
                path,
                "duration_steps and duration_quarters are mutually exclusive",
            ));
        }
        let duration = if let Some(v) = v.get("duration_quarters") {
            rational(v, path)?
        } else if let Some(v) = v.get("duration_steps") {
            rational(v, path)? / q(4, 1)
        } else {
            q(1, 4)
        };
        if duration <= q(0, 1) {
            return Err(Error::new(path, "duration must be positive"));
        }
        Ok(duration)
    }

    fn chords(&mut self, s: &Section) -> Result<()> {
        let path = format!("sections.{}.chords", s.name);
        let Some(chords) = s.value.get("chords") else {
            return Ok(());
        };
        let chords = array(chords, &path)?;
        if chords.len() != s.bars.len() {
            return Err(Error::new(
                path,
                "chord list must contain one entry per bar",
            ));
        }
        let interval = q(4, i64::from(s.meter.1));
        let mut cursor = s.start.clone();
        for (bar, length) in chords.iter().zip(&s.bars) {
            let slots = syntax::chords_bar(string(bar, &path)?, length, &interval)
                .map_err(|e| e.at(&path))?;
            for slot in slots {
                self.harmony.push((
                    &cursor + &slot.actual,
                    slot.chord,
                    s.tonic,
                    &cursor + &slot.offset,
                ));
            }
            cursor += length;
        }
        Ok(())
    }

    fn harmony_at(&self, at: &Quarter, path: &str) -> Result<(&syntax::Chord, i32)> {
        let entry = self.harmony.iter().rev().find(|(t, _, _, _)| t <= at);
        let (_, chord, tonic, _) =
            entry.ok_or_else(|| Error::new(path, "no chord exists at the requested time"))?;
        Ok((
            chord
                .as_ref()
                .ok_or_else(|| Error::new(path, "bass reference is invalid over NC"))?,
            *tonic,
        ))
    }

    fn bass_note(&self, id: &str, pitch: i32, base: i32, path: &str) -> Result<i32> {
        let instrument = self.instrument(id)?;
        let floor = optional_int(instrument, "bass_floor_midi", 28, path)?;
        let ceiling = optional_int(instrument, "bass_ceiling_midi", 39, path)?;
        let pc = i64::from(base);
        let note = floor + (pc - floor).rem_euclid(12);
        if note > ceiling {
            return Err(Error::new(path, "bass range contains no matching pitch"));
        }
        i32::try_from(note + i64::from(pitch))
            .map_err(|_| Error::new(path, "bass pitch is out of range"))
    }

    fn section(&mut self, s: &Section) -> Result<()> {
        let path = format!("sections.{}", s.name);
        let velocity = optional_int(&s.value, "velocity", 100, &path)?;
        self.pedal_instruments.clear();
        if let Some(parts) = s.value.get("parts") {
            for (name, part) in object(parts, &path)? {
                if part.is_null() {
                    continue;
                }
                self.part(s, name, part, velocity, &format!("{path}.parts.{name}"))?;
            }
        }
        if let Some(drums) = s.value.get("drums") {
            self.drums(s, drums, velocity, &format!("{path}.drums"))?;
        }
        let mut transforms = Vec::new();
        if let Some(events) = s.value.get("events") {
            for (i, v) in array(events, &path)?.iter().enumerate() {
                if super::is_extension_event(v) {
                    continue;
                }
                let p = format!("{path}.events[{i}]");
                resolve::event_kind(v, &p)?;
                if matches!(v["kind"].as_str(), Some("silence" | "dynamics")) {
                    transforms.push((v.clone(), p));
                } else {
                    self.event(s, v, velocity, &p)?;
                }
            }
        }
        for (v, p) in transforms {
            self.transforms.push((s.start.clone(), v, p));
        }
        Ok(())
    }

    fn part(
        &mut self,
        s: &Section,
        name: &str,
        part: &Value,
        section_velocity: i64,
        path: &str,
    ) -> Result<()> {
        let id = part
            .get("instrument")
            .map_or(Ok(name), |v| string(v, path))?
            .to_owned();
        self.instrument(&id)?;
        let phrase_value = required(part, "phrase", path)?;
        let material = if let Some(reference) = phrase_value.as_str() {
            let mut material = resolve::phrase(&self.doc["phrases"], reference, path)?;
            if let Some(range) = part.get("slice_items") {
                let (start, end) = bar_range(range, material.items.len(), path)?;
                material.items = material.items[start - 1..end].to_vec();
                if start != 1 {
                    material.pickup = q(0, 1);
                }
            }
            material
        } else {
            let chord_bass = part.get("relative_to").and_then(Value::as_str) == Some("chord_bass");
            let pickup = part
                .get("pickup_steps")
                .map_or(Ok(q(0, 1)), |v| Ok(rational(v, path)? / q(4, 1)))?;
            resolve::inline_phrase(
                &self.doc["phrases"],
                phrase_value,
                true,
                chord_bass,
                pickup,
                &format!("{path}.phrase"),
            )?
        };
        let settings = self.pitch_settings(&id, part, material.chord_bass, path)?;
        let transpose = signed_int(part, "transpose", 0, path)?;
        let velocity = match part.get("velocity") {
            None => section_velocity,
            Some(v) => Self::relative_velocity(v, section_velocity, &format!("{path}.velocity"))?,
        };
        let at_bar = match part.get("at_bar") {
            None => 1,
            Some(v) => bar_number(v, s.bars.len(), &format!("{path}.at_bar"))?,
        };
        let start_offset: Quarter = s.bars[..at_bar - 1].iter().cloned().sum();
        let available = &s.length - &start_offset;
        self.phrase_notes(
            s,
            &id,
            &settings,
            &material,
            part,
            &start_offset,
            velocity,
            transpose,
            path,
            true,
            &available,
        )?;
        if let Some(pedal) = part.get("pedal") {
            self.pedal(s, &id, pedal, at_bar, &start_offset, &available, path)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn pedal(
        &mut self,
        s: &Section,
        id: &str,
        pedal: &Value,
        at_bar: usize,
        start_offset: &Quarter,
        length: &Quarter,
        path: &str,
    ) -> Result<()> {
        let pedal_path = format!("{path}.pedal");
        if !self.pedal_instruments.insert(id.to_owned()) {
            return Err(Error::new(
                &pedal_path,
                "multiple parts with pedal for the same instrument in one section",
            ));
        }
        let interval = q(4, i64::from(s.meter.1));
        let range_bars = s.bars.len() - at_bar + 1;
        let section_end = &s.start + start_offset + length;
        let mut down = false;
        let mut previous_p: Option<Quarter> = None;
        let mut bar_start = start_offset.clone();
        for (index, bar_length) in s.bars[at_bar - 1..].iter().enumerate() {
            let text = phrase_bar(pedal, index, range_bars, &pedal_path)?.to_owned();
            let cells =
                syntax::pedal_bar(&text, bar_length, &interval).map_err(|e| e.at(&pedal_path))?;
            let grid_cells: Vec<syntax::GridCell> = cells
                .into_iter()
                .map(|cell| syntax::GridCell {
                    at: cell.at,
                    duration: q(1, 4),
                    token: cell.mark.to_string(),
                    token_offset: cell.token_offset,
                    tuplet: None,
                })
                .collect();
            let warped = time_cells_with_offsets(
                grid_cells,
                self.swing(s, id, &pedal_path)?.as_ref(),
                bar_length,
            );
            for (at_in_bar, _, token, token_offset) in warped {
                let at_abs = &s.start + &bar_start + &at_in_bar;
                match token.as_str() {
                    "p" => {
                        if down {
                            let release = previous_p
                                .clone()
                                .expect("down implies a press")
                                .max(&at_abs - &q(1, 32));
                            self.push_control(
                                id,
                                release,
                                q(0, 1),
                                MusicalEvent::SustainPedal {
                                    tick: 0,
                                    down: false,
                                },
                                &pedal_path,
                            )?;
                            self.events.last_mut().expect("pedal release").token_offset =
                                Some(token_offset);
                        }
                        self.push_control(
                            id,
                            at_abs.clone(),
                            q(0, 1),
                            MusicalEvent::SustainPedal {
                                tick: 0,
                                down: true,
                            },
                            &pedal_path,
                        )?;
                        self.events.last_mut().expect("pedal press").token_offset =
                            Some(token_offset);
                        down = true;
                        previous_p = Some(at_abs);
                    }
                    "-" => {
                        if !down {
                            return Err(Error::new(
                                &pedal_path,
                                "pedal sustain without a preceding pedal press",
                            )
                            .with_token_location(
                                &pedal_path,
                                token_offset,
                                "-",
                            ));
                        }
                    }
                    "." => {
                        if down {
                            self.push_control(
                                id,
                                at_abs,
                                q(0, 1),
                                MusicalEvent::SustainPedal {
                                    tick: 0,
                                    down: false,
                                },
                                &pedal_path,
                            )?;
                            self.events.last_mut().expect("pedal release").token_offset =
                                Some(token_offset);
                            down = false;
                        }
                    }
                    _ => unreachable!("pedal cells are validated by the parser"),
                }
            }
            bar_start += bar_length;
        }
        if down {
            let release = previous_p
                .expect("down implies a press")
                .max(&section_end - &q(1, 32));
            self.push_control(
                id,
                release,
                q(0, 1),
                MusicalEvent::SustainPedal {
                    tick: 0,
                    down: false,
                },
                &pedal_path,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn phrase_notes(
        &mut self,
        s: &Section,
        id: &str,
        settings: &PitchSettings,
        material: &resolve::Phrase,
        v: &Value,
        offset: &Quarter,
        velocity: i64,
        transpose: i32,
        path: &str,
        full: bool,
        available: &Quarter,
    ) -> Result<()> {
        let looping = v.get("loop").and_then(Value::as_bool).unwrap_or(false);
        let (cells, cursor) =
            self.expanded_cells(s, id, material, path, full, available, offset, looping)?;
        let (slice_start, slice_end) = slice_range(v, path, &cursor)?;
        let origin = if v.get("slice_steps").is_some() {
            slice_start.clone()
        } else {
            material.pickup.clone()
        };
        let spans = syntax::spans_with_source(cells)
            .map_err(|error| contextualize_phrase_error(error, s, offset, &slice_start))?;
        let take = optional_int(v, "take_notes", i64::MAX, path)?;
        if take <= 0 {
            return Err(Error::new(path, "take_notes must be positive"));
        }
        let selected = spans
            .into_iter()
            .map(|mut span| {
                span.at += &span.shift;
                span
            })
            .filter(|span| {
                v.get("slice_steps").is_none() || (span.at >= slice_start && span.at < slice_end)
            })
            .take(usize::try_from(take).unwrap_or(usize::MAX))
            .map(|mut span| {
                if v.get("slice_steps").is_some() {
                    span.duration = span.duration.min(&slice_end - &span.at);
                }
                span
            })
            .collect();
        let articulations = self.instrument(id)?["articulations"].clone();
        for span in syntax::articulate(
            selected,
            &self.gate(id, path)?,
            &slice_end,
            path,
            &articulations,
        )
        .map_err(|error| contextualize_phrase_error(error, s, offset, &slice_start))?
        {
            let syntax::Span {
                at,
                duration,
                token,
                source_path,
                token_offset,
                source_bar,
                ..
            } = span;
            let source_path = source_path.as_deref().unwrap_or(path);
            let performance_position = offset + at.clone() - &origin;
            let (bar, step) = section_bar_step(s, &performance_position);
            let located = |error: Error| {
                error
                    .with_token_location(source_path, token_offset.unwrap_or(0), &token)
                    .with_score_context(&s.name, s.occurrence, bar, step.clone())
            };
            let at_abs = &s.start + &performance_position;
            if at_abs < q(0, 1) {
                return Err(located(Error::new(
                    source_path,
                    "phrase note begins before score",
                )));
            }
            let parsed = syntax::note(&token).map_err(located)?;
            let outer_velocity = articulation_velocity(
                parsed.accent,
                parsed.staccato,
                parsed.tenuto,
                &articulations,
                source_path,
            )?;
            let tone_accent_velocity =
                articulation_velocity(true, false, false, &articulations, source_path)?;
            let mut seen = BTreeSet::new();
            for tone in &parsed.tones {
                let pitch_value = self
                    .pitch(s, id, settings, tone.pitch, &at_abs, source_path)
                    .and_then(|pitch| transposed(pitch, transpose, source_path))
                    .map_err(located)?;
                if !seen.insert(pitch_value) {
                    continue;
                }
                let mut note_velocity = tone
                    .velocity
                    .unwrap_or_else(|| parsed.velocity.unwrap_or(velocity));
                note_velocity += outer_velocity;
                if tone.accent {
                    note_velocity += tone_accent_velocity;
                }
                self.note(
                    id,
                    at_abs.clone(),
                    duration.clone(),
                    pitch_value,
                    note_velocity,
                    source_path,
                )
                .map_err(located)?;
                let event = self.events.last_mut().expect("emitted note");
                event.spelling = Some(token.clone());
                event.token_offset = token_offset;
                event.source_bar = source_bar;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn expanded_cells(
        &self,
        s: &Section,
        id: &str,
        material: &resolve::Phrase,
        path: &str,
        full: bool,
        available: &Quarter,
        offset: &Quarter,
        looping: bool,
    ) -> Result<(Vec<syntax::PhraseCell>, Quarter)> {
        let (mut cells, mut cursor) = Self::phrase_cells(s, material, &q(0, 1))?;
        if material.pickup >= cursor {
            return Err(Error::new(path, "pickup_steps must be shorter than phrase"));
        }
        let body = &cursor - &material.pickup;
        if full {
            let repeats = available / &body;
            if (!looping && body != *available)
                || (looping && (!repeats.is_integer() || repeats < q(1, 1)))
            {
                return Err(Error::new(
                    path,
                    "phrase length must match part length or divide it with loop",
                ));
            }
            let count = if looping {
                repeats
                    .to_usize()
                    .filter(|n| *n <= 1_000_000)
                    .ok_or_else(|| Error::new(path, "too many phrase repetitions"))?
            } else {
                1
            };
            for index in 1..count {
                let delta = &body * q(i64::try_from(index).expect("bounded repeat"), 1);
                let (repeated, length) = Self::phrase_cells(s, material, &delta)?;
                if length != cursor {
                    return Err(Error::new(
                        path,
                        "repeated phrase length must remain constant",
                    ));
                }
                cells.extend(
                    repeated
                        .into_iter()
                        .filter(|cell| cell.at >= &delta + &material.pickup),
                );
            }
            cursor = &material.pickup + available;
            let swing = self.swing(s, id, path)?;
            for cell in &mut cells {
                let start = offset + &cell.at - &material.pickup;
                let end = &start + &cell.duration;
                if let Some((group, duration)) = &cell.tuplet {
                    let group_abs = offset + group - &material.pickup;
                    let a = warp_section(&group_abs, s, swing.as_ref());
                    let b = warp_section(&(&group_abs + duration), s, swing.as_ref());
                    let map = |at: &Quarter| &a + (at - &group_abs) / duration * (&b - &a);
                    cell.at = map(&start) - offset + &material.pickup;
                    cell.duration = map(&end) - map(&start);
                } else {
                    cell.at = warp_section(&start, s, swing.as_ref()) - offset + &material.pickup;
                    cell.duration = warp_section(&end, s, swing.as_ref())
                        - warp_section(&start, s, swing.as_ref());
                }
            }
        }
        Ok((cells, cursor))
    }

    fn phrase_cells(
        s: &Section,
        material: &resolve::Phrase,
        offset: &Quarter,
    ) -> Result<(Vec<syntax::PhraseCell>, Quarter)> {
        let mut boundaries = vec![q(0, 1)];
        for length in &s.bars {
            boundaries.push(boundaries.last().expect("boundary") + length);
        }
        let mut cursor = offset - &material.pickup;
        let mut cells = Vec::new();
        for item in &material.items {
            let parsed = syntax::pattern(&item.text, s.meter, &boundaries, &cursor, false)
                .map_err(|e| e.at(&item.path))?;
            let length = parsed
                .last()
                .map(|c| &c.at + &c.duration)
                .expect("nonempty pattern");
            let mut previous = item.replaced.as_deref();
            while let Some(replaced) = previous {
                let source = syntax::pattern(&replaced.text, s.meter, &boundaries, &cursor, false)
                    .map_err(|e| e.at(&replaced.path))?;
                if source.last().map(|c| &c.at + &c.duration) != Some(length.clone()) {
                    return Err(Error::new(
                        &item.path,
                        "replacement item length must equal source length",
                    ));
                }
                previous = replaced.replaced.as_deref();
            }
            for cell in parsed {
                cells.push(syntax::PhraseCell {
                    at: &cursor + &cell.at + &material.pickup,
                    duration: cell.duration,
                    token: cell.token,
                    source_path: item.path.clone(),
                    token_offset: cell.token_offset,
                    source_item: item.source_item,
                    shift: item.shift.clone(),
                    tuplet: cell
                        .tuplet
                        .map(|(group, duration)| (&cursor + group + &material.pickup, duration)),
                });
            }
            cursor += length;
        }
        Ok((cells, cursor + &material.pickup - offset))
    }

    fn pitch(
        &self,
        s: &Section,
        id: &str,
        settings: &PitchSettings,
        pitch: syntax::Pitch<'_>,
        at: &Quarter,
        path: &str,
    ) -> Result<i32> {
        let tonic = settings.tonic.unwrap_or(s.tonic);
        let (base, interval) = match pitch {
            syntax::Pitch::ChordTone(role) => {
                let (chord, section_tonic) = self.harmony_at(at, path)?;
                (
                    (section_tonic + chord.root).rem_euclid(12),
                    syntax::chord_tone_interval(chord, role).map_err(|e| e.at(path))?,
                )
            }
            syntax::Pitch::Degree(interval) => {
                let base = if settings.chord_bass {
                    let (chord, section_tonic) = self.harmony_at(at, path)?;
                    (section_tonic + chord.bass).rem_euclid(12)
                } else {
                    tonic
                };
                (base, interval)
            }
        };
        if settings.register == "bass" {
            self.bass_note(id, interval, base, path)
        } else {
            Ok((settings.octave + 1) * 12 + base + interval)
        }
    }

    fn drums(
        &mut self,
        s: &Section,
        value: &Value,
        section_velocity: i64,
        path: &str,
    ) -> Result<()> {
        let def = resolve::drums_definition(self.doc, value, path)?;
        let base_path = value
            .as_str()
            .map_or_else(|| path.to_owned(), |name| format!("drums.{name}"));
        let base_velocity = match def.get("velocity") {
            None => section_velocity,
            Some(v) => {
                Self::relative_velocity(v, section_velocity, &format!("{base_path}.velocity"))?
            }
        };
        let overrides = def.get("overrides").cloned();
        let mut cursor = s.start.clone();
        for (i, length) in s.bars.iter().enumerate() {
            let mut instruments = BTreeMap::new();
            for (id, pattern) in object(&def, path)? {
                if !resolve::DRUM_RESERVED_KEYS.contains(&id.as_str()) {
                    instruments.insert(id.clone(), pattern.clone());
                }
            }
            let mut overridden = BTreeSet::new();
            if let Some(overrides) = &overrides {
                for entry in array(overrides, path)? {
                    if condition(&entry["when"], i + 1, s.bars.len(), path)? {
                        for (id, pattern) in object(entry, path)? {
                            if id == "when" {
                                continue;
                            }
                            if !overridden.insert(id.clone()) {
                                return Err(Error::new(
                                    path,
                                    "multiple overrides target the same instrument and bar",
                                ));
                            }
                            instruments.insert(id.clone(), pattern.clone());
                        }
                    }
                }
            }
            for (id, pattern) in instruments {
                self.instrument(&id)?;
                let p = format!("{base_path}.{id}");
                let text = phrase_bar(&pattern, i, s.bars.len(), &p)?.to_owned();
                for (at, unit, token) in self
                    .grid(s, &text, length, true, &id)
                    .map_err(|e| e.at(&p))?
                {
                    let velocity = match token.as_str() {
                        "." => continue,
                        "g" => base_velocity - 55,
                        "o" => base_velocity - 30,
                        "x" => base_velocity,
                        "X" => base_velocity + 20,
                        _ => {
                            return Err(Error::new(&p, "drum cells must be ., g, o, x, or X"));
                        }
                    };
                    self.trigger(
                        &id,
                        &cursor + at,
                        &unit * &self.gate(&id, &p)?,
                        velocity,
                        &p,
                    )?;
                }
            }
            cursor += length;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn event(&mut self, s: &Section, v: &Value, section_velocity: i64, path: &str) -> Result<()> {
        let kind = text_field(v, "kind", path)?;
        let allow_end = matches!(
            kind,
            "sustain" | "pitch_bend" | "mod_wheel" | "aftertouch" | "parameter_change"
        );
        let offset = Self::position(s, required(v, "at", path)?, path, allow_end)?;
        let at = &s.start + &offset;
        let duration = Self::duration(v, path)?;

        if kind == "phrase" {
            let id = text_field(v, "instrument", path)?.to_owned();
            self.instrument(&id)?;
            let material =
                resolve::phrase(&self.doc["phrases"], text_field(v, "phrase", path)?, path)?;
            let settings = self.pitch_settings(&id, v, material.chord_bass, path)?;
            let velocity = optional_int(v, "velocity", section_velocity, path)?;
            let transpose = signed_int(v, "transpose", 0, path)?;
            return self.phrase_notes(
                s,
                &id,
                &settings,
                &material,
                v,
                &offset,
                velocity,
                transpose,
                path,
                false,
                &q(0, 1),
            );
        }
        if kind == "hit" {
            let velocity = optional_int(v, "velocity", section_velocity, path)?;
            let ids = match required(v, "instrument", path)? {
                Value::String(id) => vec![id.clone()],
                Value::Array(list) => list
                    .iter()
                    .map(|item| string(item, path).map(str::to_owned))
                    .collect::<Result<Vec<_>>>()?,
                _ => {
                    return Err(Error::new(
                        path,
                        "hit instrument must be a string or string array",
                    ));
                }
            };
            for id in ids {
                self.trigger(&id, at.clone(), duration.clone(), velocity, path)?;
            }
            return Ok(());
        }
        let id = text_field(v, "instrument", path)?;
        let control = |key: &str| -> Result<f32> {
            let n = number(required(v, key, path)?, path)?;
            if !(if kind == "pitch_bend" { -1.0 } else { 0.0 }..=1.0).contains(&n) {
                return Err(Error::new(
                    path,
                    "control value is outside its allowed range",
                ));
            }
            #[allow(clippy::cast_possible_truncation)]
            let value = n as f32;
            Ok(value)
        };
        let native = |key: &str| -> Result<f32> {
            let n = number(required(v, key, path)?, path)?;
            #[allow(clippy::cast_possible_truncation)]
            let n = n as f32;
            if !n.is_finite() {
                return Err(Error::new(path, "parameter value must be finite"));
            }
            Ok(n)
        };
        if kind == "automation" && v.get("control").is_some() {
            let control = ControlTarget::parse(text_field(v, "control", path)?)
                .ok_or_else(|| Error::new(path, "unknown automation control"))?;
            let min = if control == ControlTarget::PitchBend {
                -1.0
            } else {
                0.0
            };
            let from = native("from_value")?;
            let to = native("to_value")?;
            if !(min..=1.0).contains(&number(required(v, "from_value", path)?, path)?)
                || !(min..=1.0).contains(&number(required(v, "to_value", path)?, path)?)
            {
                return Err(Error::new(
                    path,
                    "automation control values outside allowed range",
                ));
            }
            let end = &at + &duration;
            if end > &s.start + &s.length {
                return Err(Error::new(path, "automation exceeds section"));
            }
            return self.push_event(id, at, duration, EventKind::Ramp(control, from, to), path);
        }
        let event_kind_value = match kind {
            "sustain" => MusicalEvent::SustainPedal {
                tick: 0,
                down: required(v, "down", path)?
                    .as_bool()
                    .ok_or_else(|| Error::new(path, "down must be boolean"))?,
            },
            "pitch_bend" => MusicalEvent::PitchBend {
                tick: 0,
                value: control("value")?,
            },
            "mod_wheel" => MusicalEvent::ModWheel {
                tick: 0,
                value: control("value")?,
            },
            "aftertouch" => MusicalEvent::Aftertouch {
                tick: 0,
                value: control("value")?,
            },
            "parameter_change" => MusicalEvent::ParameterChange {
                tick: 0,
                parameter: text_field(v, "parameter", path)?.into(),
                native_value: native("native_value")?,
            },
            "automation" => MusicalEvent::ParameterRamp {
                tick: 0,
                duration_ticks: 0,
                parameter: text_field(v, "parameter", path)?.into(),
                from_value: native("from_value")?,
                to_value: native("to_value")?,
            },
            _ => return Err(Error::new(path, "unknown event kind")),
        };
        let event_duration = if kind == "automation" {
            duration
        } else {
            q(0, 1)
        };
        self.push_control(id, at, event_duration, event_kind_value, path)
    }

    fn apply_dynamics(&mut self) -> Result<()> {
        for (id, start, end, from, to, path) in &self.dynamics {
            for (other, a, b, _, _, other_path) in &self.dynamics {
                if path != other_path && id == other && start < b && a < end {
                    return Err(Error::new(path, "overlapping dynamics for instrument"));
                }
            }
            for event in &mut self.events {
                if event.id == *id
                    && event.at >= *start
                    && event.at < *end
                    && matches!(event.kind, EventKind::Ready(MusicalEvent::Note { .. }))
                {
                    let delta = q(*from, 1) + (&event.at - start) / (end - start) * q(to - from, 1);
                    event.velocity += delta.round().to_i64().expect("bounded dynamics");
                }
            }
        }
        let mut warnings = Vec::new();
        for event in &mut self.events {
            if matches!(event.kind, EventKind::Ready(MusicalEvent::Note { .. }))
                && !(1..=127).contains(&event.velocity)
            {
                let clamped = event.velocity.clamp(1, 127);
                warnings.push(super::ScoreWarning {
                    path: event.source.clone(),
                    message: format!("velocity {} clamped to {clamped}", event.velocity),
                });
                event.velocity = clamped;
            }
        }
        self.warnings.extend(warnings);
        Ok(())
    }

    fn offset_timing(&mut self, end: &Quarter) -> Result<()> {
        for event in &mut self.events {
            let path = format!("instruments.{}.timing_offset_steps", event.id);
            let Some(offset) = self.doc["instruments"][&event.id].get("timing_offset_steps") else {
                continue;
            };
            event.at += rational(offset, &path)? / q(4, 1);
            if event.at < q(0, 1) || event.at >= *end {
                return Err(Error::new(
                    &event.source,
                    "timing offset places event outside score",
                ));
            }
            if matches!(event.kind, EventKind::Ready(MusicalEvent::Note { .. })) {
                event.duration = event.duration.clone().min(end - &event.at);
            }
        }
        Ok(())
    }

    fn transform(&mut self, s: &Section, v: &Value, path: &str) -> Result<()> {
        let kind = text_field(v, "kind", path)?;
        let section_end = &s.start + &s.length;
        if kind == "dynamics" {
            let id = text_field(v, "instrument", path)?.to_owned();
            let begin = &s.start + Self::position(s, required(v, "at", path)?, path, false)?;
            let end = &begin + Self::duration(v, path)?;
            if end > section_end {
                return Err(Error::new(path, "dynamics exceeds section"));
            }
            self.dynamics.push((
                id,
                begin,
                end,
                integer(required(v, "from", path)?, path)?,
                integer(required(v, "to", path)?, path)?,
                path.into(),
            ));
            return Ok(());
        }
        let begin = &s.start + Self::position(s, required(v, "at", path)?, path, false)?;
        let end = &begin + Self::duration(v, path)?;
        if end > section_end {
            return Err(Error::new(path, "silence exceeds section"));
        }
        let except = if let Some(v) = v.get("except_instruments") {
            array(v, path)?
                .iter()
                .map(|v| string(v, path).map(str::to_owned))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        for id in &except {
            self.instrument(id)?;
        }
        self.events.retain_mut(|e| {
            if !matches!(e.kind, EventKind::Ready(MusicalEvent::Note { .. }))
                || &e.at + &e.duration <= s.start
                || e.at >= section_end
            {
                return true;
            }
            if !except.contains(&e.id) {
                if e.at >= begin && e.at < end {
                    return false;
                }
                if e.at < begin && &e.at + &e.duration > begin {
                    e.duration = &begin - &e.at;
                }
            }
            true
        });
        Ok(())
    }
}

fn slice_range(v: &Value, path: &str, length: &Quarter) -> Result<(Quarter, Quarter)> {
    let mut start = q(0, 1);
    let mut end = length.clone();
    if let Some(slice) = v.get("slice_steps") {
        start = q(optional_int(slice, "start", 1, path)? - 1, 4);
        end = &start + q(optional_int(slice, "count", 0, path)?, 4);
        if start < q(0, 1) || end <= start || end > *length {
            return Err(Error::new(path, "invalid slice_steps range"));
        }
    }
    Ok((start, end))
}

fn contextualize_phrase_error(
    mut error: Error,
    section: &Section,
    offset: &Quarter,
    slice_start: &Quarter,
) -> Error {
    if let Some(position) = error.take_score_position() {
        let position = offset + position - slice_start;
        let (bar, step) = section_bar_step(section, &position);
        error = error.with_score_context(&section.name, section.occurrence, bar, step);
    }
    error
}

fn section_bar_step(section: &Section, position: &Quarter) -> (usize, String) {
    let mut start = q(0, 1);
    for (index, length) in section.bars.iter().enumerate() {
        let end = &start + length;
        if position < &end || index + 1 == section.bars.len() {
            let mut elapsed = position - &start;
            if elapsed < q(0, 1) {
                elapsed = q(0, 1);
            } else if elapsed > *length {
                elapsed = length.clone();
            }
            return (index + 1, (elapsed * q(4, 1) + q(1, 1)).to_string());
        }
        start = end;
    }
    (1, "1".to_owned())
}

fn time_cells(
    cells: Vec<syntax::GridCell>,
    swing: Option<&super::time::Swing>,
    length: &Quarter,
) -> Vec<(Quarter, Quarter, String)> {
    time_cells_with_offsets(cells, swing, length)
        .into_iter()
        .map(|(at, duration, token, _)| (at, duration, token))
        .collect()
}

fn time_cells_with_offsets(
    cells: Vec<syntax::GridCell>,
    swing: Option<&super::time::Swing>,
    length: &Quarter,
) -> Vec<(Quarter, Quarter, String, usize)> {
    cells
        .into_iter()
        .map(|cell| {
            let start = cell.at;
            let end = &start + &cell.duration;
            let (at, end) = if let Some(swing) = swing {
                if let Some((group, duration)) = &cell.tuplet {
                    let a = swing.warp(group, length);
                    let b = swing.warp(&(group + duration), length);
                    let map = |t: &Quarter| &a + (t - group) / duration * (&b - &a);
                    (map(&start), map(&end))
                } else {
                    (swing.warp(&start, length), swing.warp(&end, length))
                }
            } else {
                (start, end)
            };
            (at.clone(), end - at, cell.token, cell.token_offset)
        })
        .collect()
}

fn bar_range(v: &Value, length: usize, path: &str) -> Result<(usize, usize)> {
    let range = array(v, path)?;
    if range.len() != 2 {
        return Err(Error::new(path, "expected [start,end] bar range"));
    }
    let a = bar_number(&range[0], length, path)?;
    let b = bar_number(&range[1], length, path)?;
    if a > b {
        return Err(Error::new(path, "bar range is reversed"));
    }
    Ok((a, b))
}

fn bar_number(v: &Value, length: usize, path: &str) -> Result<usize> {
    if v == "last" {
        return Ok(length);
    }
    let n =
        usize::try_from(integer(v, path)?).map_err(|_| Error::new(path, "bar must be positive"))?;
    if n == 0 || n > length {
        return Err(Error::new(path, "bar is outside section"));
    }
    Ok(n)
}
/// Returns bar `bar` (0-based) of a bar pattern: one bar string that every
/// bar repeats, or a list of N bar strings that repeats as an N-bar phrase.
fn phrase_bar<'a>(value: &'a Value, bar: usize, bars: usize, path: &str) -> Result<&'a str> {
    let Some(list) = value.as_array() else {
        return string(value, path);
    };
    if list.is_empty() || !bars.is_multiple_of(list.len()) {
        return Err(Error::new(
            path,
            "section bars must be a multiple of the phrase length",
        ));
    }
    string(&list[bar % list.len()], path)
}

fn condition(v: &Value, bar: usize, length: usize, path: &str) -> Result<bool> {
    let map = object(v, path)?;
    if map.len() != 1 {
        return Err(Error::new(
            path,
            "override requires exactly one bar condition",
        ));
    }
    if let Some(odd) = v.get("odd") {
        if odd != &Value::Bool(true) {
            return Err(Error::new(path, "odd must be true"));
        }
        return Ok(bar % 2 == 1);
    }
    if let Some(even) = v.get("even") {
        if even != &Value::Bool(true) {
            return Err(Error::new(path, "even must be true"));
        }
        return Ok(bar.is_multiple_of(2));
    }
    if let Some(every) = v.get("every") {
        let n = integer(every, path)?;
        if n <= 0 {
            return Err(Error::new(path, "every must be positive"));
        }
        let every =
            usize::try_from(n).map_err(|_| Error::new(path, "bar condition is too large"))?;
        return Ok(bar.is_multiple_of(every));
    }
    let bars = array(required(v, "bars", path)?, path)?;
    if bars.is_empty() {
        return Err(Error::new(path, "bars must not be empty"));
    }
    let selected = bars
        .iter()
        .map(|v| bar_number(v, length, path))
        .collect::<Result<Vec<_>>>()?;
    Ok(selected.contains(&bar))
}

fn overlaps(a_start: &Quarter, a_end: &Quarter, b_start: &Quarter, b_end: &Quarter) -> bool {
    a_start == b_start || (a_start < b_end && b_start < a_end)
}

fn quarter_ramp_value(start: &Quarter, end: &Quarter, at: &Quarter, from: f32, to: f32) -> f32 {
    if at == start {
        return from;
    }
    if at == end {
        return to;
    }
    let ratio = ((at - start) / (end - start))
        .to_f64()
        .expect("ramp interpolation ratio is between zero and one");
    super::ramp_value(from, to, ratio)
}

fn signed_int(v: &Value, key: &str, default: i64, path: &str) -> Result<i32> {
    let value = optional_int(v, key, default, path)?;
    i32::try_from(value).map_err(|_| {
        Error::new(
            format!("{path}.{key}"),
            "integer is outside the signed 32-bit range",
        )
    })
}

/// Counts the points of a ramp without expanding it.
fn ramp_point_count(duration: &Quarter) -> usize {
    (duration * q(64, 1))
        .ceil()
        .to_usize()
        .map_or(usize::MAX, |steps| steps.saturating_add(1))
}

struct Point<'a> {
    event: &'a Event,
    at: Quarter,
    duration: Quarter,
    kind: MusicalEvent,
    ramp_end: bool,
}

fn event_points(event: &Event) -> Vec<Point<'_>> {
    let (target, from, to) = match &event.kind {
        EventKind::Ready(kind) => {
            return vec![Point {
                event,
                at: event.at.clone(),
                duration: event.duration.clone(),
                kind: kind.clone(),
                ramp_end: false,
            }];
        }
        EventKind::Ramp(target, from, to) => (target, *from, *to),
    };
    let end = &event.at + &event.duration;
    let mut points = Vec::new();
    let mut at = event.at.clone();
    loop {
        let ramp_end = at == end;
        points.push(Point {
            event,
            at: at.clone(),
            duration: q(0, 1),
            kind: target.event(quarter_ramp_value(&event.at, &end, &at, from, to)),
            ramp_end,
        });
        if ramp_end {
            return points;
        }
        at = (at + q(1, 64)).min(end.clone());
    }
}

fn declared_lanes(
    events: &[Event],
    timeline: &PerformanceEvents,
    doc: &Value,
) -> Result<Vec<ScoreLane>> {
    let mut lanes: Vec<ScoreLane> = Vec::new();
    for event in events {
        if lanes.iter().any(|lane| lane.id == event.id) {
            continue;
        }
        let gain_db = match doc["instruments"].get(&event.id) {
            Some(instrument) => optional_number(
                instrument,
                "gain_db",
                0.0,
                &format!("instruments.{}", event.id),
            )?,
            None => 0.0,
        };
        lanes.push(ScoreLane {
            id: event.id.clone(),
            gain_db,
            pattern: timeline.clone(),
            sources: Vec::new(),
        });
    }
    Ok(lanes)
}

fn compile_lanes(
    events: &[Event],
    timeline: &PerformanceEvents,
    end: &Quarter,
    doc: &Value,
) -> Result<Vec<ScoreLane>> {
    let mut lanes = declared_lanes(events, timeline, doc)?;
    let mut points = Vec::new();
    for event in events {
        if event.at < q(0, 1)
            || &event.at + &event.duration > *end
            || (event.at == *end && event.duration > q(0, 1))
        {
            return Err(Error::new(
                &event.source,
                "event must fit within the score timeline",
            ));
        }
        let count = match &event.kind {
            EventKind::Ready(_) => 1,
            EventKind::Ramp(..) => ramp_point_count(&event.duration),
        };
        if points.len().saturating_add(count) > 1_000_000 {
            return Err(Error::new(
                &event.source,
                "expanded score exceeds one million events",
            ));
        }
        points.extend(event_points(event));
    }
    points.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| b.ramp_end.cmp(&a.ramp_end)));
    for Point {
        event,
        at,
        duration,
        mut kind,
        ..
    } in points
    {
        if let MusicalEvent::Note { velocity, .. } = &mut kind {
            *velocity = u8::try_from(event.velocity)
                .ok()
                .filter(|v| *v > 0 && *v <= 127)
                .ok_or_else(|| {
                    let error = Error::new(&event.source, "final velocity must be 1..127");
                    if let Some(offset) = event.token_offset {
                        error.with_token_location(
                            &event.source,
                            offset,
                            event.spelling.as_deref().unwrap_or(""),
                        )
                    } else {
                        error
                    }
                })?;
        }
        let start_tick = tick(&at, timeline.ticks_per_beat)?;
        match &mut kind {
            MusicalEvent::Note {
                tick: event_tick,
                duration_ticks,
                ..
            }
            | MusicalEvent::ParameterRamp {
                tick: event_tick,
                duration_ticks,
                ..
            } => {
                *event_tick = start_tick;
                *duration_ticks = tick(&duration, timeline.ticks_per_beat)?;
            }
            MusicalEvent::SustainPedal { tick, .. }
            | MusicalEvent::PitchBend { tick, .. }
            | MusicalEvent::ModWheel { tick, .. }
            | MusicalEvent::Aftertouch { tick, .. }
            | MusicalEvent::ParameterChange { tick, .. } => *tick = start_tick,
        }
        let lane = lanes
            .iter_mut()
            .find(|lane| lane.id == event.id)
            .expect("every event has a declared lane");
        lane.pattern.events.push(kind);
        lane.sources.push(super::EventSource {
            path: event.source.clone(),
            spelling: event.spelling.clone(),
            token_offset: event.token_offset,
            source_bar: event.source_bar,
            tick: start_tick,
            position_quarters: at.to_string(),
            duration_quarters: duration.to_string(),
            line: 0,
            column: 0,
            section: String::new(),
            bar: 0,
            step: String::new(),
            occurrence: 0,
        });
    }
    Ok(lanes)
}

type FormTimeline = (
    Vec<Section>,
    Quarter,
    Vec<(Quarter, f64)>,
    Vec<(Quarter, (u8, u8))>,
);

#[allow(clippy::too_many_lines)]
fn resolve_form(doc: &Value, mut bpm: f64, mut meter: (u8, u8)) -> Result<FormTimeline> {
    let mut sections = Vec::new();
    let mut occurrences = BTreeMap::<String, usize>::new();
    let mut start = q(0, 1);
    let mut tempos = vec![(q(0, 1), bpm)];
    let mut meters = vec![(q(0, 1), meter)];
    let form = array(&doc["form"], "form")?;
    if form.is_empty() {
        return Err(Error::new("form", "form must not be empty"));
    }
    for (i, entry) in form.iter().enumerate() {
        let path = format!("form[{i}]");
        let name = text_field(entry, "section", &path)?;
        let value = resolve::inherit(
            &doc["sections"],
            name,
            false,
            &format!("sections.{name}"),
            doc.get("drums"),
        )?;
        let count = integer(required(entry, "bars", &path)?, &format!("{path}.bars"))?;
        if !(1..=100_000).contains(&count) {
            return Err(Error::new(&path, "bars must be 1..100000"));
        }
        if let Some(v) = entry.get("bpm") {
            bpm = number(v, &format!("{path}.bpm"))?;
            if bpm <= 0.0 {
                return Err(Error::new(&path, "expected positive BPM"));
            }
            if i == 0 {
                tempos[0].1 = bpm;
            } else {
                tempos.push((start.clone(), bpm));
            }
        }
        if let Some(v) = entry.get("meter") {
            meter = syntax::meter(string(v, &path)?).map_err(|e| e.at(&path))?;
            if i == 0 {
                meters[0].1 = meter;
            } else {
                meters.push((start.clone(), meter));
            }
        }
        let bar_length = q(i64::from(meter.0) * 4, i64::from(meter.1));
        let mut bars = vec![bar_length.clone(); usize::try_from(count).expect("positive count")];
        if let Some(last) = entry.get("last_bar_quarters") {
            let length = rational(last, &format!("{path}.last_bar_quarters"))?;
            if length <= q(0, 1) || length >= bar_length {
                return Err(Error::new(
                    &path,
                    "last_bar_quarters must be positive and shorter than a complete bar",
                ));
            }
            *bars.last_mut().expect("bars") = length;
        }
        let length: Quarter = bars.iter().cloned().sum();
        let tonic_name = text_field(entry, "tonic", &path)?.to_owned();
        let tonic = syntax::tonic(&tonic_name).map_err(|e| e.at(&format!("{path}.tonic")))?;
        let scale = entry
            .get("scale")
            .map(|_| text_field(entry, "scale", &path))
            .transpose()?
            .map(str::to_owned);
        if let Some(scale) = &scale {
            let known = [
                "ionian",
                "dorian",
                "phrygian",
                "lydian",
                "mixolydian",
                "aeolian",
                "locrian",
                "harmonic_minor",
                "melodic_minor",
                "major_pentatonic",
                "minor_pentatonic",
                "whole_tone",
            ];
            if !known.contains(&scale.as_str()) {
                return Err(Error::new(
                    format!("{path}.scale"),
                    "unknown built-in scale",
                ));
            }
        }
        let occurrence = occurrences.entry(name.to_owned()).or_default();
        *occurrence += 1;
        sections.push(Section {
            swing: entry
                .get("swing")
                .or_else(|| doc["meta"].get("swing"))
                .map(|value| super::time::Swing::parse(value, &format!("{path}.swing")))
                .transpose()?,
            name: name.into(),
            occurrence: *occurrence,
            value,
            start: start.clone(),
            length: length.clone(),
            bars,
            meter,
            tonic,
            scale,
            tonic_name,
        });
        start += length;
    }
    Ok((sections, start, tempos, meters))
}

fn compile_timeline(
    meta: &Value,
    builder: &Builder<'_>,
    sections: &[Section],
    start: &Quarter,
    tempos: &[(Quarter, f64)],
    meters: &[(Quarter, (u8, u8))],
) -> Result<PerformanceEvents> {
    let mut denominators = vec![start];
    let control_step = q(1, 64);
    for event in &builder.events {
        denominators.extend([&event.at, &event.duration]);
        if matches!(event.kind, EventKind::Ramp(..)) {
            denominators.push(&control_step);
        }
    }
    for (t, _) in tempos {
        denominators.push(t);
    }
    for (t, _) in meters {
        denominators.push(t);
    }
    for section in sections {
        denominators.extend([&section.start, &section.length]);
        denominators.extend(section.bars.iter());
    }
    for (t, _, _, _) in &builder.harmony {
        denominators.push(t);
    }
    let resolution = ppq(denominators)?;
    let length_ticks = tick(start, resolution)?;
    let tempo_changes: Vec<_> = tempos
        .iter()
        .map(|(at, bpm)| {
            Ok(TempoChange {
                tick: tick(at, resolution)?,
                bpm: *bpm,
            })
        })
        .collect::<Result<_>>()?;
    let time_signature_changes: Vec<_> = meters
        .iter()
        .map(|(at, (n, d))| {
            Ok(MeterChange {
                tick: tick(at, resolution)?,
                numerator: *n,
                denominator: *d,
            })
        })
        .collect::<Result<_>>()?;
    Ok(PerformanceEvents {
        name: Some(text_field(meta, "title", "meta")?.into()),
        ticks_per_beat: resolution,
        length_ticks,
        tempo_changes,
        time_signature_changes,
        events: Vec::new(),
    })
}

fn inspect_sections(
    sections: &[Section],
    harmony: &[(Quarter, Option<syntax::Chord>, i32, Quarter)],
    timeline: &PerformanceEvents,
) -> Result<Vec<Occurrence>> {
    let resolution = timeline.ticks_per_beat;
    sections
        .iter()
        .map(|s| {
            let start_tick = tick(&s.start, resolution)?;
            let mut bar_start_ticks = Vec::with_capacity(s.bars.len());
            let mut bar_end_ticks = Vec::with_capacity(s.bars.len());
            let mut cursor = s.start.clone();
            for length in &s.bars {
                bar_start_ticks.push(tick(&cursor, resolution)?);
                cursor += length;
                bar_end_ticks.push(tick(&cursor, resolution)?);
            }
            Ok(Occurrence {
                section: s.name.clone(),
                bars: s.bars.len(),
                tonic: s.tonic_name.clone(),
                scale: s.scale.clone(),
                start_tick,
                end_tick: tick(&(&s.start + &s.length), resolution)?,
                bpm: timeline
                    .tempo_changes
                    .iter()
                    .rev()
                    .find(|t| t.tick <= start_tick)
                    .expect("initial tempo")
                    .bpm,
                meter: format!("{}/{}", s.meter.0, s.meter.1),
                chords: harmony
                    .iter()
                    .filter(|(_, _, _, at)| at >= &s.start && at < &(&s.start + &s.length))
                    .map(|(at, chord, _, _)| {
                        Ok(super::ChordChange {
                            tick: tick(at, resolution)?,
                            chord: chord
                                .as_ref()
                                .map_or_else(|| "NC".into(), |c| c.spelling.clone()),
                        })
                    })
                    .collect::<Result<_>>()?,
                bar_start_ticks,
                bar_end_ticks,
            })
        })
        .collect::<Result<_>>()
}

fn transposed(note: i32, semitones: i32, path: &str) -> Result<i32> {
    note.checked_add(semitones)
        .ok_or_else(|| Error::new(path, "transposed note is outside the MIDI range"))
}

fn articulation_velocity(
    accent: bool,
    staccato: bool,
    tenuto: bool,
    settings: &Value,
    path: &str,
) -> Result<i64> {
    let mut sum = 0;
    for (active, name, default) in [
        (accent, "accent", 16),
        (staccato, "staccato", 0),
        (tenuto, "tenuto", 0),
    ] {
        if active {
            sum += optional_int(&settings[name], "velocity", default, path)?;
        }
    }
    Ok(sum)
}

fn warp_section(at: &Quarter, s: &Section, swing: Option<&super::time::Swing>) -> Quarter {
    let Some(swing) = swing else {
        return at.clone();
    };
    let regular = q(i64::from(s.meter.0) * 4, i64::from(s.meter.1));
    let mut begin = q(0, 1);
    if at < &begin {
        let bar = (at / &regular).floor() * &regular;
        return &bar + swing.warp(&(at - &bar), &regular);
    }
    for length in &s.bars {
        if at < &(&begin + length) {
            return &begin + swing.warp(&(at - &begin), length);
        }
        begin += length;
    }
    let bar = &begin + ((at - &begin) / &regular).floor() * &regular;
    &bar + swing.warp(&(at - &bar), &regular)
}

fn position_offset(at: &Value, path: &str) -> Result<Quarter> {
    if let Some(v) = at.get("offset_quarters") {
        rational(v, path)
    } else {
        Ok(q(optional_int(at, "step", 1, path)? - 1, 4))
    }
}

fn musical_position(
    sections: &[Section],
    at: &Value,
    path: &str,
    allow_end: bool,
) -> Result<Quarter> {
    let offset = position_offset(at, path)?;
    if let Some(section_value) = at.get("section") {
        let name = string(section_value, path)?;
        let occurrence = optional_int(at, "occurrence", 1, path)?;
        if occurrence < 1 {
            return Err(Error::new(path, "occurrence must be positive"));
        }
        let section = sections
            .iter()
            .filter(|s| s.name == name)
            .nth(usize::try_from(occurrence).expect("positive occurrence") - 1)
            .ok_or_else(|| Error::new(path, format!("undefined section occurrence {name}")))?;
        let bar = bar_number(required(at, "bar", path)?, section.bars.len(), path)?;
        let bar_length = &section.bars[bar - 1];
        if offset < q(0, 1)
            || offset > *bar_length
            || (offset == *bar_length && !(allow_end && bar == section.bars.len()))
        {
            return Err(Error::new(
                path,
                "step or offset must be within the selected bar",
            ));
        }
        return Ok(&section.start
            + section.bars[..bar - 1].iter().cloned().sum::<Quarter>()
            + offset);
    }
    let total: usize = sections.iter().map(|s| s.bars.len()).sum();
    let bar = bar_number(required(at, "bar", path)?, total, path)?;
    let mut remaining = bar;
    let mut base = q(0, 1);
    for section in sections {
        if remaining > section.bars.len() {
            remaining -= section.bars.len();
            base += &section.length;
            continue;
        }
        let bar_length = &section.bars[remaining - 1];
        if offset < q(0, 1)
            || offset > *bar_length
            || (offset == *bar_length && !(allow_end && bar == total))
        {
            return Err(Error::new(
                path,
                "step or offset must be within the selected bar",
            ));
        }
        return Ok(&base
            + section.bars[..remaining - 1]
                .iter()
                .cloned()
                .sum::<Quarter>()
            + offset);
    }
    Err(Error::new(path, "bar is outside the score"))
}

fn expand_tempos(
    doc: &Value,
    sections: &[Section],
    tempos: &mut Vec<(Quarter, f64)>,
    end: &Quarter,
) -> Result<()> {
    let mut ramps = Vec::new();
    if let Some(changes) = doc.get("time_changes") {
        for (index, value) in array(changes, "time_changes")?.iter().enumerate() {
            let path = format!("time_changes[{index}]");
            let at = musical_position(sections, required(value, "at", &path)?, &path, false)?;
            let bpm = number(required(value, "bpm", &path)?, &path)?;
            if at < q(0, 1)
                || at >= *end
                || bpm <= 0.0
                || tempos.iter().any(|(t, _)| t == &at)
                || ramps.iter().any(|(t, _, _, _)| t == &at)
            {
                return Err(Error::new(
                    path,
                    "tempo change must be unique, positive, and within the score",
                ));
            }
            if let Some(over) = value.get("over_quarters") {
                let over = rational(over, &path)?;
                if over <= q(0, 1) || !(&over * q(4, 1)).is_integer() || &at + &over > *end {
                    return Err(Error::new(
                        path,
                        "tempo ramp requires a positive multiple of 1/4 within score",
                    ));
                }
                ramps.push((at, over, bpm, path));
            } else {
                tempos.push((at, bpm));
            }
        }
    }
    ramps.sort_by(|a, b| a.0.cmp(&b.0));
    for (at, over, _, path) in &ramps {
        let finish = at + over;
        if tempos.iter().any(|(t, _)| t > at && t < &finish)
            || ramps.iter().any(|(t, _, _, _)| t > at && t < &finish)
        {
            return Err(Error::new(path, "tempo change overlaps tempo ramp"));
        }
    }
    for (at, over, bpm, path) in ramps {
        tempos.sort_by(|a, b| a.0.cmp(&b.0));
        let from = tempos
            .iter()
            .rev()
            .find(|(t, _)| t < &at)
            .expect("initial tempo")
            .1;
        let count = (&over * q(4, 1))
            .to_u32()
            .filter(|n| *n <= 1_000_000)
            .ok_or_else(|| Error::new(path, "too many tempo steps"))?;
        for k in 0..count {
            tempos.push((
                &at + q(i64::from(k), 4),
                from + (bpm - from) * (f64::from(k + 1) / f64::from(count)),
            ));
        }
    }
    tempos.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(())
}
