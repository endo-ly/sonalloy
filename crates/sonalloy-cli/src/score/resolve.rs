use super::{Error, Result, array, fields, integer, number, object, required, string, text_field};
use serde_json::Value;

pub(super) const DRUM_RESERVED_KEYS: &[&str] = &["from", "velocity", "overrides", "when"];

fn merge_drums_into(result: &mut Value, overlay: &Value, path: &str) -> Result<()> {
    let out = result
        .as_object_mut()
        .ok_or_else(|| Error::new(path, "expected a drums mapping"))?;
    for (key, value) in object(overlay, path)? {
        if key == "from" {
            continue;
        }
        if value.is_null() {
            out.remove(key);
            continue;
        }
        if key == "overrides" {
            let target = out
                .entry(key.clone())
                .or_insert_with(|| serde_json::json!([]));
            target
                .as_array_mut()
                .ok_or_else(|| Error::new(path, "expected overrides list"))?
                .extend(array(value, path)?.iter().cloned());
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn resolve_named_drums(top_drums: Option<&Value>, name: &str, path: &str) -> Result<Value> {
    let top = top_drums.ok_or_else(|| Error::new(path, "undefined drums reference"))?;
    inherit(top, name, true, path, Some(top))
}

fn merge_section_drums(
    result: &mut Value,
    child: &Value,
    path: &str,
    top_drums: Option<&Value>,
) -> Result<()> {
    if child.is_null() {
        result
            .as_object_mut()
            .expect("merged section mapping")
            .remove("drums");
        return Ok(());
    }
    if child.is_string() {
        result["drums"] = child.clone();
        return Ok(());
    }
    let child_map = object(child, path)?;
    let mut base = if let Some(from) = child_map.get("from") {
        resolve_named_drums(top_drums, string(from, path)?, path)?
    } else {
        match result.get("drums") {
            Some(Value::String(name)) => resolve_named_drums(top_drums, name, path)?,
            Some(Value::Object(_)) => result["drums"].clone(),
            _ => serde_json::json!({}),
        }
    };
    merge_drums_into(&mut base, child, path)?;
    result["drums"] = base;
    Ok(())
}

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

/// Merges a `from` chain. With `drums = true`, `dict` is the top-level
/// `drums` dictionary and entries are flat drum definitions; otherwise
/// `dict` holds sections and `parts`/`drums` merge key by key.
pub(super) fn inherit(
    dict: &Value,
    name: &str,
    drums: bool,
    path: &str,
    top_drums: Option<&Value>,
) -> Result<Value> {
    fn visit(
        dict: &Value,
        name: &str,
        drums: bool,
        path: &str,
        top_drums: Option<&Value>,
        stack: &mut Vec<String>,
    ) -> Result<Value> {
        if stack.len() >= 128 || stack.iter().any(|s| s == name) {
            return Err(Error::new(path, format!("cyclic reference to {name}")));
        }
        let value = dict
            .get(name)
            .ok_or_else(|| Error::new(path, format!("undefined reference {name}")))?;
        stack.push(name.into());
        let mut result = if let Some(from) = value.get("from") {
            visit(dict, string(from, path)?, drums, path, top_drums, stack)?
        } else {
            serde_json::json!({})
        };
        if drums {
            merge_drums_into(&mut result, value, path)?;
        } else {
            for (key, child) in object(value, path)?.clone() {
                if key == "from" {
                    continue;
                }
                match key.as_str() {
                    "parts" => merge_parts(&mut result, &child, path)?,
                    "drums" => merge_section_drums(&mut result, &child, path, top_drums)?,
                    _ => {
                        if child.is_null() {
                            result
                                .as_object_mut()
                                .expect("merged section mapping")
                                .remove(&key);
                        } else {
                            result[&key] = child;
                        }
                    }
                }
            }
        }
        stack.pop();
        Ok(result)
    }
    visit(dict, name, drums, path, top_drums, &mut Vec::new())
}

/// Resolves a section `drums` value (reference name or inline definition)
/// against the top-level `drums` dictionary into one flat definition.
pub(super) fn drums_definition(doc: &Value, value: &Value, path: &str) -> Result<Value> {
    let top = doc.get("drums");
    if let Some(name) = value.as_str() {
        return resolve_named_drums(top, name, path);
    }
    let map = object(value, path)?;
    let mut base = if let Some(from) = map.get("from") {
        resolve_named_drums(top, string(from, path)?, path)?
    } else {
        serde_json::json!({})
    };
    merge_drums_into(&mut base, value, path)?;
    Ok(base)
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
            let range = array(required(item, "items", &origin)?, &origin)?;
            if range.len() != 2 {
                return Err(Error::new(&origin, "items must be [start,end]"));
            }
            let start = usize::try_from(integer(&range[0], &origin)?).unwrap_or(0);
            let end = usize::try_from(integer(&range[1], &origin)?).unwrap_or(0);
            if start == 0 || end < start || end > source.items.len() {
                return Err(Error::new(&origin, "item range is outside phrase"));
            }
            let shift = item
                .get("shift_steps")
                .map_or(Ok(super::q(0, 1)), |v| super::time::rational(v, &origin))?
                / super::q(4, 1);
            for mut item in source.items[start - 1..end].iter().cloned() {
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

fn validate_velocity_value(value: &Value, path: &str, relative: bool) -> Result<()> {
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
    if let Some(drums) = doc.get("drums") {
        for (name, value) in object(drums, "drums")? {
            let p = format!("drums.{name}");
            validate_drums_map(doc, value, &p)?;
            inherit(drums, name, true, &p, Some(drums))?;
        }
    }
    for (name, _) in object(sections, "sections")? {
        let path = format!("sections.{name}");
        let top = doc.get("drums");
        let section = inherit(sections, name, false, &path, top)?;
        validate_section_references(doc, &section, &path)?;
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
            for item in array(chords, &path)? {
                string(item, &path)?;
            }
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
        match pedal {
            Value::String(_) => {}
            Value::Array(list) => {
                if list.is_empty() {
                    return Err(Error::new(path, "pedal must not be empty"));
                }
                for item in list {
                    string(item, path)?;
                }
            }
            _ => return Err(Error::new(path, "expected a pedal string or list")),
        }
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
        if DRUM_RESERVED_KEYS.contains(&name.as_str()) {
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

fn validate_bar_condition(v: &Value, path: &str) -> Result<()> {
    let map = object(v, path)?;
    if map.len() != 1 {
        return Err(Error::new(
            path,
            "override requires exactly one bar condition",
        ));
    }
    let key = map.keys().next().expect("one condition");
    match key.as_str() {
        "odd" | "even" => {
            if map[key] != Value::Bool(true) {
                return Err(Error::new(path, "bar condition must be true"));
            }
        }
        "every" => {
            if integer(&map[key], path)? < 1 {
                return Err(Error::new(path, "every must be positive"));
            }
        }
        "bars" => {
            let bars = array(&map[key], path)?;
            if bars.is_empty() {
                return Err(Error::new(path, "bars must not be empty"));
            }
            for bar in bars {
                if bar != "last" {
                    integer(bar, path)?;
                }
            }
        }
        _ => return Err(Error::new(path, "unknown bar condition")),
    }
    Ok(())
}

fn require_trigger_note(doc: &Value, id: &str, path: &str) -> Result<()> {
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

fn instrument_exists(doc: &Value, id: &str) -> bool {
    doc.get("instruments").and_then(|v| v.get(id)).is_some()
}

fn validate_drums_map(doc: &Value, value: &Value, path: &str) -> Result<()> {
    let map = object(value, path)?;
    for (key, item) in map {
        let p = format!("{path}.{key}");
        match key.as_str() {
            "from" => {
                let name = string(item, &p)?;
                if doc.get("drums").and_then(|drums| drums.get(name)).is_none() {
                    return Err(Error::new(&p, format!("undefined drums reference {name}")));
                }
            }
            "velocity" => validate_velocity_value(item, &p, true)?,
            "overrides" => {
                for (i, entry) in array(item, &p)?.iter().enumerate() {
                    let ep = format!("{p}[{i}]");
                    let entry_map = object(entry, &ep)?;
                    validate_bar_condition(required(entry, "when", &ep)?, &format!("{ep}.when"))?;
                    for (id, pattern) in entry_map {
                        if id == "when" {
                            continue;
                        }
                        if !instrument_exists(doc, id) {
                            return Err(Error::new(
                                format!("{ep}.{id}"),
                                format!("undefined instrument {id}"),
                            ));
                        }
                        require_trigger_note(doc, id, &format!("{ep}.{id}"))?;
                        if pattern.is_null() {
                            return Err(Error::new(
                                format!("{ep}.{id}"),
                                "override pattern must be a bar string",
                            ));
                        }
                        string(pattern, &format!("{ep}.{id}"))?;
                    }
                }
            }
            _ => {
                if key == "when" {
                    return Err(Error::new(
                        &p,
                        "when is only allowed inside drums overrides",
                    ));
                }
                if !instrument_exists(doc, key) {
                    return Err(Error::new(&p, format!("undefined instrument {key}")));
                }
                require_trigger_note(doc, key, &p)?;
                if item.is_null() {
                    continue;
                }
                bar_strings(item, &p)?;
            }
        }
    }
    Ok(())
}

/// Checks a drum pattern: one bar string, or a non-empty list of bar strings.
fn bar_strings(value: &Value, path: &str) -> Result<()> {
    let Some(list) = value.as_array() else {
        return string(value, path).map(|_| ());
    };
    if list.is_empty() {
        return Err(Error::new(path, "drum pattern must not be empty"));
    }
    for item in list {
        string(item, path)?;
    }
    Ok(())
}

fn validate_drums_value(doc: &Value, value: &Value, path: &str) -> Result<()> {
    if let Some(name) = value.as_str() {
        if doc.get("drums").and_then(|drums| drums.get(name)).is_none() {
            return Err(Error::new(
                path,
                format!("undefined drums reference {name}"),
            ));
        }
        return Ok(());
    }
    validate_drums_map(doc, value, path)
}

#[allow(clippy::too_many_lines)]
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
    if let Some(drums) = section.get("drums") {
        validate_drums_value(doc, drums, &format!("{path}.drums"))?;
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
                "hit" => match required(entry, "instrument", &p)? {
                    Value::String(_) => {
                        check_instrument(
                            required(entry, "instrument", &p)?,
                            &format!("{p}.instrument"),
                        )?;
                        require_trigger_note(
                            doc,
                            string(required(entry, "instrument", &p)?, &p)?,
                            &format!("{p}.instrument"),
                        )?;
                    }
                    Value::Array(ids) => {
                        for (j, id) in ids.iter().enumerate() {
                            check_instrument(id, &format!("{p}.instrument[{j}]"))?;
                            require_trigger_note(
                                doc,
                                string(id, &p)?,
                                &format!("{p}.instrument[{j}]"),
                            )?;
                        }
                    }
                    _ => {}
                },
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
