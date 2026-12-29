use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::lower::MAX_SECTION_BARS;
use super::{Error, Result, array, integer, object, required, resolve, string, syntax};

/// Keys that drum definitions, items, and overrides give a meaning of their own.
pub(super) const RESERVED_KEYS: &[&str] = &[
    "from",
    "velocity",
    "overrides",
    "when",
    "items",
    "use",
    "bars",
    "times",
];

/// The longest chain of `use` and `from` references.
const MAX_DEPTH: usize = 32;

/// One bar of a drum lane and the Score text that wrote it.
#[derive(Clone)]
pub(super) struct DrumBar {
    pub(super) text: String,
    pub(super) path: String,
    /// Offset of the bar inside the scalar at `path`.
    pub(super) offset: usize,
}

/// The bars of one instrument; `None` is a silent bar.
struct Lane {
    path: String,
    bars: Vec<Option<DrumBar>>,
}

struct DrumOverride {
    condition: BarCondition,
    path: String,
    bars: BTreeMap<String, DrumBar>,
}

enum BarCondition {
    Odd,
    Even,
    Every(usize),
    Bars { numbers: Vec<usize>, last: bool },
}

impl BarCondition {
    fn parse(value: &Value, path: &str) -> Result<Self> {
        let mut entries = object(value, path)?.iter();
        let (Some((key, value)), None) = (entries.next(), entries.next()) else {
            return Err(Error::new(
                path,
                "override requires exactly one bar condition",
            ));
        };
        match key.as_str() {
            "odd" | "even" if value != &Value::Bool(true) => {
                Err(Error::new(path, "bar condition must be true"))
            }
            "odd" => Ok(Self::Odd),
            "even" => Ok(Self::Even),
            "every" => positive(value, path).map(Self::Every),
            "bars" => {
                let bars = array(value, path)?;
                if bars.is_empty() {
                    return Err(Error::new(path, "bars must not be empty"));
                }
                Ok(Self::Bars {
                    numbers: bars
                        .iter()
                        .filter(|bar| *bar != "last")
                        .map(|bar| positive(bar, path))
                        .collect::<Result<_>>()?,
                    last: bars.iter().any(|bar| bar == "last"),
                })
            }
            _ => Err(Error::new(path, "unknown bar condition")),
        }
    }

    /// Whether the 1-based `bar` of a section of `count` bars matches.
    fn matches(&self, bar: usize, count: usize) -> Result<bool> {
        Ok(match self {
            Self::Odd => bar % 2 == 1,
            Self::Even => bar.is_multiple_of(2),
            Self::Every(interval) => bar.is_multiple_of(*interval),
            Self::Bars { numbers, last } => {
                if numbers.iter().any(|number| *number > count) {
                    return Err(Error::new("", "bar is outside section"));
                }
                numbers.contains(&bar) || (*last && bar == count)
            }
        })
    }
}

/// A drum definition with its references resolved.
#[derive(Default)]
pub(super) struct DrumDefinition {
    /// The declared velocity and its Score path.
    pub(super) velocity: Option<(Value, String)>,
    lanes: BTreeMap<String, Lane>,
    overrides: Vec<DrumOverride>,
}

impl DrumDefinition {
    /// The bars of every instrument over a section of `count` bars.
    pub(super) fn bars(&self, count: usize) -> Result<Vec<BTreeMap<String, DrumBar>>> {
        let mut bars = vec![BTreeMap::new(); count];
        for (id, lane) in &self.lanes {
            check_repeat(lane.bars.len(), count, &lane.path)?;
            for (bar, pattern) in bars.iter_mut().zip(lane.bars.iter().cycle()) {
                if let Some(pattern) = pattern {
                    bar.insert(id.clone(), pattern.clone());
                }
            }
        }
        for (index, bar) in bars.iter_mut().enumerate() {
            let mut overridden = BTreeSet::new();
            for entry in &self.overrides {
                if !entry
                    .condition
                    .matches(index + 1, count)
                    .map_err(|error| error.at(&format!("{}.when", entry.path)))?
                {
                    continue;
                }
                for (id, pattern) in &entry.bars {
                    if !overridden.insert(id) {
                        return Err(Error::new(
                            &pattern.path,
                            "multiple overrides target the same instrument and bar",
                        ));
                    }
                    bar.insert(id.clone(), pattern.clone());
                }
            }
        }
        Ok(bars)
    }

