use super::{
    Error, Result, array, drums, fields, integer, number, object, required, string, text_field,
};
use serde_json::Value;

fn merge_parts(result: &mut Value, child: &Value, path: &str) -> Result<()> {
    if child.is_null() {
        result
            .as_object_mut()
            .expect("merged section mapping")
            .remove("parts");
        return Ok(());
    }
    let target = result
        .as_object_mut()
        .expect("merged section mapping")
        .entry("parts".to_owned())
        .or_insert_with(|| serde_json::json!({}));
    for (name, part) in object(child, path)? {
        if part.is_null() {
            target
                .as_object_mut()
                .expect("merged parts mapping")
                .remove(name);
        } else {
            target[name] = part.clone();
        }
    }
    Ok(())
}

/// Lists the section `name` and its `from` ancestors, the farthest first.
pub(super) fn lineage<'a>(sections: &'a Value, name: &'a str) -> Result<Vec<(&'a str, &'a Value)>> {
    let path = format!("sections.{name}");
    let mut chain: Vec<(&str, &Value)> = Vec::new();
    let mut next = Some(name);
    while let Some(name) = next {
        if chain.len() >= 128 || chain.iter().any(|(visited, _)| *visited == name) {
            return Err(Error::new(path, format!("cyclic reference to {name}")));
        }
        let section = sections
            .get(name)
            .ok_or_else(|| Error::new(&path, format!("undefined reference {name}")))?;
        chain.push((name, section));
        next = section
            .get("from")
            .map(|from| string(from, &path))
            .transpose()?;
    }
    chain.reverse();
    Ok(chain)
}

/// Merges the section `name` over its `from` ancestors, except for `drums`,
/// which [`drums::section`] resolves.
pub(super) fn inherit(sections: &Value, name: &str) -> Result<Value> {
    let path = format!("sections.{name}");
    let mut result = serde_json::json!({});
    for (_, section) in lineage(sections, name)? {
        for (key, child) in object(section, &path)? {
            match key.as_str() {
                "from" | "drums" => {}
                "parts" => merge_parts(&mut result, child, &path)?,
                _ if child.is_null() => {
                    result
                        .as_object_mut()
                        .expect("merged section mapping")
                        .remove(key);
                }
                _ => result[key] = child.clone(),
            }
        }
    }
    Ok(result)
}

/// Reads an inclusive 1-based `[start, end]` range over `length` entries.
pub(super) fn range(value: &Value, length: usize, path: &str) -> Result<std::ops::Range<usize>> {
    let [start, end] = array(value, path)?.as_slice() else {
        return Err(Error::new(path, "expected [start, end]"));
    };
    let start = usize::try_from(integer(start, path)?).unwrap_or(0);
    let end = usize::try_from(integer(end, path)?).unwrap_or(0);
    if start == 0 || end < start || end > length {
        return Err(Error::new(
            path,
            format!("range must be within 1..{length}"),
        ));
    }
    Ok(start - 1..end)
}

#[derive(Clone)]
pub(super) struct PhraseItem {
    pub(super) text: String,
    pub(super) path: String,
    pub(super) shift: super::time::Quarter,
    pub(super) source_item: usize,
    pub(super) replaced: Option<Box<PhraseItem>>,
}

pub(super) struct Phrase {
    pub(super) items: Vec<PhraseItem>,
    pub(super) chord_bass: bool,
    pub(super) pickup: super::time::Quarter,
}

pub(super) fn phrase(dict: &Value, name: &str, path: &str) -> Result<Phrase> {
    visit_phrase(dict, name, path, &mut Vec::new())
}

