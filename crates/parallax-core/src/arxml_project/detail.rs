//! What an element of an ARXML project says, as an outline to read, and what differs
//! between two of them, in a few words.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use crate::convert::arxml::{COMMENTS, IDS};

type Object = Map<String, Value>;

/// The value of an XML element that holds only text, with its attributes.
fn leaf(value: &Value) -> Option<(&str, Option<&Object>)> {
    match value {
        Value::String(text) => Some((text, None)),
        Value::Object(map) => {
            let attributes = map.get("@attributes").and_then(Value::as_object);
            let text = match map.get("@content").map(|c| c.as_array().map(Vec::as_slice)) {
                None => "",
                Some(Some([only])) => only.as_object().filter(|o| o.len() == 1)?.get("@text")?.as_str()?,
                Some(_) => return None,
            };
            let known = map.keys().all(|k| k == "@attributes" || k == "@content");
            (known && attributes.is_some()).then_some((text, attributes))
        }
        _ => None,
    }
}

/// The items of unnamed content: the XML element and what is in it.
fn entry(item: &Value) -> Option<(&str, &Value)> {
    item.as_object()?.iter().next().map(|(tag, value)| (tag.as_str(), value))
}

fn content(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value.get("@content").and_then(Value::as_array).into_iter().flatten().filter_map(entry)
}

/// The last name of the definition that a configuration container or value is for.
fn definition(value: &Value) -> Option<&str> {
    let (_, value) = content(value).find(|(tag, _)| *tag == "DEFINITION-REF")?;
    super::name(leaf(value)?.0.trim()).into()
}

// ---- Outline ----

/// The structure as indented lines, `TAG: value`, without the brackets and the levels
/// that JSON needs. Whatever differs in the structure differs here as well.
pub(super) fn outline(value: &Value) -> String {
    let mut out = String::new();
    match value {
        // What the files say outside their packages: one entry each.
        Value::Array(files) => files.iter().for_each(|f| children(f, 0, None, &mut out)),
        _ => children(value, 0, None, &mut out),
    }
    out
}

fn line(out: &mut String, depth: usize, text: &str) {
    out.extend(std::iter::repeat_n("  ", depth));
    out.push_str(text);
    out.push('\n');
}

/// Text on one line, in quotes where its edges would not show.
fn shown(text: &str) -> String {
    let plain = !text.is_empty() && text.trim() == text && !text.starts_with('"') && !text.contains(char::is_control);
    if plain { text.to_owned() } else { Value::from(text).to_string() }
}

fn attributes(of: Option<&Object>) -> String {
    let plain = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || "-_./:+".contains(c));
    let one = |(key, value): (&String, &Value)| match value.as_str() {
        Some(v) if plain(v) => format!("{key}={v}"),
        _ => format!("{key}={value}"),
    };
    match of {
        Some(all) if !all.is_empty() => format!(" [{}]", all.iter().map(one).collect::<Vec<_>>().join(", ")),
        _ => String::new(),
    }
}

/// An XML element, `named` when its name is not among its children.
fn element(tag: &str, named: Option<&str>, value: &Value, depth: usize, out: &mut String) {
    if let (Some((text, attrs)), None) = (leaf(value), named) {
        let value = if text.is_empty() { String::new() } else { format!(" {}", shown(text)) };
        return line(out, depth, &format!("{tag}{}:{value}", attributes(attrs)));
    }
    let title = named.map(shown).or_else(|| definition(value).map(|d| format!("({})", shown(d))));
    line(out, depth, &title.map_or(tag.to_owned(), |t| format!("{tag} {t}")));
    children(value, depth + 1, named, out);
}

fn children(value: &Value, depth: usize, named: Option<&str>, out: &mut String) {
    let map = match value {
        Value::Object(map) => map,
        Value::String(text) if text.is_empty() => return,
        other => return line(out, depth, &format!("@text: {}", other.as_str().map_or(other.to_string(), shown))),
    };
    for (key, value) in map {
        match (key.as_str(), value) {
            ("@attributes", Value::Object(all)) => {
                for (key, value) in all {
                    line(out, depth, &format!("@{key}: {}", shown(value.as_str().unwrap_or_default())));
                }
            }
            ("@content" | "@before" | "@after", Value::Array(items)) => {
                for (tag, value) in items.iter().filter_map(entry) {
                    let own_name = tag == "SHORT-NAME" && named.is_some() && value.as_str() == named;
                    match tag {
                        _ if own_name => {}
                        "@text" | "@comment" | "@processingInstruction" => {
                            line(out, depth, &format!("{tag}: {}", shown(value.as_str().unwrap_or_default())))
                        }
                        _ => element(tag, None, value, depth, out),
                    }
                }
            }
            ("@named", Value::Object(kinds)) => {
                for (tag, names) in kinds {
                    for (name, value) in names.as_object().into_iter().flatten() {
                        element(tag, Some(name), value, depth, out);
                    }
                }
            }
            // Matched by target, which is in the value too.
            ("@references", Value::Object(kinds)) => {
                for (tag, targets) in kinds {
                    for value in targets.as_object().into_iter().flatten().map(|(_, v)| v) {
                        element(tag, None, value, depth, out);
                    }
                }
            }
            (COMMENTS, Value::Array(all)) => {
                for comment in all {
                    line(out, depth, &format!("@comment: {}", shown(comment.as_str().unwrap_or_default())));
                }
            }
            ("@definitions", Value::Array(all)) => {
                for (i, one) in all.iter().enumerate() {
                    line(out, depth, &format!("@definition {}", i + 1));
                    children(one, depth + 1, None, out);
                }
            }
            (tag, value) => element(tag, None, value, depth, out),
        }
    }
}