    /// The bars of the longest lane.
    fn length(&self) -> Option<usize> {
        self.lanes.values().map(|lane| lane.bars.len()).max()
    }
}

/// Resolves the drums a section plays, following the section's own `from`.
pub(super) fn section(doc: &Value, name: &str) -> Result<Option<DrumDefinition>> {
    let mut drums = None;
    for (name, section) in resolve::lineage(&doc["sections"], name)? {
        let Some(value) = section.get("drums") else {
            continue;
        };
        let path = format!("sections.{name}.drums");
        drums = match value {
            Value::Null => None,
            Value::String(reference) => Some(named(doc, reference, &path, &mut Vec::new())?),
            _ => Some(definition(
                doc,
                value,
                &path,
                drums.unwrap_or_default(),
                &mut Vec::new(),
            )?),
        };
    }
    Ok(drums)
}

/// Validates every top-level definition, including unused ones.
pub(super) fn validate(doc: &Value) -> Result<()> {
    let Some(drums) = doc.get("drums") else {
        return Ok(());
    };
    for name in object(drums, "drums")?.keys() {
        named(doc, name, &format!("drums.{name}"), &mut Vec::new())?;
    }
    Ok(())
}

/// Resolves the top-level definition `name` that the field at `path` refers to.
fn named(doc: &Value, name: &str, path: &str, stack: &mut Vec<String>) -> Result<DrumDefinition> {
    if stack.iter().any(|entry| entry == name) {
        return Err(Error::new(path, format!("cyclic drums reference {name}")));
    }
    if stack.len() >= MAX_DEPTH {
        return Err(Error::new(
            path,
            format!("drums references exceed {MAX_DEPTH} levels"),
        ));
    }
    let value = doc
        .get("drums")
        .and_then(|drums| drums.get(name))
        .ok_or_else(|| Error::new(path, format!("undefined drums reference {name}")))?;
    let path = format!("drums.{name}");
    stack.push(name.to_owned());
    let resolved = definition(doc, value, &path, DrumDefinition::default(), stack)?;
    stack.pop();
    if resolved.lanes.is_empty() && value.get("from").is_none() {
        return Err(Error::new(
            path,
            "drum definition requires items, from, or an instrument pattern",
        ));
    }
    Ok(resolved)
}

/// Resolves the definition written at `path`. Instrument keys, `velocity`, and
/// `overrides` alone extend `base`; `items` and `from` replace it.
fn definition(
    doc: &Value,
    value: &Value,
    path: &str,
    base: DrumDefinition,
    stack: &mut Vec<String>,
) -> Result<DrumDefinition> {
    let map = object(value, path)?;
    let mut result = match (map.get("items"), map.get("from")) {
        (Some(items), _) => {
            if let Some(key) = map
                .keys()
                .find(|key| key.as_str() == "from" || !RESERVED_KEYS.contains(&key.as_str()))
            {
                return Err(Error::new(
                    format!("{path}.{key}"),
                    format!("{key} cannot be combined with items"),
                ));
            }
            DrumDefinition {
                lanes: item_lanes(doc, items, &format!("{path}.items"), stack)?,
                ..DrumDefinition::default()
            }
        }
        (None, Some(from)) => {
            let path = format!("{path}.from");
            named(doc, string(from, &path)?, &path, stack)?
        }
        (None, None) => base,
    };
    for (key, value) in map {
        let path = format!("{path}.{key}");
        match key.as_str() {
            "items" | "from" => {}
            "velocity" => {
                resolve::validate_velocity_value(value, &path, true)?;
                result.velocity = Some((value.clone(), path));
            }
            "overrides" => {
                for (index, entry) in array(value, &path)?.iter().enumerate() {
                    result
                        .overrides
                        .push(drum_override(doc, entry, format!("{path}[{index}]"))?);
                }
            }
            id => {
                instrument(doc, id, &path)?;
                if value.is_null() {
                    result.lanes.remove(id);
                } else {
                    let bars = drum_bars(value, &path)?.into_iter().map(Some).collect();
                    result.lanes.insert(id.to_owned(), Lane { path, bars });
                }
            }
        }
    }
    Ok(result)
}

