use super::time::{Quarter, q};
use super::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pitch<'a> {
    Degree(i32),
    ChordTone(&'a str),
}

pub(super) fn pitch(token: &str) -> Result<Pitch<'_>> {
    if let Some(role) = token.strip_prefix('c') {
        chord_role(role)?;
        Ok(Pitch::ChordTone(role))
    } else {
        degree(token).map(Pitch::Degree)
    }
}

/// One tone of a note token. For a single tone the articulation marks live on
/// the enclosing [`NoteToken`]; inside a chord each tone may carry its own
/// `^` and `@velocity`.
pub(super) struct Tone<'a> {
    pub(super) pitch: Pitch<'a>,
    pub(super) accent: bool,
    pub(super) velocity: Option<i64>,
}

/// A single note or an inline chord such as `(3 5 7)^!@108:2~`.
#[allow(clippy::struct_excessive_bools)]
pub(super) struct NoteToken<'a> {
    pub(super) tones: Vec<Tone<'a>>,
    pub(super) accent: bool,
    pub(super) staccato: bool,
    pub(super) tenuto: bool,
    pub(super) velocity: Option<i64>,
    pub(super) legato: bool,
}

fn split_velocity(body: &str) -> Result<(&str, Option<i64>)> {
    let Some((head, velocity)) = body.split_once('@') else {
        return Ok((body, None));
    };
    if velocity.is_empty() || !velocity.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::new("", "expected velocity 1..127 after @"));
    }
    let velocity = velocity
        .parse::<i64>()
        .ok()
        .filter(|v| (1..=127).contains(v))
        .ok_or_else(|| Error::new("", "expected velocity 1..127 after @"))?;
    Ok((head, Some(velocity)))
}

fn articulation_marks(marks: &str, legato: bool) -> Result<(bool, bool, bool)> {
    for mark in ['^', '!', '_'] {
        if marks.matches(mark).count() > 1 {
            return Err(Error::new("", "duplicate articulation"));
        }
    }
    if !marks.chars().all(|c| matches!(c, '^' | '!' | '_'))
        || (marks.contains('!') && marks.contains('_'))
        || (legato && marks.contains(['!', '_']))
    {
        return Err(Error::new("", "incompatible articulation or legato"));
    }
    Ok((
        marks.contains('^'),
        marks.contains('!'),
        marks.contains('_'),
    ))
}

fn chord_tone_element(element: &str) -> Result<Tone<'_>> {
    let (head, velocity) = split_velocity(element)?;
    let (pitch_text, accent) = if head.contains('^') {
        if head.matches('^').count() > 1 || !head.ends_with('^') {
            return Err(Error::new("", "invalid chord tone accent"));
        }
        (&head[..head.len() - 1], true)
    } else {
        (head, false)
    };
    Ok(Tone {
        pitch: pitch(pitch_text)?,
        accent,
        velocity,
    })
}

pub(super) fn note(token: &str) -> Result<NoteToken<'_>> {
    let legato = token.ends_with('~');
    let body = token.strip_suffix('~').unwrap_or(token);
    if let Some(inner) = body.strip_prefix('(') {
        let close = body
            .find(')')
            .ok_or_else(|| Error::new("", "unclosed chord"))?;
        if inner[..close - 1].contains('(') {
            return Err(Error::new("", "nested chord is not allowed"));
        }
        let (marks, velocity) = split_velocity(&body[close + 1..])?;
        let (accent, staccato, tenuto) = articulation_marks(marks, legato)?;
        let elements: Vec<&str> = inner[..close - 1].split_whitespace().collect();
        if elements.len() < 2 {
            return Err(Error::new("", "chord requires at least two tones"));
        }
        let tones = elements
            .into_iter()
            .map(chord_tone_element)
            .collect::<Result<Vec<_>>>()?;
        if accent && tones.iter().any(|tone| tone.accent) {
            return Err(Error::new("", "duplicate accent inside and outside chord"));
        }
        return Ok(NoteToken {
            tones,
            accent,
            staccato,
            tenuto,
            velocity,
            legato,
        });
    }
    let (head, velocity) = split_velocity(body)?;
    let start = head.find(['^', '!', '_']).unwrap_or(head.len());
    let (accent, staccato, tenuto) = articulation_marks(&head[start..], legato)?;
    Ok(NoteToken {
        tones: vec![Tone {
            pitch: pitch(&head[..start])?,
            accent: false,
            velocity: None,
        }],
        accent,
        staccato,
        tenuto,
        velocity,
        legato,
    })
}

pub(crate) fn degree(token: &str) -> Result<i32> {
    degree_parts(token).map(|(semitone, _)| semitone)
}

fn degree_parts(token: &str) -> Result<(i32, u8)> {
    let bytes = token.as_bytes();
    let mut index = 0;
    let mut accidental = 0;
    if bytes.first() == Some(&b'b') || bytes.first() == Some(&b'#') {
        let c = bytes[0];
        while bytes.get(index) == Some(&c) {
            accidental += if c == b'b' { -1 } else { 1 };
            index += 1;
        }
        if index > 2 {
            return Err(Error::new("", "expected at most two accidentals"));
        }
    }
    let Some(n @ b'1'..=b'7') = bytes.get(index) else {
        return Err(Error::new(
            "",
            "expected degree 1..7 with optional accidentals and octave marks",
        ));
    };
    let semitone = [0, 2, 4, 5, 7, 9, 11][usize::from(*n - b'1')];
    index += 1;
    let suffix = &token[index..];
    if !(suffix.chars().all(|c| c == '\'') || suffix.chars().all(|c| c == ',')) || suffix.len() > 12
    {
        return Err(Error::new(
            "",
            "expected only apostrophes or only commas after the degree",
        ));
    }
    let octaves =
        i32::try_from(suffix.len()).unwrap_or(0) * if suffix.starts_with(',') { -1 } else { 1 };
    Ok((semitone + accidental + 12 * octaves, *n - b'0'))
}

