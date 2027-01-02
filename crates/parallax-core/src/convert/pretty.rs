//! Re-indenting XML and JSON so that minified files diff line by line.

use quick_xml::events::Event;
use quick_xml::reader::Reader;
use quick_xml::writer::Writer;

use crate::{Error, Result};

/// Deeper levels are indented like this one. Indenting every level of a file that
/// nests 20,000 deep makes gigabytes of spaces out of 140 KB.
const MAX_INDENT: usize = 64;

fn new_line(out: &mut Vec<u8>, depth: usize) {
    out.push(b'\n');
    out.resize(out.len() + 2 * depth.min(MAX_INDENT), b' ');
}

pub fn xml(text: &str) -> Result<String> {
    // Only whitespace between elements is dropped; text keeps its spaces, also
    // around entity references (`trim_text` would turn `a &amp; b` into `a&amp;b`).
    let mut reader = Reader::from_str(text);
    let mut writer = Writer::new(Vec::with_capacity(text.len() + text.len() / 4));
    let (mut depth, mut at_break) = (0usize, false);
    loop {
        let event = match reader.read_event().map_err(|e| Error::Unsupported(format!("XML: {e}")))? {
            Event::Eof => break,
            Event::Text(t) if t.trim_ascii().is_empty() => continue,
            event => event,
        };
        // Text stays on the line of what is around it; anything else starts one.
        let inline = matches!(event, Event::Text(_) | Event::CData(_));
        let opens = matches!(event, Event::Start(_));
        if matches!(event, Event::End(_)) {
            depth = depth.saturating_sub(1);
        }
        if at_break && !inline {
            new_line(writer.get_mut(), depth);
        }
        writer.write_event(event).map_err(|e| Error::Unsupported(format!("XML: {e}")))?;
        depth += usize::from(opens);
        at_break = !inline;
    }
    let mut out = String::from_utf8(writer.into_inner()).map_err(|e| Error::Unsupported(e.to_string()))?;
    out.push('\n');
    Ok(out)
}

/// The JSON text with one value per line. Numbers are copied as they are written:
/// as 64-bit values, two that differ in their last digits would look the same.
pub fn json(data: &[u8]) -> Result<String> {
    let text = crate::text::decode(data).text;
    serde_json::from_str::<serde::de::IgnoredAny>(&text).map_err(|e| Error::Unsupported(format!("JSON: {e}")))?;
    let mut out = Vec::with_capacity(text.len() + text.len() / 2);
    let mut depth = 0usize;
    let mut tokens = JsonTokens { text: &text, at: 0 }.peekable();
    while let Some(token) = tokens.next() {
        match token {
            "{" | "[" => {
                out.extend_from_slice(token.as_bytes());
                if let Some(end) = tokens.next_if(|t| matches!(*t, "}" | "]")) {
                    out.extend_from_slice(end.as_bytes());
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            "}" | "]" => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.extend_from_slice(token.as_bytes());
            }
            "," => {
                out.push(b',');
                new_line(&mut out, depth);
            }
            ":" => out.extend_from_slice(b": "),
            // Escapes that are not needed are written as the characters they stand for.
            _ if token.contains('\\') => {
                let plain = serde_json::from_str::<String>(token).and_then(|s| serde_json::to_string(&s));
                out.extend_from_slice(plain.as_deref().unwrap_or(token).as_bytes());
            }
            _ => out.extend_from_slice(token.as_bytes()),
        }
    }
    out.push(b'\n');
    String::from_utf8(out).map_err(|e| Error::Unsupported(e.to_string()))
}

/// The tokens of valid JSON text: punctuation, strings with their quotes, and
/// numbers and names as they are written.
struct JsonTokens<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Iterator for JsonTokens<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.text.as_bytes();
        while bytes.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
        let start = self.at;
        match bytes.get(start)? {
            b'{' | b'}' | b'[' | b']' | b',' | b':' => self.at += 1,
            b'"' => {
                self.at += 1;
                while let Some(&c) = bytes.get(self.at) {
                    self.at += if c == b'\\' { 2 } else { 1 };
                    if c == b'"' {
                        break;
                    }
                }
            }
            _ => {
                while bytes.get(self.at).is_some_and(|c| !c.is_ascii_whitespace() && !b"{}[],:\"".contains(c)) {
                    self.at += 1;
                }
            }
        }
        self.text.get(start..self.at.min(bytes.len()))
    }
}

/// Whether two JSON files hold the same data, whatever their formatting and key
/// order; `None` when one is not JSON. Numbers count with every digit (and `1` is
/// not `1.0`), although values of 64 bits cannot tell them apart. Files where an
/// object has a key twice are the same only when nothing but spacing differs: values
/// keep one of the two.
pub fn same_json(left: &[u8], right: &[u8]) -> Option<bool> {
    let parse = |data: &[u8]| serde_json::from_slice::<serde_json::Value>(data).ok();
    if parse(left)? != parse(right)? {
        return Some(false);
    }
    if [left, right].into_iter().any(has_repeated_key) {
        let tokens = |data| std::str::from_utf8(data).ok().map(|text| JsonTokens { text, at: 0 });
        return Some(tokens(left)?.eq(tokens(right)?));
    }
    // The values have the same types at each place, so numbers turned into strings
    // cannot be taken for strings of the other side.
    let exact = |data: &[u8]| parse(quoted_numbers(data)?.as_bytes());
    if [left, right].into_iter().any(has_long_number) { Some(exact(left)? == exact(right)?) } else { Some(true) }
}