/// Joins the `items` of a definition into one lane per instrument.
fn item_lanes(
    doc: &Value,
    items: &Value,
    path: &str,
    stack: &mut Vec<String>,
) -> Result<BTreeMap<String, Lane>> {
    let mut ids = BTreeSet::new();
    let mut bars = Vec::new();
    for (index, item) in array(items, path)?.iter().enumerate() {
        let path = format!("{path}[{index}]");
        let group = item_bars(doc, item, &path, stack, &mut ids)?;
        let times = item
            .get("times")
            .map_or(Ok(1), |times| positive(times, &format!("{path}.times")))?;
        // No section can play more bars, so `times` cannot expand without bound.
        if group.len().saturating_mul(times) > MAX_SECTION_BARS - bars.len() {
            return Err(Error::new(
                path,
                format!("items exceed {MAX_SECTION_BARS} bars"),
            ));
        }
        for _ in 0..times {
            bars.extend(group.iter().cloned());
        }
    }
    if bars.is_empty() {
        return Err(Error::new(path, "items must not be empty"));
    }
    Ok(ids
        .into_iter()
        .map(|id| {
            let lane = Lane {
                path: path.to_owned(),
                bars: bars.iter().map(|bar| bar.get(&id).cloned()).collect(),
            };
            (id, lane)
        })
        .collect())
}

/// Resolves one pass of the item at `path` and adds the instruments it covers to
/// `ids`, including those it silences.
fn item_bars(
    doc: &Value,
    item: &Value,
    path: &str,
    stack: &mut Vec<String>,
    ids: &mut BTreeSet<String>,
) -> Result<Vec<BTreeMap<String, DrumBar>>> {
    let map = object(item, path)?;
    let mut rows = Vec::new();
    for (key, value) in map {
        let path = format!("{path}.{key}");
        match key.as_str() {
            "use" | "bars" | "times" => {}
            id => {
                instrument(doc, id, &path)?;
                let row = if value.is_null() {
                    None
                } else {
                    Some(drum_bars(value, &path)?)
                };
                rows.push((id, path, row));
            }
        }
    }
    let mut bars = if let Some(reference) = map.get("use") {
        let use_path = format!("{path}.use");
        let name = string(reference, &use_path)?;
        let source = named(doc, name, &use_path, stack)?;
        let length = source.length().ok_or_else(|| {
            Error::new(&use_path, format!("drums definition {name} has no pattern"))
        })?;
        let mut bars = source.bars(length)?;
        ids.extend(source.lanes.into_keys());
        if let Some(range) = map.get("bars") {
            bars = bars[resolve::range(range, length, &format!("{path}.bars"))?].to_vec();
        }
        bars
    } else {
        if map.contains_key("bars") {
            return Err(Error::new(format!("{path}.bars"), "bars requires use"));
        }
        if let Some((_, path, _)) = rows.iter().find(|(_, _, row)| row.is_none()) {
            return Err(Error::new(path, "null requires use"));
        }
        let length = rows
            .iter()
            .filter_map(|(_, _, row)| row.as_ref().map(Vec::len))
            .max()
            .ok_or_else(|| Error::new(path, "item requires use or an instrument pattern"))?;
        vec![BTreeMap::new(); length]
    };
    for (id, path, row) in rows {
        let Some(row) = row else {
            for bar in &mut bars {
                bar.remove(id);
            }
            continue;
        };
        check_repeat(row.len(), bars.len(), &path)?;
        for (bar, pattern) in bars.iter_mut().zip(row.iter().cycle()) {
            bar.insert(id.to_owned(), pattern.clone());
        }
    }
    ids.extend(bars.iter().flat_map(BTreeMap::keys).cloned());
    Ok(bars)
}