pub(crate) fn tonic(token: &str) -> Result<i32> {
    let mut chars = token.chars();
    let base: i32 = match chars.next() {
        Some('C') => 0,
        Some('D') => 2,
        Some('E') => 4,
        Some('F') => 5,
        Some('G') => 7,
        Some('A') => 9,
        Some('B') => 11,
        _ => return Err(Error::new("", "expected tonic C..B with optional b or #")),
    };
    let suffix: String = chars.collect();
    let delta = match suffix.as_str() {
        "" => 0,
        "b" => -1,
        "#" => 1,
        "bb" => -2,
        "##" => 2,
        _ => return Err(Error::new("", "invalid tonic accidental")),
    };
    Ok((base + delta).rem_euclid(12))
}

#[derive(Debug, Clone)]
pub(crate) struct Chord {
    pub(super) spelling: String,
    pub(crate) root: i32,
    pub(crate) bass: i32,
    tones: Vec<ChordTone>,
}

#[derive(Debug, Clone)]
struct ChordTone {
    degree: u8,
    accidental: i32,
    semitones: i32,
    spelling: String,
}

fn chord_tone(text: &str) -> Result<ChordTone> {
    let body = text.trim_start_matches(['b', '#']);
    let prefix = &text[..text.len() - body.len()];
    if prefix.len() > 2 || (prefix.contains('b') && prefix.contains('#')) {
        return Err(Error::new("", "invalid chord accidental"));
    }
    if body.is_empty() || body.starts_with('0') || !body.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::new("", "expected chord degree 1..13"));
    }
    let degree = body
        .parse::<u8>()
        .ok()
        .filter(|n| (1..=13).contains(n))
        .ok_or_else(|| Error::new("", "expected chord degree 1..13"))?;
    let accidental = i32::try_from(prefix.len()).expect("bounded accidental")
        * if prefix.starts_with('b') { -1 } else { 1 };
    let semitones = [0, 2, 4, 5, 7, 9, 11][usize::from((degree - 1) % 7)]
        + 12 * i32::from((degree - 1) / 7)
        + accidental;
    Ok(ChordTone {
        degree,
        accidental,
        semitones,
        spelling: text.into(),
    })
}

fn chord_quality(quality: &str) -> Result<Vec<ChordTone>> {
    let (base, modifiers) = if let Some((base, rest)) = quality.split_once('(') {
        (
            base,
            Some(
                rest.strip_suffix(')')
                    .ok_or_else(|| Error::new("", "unclosed chord modifiers"))?,
            ),
        )
    } else {
        (quality, None)
    };
    if base.is_empty() {
        let direct = modifiers.ok_or_else(|| Error::new("", "expected chord quality"))?;
        return normalize_tones(
            direct
                .split(',')
                .map(chord_tone)
                .collect::<Result<Vec<_>>>()?,
        );
    }
    let (triad, extension) = if let Some(rest) = base.strip_prefix("dim") {
        (["1", "b3", "b5"], rest)
    } else if let Some(rest) = base.strip_prefix("aug") {
        (["1", "3", "#5"], rest)
    } else if base == "sus2" {
        (["1", "2", "5"], "")
    } else if base == "sus4" || base == "7sus4" {
        (["1", "4", "5"], if base == "7sus4" { "7" } else { "" })
    } else if let Some(rest) = base.strip_prefix("maj") {
        (["1", "3", "5"], rest)
    } else if let Some(rest) = base.strip_prefix('m') {
        (["1", "b3", "5"], rest)
    } else {
        (["1", "3", "5"], base)
    };
    let mut tones = triad
        .into_iter()
        .map(chord_tone)
        .collect::<Result<Vec<_>>>()?;
    let extension = if extension == "7b5" {
        tones[2] = chord_tone("b5")?;
        "7"
    } else {
        extension
    };
    let major_seventh = base.starts_with("maj") || extension.starts_with("Maj");
    let extension = extension.strip_prefix("Maj").unwrap_or(extension);
    match extension {
        "" if base == "maj"
            || base == "m"
            || base == "dim"
            || base == "aug"
            || base.starts_with("sus") => {}
        "6" => tones.push(chord_tone("6")?),
        "add9" => tones.push(chord_tone("9")?),
        "7" | "9" | "11" | "13" => {
            tones.push(chord_tone(if base == "dim7" {
                "bb7"
            } else if major_seventh {
                "7"
            } else {
                "b7"
            })?);
            let top = extension.parse::<u8>().expect("known extension");
            for n in [9, 11, 13].into_iter().filter(|n| *n <= top) {
                tones.push(chord_tone(&n.to_string())?);
            }
        }
        _ => return Err(Error::new("", "unknown chord quality")),
    }
    if let Some(modifiers) = modifiers {
        let mut additions = Vec::new();
        let mut alterations = Vec::new();
        let mut omissions = Vec::new();
        for modifier in modifiers.split(',') {
            match modifier {
                "add9" | "add11" | "add13" => additions.push(chord_tone(&modifier[3..])?),
                "b5" | "#5" | "b9" | "#9" | "#11" | "b13" => {
                    alterations.push(chord_tone(modifier)?);
                }
                "omit3" | "omit5" | "omit7" => {
                    omissions.push(modifier[4..].parse::<u8>().expect("known omission"));
                }
                _ => return Err(Error::new("", "unknown chord modifier")),
            }
        }
        tones.extend(additions);
        for tone in &alterations {
            if omissions.contains(&tone.degree) {
                return Err(Error::new("", "chord degree is both altered and omitted"));
            }
            tones.retain(|t| t.degree != tone.degree || t.accidental != 0);
        }
        tones.extend(alterations);
        tones.retain(|tone| !omissions.contains(&tone.degree));
    }
    normalize_tones(tones)
}