// ---- What differs ----

/// One difference: what, and its value on each side that has it.
struct Difference {
    what: String,
    sides: [Option<String>; 2],
    /// Only a UUID, timestamp or checksum.
    id: bool,
}

/// The differences between two structures in a few words, `LENGTH 3 → 7`, and whether
/// they are only in UUIDs, timestamps and checksums.
pub(super) fn brief(left: &Value, right: &Value) -> (String, bool) {
    const SHOWN: usize = 3;
    let mut all = Differences::default();
    all.compare(left, right, "");
    let mut found = all.found;
    let ids = !found.is_empty() && found.iter().all(|d| d.id);
    if ids {
        return ("only UUIDs, timestamps or checksums".into(), true);
    }
    found.retain(|d| !d.id);
    let mut parts: Vec<String> = found.iter().take(SHOWN).map(Difference::describe).collect();
    if found.len() > SHOWN {
        parts.push(format!("{} more", found.len() - SHOWN));
    }
    (parts.join(", "), false)
}

impl Difference {
    fn describe(&self) -> String {
        let what = &self.what;
        match &self.sides {
            [Some(l), Some(r)] => {
                // Of two paths the names are enough, unless they are the same.
                let short = |t: &str| t.starts_with('/').then(|| super::name(t.trim()).to_owned());
                let (l, r) = match (short(l), short(r)) {
                    (Some(a), Some(b)) if a != b => (a, b),
                    _ => (l.clone(), r.clone()),
                };
                format!("{what} {} → {}", cut(&l), cut(&r))
            }
            [Some(v), None] | [None, Some(v)] => {
                let change = if self.sides[0].is_some() { "removed" } else { "added" };
                let value = if v.trim().is_empty() { String::new() } else { format!(" {}", cut(v)) };
                format!("{change} {what}{value}")
            }
            [None, None] => what.clone(),
        }
    }
}

/// A value short enough for a list, on one line.
fn cut(text: &str) -> String {
    const LONG: usize = 48;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.chars().count() {
        0 => "(empty)".into(),
        n if n > LONG => format!("…{}", text.chars().skip(n - LONG + 1).collect::<String>()),
        _ => text,
    }
}

/// What the list says about a part that only one side has.
fn value_of(value: &Value) -> String {
    match leaf(value) {
        Some((text, _)) => text.to_owned(),
        None => content(value)
            .filter(|(tag, _)| matches!(*tag, "SHORT-NAME" | "VALUE" | "VALUE-REF"))
            .find_map(|(_, v)| leaf(v))
            .map(|(text, _)| text.to_owned())
            .unwrap_or_default(),
    }
}

/// The members of two objects side by side, by name.
fn members<'a>(l: Option<&'a Value>, r: Option<&'a Value>) -> BTreeMap<&'a str, [Option<&'a Value>; 2]> {
    let mut out = BTreeMap::<&str, [Option<&Value>; 2]>::new();
    for (side, value) in [l, r].into_iter().enumerate() {
        for (key, value) in value.and_then(Value::as_object).into_iter().flatten() {
            out.entry(key).or_default()[side] = Some(value);
        }
    }
    out.retain(|_, [l, r]| l != r);
    out
}

/// Collects what differs, with the names of the parts around it.
#[derive(Default)]
struct Differences<'a> {
    names: Vec<&'a str>,
    found: Vec<Difference>,
}

impl<'a> Differences<'a> {
    fn add(&mut self, what: String, sides: [Option<String>; 2]) {
        self.found.push(Difference { what, sides, id: false });
    }

    /// `of` with the innermost names around it: `Speed/LENGTH`.
    fn label(&self, of: &str) -> String {
        let near = self.names[self.names.len().saturating_sub(2)..].join("/");
        match (near.is_empty(), of) {
            (true, _) => of.to_owned(),
            // The value of a configuration parameter goes by the parameter.
            (false, "" | "VALUE" | "VALUE-REF") => near,
            _ => format!("{near}/{of}"),
        }
    }