fn drum_override(doc: &Value, entry: &Value, path: String) -> Result<DrumOverride> {
    let condition = BarCondition::parse(required(entry, "when", &path)?, &format!("{path}.when"))?;
    let mut bars = BTreeMap::new();
    for (id, value) in object(entry, &path)? {
        if id == "when" {
            continue;
        }
        let path = format!("{path}.{id}");
        instrument(doc, id, &path)?;
        let text = string(value, &path)?;
        if let Some(offset) = text.find("||") {
            return Err(Error::new("", "override pattern must be one bar")
                .with_token_location(&path, offset, "||"));
        }
        bars.insert(
            id.clone(),
            DrumBar {
                text: text.to_owned(),
                path,
                offset: 0,
            },
        );
    }
    Ok(DrumOverride {
        condition,
        path,
        bars,
    })
}

fn drum_bars(value: &Value, path: &str) -> Result<Vec<DrumBar>> {
    Ok(syntax::bars(string(value, path)?)
        .map_err(|error| error.at(path))?
        .into_iter()
        .map(|(offset, text)| DrumBar {
            text: text.to_owned(),
            path: path.to_owned(),
            offset,
        })
        .collect())
}

fn check_repeat(length: usize, count: usize, path: &str) -> Result<()> {
    if !count.is_multiple_of(length) {
        return Err(Error::new(
            path,
            format!("a {length}-bar drum pattern cannot repeat evenly over {count} bars"),
        ));
    }
    Ok(())
}

fn positive(value: &Value, path: &str) -> Result<usize> {
    usize::try_from(integer(value, path)?)
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| Error::new(path, "expected a positive integer"))
}