fn normalize_tones(mut tones: Vec<ChordTone>) -> Result<Vec<ChordTone>> {
    tones.sort_by_key(|t| (t.degree, t.accidental));
    tones.dedup_by_key(|tone| (tone.degree, tone.accidental));
    if tones.is_empty() {
        return Err(Error::new("", "chord must contain tones"));
    }
    Ok(tones)
}

pub(crate) fn chord(text: &str) -> Result<Option<Chord>> {
    if text == "NC" {
        return Ok(None);
    }
    let (body, bass) = text
        .split_once('/')
        .map_or((text, None), |(a, b)| (a, Some(b)));
    let (root, quality) = body
        .split_once(':')
        .ok_or_else(|| Error::new("", "expected degree:quality[/bass] or NC"))?;
    let (root, root_step) = degree_parts(root)?;
    let (bass, _) = bass
        .map(degree_parts)
        .transpose()?
        .unwrap_or((root, root_step));
    let tones = chord_quality(quality)?;
    Ok(Some(Chord {
        spelling: text.into(),
        root,
        bass,
        tones,
    }))
}

pub(super) fn chord_tone_interval(chord: &Chord, role: &str) -> Result<i32> {
    let (degree, accidental, octave) = chord_role(role)?;
    let candidates: Vec<_> = chord
        .tones
        .iter()
        .filter(|tone| {
            tone.degree == degree && accidental.is_none_or(|value| tone.accidental == value)
        })
        .collect();
    let [tone] = candidates.as_slice() else {
        return Err(Error::new(
            "",
            format!(
                "chord tone `{role}` is absent or ambiguous in `{}`; available tones: {}",
                chord.spelling,
                chord
                    .tones
                    .iter()
                    .map(|tone| tone.spelling.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    };
    tone.semitones
        .checked_add(octave)
        .ok_or_else(|| Error::new("", "chord tone interval is out of range"))
}

pub(super) fn chord_role(role: &str) -> Result<(u8, Option<i32>, i32)> {
    let body = role.trim_end_matches(['\'', ',']);
    let suffix = &role[body.len()..];
    if suffix.len() > 12 || !(suffix.chars().all(|c| c == '\'') || suffix.chars().all(|c| c == ','))
    {
        return Err(Error::new("", "invalid chord tone octave marks"));
    }
    let tone = chord_tone(body)?;
    let accidental = body.starts_with(['b', '#']).then_some(tone.accidental);
    let octave = i32::try_from(suffix.len()).expect("bounded octave")
        * if suffix.starts_with(',') { -12 } else { 12 };
    Ok((tone.degree, accidental, octave))
}

pub(super) fn meter(text: &str) -> Result<(u8, u8)> {
    let (n, d) = text
        .split_once('/')
        .ok_or_else(|| Error::new("", "expected numerator/denominator"))?;
    let n = n
        .parse::<u8>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::new("", "meter numerator must be 1..255"))?;
    let d = d
        .parse::<u8>()
        .ok()
        .filter(|d| d.is_power_of_two())
        .ok_or_else(|| Error::new("", "meter denominator must be a power of two in 1..128"))?;
    Ok((n, d))
}

pub(super) struct GridCell {
    pub(super) at: Quarter,
    pub(super) duration: Quarter,
    pub(super) token: String,
    pub(super) token_offset: usize,
    pub(super) tuplet: Option<(Quarter, Quarter)>,
}

/// Splits a pattern at its `||` bar lines into bars and their offsets.
pub(super) fn bars(text: &str) -> Result<Vec<(usize, &str)>> {
    let mut bars = Vec::new();
    let mut start = 0;
    loop {
        let line = text[start..].find("||").map(|index| start + index);
        let bar = &text[start..line.unwrap_or(text.len())];
        if bar.trim().is_empty() {
            let error = Error::new("", "every bar must contain a pattern");
            return Err(match line.or_else(|| start.checked_sub(2)) {
                Some(line) => error.with_token_location("", line, "||"),
                None => error,
            });
        }
        bars.push((start, bar));
        let Some(line) = line else {
            return Ok(bars);
        };
        start = line + 2;
    }
}

/// Parses one bar of a drum pattern.
pub(super) fn grid(text: &str, meter: (u8, u8), length: &Quarter) -> Result<Vec<GridCell>> {
    let cells = pattern(text, meter, &[q(0, 1), length.clone()], &q(0, 1), true)?;
    if cells.last().map(|c| &c.at + &c.duration).as_ref() != Some(length) {
        return Err(Error::new("", "grid length must equal the bar length"));
    }
    Ok(cells)
}

pub(super) fn pattern(
    text: &str,
    meter: (u8, u8),
    boundaries: &[Quarter],
    start: &Quarter,
    drums: bool,
) -> Result<Vec<GridCell>> {
    if meter.1 > 16 {
        return Err(Error::new("", "use events for meter denominators above 16"));
    }
    PatternParser {
        text,
        boundaries,
        start,
        drums,
        interval: q(4, i64::from(meter.1)),
        bar_length: q(i64::from(meter.0) * 4, i64::from(meter.1)),
        cursor: 0,
        at: start.clone(),
        cells: Vec::new(),
    }
    .parse()
}

struct PatternParser<'a> {
    text: &'a str,
    boundaries: &'a [Quarter],
    start: &'a Quarter,
    drums: bool,
    interval: Quarter,
    bar_length: Quarter,
    cursor: usize,
    at: Quarter,
    cells: Vec<GridCell>,
}

impl PatternParser<'_> {
    fn location(&self) -> (Quarter, Quarter) {
        let bar = self
            .boundaries
            .iter()
            .rev()
            .find(|b| *b <= &self.at)
            .cloned()
            .unwrap_or_else(|| (&self.at / &self.bar_length).floor() * &self.bar_length);
        let bar = if let Some(last) = self.boundaries.last().filter(|last| self.at >= **last) {
            last + ((&self.at - last) / &self.bar_length).floor() * &self.bar_length
        } else {
            bar
        };
        let next = self
            .boundaries
            .iter()
            .find(|b| *b > &self.at)
            .cloned()
            .unwrap_or_else(|| &bar + &self.bar_length);
        (bar, next)
    }

    fn error(&self, offset: usize, message: &str) -> Error {
        let end = self.text[offset..]
            .chars()
            .next()
            .map_or(offset, |c| offset + c.len_utf8());
        Error::new("", message).with_token_location("", offset, &self.text[offset..end])
    }

    fn parse(mut self) -> Result<Vec<GridCell>> {
        let mut assertion = false;
        while self.cursor < self.text.len() {
            let ch = self.text[self.cursor..].chars().next().expect("character");
            if ch.is_whitespace() {
                self.cursor += ch.len_utf8();
                continue;
            }
            if ch == '|' {
                let offset = self.cursor;
                let barline = self.text[self.cursor..].starts_with("||");
                self.cursor += if barline { 2 } else { 1 };
                if self.cells.is_empty() || assertion || self.text[self.cursor..].trim().is_empty()
                {
                    return Err(self.error(offset, "boundary assertion must occur between tokens"));
                }
                let (bar, next) = self.location();
                let boundary = if barline {
                    self.at == bar
                } else {
                    ((&self.at - bar) / &self.interval).is_integer() || self.at == next
                };
                if !boundary {
                    return Err(self.error(
                        offset,
                        "boundary assertion is not at the requested boundary",
                    ));
                }
                assertion = true;
                continue;
            }
            assertion = false;
            if ch == '[' {
                self.tuplet()?;
            } else {
                self.token(ch)?;
            }
        }
        if self.cells.is_empty() {
            return Err(Error::new("", "pattern must contain tokens"));
        }
        Ok(self.cells)
    }

    fn tuplet(&mut self) -> Result<()> {
        let offset = self.cursor;
        let close = self.text[self.cursor + 1..]
            .find(']')
            .map(|i| self.cursor + 1 + i)
            .ok_or_else(|| self.error(offset, "unclosed tuplet"))?;
        let inner = &self.text[self.cursor + 1..close];
        if inner.contains(['[', '|']) {
            return Err(self.error(offset, "invalid tuplet content"));
        }
        let mut tokens = Vec::new();
        if self.drums {
            tokens.extend(
                inner
                    .char_indices()
                    .filter(|(_, c)| !c.is_whitespace())
                    .map(|(i, c)| (c.to_string(), self.cursor + 1 + i)),
            );
        } else {
            let mut index = 0;
            while index < inner.len() {
                let rest = &inner[index..];
                let Some(ch) = rest.chars().next() else {
                    break;
                };
                if ch.is_whitespace() {
                    index += ch.len_utf8();
                    continue;
                }
                let end = if ch == '(' {
                    match rest.find(')') {
                        Some(close) => index + close + 1,
                        None => return Err(self.error(offset, "unclosed chord")),
                    }
                } else {
                    index + rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len())
                };
                tokens.push((inner[index..end].to_owned(), self.cursor + 1 + index));
                index = end;
            }
        }
        if tokens.is_empty() || tokens.iter().any(|(t, _)| t.contains(':')) {
            return Err(self.error(offset, "tuplet requires tokens without lengths"));
        }
        self.cursor = close + 1;
        let duration = if self.text[self.cursor..].starts_with(':') {
            if self.drums {
                return Err(self.error(offset, "drum tuplets cannot specify a length"));
            }
            self.cursor += 1;
            let end = self.text[self.cursor..]
                .find(|c: char| c.is_whitespace() || c == '|')
                .map_or(self.text.len(), |i| self.cursor + i);
            let duration = token_length(&self.text[self.cursor..end])
                .map_err(|e| e.with_token_location("", offset, &self.text[offset..end]))?;
            self.cursor = end;
            duration
        } else {
            let (bar, next) = self.location();
            if !((&self.at - bar) / &self.interval).is_integer() {
                return Err(self.error(offset, "tuplet must start at an interval boundary"));
            }
            self.interval.clone().min(next - &self.at)
        };
        let unit = &duration / q(i64::try_from(tokens.len()).expect("token count"), 1);
        let group = &self.at - self.start;
        for (token, token_offset) in tokens {
            self.cells.push(GridCell {
                at: &self.at - self.start,
                duration: unit.clone(),
                token,
                token_offset,
                tuplet: Some((group.clone(), duration.clone())),
            });
            self.at += &unit;
        }
        Ok(())
    }

    fn token(&mut self, ch: char) -> Result<()> {
        let offset = self.cursor;
        if ch == ']' {
            return Err(self.error(offset, "unexpected closing bracket"));
        }
        let end = if self.drums {
            offset + ch.len_utf8()
        } else if ch == '(' {
            let Some(close) = self.text[offset..].find(')') else {
                return Err(self.error(offset, "unclosed chord"));
            };
            let after = offset + close + 1;
            self.text[after..]
                .find(|c: char| c.is_whitespace() || matches!(c, '|' | '[' | ']'))
                .map_or(self.text.len(), |i| after + i)
        } else {
            self.text[offset..]
                .find(|c: char| c.is_whitespace() || matches!(c, '|' | '[' | ']'))
                .map_or(self.text.len(), |i| offset + i)
        };
        let raw = &self.text[offset..end];
        let legato = raw.ends_with('~');
        let body = raw.strip_suffix('~').unwrap_or(raw);
        let (token, duration) = if let Some((body, len)) = body.rsplit_once(':') {
            if self.drums {
                return Err(self.error(offset, "drum tokens cannot specify a length"));
            }
            (
                format!("{body}{}", if legato { "~" } else { "" }),
                token_length(len).map_err(|e| e.with_token_location("", offset, raw))?,
            )
        } else {
            (raw.to_owned(), q(1, 4))
        };
        self.cells.push(GridCell {
            at: &self.at - self.start,
            duration: duration.clone(),
            token,
            token_offset: offset,
            tuplet: None,
        });
        self.at += duration;
        self.cursor = end;
        Ok(())
    }
}