/// Whether a number has more digits than a 64-bit float surely keeps, an exponent
/// that may be out of its range, or a sign that a zero does not show.
fn has_long_number(data: &[u8]) -> bool {
    std::str::from_utf8(data).is_ok_and(|text| {
        JsonTokens { text, at: 0 }
            .any(|t| is_number(t) && (t.len() > 15 || t.contains(['e', 'E']) || t.starts_with("-0")))
    })
}

fn has_repeated_key(data: &[u8]) -> bool {
    use std::borrow::Cow;
    let Ok(text) = std::str::from_utf8(data) else { return false };
    // The keys seen in each open object; an array has none.
    let mut open: Vec<Option<std::collections::HashSet<Cow<str>>>> = Vec::new();
    let mut last = "";
    for token in (JsonTokens { text, at: 0 }) {
        match token {
            "{" => open.push(Some(Default::default())),
            "[" => open.push(None),
            "}" | "]" => drop(open.pop()),
            ":" => {
                // Two spellings of a key are the same key.
                let key = match last.contains('\\') {
                    true => {
                        serde_json::from_str::<String>(last).map_or(Cow::Borrowed(last), |k| format!("\"{k}\"").into())
                    }
                    false => Cow::Borrowed(last),
                };
                if open.last_mut().and_then(Option::as_mut).is_some_and(|keys| !keys.insert(key)) {
                    return true;
                }
            }
            _ => {}
        }
        last = token;
    }
    false
}

fn is_number(token: &str) -> bool {
    token.starts_with(|c: char| c == '-' || c.is_ascii_digit())
}

/// The JSON text with each number as a string of its exact decimal value.
fn quoted_numbers(data: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for token in (JsonTokens { text, at: 0 }) {
        if is_number(token) {
            let whole = !token.contains(['.', 'e', 'E']);
            let value = super::dcm::number(token).unwrap_or_else(|| token.to_string());
            out.push_str(&format!("\"{value}{}\"", if whole { "" } else { " decimal" }));
        } else {
            out.push_str(token);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn indents() {
        let x = super::xml("<a><b x=\"1\">t &amp; u</b><c/></a>").unwrap();
        assert_eq!(x, "<a>\n  <b x=\"1\">t &amp; u</b>\n  <c/>\n</a>\n");
        let j = super::json(br#"{"z":1,"a":[1,2]}"#).unwrap();
        assert_eq!(j, "{\n  \"z\": 1,\n  \"a\": [\n    1,\n    2\n  ]\n}\n");
    }

    #[test]
    fn json_is_printed_as_serde_does_but_with_its_numbers() {
        let text = r#" {"a":[], "b":{ }, "c":[{"d":"x\"],{y\\"},"\u00e9\n"], "e":null,"f":[[true]]} "#;
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(super::json(text.as_bytes()).unwrap(), serde_json::to_string_pretty(&value).unwrap() + "\n");
        let big = super::json(b"[18446744073709551617,0.10000000000000000001,1.0]").unwrap();
        assert_eq!(big, "[\n  18446744073709551617,\n  0.10000000000000000001,\n  1.0\n]\n");
        assert!(super::json(b"{\"a\":1,}").is_err());
    }

    #[test]
    fn json_numbers_count_with_every_digit() {
        let same = |a: &str, b: &str| super::same_json(a.as_bytes(), b.as_bytes());
        assert_eq!(same(r#"{"a":1,"b":[2.50]}"#, r#"{ "b": [2.5], "a": 1 }"#), Some(true));
        assert_eq!(same(r#"{"a":18446744073709551616,"b":1}"#, r#"{"b":1,"a":18446744073709551616}"#), Some(true));
        assert_eq!(same("[18446744073709551616]", "[18446744073709551617]"), Some(false));
        assert_eq!(same("[-9223372036854775809]", "[-9223372036854775810]"), Some(false));
        assert_eq!(same("[0.1]", "[0.10000000000000000001]"), Some(false));
        assert_eq!(same("[1]", "[1.0]"), Some(false));
        assert_eq!(same("[1]", "[\"1\"]"), Some(false));
        assert_eq!(same("[1e3,1.0]", "[1000.0,1.0]"), Some(true));
        assert_eq!(same("[1", "[1"), None);
        assert_eq!(same("[0.0]", "[-0.0]"), same("[0.0,1e9]", "[-0.0,1e9]"));
        assert_eq!(same(r#"{"x":0,"x":2}"#, r#"{"x":1,"x":2}"#), Some(false));
        assert_eq!(same(r#"{"x":0,"x":2}"#, r#"{ "x": 0, "x": 2 }"#), Some(true));
        assert_eq!(same(r#"{"x":0,"\u0078":2}"#, r#"{"x":2}"#), Some(false));
        assert_eq!(same(r#"[{"x":1},{"x":{"x":1}}]"#, r#"[ {"x":1}, {"x":{"x":1}} ]"#), Some(true));
    }

    /// Indentation must not make gigabytes out of a small file of many levels.
    #[test]
    fn deep_nesting_stays_small() {
        let n = 20_000;
        let out = super::xml(&format!("{}x{}", "<a>".repeat(n), "</a>".repeat(n))).unwrap();
        assert!(out.len() < n * 2 * 150, "{}", out.len());
        let out = super::json(format!("{}1{}", "[".repeat(n), "]".repeat(n)).as_bytes());
        assert!(out.is_err() || out.unwrap().len() < n * 2 * 150);
    }
}