fn visit_phrase(dict: &Value, name: &str, path: &str, stack: &mut Vec<String>) -> Result<Phrase> {
    if stack.len() >= 128 || stack.iter().any(|s| s == name) {
        return Err(Error::new(path, format!("cyclic phrase reference {name}")));
    }
    let mut value = dict;
    for key in name.split('.') {
        value = value
            .get(key)
            .ok_or_else(|| Error::new(path, format!("undefined phrase {name}")))?;
    }
    let path = &format!("phrases.{name}");
    stack.push(name.into());
    if !value.is_array() {
        fields(
            value,
            &["items", "from", "replace", "relative_to", "pickup_steps"],
            path,
        )?;
        if value.get("items").is_some() == value.get("from").is_some() {
            return Err(Error::new(path, "expected exactly one of items or from"));
        }
        if value.get("replace").is_some() && value.get("from").is_none() {
            return Err(Error::new(path, "replace requires from"));
        }
    }
    let mut result = if let Some(from) = value.get("from") {
        visit_phrase(dict, string(from, path)?, path, stack)?
    } else {
        let list = if value.is_array() {
            value
        } else {
            required(value, "items", path)?
        };
        let items = phrase_items(dict, list, value.is_array(), path, stack)?;
        Phrase {
            items,
            chord_bass: false,
            pickup: super::q(0, 1),
        }
    };
    if let Some(relative) = value.get("relative_to") {
        result.chord_bass = match string(relative, path)? {
            "tonic" => false,
            "chord_bass" => true,
            _ => return Err(Error::new(path, "relative_to must be tonic or chord_bass")),
        };
    }
    if let Some(pickup) = value.get("pickup_steps") {
        result.pickup = super::time::rational(pickup, path)? / super::q(4, 1);
        if result.pickup <= super::q(0, 1) {
            return Err(Error::new(path, "pickup_steps must be positive"));
        }
    }
    if let Some(replace) = value.get("replace") {
        for (key, text) in object(replace, path)? {
            let origin = format!("{path}.replace.{key}");
            let index = key
                .parse::<usize>()
                .ok()
                .filter(|i| *i > 0 && *i <= result.items.len())
                .ok_or_else(|| Error::new(&origin, "replacement item is outside phrase"))?;
            let previous = result.items[index - 1].clone();
            result.items[index - 1] = PhraseItem {
                text: string(text, &origin)?.into(),
                path: origin,
                shift: previous.shift.clone(),
                source_item: index,
                replaced: Some(Box::new(previous)),
            };
        }
    }
    stack.pop();
    Ok(result)
}

/// Builds a phrase from an inline item list (a part's `phrase` array).
pub(super) fn inline_phrase(
    dict: &Value,
    items: &Value,
    bare: bool,
    chord_bass: bool,
    pickup: super::time::Quarter,
    path: &str,
) -> Result<Phrase> {
    Ok(Phrase {
        items: phrase_items(dict, items, bare, path, &mut Vec::new())?,
        chord_bass,
        pickup,
    })
}

fn phrase_items(
    dict: &Value,
    list: &Value,
    bare: bool,
    path: &str,
    stack: &mut Vec<String>,
) -> Result<Vec<PhraseItem>> {
    let mut items = Vec::new();
    for (index, item) in array(list, path)?.iter().enumerate() {
        let origin = if bare {
            format!("{path}[{index}]")
        } else {
            format!("{path}.items[{index}]")
        };
        if let Some(text) = item.as_str() {
            items.push(PhraseItem {
                text: text.into(),
                path: origin,
                shift: super::q(0, 1),
                source_item: index + 1,
                replaced: None,
            });
        } else {
            fields(item, &["use", "items", "shift_steps"], &origin)?;
            let source = visit_phrase(dict, text_field(item, "use", &origin)?, &origin, stack)?;
            let range = range(
                required(item, "items", &origin)?,
                source.items.len(),
                &origin,
            )?;
            let shift = item
                .get("shift_steps")
                .map_or(Ok(super::q(0, 1)), |v| super::time::rational(v, &origin))?
                / super::q(4, 1);
            for mut item in source.items[range].iter().cloned() {
                item.shift += &shift;
                items.push(item);
            }
        }
    }
    if items.is_empty() {
        return Err(Error::new(path, "phrase requires at least one item"));
    }
    Ok(items)
}