fn token_length(text: &str) -> Result<Quarter> {
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit() || c == b'/') {
        return Err(Error::new(
            "",
            "expected a positive integer or fraction token length",
        ));
    }
    let length = super::time::rational(&serde_json::Value::String(text.into()), "")?;
    if length <= q(0, 1) {
        return Err(Error::new("", "token length must be positive"));
    }
    Ok(length / q(4, 1))
}

/// One chord of a `chords` bar: its nominal offset in the bar and the offset
/// after applying `<` anticipation (one step earlier per `<`).
pub(super) struct ChordSlot {
    pub(super) chord: Option<Chord>,
    pub(super) offset: Quarter,
    pub(super) actual: Quarter,
}

fn split_chord_length(rest: &str) -> (String, Option<Quarter>) {
    if let Some(index) = rest.rfind(':') {
        let (prefix, suffix) = rest.split_at(index);
        let suffix = &suffix[1..];
        if !prefix.is_empty()
            && !suffix.is_empty()
            && suffix.bytes().all(|c| c.is_ascii_digit() || c == b'/')
            && chord(prefix).is_ok()
            && let Ok(length) = token_length(suffix)
        {
            return (prefix.to_owned(), Some(length));
        }
    }
    (rest.to_owned(), None)
}

#[allow(clippy::too_many_lines)]
pub(super) fn chords_bar(
    text: &str,
    bar_length: &Quarter,
    interval: &Quarter,
) -> Result<Vec<ChordSlot>> {
    enum Entry {
        Chord {
            chord: Option<Chord>,
            length: Option<Quarter>,
            anticipation: usize,
        },
        Assertion,
    }
    let mut entries = Vec::new();
    for token in text.split_whitespace() {
        let offset = token.as_ptr() as usize - text.as_ptr() as usize;
        if token == "|" {
            entries.push(Entry::Assertion);
            continue;
        }
        let anticipation = token.bytes().take_while(|c| *c == b'<').count();
        let rest = &token[anticipation..];
        if rest.is_empty() {
            return Err(Error::new("", "expected chord after anticipation"));
        }
        let (text, length) = split_chord_length(rest);
        let chord = chord(&text).map_err(|error| error.with_token_location("", offset, token))?;
        entries.push(Entry::Chord {
            chord,
            length,
            anticipation,
        });
    }
    let chords: Vec<&Entry> = entries
        .iter()
        .filter(|e| matches!(e, Entry::Chord { .. }))
        .collect();
    if chords.is_empty() {
        return Err(Error::new("", "chords bar requires at least one chord"));
    }
    let explicit = chords.iter().any(|entry| {
        matches!(
            entry,
            Entry::Chord {
                length: Some(_),
                ..
            }
        )
    });
    let mut offsets = Vec::with_capacity(chords.len());
    if explicit {
        let mut cursor = q(0, 1);
        for entry in &chords {
            let Entry::Chord { length, .. } = entry else {
                unreachable!("filtered chords")
            };
            let Some(length) = length else {
                return Err(Error::new(
                    "",
                    "every chord must specify a length when one chord does",
                ));
            };
            offsets.push(cursor.clone());
            cursor += length;
        }
        if cursor != *bar_length {
            return Err(Error::new("", "chord lengths must sum to the bar length"));
        }
    } else {
        let unit = bar_length / q(i64::try_from(chords.len()).expect("chord count"), 1);
        let mut cursor = q(0, 1);
        for _ in &chords {
            offsets.push(cursor.clone());
            cursor += &unit;
        }
    }
    let mut slots = Vec::with_capacity(chords.len());
    let mut index = 0;
    let mut assertion = false;
    for entry in &entries {
        match entry {
            Entry::Assertion => {
                if index == 0 || index >= offsets.len() || assertion {
                    return Err(Error::new(
                        "",
                        "boundary assertion must occur between chord tokens",
                    ));
                }
                if !(&offsets[index] / interval).is_integer() {
                    return Err(Error::new(
                        "",
                        "boundary assertion is not at the requested boundary",
                    ));
                }
                assertion = true;
            }
            Entry::Chord {
                chord,
                anticipation,
                ..
            } => {
                let offset = offsets[index].clone();
                slots.push(ChordSlot {
                    chord: chord.clone(),
                    actual: &offset
                        - &q(i64::try_from(*anticipation).expect("anticipation count"), 4),
                    offset,
                });
                index += 1;
                assertion = false;
            }
        }
    }
    if assertion {
        return Err(Error::new(
            "",
            "boundary assertion must occur between chord tokens",
        ));
    }
    Ok(slots)
}