    fn compare(&mut self, l: &'a Value, r: &'a Value, tag: &str) {
        if l == r {
            return;
        }
        match [l, r].map(|v| v.get("@definitions").is_some()) {
            [false, false] => {}
            [true, false] => return self.add("contradicting definitions on the left".into(), [None, None]),
            [false, true] => return self.add("contradicting definitions on the right".into(), [None, None]),
            [true, true] => return self.add("contradicting definitions on both sides".into(), [None, None]),
        }
        if let (Some((lt, _)), Some((rt, _))) = (leaf(l), leaf(r)) {
            self.attributes(l.get("@attributes"), r.get("@attributes"), tag);
            if lt != rt {
                self.add(self.label(tag), [Some(lt.into()), Some(rt.into())]);
            }
            return;
        }
        // Parameters and references of a configuration all have the same few tags.
        let parameter = definition(l).filter(|d| {
            definition(r) == Some(d) && (tag.ends_with("-PARAM-VALUE") || tag.ends_with("-REFERENCE-VALUE"))
        });
        self.names.extend(parameter);
        for (key, [a, b]) in members(Some(l), Some(r)) {
            let items = |v: Option<&'a Value>| v.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            match key {
                "@attributes" => self.attributes(a, b, tag),
                "@content" | "@before" | "@after" => self.items(items(a), items(b), tag),
                "@named" | "@references" => {
                    for (tag, [a, b]) in members(a, b) {
                        for (name, sides) in members(a, b) {
                            match sides {
                                [Some(a), Some(b)] if key == "@named" => {
                                    self.names.push(name);
                                    self.compare(a, b, "");
                                    self.names.pop();
                                }
                                [Some(a), Some(b)] => self.compare(a, b, tag),
                                sides => {
                                    let text = |v: &Value| if key == "@named" { name.to_owned() } else { value_of(v) };
                                    self.add(self.label(tag), sides.map(|v| v.map(text)));
                                }
                            }
                        }
                    }
                }
                COMMENTS => self.add("comments".into(), [None, None]),
                // Text on one side, elements on the other; or the files' own entries.
                _ => match (a, b) {
                    (Some(a), Some(b)) => self.compare(a, b, key),
                    _ => self.add(self.label(key), [a, b].map(|v| v.map(value_of))),
                },
            }
        }
        if !(l.is_object() && r.is_object()) {
            self.add(self.label(tag), [None, None]);
        }
        if parameter.is_some() {
            self.names.pop();
        }
    }

    fn attributes(&mut self, l: Option<&'a Value>, r: Option<&'a Value>, tag: &str) {
        for (key, sides) in members(l, r) {
            let what = self.label(format!("{tag} {key}").trim_start());
            let sides = sides.map(|v| v.and_then(Value::as_str).map(str::to_owned));
            self.found.push(Difference { what, sides, id: IDS.contains(&key) });
        }
    }

    /// Unnamed content: what both sides have is left out, and the rest compared kind by
    /// kind, so that one entry more is one difference wherever it is.
    fn items(&mut self, l: &'a [Value], r: &'a [Value], tag: &str) {
        // How many more of an entry the left side has.
        let mut more: HashMap<String, i64> = HashMap::new();
        let texts = [l, r].map(|side| side.iter().map(Value::to_string).collect::<Vec<_>>());
        for (side, by) in texts.iter().zip([1, -1]) {
            side.iter().for_each(|t| *more.entry(t.clone()).or_default() += by);
        }
        let mut only = |side: usize, sign: i64| -> Vec<&'a Value> {
            let mut out = Vec::new();
            for (item, text) in [l, r][side].iter().zip(&texts[side]) {
                let n = more.get_mut(text).expect("counted above");
                if *n * sign > 0 {
                    *n -= sign;
                    out.push(item);
                }
            }
            out
        };
        let (left, mut right) = (only(0, 1), only(1, -1));
        if left.is_empty() && right.is_empty() {
            return self.add(format!("order of {}", self.label(tag)).trim_end().to_owned(), [None, None]);
        }
        let kind = |item: &'a Value| entry(item).map(|(tag, value)| (tag, definition(value)));
        for item in left {
            let other = right.iter().position(|r| kind(r) == kind(item)).map(|at| right.remove(at));
            self.item([Some(item), other]);
        }
        right.into_iter().for_each(|item| self.item([None, Some(item)]));
    }

    fn item(&mut self, sides: [Option<&'a Value>; 2]) {
        let sides = sides.map(|v| v.and_then(entry));
        let Some((tag, value)) = sides[0].or(sides[1]) else { return };
        match (tag, sides) {
            ("@comment", _) => self.add("comments".into(), [None, None]),
            ("@text" | "@processingInstruction", _) => {
                self.add(self.label("text"), sides.map(|v| v.and_then(|(_, v)| v.as_str()).map(str::to_owned)))
            }
            (_, [Some((_, l)), Some((_, r))]) => self.compare(l, r, tag),
            _ => self.add(self.label(definition(value).unwrap_or(tag)), sides.map(|v| v.map(|(_, v)| value_of(v)))),
        }
    }
}