pub(super) fn validate_velocity_value(value: &Value, path: &str, relative: bool) -> Result<()> {
    if let Some(text) = value.as_str() {
        if !relative {
            return Err(Error::new(path, "expected velocity 1..127"));
        }
        let digits = text
            .strip_prefix(['+', '-'])
            .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
        if digits.is_none() {
            return Err(Error::new(path, "expected \"+N\" or \"-N\" velocity"));
        }
        return Ok(());
    }
    let velocity = integer(value, path)?;
    if relative && velocity < 0 {
        return Err(Error::new(
            path,
            format!("quote relative velocity as \"{velocity}\""),
        ));
    }
    if !(1..=127).contains(&velocity) {
        return Err(Error::new(path, "expected velocity 1..127"));
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
pub(super) fn validate_structure(
    doc: &Value,
    source_less_instruments: &std::collections::BTreeSet<String>,
) -> Result<()> {
    fields(
        doc,
        &[
            "meta",
            "form",
            "time_changes",
            "sections",
            "phrases",
            "drums",
            "instruments",
            "notes",
        ],
        "",
    )?;
    let meta = required(doc, "meta", "")?;
    fields(
        meta,
        &[
            "title",
            "bpm",
            "meter",
            "tuning",
            "reference_octave",
            "gate",
            "swing",
            "master",
            "fade_out_seconds",
        ],
        "meta",
    )?;
    if let Some(value) = meta.get("swing") {
        super::time::Swing::parse(value, "meta.swing")?;
    }
    if let Some(fade) = meta.get("fade_out_seconds")
        && number(fade, "meta.fade_out_seconds")? < 0.0
    {
        return Err(Error::new(
            "meta.fade_out_seconds",
            "fade must be nonnegative",
        ));
    }
    for key in ["title", "meter"] {
        text_field(meta, key, "meta")?;
    }
    if let Some(tuning) = meta.get("tuning")
        && string(tuning, "meta.tuning")? != "12edo"
    {
        return Err(Error::new("meta.tuning", "expected 12edo"));
    }
    if let Some(master) = meta.get("master") {
        fields(
            master,
            &["target_lufs", "max_true_peak_db", "target_lra_lu"],
            "meta.master",
        )?;
        for (key, min, max) in [
            ("target_lufs", -70.0, -5.0),
            ("max_true_peak_db", -9.0, 0.0),
        ] {
            let path = format!("meta.master.{key}");
            let value = number(required(master, key, "meta.master")?, &path)?;
            if !(min..=max).contains(&value) {
                return Err(Error::new(path, format!("expected {min}..{max}")));
            }
        }
        if let Some(lra) = master.get("target_lra_lu")
            && number(lra, "meta.master.target_lra_lu")? < 0.0
        {
            return Err(Error::new(
                "meta.master.target_lra_lu",
                "expected nonnegative LRA target",
            ));
        }
    }
    for (i, entry) in array(required(doc, "form", "")?, "form")?
        .iter()
        .enumerate()
    {
        fields(
            entry,
            &[
                "section",
                "bars",
                "tonic",
                "scale",
                "bpm",
                "meter",
                "last_bar_quarters",
                "swing",
            ],
            &format!("form[{i}]"),
        )?;
    }
    if let Some(changes) = doc.get("time_changes") {
        for (i, v) in array(changes, "time_changes")?.iter().enumerate() {
            let path = format!("time_changes[{i}]");
            fields(v, &["at", "bpm", "over_quarters"], &path)?;
            let at = required(v, "at", &path)?;
            let at_path = format!("{path}.at");
            fields(
                at,
                &["section", "occurrence", "bar", "step", "offset_quarters"],
                &at_path,
            )?;
            required(at, "bar", &at_path)?;
            if at.get("step").is_some() && at.get("offset_quarters").is_some() {
                return Err(Error::new(
                    &at_path,
                    "step and offset_quarters are mutually exclusive",
                ));
            }
            if let Some(section) = at.get("section") {
                string(section, &at_path)?;
            }
            if let Some(occurrence) = at.get("occurrence")
                && integer(occurrence, &at_path)? < 1
            {
                return Err(Error::new(&at_path, "occurrence must be positive"));
            }
        }
    }
    let sections = required(doc, "sections", "")?;
    let instruments = required(doc, "instruments", "")?;
    validate_sections(sections)?;
    validate_instruments(instruments, source_less_instruments)?;
    if let Some(notes) = doc.get("notes") {
        string(notes, "notes")?;
    }
    if let Some(phrases) = doc.get("phrases") {
        validate_phrases(phrases, phrases, "")?;
    }
    drums::validate(doc)?;
    for (name, _) in object(sections, "sections")? {
        let section = inherit(sections, name)?;
        validate_section_references(doc, &section, &format!("sections.{name}"))?;
        drums::section(doc, name)?;
    }
    Ok(())
}

fn validate_phrases(root: &Value, node: &Value, prefix: &str) -> Result<()> {
    for (name, value) in object(node, "phrases")? {
        let name = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        if value.is_array() || value.get("from").is_some() || value.get("items").is_some() {
            phrase(root, &name, &format!("phrases.{name}"))?;
        } else {
            validate_phrases(root, value, &name)?;
        }
    }
    Ok(())
}

fn position(v: &Value, path: &str) -> Result<()> {
    fields(v, &["bar", "step", "offset_quarters"], path)?;
    if v.get("step").is_some() && v.get("offset_quarters").is_some() {
        return Err(Error::new(
            path,
            "step and offset_quarters are mutually exclusive",
        ));
    }
    Ok(())
}

const EVENT_COMMON_KEYS: &[&str] = &[
    "kind",
    "at",
    "instrument",
    "phrase",
    "slice_steps",
    "take_notes",
    "velocity",
    "register",
    "octave",
    "tonic",
    "transpose",
    "duration_steps",
    "duration_quarters",
    "except_instruments",
    "from",
    "to",
    "down",
    "value",
    "parameter",
    "control",
    "native_value",
    "from_value",
    "to_value",
];

fn event(v: &Value, path: &str) -> Result<()> {
    fields(v, EVENT_COMMON_KEYS, path)?;
    text_field(v, "kind", path)?;
    if let Some(at) = v.get("at") {
        position(at, &format!("{path}.at"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
pub(super) fn event_kind(v: &Value, path: &str) -> Result<()> {
    event(v, path)?;
    let kind = text_field(v, "kind", path)?;
    let (specific, required_keys): (&[&str], &[&str]) = match kind {
        "hit" => (&["instrument", "velocity"], &["instrument"]),
        "phrase" => (
            &[
                "instrument",
                "phrase",
                "slice_steps",
                "take_notes",
                "velocity",
                "register",
                "octave",
                "tonic",
                "transpose",
            ],
            &["instrument", "phrase"],
        ),
        "silence" => (&["except_instruments"], &[]),
        "dynamics" => (&["instrument", "from", "to"], &["instrument", "from", "to"]),
        "sustain" => (&["instrument", "down"], &["instrument", "down"]),
        "pitch_bend" | "mod_wheel" | "aftertouch" => {
            (&["instrument", "value"], &["instrument", "value"])
        }
        "parameter_change" => (
            &["instrument", "parameter", "native_value"],
            &["instrument", "parameter", "native_value"],
        ),
        "automation" => (
            &[
                "instrument",
                "parameter",
                "control",
                "from_value",
                "to_value",
            ],
            &["instrument", "from_value", "to_value"],
        ),
        _ => return Err(Error::new(format!("{path}.kind"), "unknown event kind")),
    };
    let mut allowed = vec!["kind", "at"];
    allowed.extend_from_slice(specific);
    if matches!(kind, "hit" | "silence" | "dynamics" | "automation") {
        allowed.extend(["duration_steps", "duration_quarters"]);
    }
    fields(v, &allowed, path)?;
    required(v, "at", path)?;
    for key in required_keys {
        required(v, key, path)?;
    }
    if kind == "automation" && v.get("parameter").is_some() == v.get("control").is_some() {
        return Err(Error::new(
            path,
            "automation requires exactly one of parameter or control",
        ));
    }
    if let Some(control) = v.get("control")
        && !["mod_wheel", "aftertouch", "pitch_bend"].contains(&string(control, path)?)
    {
        return Err(Error::new(path, "unknown automation control"));
    }
    if kind == "dynamics" {
        for key in ["from", "to"] {
            if !(-126..=126).contains(&integer(required(v, key, path)?, path)?) {
                return Err(Error::new(path, "dynamics values must be -126..126"));
            }
        }
    }
    if kind == "hit"
        && let Some(instrument) = v.get("instrument")
    {
        match instrument {
            Value::String(_) => {}
            Value::Array(list) => {
                if list.is_empty() {
                    return Err(Error::new(path, "hit instrument array must not be empty"));
                }
                for item in list {
                    string(item, path)?;
                }
            }
            _ => return Err(Error::new(path, "expected a string or string array")),
        }
    }
    if kind == "phrase" {
        validate_pitch_settings(v, path)?;
        if let Some(slice) = v.get("slice_steps") {
            fields(slice, &["start", "count"], &format!("{path}.slice_steps"))?;
            integer(
                required(slice, "start", &format!("{path}.slice_steps"))?,
                path,
            )?;
            integer(
                required(slice, "count", &format!("{path}.slice_steps"))?,
                path,
            )?;
        }
        if let Some(take) = v.get("take_notes")
            && integer(take, path)? < 1
        {
            return Err(Error::new(path, "take_notes must be positive"));
        }
    }
    if matches!(kind, "hit" | "phrase")
        && let Some(velocity) = v.get("velocity")
    {
        validate_velocity_value(velocity, &format!("{path}.velocity"), false)?;
    }
    if matches!(kind, "silence" | "automation" | "dynamics")
        && v.get("duration_steps").is_none()
        && v.get("duration_quarters").is_none()
    {
        return Err(Error::new(
            path,
            "duration_steps or duration_quarters is required",
        ));
    }
    if v.get("duration_steps").is_some() && v.get("duration_quarters").is_some() {
        return Err(Error::new(
            path,
            "duration_steps and duration_quarters are mutually exclusive",
        ));
    }
    validate_event_values(v, kind, path)?;
    Ok(())
}

fn validate_event_values(v: &Value, kind: &str, path: &str) -> Result<()> {
    if let Some(down) = v.get("down")
        && !down.is_boolean()
    {
        return Err(Error::new(format!("{path}.down"), "expected a boolean"));
    }
    for key in ["native_value", "from_value", "to_value"] {
        if let Some(value) = v.get(key) {
            number(value, &format!("{path}.{key}"))?;
        }
    }
    if let Some(value) = v.get("value") {
        let value = number(value, &format!("{path}.value"))?;
        let min = if kind == "pitch_bend" { -1.0 } else { 0.0 };
        if !(min..=1.0).contains(&value) {
            return Err(Error::new(
                format!("{path}.value"),
                format!("expected {min}..1"),
            ));
        }
    }
    if kind == "automation"
        && let Some(control) = v.get("control").and_then(Value::as_str)
    {
        let min = if control == "pitch_bend" { -1.0 } else { 0.0 };
        for key in ["from_value", "to_value"] {
            let value = number(required(v, key, path)?, &format!("{path}.{key}"))?;
            if !(min..=1.0).contains(&value) {
                return Err(Error::new(
                    format!("{path}.{key}"),
                    format!("expected {min}..1"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_sections(sections: &Value) -> Result<()> {
    for (name, section) in object(sections, "sections")? {
        let path = format!("sections.{name}");
        if name.contains('#') {
            return Err(Error::new(path, "section name must not contain #"));
        }
        if section.is_null() {
            continue;
        }
        if let Some(velocity) = section.get("velocity")
            && !velocity.is_null()
            && !(1..=127).contains(&integer(velocity, &format!("{path}.velocity"))?)
        {
            return Err(Error::new(
                format!("{path}.velocity"),
                "expected velocity 1..127",
            ));
        }
        fields(
            section,
            &[
                "from", "chords", "parts", "drums", "events", "velocity", "notes",
            ],
            &path,
        )?;
        if let Some(notes) = section.get("notes")
            && !notes.is_null()
        {
            string(notes, &format!("{path}.notes"))?;
        }
        if let Some(chords) = section.get("chords")
            && !chords.is_null()
        {
            validate_pattern(chords, &format!("{path}.chords"))?;
        }
        if let Some(parts) = section.get("parts")
            && !parts.is_null()
        {
            for (part_name, part) in object(parts, &format!("{path}.parts"))? {
                if part.is_null() {
                    continue;
                }
                validate_part(part, &format!("{path}.parts.{part_name}"))?;
            }
        }
        if let Some(events) = section.get("events")
            && !events.is_null()
        {
            for (i, e) in array(events, &path)?.iter().enumerate() {
                if !super::is_extension_event(e) {
                    event(e, &format!("{path}.events[{i}]"))?;
                }
            }
        }
    }
    Ok(())
}

/// Checks that a pattern of bars is a string or a list of strings.
fn validate_pattern(value: &Value, path: &str) -> Result<()> {
    match value {
        Value::String(_) => Ok(()),
        Value::Array(items) if !items.is_empty() => {
            for (index, item) in items.iter().enumerate() {
                string(item, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        _ => Err(Error::new(path, "expected a string or a list of strings")),
    }
}

#[allow(clippy::too_many_lines)]
fn validate_part(value: &Value, path: &str) -> Result<()> {
    fields(
        value,
        &[
            "instrument",
            "phrase",
            "at_bar",
            "loop",
            "velocity",
            "pedal",
            "register",
            "octave",
            "relative_to",
            "pickup_steps",
            "slice_items",
            "tonic",
            "transpose",
        ],
        path,
    )?;
    let phrase_value = required(value, "phrase", path)?;
    let inline = phrase_value.is_array();
    if inline {
        if array(phrase_value, path)?.is_empty() {
            return Err(Error::new(path, "phrase must not be empty"));
        }
        if value.get("slice_items").is_some() {
            return Err(Error::new(
                format!("{path}.slice_items"),
                "slice_items requires a phrase reference",
            ));
        }
    } else {
        if string(phrase_value, path)?.is_empty() {
            return Err(Error::new(path, "phrase reference must not be empty"));
        }
        if value.get("relative_to").is_some() {
            return Err(Error::new(
                format!("{path}.relative_to"),
                "relative_to requires an inline phrase",
            ));
        }
        if value.get("pickup_steps").is_some() {
            return Err(Error::new(
                format!("{path}.pickup_steps"),
                "pickup_steps requires an inline phrase",
            ));
        }
    }
    if let Some(instrument) = value.get("instrument") {
        string(instrument, &format!("{path}.instrument"))?;
    }
    if let Some(at_bar) = value.get("at_bar") {
        match at_bar {
            Value::String(text) if text == "last" => {}
            _ => {
                if integer(at_bar, &format!("{path}.at_bar"))? < 1 {
                    return Err(Error::new(
                        format!("{path}.at_bar"),
                        "at_bar must be positive or last",
                    ));
                }
            }
        }
    }
    if let Some(loop_) = value.get("loop")
        && !loop_.is_boolean()
    {
        return Err(Error::new(format!("{path}.loop"), "loop must be boolean"));
    }
    if let Some(velocity) = value.get("velocity") {
        validate_velocity_value(velocity, &format!("{path}.velocity"), true)?;
    }
    if let Some(pedal) = value.get("pedal") {
        validate_pattern(pedal, &format!("{path}.pedal"))?;
    }
    if let Some(relative) = value.get("relative_to")
        && !["tonic", "chord_bass"].contains(&string(relative, path)?)
    {
        return Err(Error::new(
            format!("{path}.relative_to"),
            "relative_to must be tonic or chord_bass",
        ));
    }
    if let Some(pickup) = value.get("pickup_steps")
        && super::time::rational(pickup, path)? <= super::q(0, 1)
    {
        return Err(Error::new(
            format!("{path}.pickup_steps"),
            "pickup_steps must be positive",
        ));
    }
    if let Some(slice) = value.get("slice_items") {
        let range = array(slice, &format!("{path}.slice_items"))?;
        if range.len() != 2
            || range
                .iter()
                .any(|item| integer(item, path).is_err() || integer(item, path).unwrap_or(0) < 1)
        {
            return Err(Error::new(
                format!("{path}.slice_items"),
                "slice_items must be [start, end] positive integers",
            ));
        }
    }
    validate_pitch_settings(value, path)
}

fn validate_pitch_settings(value: &Value, path: &str) -> Result<()> {
    if let Some(register) = value.get("register")
        && !["standard", "bass"].contains(&string(register, path)?)
    {
        return Err(Error::new(
            format!("{path}.register"),
            "register must be standard or bass",
        ));
    }
    if let Some(octave) = value.get("octave")
        && !(-1..=9).contains(&integer(octave, &format!("{path}.octave"))?)
    {
        return Err(Error::new(format!("{path}.octave"), "octave must be -1..9"));
    }
    if let Some(transpose) = value.get("transpose") {
        integer(transpose, &format!("{path}.transpose"))?;
    }
    if let Some(tonic) = value.get("tonic") {
        super::syntax::tonic(string(tonic, path)?).map_err(|e| e.at(&format!("{path}.tonic")))?;
    }
    Ok(())
}

fn validate_articulations(v: &Value, path: &str) -> Result<()> {
    if let Some(articulations) = v.get("articulations") {
        fields(
            articulations,
            &["accent", "staccato", "tenuto"],
            &format!("{path}.articulations"),
        )?;
        for (name, settings) in object(articulations, path)? {
            let p = format!("{path}.articulations.{name}");
            fields(
                settings,
                if name == "accent" {
                    &["velocity"]
                } else {
                    &["gate", "velocity"]
                },
                &p,
            )?;
            if let Some(value) = settings.get("velocity")
                && !(-126..=126).contains(&integer(value, &p)?)
            {
                return Err(Error::new(&p, "articulation velocity must be -126..126"));
            }
            if let Some(value) = settings.get("gate") {
                let gate = super::time::rational(value, &p)?;
                if gate <= super::q(0, 1) || gate > super::q(1, 1) {
                    return Err(Error::new(
                        &p,
                        "gate must be greater than zero and at most one",
                    ));
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn validate_instruments(
    instruments: &Value,
    source_less_instruments: &std::collections::BTreeSet<String>,
) -> Result<()> {
    if object(instruments, "instruments")?.is_empty() {
        return Err(Error::new(
            "instruments",
            "at least one instrument is required",
        ));
    }
    for (name, v) in object(instruments, "instruments")? {
        let path = format!("instruments.{name}");
        if drums::RESERVED_KEYS.contains(&name.as_str()) {
            return Err(Error::new(
                &path,
                "drum reserved keys cannot be used as instrument ids",
            ));
        }
        fields(
            v,
            &[
                "preset",
                "definition",
                "external",
                "gain_db",
                "pan",
                "role",
                "sound",
                "register",
                "octave",
                "articulations",
                "swing",
                "timing_offset_steps",
                "gate",
                "trigger_note_midi",
                "bass_floor_midi",
                "bass_ceiling_midi",
                "audio_input",
            ],
            &path,
        )?;
        validate_pitch_settings(v, &path)?;
        if let Some(value) = v.get("sound") {
            string(value, &format!("{path}.sound"))?;
        }
        if let Some(value) = v.get("swing") {
            super::time::Swing::parse(value, &format!("{path}.swing"))?;
        }
        if let Some(value) = v.get("timing_offset_steps") {
            super::time::rational(value, &format!("{path}.timing_offset_steps"))?;
        }
        validate_articulations(v, &path)?;
        if let Some(value) = v.get("gate") {
            let gate = super::time::rational(value, &format!("{path}.gate"))?;
            if gate <= super::q(0, 1) || gate > super::q(1, 1) {
                return Err(Error::new(
                    format!("{path}.gate"),
                    "gate must be greater than zero and at most one",
                ));
            }
        }
        for key in ["preset", "definition", "role", "audio_input"] {
            if let Some(value) = v.get(key) {
                string(value, &format!("{path}.{key}"))?;
            }
        }
        if let Some(value) = v.get("gain_db") {
            let gain_path = format!("{path}.gain_db");
            let gain = number(value, &gain_path)?;
            super::validate_gain_db(gain, &gain_path)?;
        }
        if let Some(value) = v.get("pan") {
            let pan = number(value, &format!("{path}.pan"))?;
            if !(-1.0..=1.0).contains(&pan) {
                return Err(Error::new(format!("{path}.pan"), "expected pan -1..1"));
            }
        }
        for key in ["trigger_note_midi", "bass_floor_midi", "bass_ceiling_midi"] {
            if let Some(value) = v.get(key)
                && !(0..=127).contains(&integer(value, &format!("{path}.{key}"))?)
            {
                return Err(Error::new(
                    format!("{path}.{key}"),
                    "expected MIDI note 0..127",
                ));
            }
        }
        if super::optional_int(v, "bass_floor_midi", 28, &path)?
            > super::optional_int(v, "bass_ceiling_midi", 39, &path)?
        {
            return Err(Error::new(path, "bass floor must not exceed bass ceiling"));
        }
        let count = ["preset", "definition", "external"]
            .iter()
            .filter(|key| v.get(**key).is_some())
            .count();
        if count == 0 {
            if source_less_instruments.contains(name) {
                continue;
            }
            return Err(Error::new(
                &path,
                "expected exactly one of preset, definition, or external: true",
            ));
        }
        if count != 1 || v.get("external").is_some_and(|v| v != &Value::Bool(true)) {
            return Err(Error::new(
                &path,
                "expected exactly one of preset, definition, or external: true",
            ));
        }
    }
    Ok(())
}

fn validate_hit_instruments(doc: &Value, entry: &Value, path: &str) -> Result<()> {
    let targets: Vec<(String, String)> = match required(entry, "instrument", path)? {
        Value::String(id) => vec![(id.clone(), format!("{path}.instrument"))],
        Value::Array(ids) => ids
            .iter()
            .enumerate()
            .map(|(j, id)| {
                Ok((
                    string(id, path)?.to_owned(),
                    format!("{path}.instrument[{j}]"),
                ))
            })
            .collect::<Result<_>>()?,
        _ => Vec::new(),
    };
    for (id, target) in &targets {
        if !instrument_exists(doc, id) {
            return Err(Error::new(target, format!("undefined instrument {id}")));
        }
        require_trigger_note(doc, id, target)?;
    }
    Ok(())
}

pub(super) fn require_trigger_note(doc: &Value, id: &str, path: &str) -> Result<()> {
    let has_trigger = doc["instruments"][id].get("trigger_note_midi").is_some();
    if !has_trigger {
        return Err(Error::new(
            path,
            format!(
                "instrument `{id}` requires `instruments.{id}.trigger_note_midi` for drums or hit events"
            ),
        ));
    }
    Ok(())
}

pub(super) fn instrument_exists(doc: &Value, id: &str) -> bool {
    doc.get("instruments").and_then(|v| v.get(id)).is_some()
}

fn validate_section_references(doc: &Value, section: &Value, path: &str) -> Result<()> {
    if let Some(parts) = section.get("parts") {
        for (name, part) in object(parts, &format!("{path}.parts"))? {
            if part.is_null() {
                continue;
            }
            let p = format!("{path}.parts.{name}");
            let id = part
                .get("instrument")
                .map_or(Ok(name.as_str()), |v| string(v, &p))?;
            if !instrument_exists(doc, id) {
                return Err(Error::new(
                    format!("{p}.instrument"),
                    format!("undefined instrument {id}"),
                ));
            }
            match required(part, "phrase", &p)? {
                Value::String(reference) => {
                    phrase(&doc["phrases"], reference, &p)?;
                }
                Value::Array(_) => {
                    let phrase_path = format!("{p}.phrase");
                    inline_phrase(
                        &doc["phrases"],
                        required(part, "phrase", &p)?,
                        true,
                        false,
                        super::q(0, 1),
                        &phrase_path,
                    )?;
                }
                _ => {
                    return Err(Error::new(
                        format!("{p}.phrase"),
                        "phrase must be a reference name or an item list",
                    ));
                }
            }
        }
    }
    if let Some(list) = section.get("events") {
        for (i, entry) in array(list, path)?.iter().enumerate() {
            if super::is_extension_event(entry) {
                continue;
            }
            let p = format!("{path}.events[{i}]");
            event_kind(entry, &p)?;
            let kind = text_field(entry, "kind", &p)?;
            let check_instrument = |value: &Value, target_path: &str| -> Result<()> {
                let id = string(value, target_path)?;
                if !instrument_exists(doc, id) {
                    return Err(Error::new(
                        target_path,
                        format!("undefined instrument {id}"),
                    ));
                }
                Ok(())
            };
            match kind {
                "hit" => validate_hit_instruments(doc, entry, &p)?,
                "phrase" | "dynamics" | "parameter_change" => {
                    check_instrument(
                        required(entry, "instrument", &p)?,
                        &format!("{p}.instrument"),
                    )?;
                }
                _ => {}
            }
            if kind == "phrase"
                && let Some(reference) = entry.get("phrase")
            {
                phrase(&doc["phrases"], string(reference, &p)?, &p)?;
            }
            if let Some(except) = entry.get("except_instruments") {
                for (j, id) in array(except, &p)?.iter().enumerate() {
                    check_instrument(id, &format!("{p}.except_instruments[{j}]"))?;
                }
            }
        }
    }
    Ok(())
}