/// One cell of a `pedal` bar: `p` presses, `-` holds, `.` releases.
pub(super) struct PedalCell {
    pub(super) at: Quarter,
    pub(super) mark: char,
    pub(super) token_offset: usize,
}

pub(super) fn pedal_bar(
    text: &str,
    bar_length: &Quarter,
    interval: &Quarter,
) -> Result<Vec<PedalCell>> {
    let steps = bar_length / &q(1, 4);
    if !steps.is_integer() {
        return Err(Error::new("", "pedal bar must align to sixteenth steps"));
    }
    let mut cells = Vec::new();
    let mut assertion = false;
    for (position, ch) in text.char_indices() {
        if ch.is_whitespace() {
            continue;
        }
        if ch == '|' {
            let follows = text[position + 1..]
                .chars()
                .any(|c| matches!(c, 'p' | '-' | '.'));
            let at = q(i64::try_from(cells.len()).unwrap_or(i64::MAX), 4);
            if cells.is_empty() || assertion || !follows || !(&at / interval).is_integer() {
                return Err(Error::new(
                    "",
                    "boundary assertion must occur between pedal cells at an interval boundary",
                ));
            }
            assertion = true;
            continue;
        }
        if !matches!(ch, 'p' | '-' | '.') {
            return Err(
                Error::new("", "pedal cells must be p, -, or .").with_token_location(
                    "",
                    position,
                    &ch.to_string(),
                ),
            );
        }
        cells.push(PedalCell {
            at: q(i64::try_from(cells.len()).expect("pedal cell count"), 4),
            mark: ch,
            token_offset: position,
        });
        assertion = false;
    }
    if assertion {
        return Err(Error::new(
            "",
            "boundary assertion must occur between pedal cells at an interval boundary",
        ));
    }
    if Quarter::from_integer(cells.len().into()) != steps {
        return Err(Error::new(
            "",
            "pedal pattern length must equal the bar length",
        ));
    }
    Ok(cells)
}