fn instrument(doc: &Value, id: &str, path: &str) -> Result<()> {
    if RESERVED_KEYS.contains(&id) {
        return Err(Error::new(path, format!("{id} is not allowed here")));
    }
    if !resolve::instrument_exists(doc, id) {
        return Err(Error::new(path, format!("undefined instrument {id}")));
    }
    resolve::require_trigger_note(doc, id, path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn document(drums: &Value) -> Value {
        let instrument = json!({"trigger_note_midi": 36});
        json!({
            "instruments": {"kick": instrument, "snare": instrument, "hat": instrument},
            "drums": drums,
            "sections": {"a": {"drums": "beat"}}
        })
    }

    /// Renders each bar as `instrument=pattern` pairs.
    fn played(doc: &Value, count: usize) -> Vec<String> {
        section(doc, "a")
            .unwrap()
            .unwrap()
            .bars(count)
            .unwrap()
            .iter()
            .map(|bar| {
                bar.iter()
                    .map(|(id, bar)| format!("{id}={}", bar.text.trim()))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    fn error(doc: &Value, count: usize) -> Error {
        section(doc, "a")
            .and_then(|drums| drums.unwrap().bars(count))
            .err()
            .expect("drums are rejected")
    }

    #[test]
    fn items_play_in_order_and_repeat_their_short_patterns() {
        let doc = document(&json!({"beat": {"items": [
            {"kick": "x... || X...", "hat": "xoxx"},
            {"snare": "g...", "times": 2},
        ]}}));

        assert_eq!(
            played(&doc, 8),
            [
                "hat=xoxx kick=x...",
                "hat=xoxx kick=X...",
                "snare=g...",
                "snare=g...",
                "hat=xoxx kick=x...",
                "hat=xoxx kick=X...",
                "snare=g...",
                "snare=g...",
            ]
        );
    }

    #[test]
    fn use_takes_a_range_and_replaces_or_silences_instruments() {
        let doc = document(&json!({
            "source": {
                "velocity": 40,
                "kick": "1 || 2 || 3 || 4",
                "hat": "h",
                "overrides": [{"when": {"bars": ["last"]}, "snare": "s"}]
            },
            "beat": {"items": [
                {"use": "source", "bars": [3, 4], "hat": null},
                {"use": "source", "bars": [1, 2], "kick": "k", "times": 2},
                {"use": "source", "bars": [1, 1], "kick": null, "hat": null},
            ]}
        }));

        assert_eq!(
            played(&doc, 7),
            [
                "kick=3",
                "kick=4 snare=s",
                "hat=h kick=k",
                "hat=h kick=k",
                "hat=h kick=k",
                "hat=h kick=k",
                "",
            ]
        );
        assert!(section(&doc, "a").unwrap().unwrap().velocity.is_none());
    }

    #[test]
    fn section_drums_extend_or_replace_the_parent_section() {
        let mut doc = document(&json!({
            "beat": {
                "items": [{"kick": "k", "hat": "h"}],
                "overrides": [{"when": {"even": true}, "kick": "K"}]
            },
            "fill": {"snare": "f"}
        }));
        doc["sections"] = json!({
            "parent": {"drums": "beat"},
            "a": {"from": "parent"}
        });
        for (drums, expected) in [
            (
                json!({"hat": null, "snare": "s || t"}),
                ["kick=k snare=s", "kick=K snare=t"],
            ),
            (json!({"velocity": 90}), ["hat=h kick=k", "hat=h kick=K"]),
            (
                json!({"overrides": [
                    {"when": {"odd": true}, "kick": "o"},
                    {"when": {"bars": ["last"]}, "hat": "H"}
                ]}),
                ["hat=h kick=o", "hat=H kick=K"],
            ),
            (json!({"from": "fill"}), ["snare=f"; 2]),
            (json!({"items": [{"snare": "s"}]}), ["snare=s"; 2]),
        ] {
            doc["sections"]["a"]["drums"] = drums;
            assert_eq!(played(&doc, 2), expected);
        }

        doc["sections"]["a"]["drums"] = Value::Null;
        assert!(section(&doc, "a").unwrap().is_none());
    }

    #[test]
    fn invalid_definitions_report_the_field_at_fault() {
        let long = json!({"kick": "x || x"});
        for (beat, path) in [
            (
                json!({"items": [{"use": "beat"}]}),
                "drums.beat.items[0].use",
            ),
            (json!({"from": "loop"}), "drums.loop.items[0].use"),
            (json!({"items": [{"times": 2}]}), "drums.beat.items[0]"),
            (
                json!({"items": [{"kick": "x", "hat": null}]}),
                "drums.beat.items[0].hat",
            ),
            (
                json!({"items": [{"kick": "x", "bars": [1, 1]}]}),
                "drums.beat.items[0].bars",
            ),
            (
                json!({"items": [{"use": "long", "bars": [2, 3]}]}),
                "drums.beat.items[0].bars",
            ),
            (
                json!({"items": [{"use": "long", "hat": "x || x || x || x"}]}),
                "drums.beat.items[0].hat",
            ),
            (
                json!({"items": [{"kick": "x || x || x", "hat": "x || x"}]}),
                "drums.beat.items[0].hat",
            ),
            (
                json!({"items": [{"kick": "x", "times": 0}]}),
                "drums.beat.items[0].times",
            ),
            (
                json!({"items": [{"kick": "x"}], "from": "long"}),
                "drums.beat.from",
            ),
            (
                json!({"items": [{"kick": "x"}], "hat": "x"}),
                "drums.beat.hat",
            ),
            (json!({"velocity": 90}), "drums.beat"),
            (json!({"kick": ["x"]}), "drums.beat.kick"),
            (json!({"kick": "x || x || x"}), "drums.beat.kick"),
            (
                json!({"items": [{"kick": "x || x || x"}]}),
                "drums.beat.items",
            ),
            (
                json!({"kick": "x", "overrides": [{"when": {"odd": true}, "kick": "x || x"}]}),
                "drums.beat.overrides[0].kick",
            ),
            (
                json!({"kick": "x", "overrides": [
                    {"when": {"odd": true}, "kick": "x"},
                    {"when": {"bars": [3]}, "kick": "X"}
                ]}),
                "drums.beat.overrides[1].kick",
            ),
        ] {
            let doc = document(&json!({
                "beat": beat,
                "long": long,
                "loop": {"items": [{"use": "beat"}]}
            }));
            assert_eq!(error(&doc, 4).path, path, "{beat}");
        }
    }
}