pub(super) struct Span {
    pub(super) at: Quarter,
    pub(super) duration: Quarter,
    pub(super) token: String,
    pub(super) source_path: Option<String>,
    pub(super) token_offset: Option<usize>,
    pub(super) source_bar: Option<usize>,
    unit: Quarter,
    pub(super) shift: Quarter,
}

pub(super) fn articulate(
    mut notes: Vec<Span>,
    gate: &Quarter,
    end: &Quarter,
    path: &str,
    settings: &serde_json::Value,
) -> Result<Vec<Span>> {
    let mut connections = Vec::with_capacity(notes.len());
    for span in &mut notes {
        let source_path = span.source_path.as_deref().unwrap_or(path);
        let token_error = |error: Error| {
            let error = if let Some(offset) = span.token_offset {
                error.with_token_location(source_path, offset, &span.token)
            } else {
                error.at(source_path)
            };
            error.with_score_position(span.at.clone(), span.source_bar)
        };
        let parsed = note(&span.token).map_err(token_error)?;
        let connected = parsed.legato;
        if !connected {
            let articulation = if parsed.staccato {
                Some(("staccato", q(1, 2)))
            } else if parsed.tenuto {
                Some(("tenuto", q(1, 1)))
            } else {
                None
            };
            let selected = if let Some((name, default)) = articulation {
                settings[name]
                    .get("gate")
                    .map_or(Ok(default), |v| super::time::rational(v, source_path))?
            } else {
                gate.clone()
            };
            span.duration *= selected;
        }
        connections.push(connected);
    }
    for i in 0..notes.len() {
        if connections[i] {
            let note = &notes[i];
            let source_path = note.source_path.as_deref().unwrap_or(path);
            let error = |message| {
                let error = Error::new(source_path, message);
                let error = if let Some(offset) = note.token_offset {
                    error.with_token_location(source_path, offset, &note.token)
                } else {
                    error
                };
                error.with_score_position(note.at.clone(), note.source_bar)
            };
            let next = notes
                .get(i + 1)
                .ok_or_else(|| error("legato has no following note"))?;
            if &note.at + &note.duration != next.at {
                return Err(error("legato cannot cross a rest or gap"));
            }
            let overlap = q(1, 64).min(next.unit.clone().min(next.duration.clone()) / q(4, 1));
            notes[i].duration = (&next.at + overlap).min(end.clone()) - &notes[i].at;
        }
    }
    Ok(notes)
}

#[derive(Clone)]
pub(super) struct PhraseCell {
    pub(super) at: Quarter,
    pub(super) duration: Quarter,
    pub(super) token: String,
    pub(super) source_path: String,
    pub(super) token_offset: usize,
    pub(super) source_item: usize,
    pub(super) shift: Quarter,
    pub(super) tuplet: Option<(Quarter, Quarter)>,
}

pub(super) fn spans_with_source(cells: Vec<PhraseCell>) -> Result<Vec<Span>> {
    let mut result: Vec<Span> = Vec::new();
    let mut active = false;
    for PhraseCell {
        at,
        duration: unit,
        token,
        source_path,
        token_offset,
        source_item: source_bar,
        shift,
        ..
    } in cells
    {
        let located_error = |message| {
            Error::new(&source_path, message)
                .with_token_location(&source_path, token_offset, &token)
                .with_score_position(at.clone(), Some(source_bar))
        };
        match token.as_str() {
            "-" => {
                if !active {
                    return Err(located_error("tie has no preceding note"));
                }
                let last = result.last_mut().expect("active note");
                if &last.at + &last.duration != at {
                    return Err(located_error("tie crosses an unnotated gap"));
                }
                last.duration = at + unit - &last.at;
            }
            "." => active = false,
            _ => {
                result.push(Span {
                    at,
                    duration: unit.clone(),
                    unit,
                    token,
                    source_path: Some(source_path),
                    token_offset: Some(token_offset),
                    source_bar: Some(source_bar),
                    shift,
                });
                active = true;
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_qualities_normalize_tones() {
        for (quality, expected) in [
            ("maj", vec![0, 4, 7]),
            ("m", vec![0, 3, 7]),
            ("dim", vec![0, 3, 6]),
            ("aug", vec![0, 4, 8]),
            ("maj7", vec![0, 4, 7, 11]),
            ("m7", vec![0, 3, 7, 10]),
            ("7", vec![0, 4, 7, 10]),
            ("m7b5", vec![0, 3, 6, 10]),
            ("dim7", vec![0, 3, 6, 9]),
            ("sus4", vec![0, 5, 7]),
            ("7sus4", vec![0, 5, 7, 10]),
        ] {
            let chord = chord(&format!("1:{quality}")).unwrap().unwrap();
            assert_eq!(
                chord.tones.iter().map(|t| t.semitones).collect::<Vec<_>>(),
                expected
            );
        }
        for (quality, expected) in [
            ("sus2", vec![0, 2, 7]),
            ("6", vec![0, 4, 7, 9]),
            ("m6", vec![0, 3, 7, 9]),
            ("mMaj7", vec![0, 3, 7, 11]),
            ("9", vec![0, 4, 7, 10, 14]),
            ("maj9", vec![0, 4, 7, 11, 14]),
            ("m9", vec![0, 3, 7, 10, 14]),
            ("11", vec![0, 4, 7, 10, 14, 17]),
            ("maj11", vec![0, 4, 7, 11, 14, 17]),
            ("m11", vec![0, 3, 7, 10, 14, 17]),
            ("13", vec![0, 4, 7, 10, 14, 17, 21]),
            ("maj13", vec![0, 4, 7, 11, 14, 17, 21]),
            ("m13", vec![0, 3, 7, 10, 14, 17, 21]),
            ("add9", vec![0, 4, 7, 14]),
            ("madd9", vec![0, 3, 7, 14]),
        ] {
            let parsed = chord(&format!("1:{quality}")).unwrap().unwrap();
            assert_eq!(
                parsed
                    .tones
                    .iter()
                    .map(|tone| tone.semitones)
                    .collect::<Vec<_>>(),
                expected,
                "{quality}"
            );
        }
        let altered = chord("1:7(b9,#9,#11,omit5,add13)").unwrap().unwrap();
        assert_eq!(
            altered
                .tones
                .iter()
                .map(|t| t.semitones)
                .collect::<Vec<_>>(),
            [0, 4, 10, 13, 15, 18, 21]
        );
        let direct = chord("1:(1,b3,5,b7,#11,bb13)").unwrap().unwrap();
        assert_eq!(direct.tones.last().unwrap().semitones, 19);
        for invalid in [
            "1:7(b5,omit5)",
            "1:7(foo)",
            "1:(14)",
            "1:()",
            "1:7(b9",
            "1:what",
            "1:(+3)",
            "1:(03)",
        ] {
            assert!(chord(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn chord_tone_roles_select_degrees_and_keep_compound_intervals() {
        let chord = chord("1:7(b9,#9)").unwrap().unwrap();
        assert!(chord_tone_interval(&chord, "9").is_err());
        assert_eq!(chord_tone_interval(&chord, "b9").unwrap(), 13);
        assert_eq!(chord_tone_interval(&chord, "#9'").unwrap(), 27);
        let direct = super::chord("1:(1,b3,5,b7,#11)/5").unwrap().unwrap();
        assert_eq!(chord_tone_interval(&direct, "#11'").unwrap(), 30);
        assert!(chord_tone_interval(&direct, "2").is_err());
    }

    #[test]
    fn inline_chords_parse_tones_marks_and_velocities() {
        let parsed = note("(3 5@80 7^)!@108").unwrap();
        assert_eq!(parsed.tones.len(), 3);
        assert!(parsed.staccato);
        assert!(!parsed.accent);
        assert_eq!(parsed.velocity, Some(108));
        assert!(!parsed.legato);
        assert!(note("(1 3)~").unwrap().legato);
        assert_eq!(parsed.tones[1].velocity, Some(80));
        assert!(parsed.tones[2].accent);
        let plain = note("(c1 c3 7,)").unwrap();
        assert_eq!(
            plain.tones.iter().map(|t| t.pitch).collect::<Vec<_>>(),
            [
                Pitch::ChordTone("1"),
                Pitch::ChordTone("3"),
                Pitch::Degree(-1)
            ]
        );
        for token in [
            "(1)",
            "(1 2",
            "((1 2) 3)",
            "(1 - 3)",
            "(1 . 3)",
            "(1! 3)",
            "(1 3:_)",
            "(1^ 3)^",
            "(1 3)~!",
            "(1 3)@0",
            "(1 3):x",
        ] {
            assert!(note(token).is_err(), "{token}");
        }
    }

    #[test]
    fn bar_lines_split_patterns_and_empty_bars_point_at_the_line() {
        assert_eq!(
            bars("x... | x... || .x..").unwrap(),
            [(0, "x... | x... "), (14, " .x..")]
        );
        for (text, line) in [
            ("|| x", Some(0)),
            ("x ||", Some(2)),
            ("x || || x", Some(5)),
            (" ", None),
        ] {
            let error = bars(text).unwrap_err();
            let located = error
                .context
                .and_then(|context| context.token_location)
                .map(|(offset, _)| offset);
            assert_eq!(located, line, "{text}");
        }
    }

    #[test]
    fn chords_bars_divide_equally_or_by_explicit_lengths_and_anticipate() {
        let bar = q(4, 1);
        let interval = q(1, 1);
        let slots = chords_bar("1:maj7 4:maj7", &bar, &interval).unwrap();
        assert_eq!(
            slots.iter().map(|s| s.offset.clone()).collect::<Vec<_>>(),
            [q(0, 1), q(2, 1)]
        );
        let slots = chords_bar("3:m7:8 | 6:m7:4 <2:m7:4", &bar, &interval).unwrap();
        assert_eq!(
            slots
                .iter()
                .map(|s| (s.offset.clone(), s.actual.clone()))
                .collect::<Vec<_>>(),
            [(q(0, 1), q(0, 1)), (q(2, 1), q(2, 1)), (q(3, 1), q(11, 4))]
        );
        assert_eq!(slots[2].chord.as_ref().unwrap().root, 2);
        let slots = chords_bar("1:7:16", &bar, &interval).unwrap();
        assert_eq!(slots.len(), 1);
        assert!(chords_bar("1:maj 4:maj:8", &bar, &interval).is_err());
        assert!(chords_bar("1:maj:8 4:maj:4", &bar, &interval).is_err());
        assert!(chords_bar("1:maj:6 4:maj:6 5:maj:6", &bar, &interval).is_err());
        assert!(chords_bar("| 1:maj", &bar, &interval).is_err());
        assert!(chords_bar("1:maj |", &bar, &interval).is_err());
        assert!(chords_bar("1:maj | | 4:maj", &bar, &interval).is_err());
        assert!(chords_bar("<", &bar, &interval).is_err());
    }

    #[test]
    fn pedal_bars_require_one_cell_per_step_without_tuplets() {
        let bar = q(4, 1);
        let interval = q(1, 1);
        let cells = pedal_bar("p--- ---- | p--- ----", &bar, &interval).unwrap();
        assert_eq!(cells.len(), 16);
        assert_eq!(cells[0].mark, 'p');
        assert_eq!(cells[8].mark, 'p');
        assert!(pedal_bar("p--- ----", &bar, &interval).is_err());
        assert!(pedal_bar("p-pa ---- p--- ----", &bar, &interval).is_err());
        assert!(pedal_bar("[pp]-- ---- ---- ----", &bar, &interval).is_err());
        assert!(pedal_bar("|p--- ---- p--- ----", &bar, &interval).is_err());
        assert!(pedal_bar("p-- | p----- ---- ----", &bar, &interval).is_err());
    }

    #[test]
    fn note_attributes_are_strict_and_legato_stays_within_the_next_note() {
        let note = note("bb3'@127~").unwrap();
        assert_eq!(note.tones.len(), 1);
        assert_eq!(
            (note.tones[0].pitch, note.velocity, note.legato),
            (Pitch::Degree(14), Some(127), true)
        );
        assert_eq!(super::note("1@1").unwrap().velocity, Some(1));
        let cell = |at: Quarter, token: &str| PhraseCell {
            at,
            duration: q(1, 128),
            token: token.into(),
            source_path: "line".into(),
            token_offset: 0,
            source_item: 1,
            shift: q(0, 1),
            tuplet: None,
        };
        let connected = articulate(
            spans_with_source(vec![
                cell(q(0, 1), "1~"),
                cell(q(1, 128), "3"),
                cell(q(1, 64), "-"),
            ])
            .unwrap(),
            &q(1, 1),
            &q(3, 128),
            "line",
            &serde_json::Value::Null,
        )
        .unwrap();
        assert_eq!(connected[0].duration, q(5, 512));
        for token in [
            "1@0", "1@128", "1@", "1@@80", "1~@80", "1@+80", "1~~", ".@80", "-~",
        ] {
            assert!(super::note(token).is_err(), "{token}");
        }
    }
}
