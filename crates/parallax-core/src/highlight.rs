//! Syntax highlighting for the visible part of a document.
//!
//! Uses syntect with the extended grammar set of `bat` (TypeScript, TOML,
//! Dockerfile, … on top of the Sublime defaults) and Oniguruma, the regex engine
//! the grammars are written for and about 3.5 times faster than fancy-regex.
//! Highlighted lines are kept; an edit re-parses only until the parser is back in
//! the state it had before, usually a few lines on. Parser state is check-pointed
//! every [`CHECKPOINT_EVERY`] lines, so scrolling anywhere in a large file only
//! parses from the nearest checkpoint instead of from the top, and where the last
//! pass stopped, so scrolling on parses only the lines that come into view. A jump
//! far past the parsed region starts a fresh parse shortly before the target
//! instead, which is exact for almost all code and keeps the first paint fast;
//! scrolling on from there extends that parse and keeps checking it against
//! parses that started later, so a wrong start does not colour the rest wrong.
//!
//! Extra grammars for automotive and embedded formats (A2L, DBC, Intel HEX,
//! S-record), for FreeMarker templates, Conan files, oAW Xpand, Xtend and Check and for the
//! generated content views live in `src/syntaxes`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::LazyLock;

use serde::Serialize;
use syntect::highlighting::{Color, HighlightIterator, HighlightState, Highlighter, Theme};
use syntect::parsing::{ParseState, ScopeStack, SyntaxDefinition, SyntaxReference, SyntaxSet};

use crate::text::{TextDoc, utf16_len};

const CHECKPOINT_EVERY: usize = 32;
/// Lines longer than this (minified code) are shown without highlighting.
const MAX_LINE_LEN: usize = 5_000;
/// Documents larger than this are shown without highlighting.
pub const MAX_DOC_BYTES: usize = 32 * 1024 * 1024;

/// Parsing more than this many lines to reach a far target is replaced by a fresh
/// parse [`RESYNC_LINES`] before it.
const FAR_JUMP: usize = 3_000;
const RESYNC_LINES: usize = 200;
/// Lines a resynced run gains above the target when scrolling up out of it, so
/// that not every step up has to resync again.
const RUN_UP_LINES: usize = 64;
/// Every so many lines a run starts another witness, see [`Run::witnesses`].
const WITNESS_EVERY: usize = 64;
/// Two parses agree when they coloured this many lines before a point the same.
const AGREE_LINES: usize = 32;

const CUSTOM_SYNTAXES: &[&str] = &[
    include_str!("syntaxes/config-definitions.sublime-syntax"),
    include_str!("syntaxes/a2l.sublime-syntax"),
    include_str!("syntaxes/dbc.sublime-syntax"),
    include_str!("syntaxes/intel-hex.sublime-syntax"),
    include_str!("syntaxes/srec.sublime-syntax"),
    include_str!("syntaxes/freemarker.sublime-syntax"),
    include_str!("syntaxes/html-freemarker.sublime-syntax"),
    include_str!("syntaxes/xml-freemarker.sublime-syntax"),
    include_str!("syntaxes/conan.sublime-syntax"),
    include_str!("syntaxes/xtend-oaw.sublime-syntax"),
    include_str!("syntaxes/check-oaw.sublime-syntax"),
    include_str!("syntaxes/xpand.sublime-syntax"),
    include_str!("syntaxes/parallax-views.sublime-syntax"),
];

/// Extensions the bundled grammars do not list.
const EXTENSION_ALIASES: &[(&str, &str)] = &[("psgi", "Perl"), ("pyw", "Python")];

/// XML dialects that the bundled XML grammar does not list.
const XML_EXTENSIONS: &[&str] = &[
    "arxml", "odx", "odx-d", "odx-c", "odx-v", "odx-f", "odx-fd", "odx-e", "odx-cs", "odx-m", "cdd", "cdfx", "fibex",
    "xdm", "epc", "ecuc", "svg", "xsd", "xsl", "xslt", "xaml", "plist", "resx", "nuspec", "props", "targets", "csproj",
    "vcxproj", "xlf", "wsdl", "kml", "gpx", "xmi", "uml", "aird", "launch", "mwe", "oaw", "xml",
];

/// The extensions and file names the bundled XML grammar lists itself (a test
/// checks that they are these).
const XML_GRAMMAR_NAMES: &[&str] = &["xml", "xsd", "xslt", "tld", "dtml", "rng", "rss", "opml", "svg", "xaml"];

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let mut builder = two_face::syntax::extra_newlines().into_builder();
    for source in CUSTOM_SYNTAXES {
        builder.add(SyntaxDefinition::load_from_str(source, true, None).expect("bundled syntax definitions are valid"));
    }
    builder.build()
});
static THEMES: LazyLock<two_face::theme::EmbeddedLazyThemeSet> = LazyLock::new(two_face::theme::extra);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThemeKind {
    #[default]
    Dark,
    Light,
}

fn theme(kind: ThemeKind) -> &'static Theme {
    use two_face::theme::EmbeddedThemeName as N;
    THEMES.get(match kind {
        ThemeKind::Dark => N::OneHalfDark,
        ThemeKind::Light => N::OneHalfLight,
    })
}

/// A highlighted range of a line: start and end in UTF-16 units, colour as `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Span(pub u32, pub u32, pub u32);

/// Picks a grammar by file name (`Makefile`), extension, then first line (`#!/bin/sh`).
pub fn detect_syntax(path: &str, first_line: &str) -> Option<&'static SyntaxReference> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ss = &*SYNTAXES;
    let ext = name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    if name.eq_ignore_ascii_case("conan.lock") {
        return ss.find_syntax_by_name("JSON");
    }
    ss.find_syntax_by_extension(name)
        .or_else(|| ext.as_deref().and_then(|ext| ss.find_syntax_by_extension(ext)))
        .or_else(|| ext.as_deref().filter(|e| XML_EXTENSIONS.contains(e)).and_then(|_| ss.find_syntax_by_name("XML")))
        .or_else(|| {
            let ext = ext.as_deref()?;
            EXTENSION_ALIASES.iter().find(|(e, _)| *e == ext).and_then(|(_, s)| ss.find_syntax_by_name(s))
        })
        .or_else(|| ss.find_syntax_by_first_line(first_line))
        .filter(|s| s.name != "Plain Text")
}

/// Whether a file name denotes XML, including dialects like ARXML or ODX. Answered
/// without the grammars, which take a quarter of a second to load: a comparison of
/// two small files needs nothing else of them.
pub fn is_xml_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    XML_EXTENSIONS.iter().chain(XML_GRAMMAR_NAMES).any(|e| ext.eq_ignore_ascii_case(e))
        || XML_GRAMMAR_NAMES.iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// The grammar for text produced by the content views.
pub fn view_syntax() -> &'static SyntaxReference {
    SYNTAXES.find_syntax_by_name("Parallax View").expect("bundled view syntax")
}

pub fn syntax_names() -> Vec<String> {
    let mut names: Vec<String> = SYNTAXES.syntaxes().iter().filter(|s| !s.hidden).map(|s| s.name.clone()).collect();
    names.sort();
    names
}

pub fn find_syntax(name: &str) -> Option<&'static SyntaxReference> {
    SYNTAXES.find_syntax_by_name(name)
}

/// A parse state kept between calls.
#[derive(Clone, PartialEq)]
struct State(ParseState, HighlightState);

// SAFETY: with Oniguruma a ParseState holds `onig::Region`s, match buffers that
// are not Send only because they are raw pointers to memory the region owns
// (cloning copies it). Nothing ties them to a thread; a State is only ever used
// by whoever owns the DocHighlighter, which callers keep behind a lock.
unsafe impl Send for State {}

/// A highlighted line: a hash of its text, which says whether it still applies
/// after an edit elsewhere, and its spans.
struct Line {
    hash: u64,
    spans: Vec<Span>,
}

/// What was known past an edit, in the line numbers from before it. Parsing
/// after the edit compares its state with these; once one matches, the lines
/// beyond are taken over, shifted by the lines the edit added or removed.
struct Stale {
    /// The first line the edit touched.
    edit: usize,
    /// Lines of the document before the edit.
    before: usize,
    states: BTreeMap<usize, State>,
    /// Lines from `edit` on.
    lines: Vec<Option<Line>>,
}

/// Lines parsed after a far jump, from a state that is only most likely right.
/// Kept apart from the exact lines, which replace them once parsing gets there.
struct Run {
    /// The first line of the run.
    from: usize,
    lines: VecDeque<Vec<Span>>,
    /// States at the start of the first line and of every [`CHECKPOINT_EVERY`]th.
    states: BTreeMap<usize, State>,
    /// The state after the last line.
    state: State,
    /// Up to two parses of the same lines that started later, oldest first. The run
    /// may have started inside a string or comment and be wrong from then on; when
    /// both witnesses agree on other colours, it is.
    witnesses: VecDeque<Witness>,
}

struct Witness {
    lines: Vec<Vec<Span>>,
    state: State,
}

impl Run {
    fn new(from: usize, state: State) -> Self {
        Run { from, lines: VecDeque::new(), states: BTreeMap::new(), state, witnesses: VecDeque::new() }
    }

    fn end(&self) -> usize {
        self.from + self.lines.len()
    }

    /// Parses `line`, the one after the last, and returns how many lines that took.
    fn push(&mut self, line: &str, parser: &mut LineParser) -> usize {
        let i = self.end();
        if self.lines.is_empty() || i.is_multiple_of(CHECKPOINT_EVERY) {
            self.states.insert(i, self.state.clone());
        }
        self.lines.push_back(parser.spans(&mut self.state, line));
        for w in &mut self.witnesses {
            w.lines.push(parser.spans(&mut w.state, line));
        }
        1 + self.witnesses.len()
    }

    /// Replaces the oldest witness by one that starts at the end of the run. Returns
    /// whether the witnesses so far contradict the run.
    fn next_witness(&mut self, parser: &LineParser) -> bool {
        let mut contradicted = false;
        if let [Some(a), Some(b)] = [0, 1].map(|n| self.witnesses.get(n)) {
            let [a, b] = [a, b].map(|w| w.lines.iter().rev().take(AGREE_LINES));
            contradicted = a.clone().eq(b) && !a.eq(self.lines.iter().rev().take(AGREE_LINES));
            self.witnesses.pop_front();
        }
        self.witnesses.push_back(Witness { lines: Vec::new(), state: parser.fresh() });
        contradicted
    }

    /// Puts `above`, which reaches into this run or up to it, in front of the lines
    /// from its end on. Both have the same state there. Moves only the new lines.
    fn join(&mut self, above: Run) {
        let at = above.end();
        self.lines.drain(..at - self.from);
        above.lines.into_iter().rev().for_each(|l| self.lines.push_front(l));
        while self.states.first_key_value().is_some_and(|(&l, _)| l < at) {
            self.states.pop_first();
        }
        self.states.extend(above.states);
        self.from = above.from;
    }
}

/// Parses lines of one grammar into spans of one theme.
struct LineParser {
    syntax: &'static SyntaxReference,
    highlighter: Highlighter<'static>,
    default_fg: Color,
    buf: String,
}

impl LineParser {
    fn new(syntax: &'static SyntaxReference, theme: &'static Theme) -> Self {
        LineParser {
            syntax,
            highlighter: Highlighter::new(theme),
            default_fg: theme.settings.foreground.unwrap_or(Color::WHITE),
            buf: String::new(),
        }
    }

    /// The state at the start of a document.
    fn fresh(&self) -> State {
        State(ParseState::new(self.syntax), HighlightState::new(&self.highlighter, ScopeStack::new()))
    }

    /// The spans of `line`; moves `state` to the start of the next one.
    fn spans(&mut self, State(parse, hl): &mut State, line: &str) -> Vec<Span> {
        if line.len() > MAX_LINE_LEN {
            return Vec::new();
        }
        self.buf.clear();
        self.buf.push_str(line);
        self.buf.push('\n');
        let Ok(ops) = parse.parse_line(&self.buf, &SYNTAXES) else { return Vec::new() };
        let mut spans: Vec<Span> = Vec::new();
        let mut pos = 0u32;
        for (style, piece) in HighlightIterator::new(hl, &ops, &self.buf, &self.highlighter) {
            let piece = piece.strip_suffix('\n').unwrap_or(piece);
            let len = utf16_len(piece) as u32;
            let fg = style.foreground;
            if len > 0 && fg != self.default_fg {
                let rgb = (fg.r as u32) << 16 | (fg.g as u32) << 8 | fg.b as u32;
                match spans.last_mut() {
                    Some(last) if last.1 == pos && last.2 == rgb => last.1 += len,
                    _ => spans.push(Span(pos, pos + len, rgb)),
                }
            }
            pos += len;
        }
        spans
    }
}

/// Incremental highlighter for one document and one theme. Highlighted lines are
/// kept, so scrolling back and fetching rows again after an edit cost nothing;
/// an edit re-parses only until the parser is in the state it was in before.
pub struct DocHighlighter {
    syntax: Option<&'static SyntaxReference>,
    theme: ThemeKind,
    /// Parse states at line starts, every [`CHECKPOINT_EVERY`] lines of exactly
    /// parsed text, and where an edit's re-parse met the old states.
    states: BTreeMap<usize, State>,
    /// The line the last exact pass stopped at and the state at its start.
    resume: Option<(usize, State)>,
    lines: Vec<Option<Line>>,
    stale: Option<Stale>,
    run: Option<Run>,
    /// Lines of the document when it was last highlighted.
    doc_lines: usize,
    /// Lines parsed so far, for tests.
    parsed: usize,
}

fn line_hash(line: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    line.hash(&mut h);
    h.finish()
}

impl DocHighlighter {
    pub fn new(syntax: Option<&'static SyntaxReference>, theme: ThemeKind) -> Self {
        DocHighlighter {
            syntax,
            theme,
            states: BTreeMap::new(),
            resume: None,
            lines: Vec::new(),
            stale: None,
            run: None,
            doc_lines: 0,
            parsed: 0,
        }
    }

    /// After an edit from `line` on: what is known past it becomes stale until
    /// parsing confirms it.
    pub fn invalidate_from(&mut self, line: usize) {
        // A second edit before the first was confirmed: start over from here.
        let earlier = self.stale.take().map_or(line, |s| s.edit.min(line));
        let states = self.states.split_off(&(earlier + 1));
        self.resume.take_if(|(l, _)| *l > earlier);
        self.run.take_if(|run| run.end() > earlier);
        let lines = if earlier < self.lines.len() { self.lines.split_off(earlier) } else { Vec::new() };
        self.stale = Some(Stale { edit: earlier, before: self.doc_lines, states, lines });
    }

    pub fn syntax_name(&self) -> Option<&str> {
        self.syntax.map(|s| s.name.as_str())
    }

    /// Spans for lines `start..end`; empty vectors when highlighting is off.
    pub fn highlight(&mut self, doc: &TextDoc, start: usize, end: usize) -> Vec<Vec<Span>> {
        let end = end.min(doc.len());
        let start = start.min(end);
        let Some(syntax) = self.syntax else {
            return vec![Vec::new(); end - start];
        };
        if doc.text.len() > MAX_DOC_BYTES {
            return vec![Vec::new(); end - start];
        }
        self.doc_lines = doc.len();
        if self.lines.len() > doc.len() {
            self.lines.truncate(doc.len());
        }
        let known = |me: &Self, i: usize| me.lines.get(i).is_some_and(Option::is_some);
        let Some(first_missing) = (start..end).find(|&i| !known(self, i)) else {
            return (start..end).map(|i| self.lines[i].as_ref().map(|l| l.spans.clone()).unwrap_or_default()).collect();
        };
        let mut parser = LineParser::new(syntax, theme(self.theme));
        let checkpoint = self.states.range(..=first_missing).next_back().map(|(&l, s)| (l, s));
        let resume = self.resume.as_ref().filter(|(l, _)| *l <= first_missing).map(|(l, s)| (*l, s));
        let nearest = checkpoint.into_iter().chain(resume).max_by_key(|(l, _)| *l);
        let from = nearest.map_or(0, |(l, _)| l);
        if first_missing - from > FAR_JUMP {
            return self.highlight_far(doc, start, end, &mut parser);
        }
        let mut state = nearest.map_or_else(|| parser.fresh(), |(_, s)| s.clone());
        let delta = self.stale.as_ref().map_or(0, |s| doc.len() as isize - s.before as isize);
        if self.lines.len() < doc.len() {
            self.lines.resize_with(doc.len(), || None);
        }
        let mut out: Vec<Vec<Span>> = Vec::with_capacity(end - start);
        // Known lines before the state parsing starts from.
        out.extend((start..from).map(|j| self.lines[j].as_ref().map(|l| l.spans.clone()).unwrap_or_default()));
        for i in from..end {
            if i % CHECKPOINT_EVERY == 0 && i > 0 {
                self.states.entry(i).or_insert_with(|| state.clone());
            }
            if self.adopt_stale(doc, i, delta, &state) && (i.max(start)..end).all(|j| known(self, j)) {
                // The rest is known again.
                out.extend(
                    (i.max(start)..end).map(|j| self.lines[j].as_ref().map(|l| l.spans.clone()).unwrap_or_default()),
                );
                return out;
            }
            let line = doc.line(i);
            self.parsed += 1;
            let spans = parser.spans(&mut state, line);
            if i >= start {
                out.push(spans.clone());
            }
            self.lines[i] = Some(Line { hash: line_hash(line), spans });
        }
        self.resume = Some((end, state));
        out
    }

    /// Spans for lines far beyond the exactly parsed region: resyncs shortly before
    /// them, or extends the run of an earlier call when they are next to it.
    fn highlight_far(&mut self, doc: &TextDoc, start: usize, end: usize, parser: &mut LineParser) -> Vec<Vec<Span>> {
        let near = |run: &Run| start + RESYNC_LINES >= run.from && start <= run.end() + RESYNC_LINES;
        let mut run = match self.run.take().filter(near) {
            Some(run) if start < run.from => self.extend_up(doc, run, start, end, parser),
            Some(run) => run,
            None => self.resync(doc, start, parser),
        };
        let mut contradicted = false;
        while run.end() < end {
            let i = run.end();
            if i.is_multiple_of(WITNESS_EVERY) {
                contradicted |= run.next_witness(parser);
            }
            self.parsed += run.push(doc.line(i), parser);
        }
        if contradicted {
            // Start over close to the lines wanted. The witnesses are as far as before.
            let witnesses = std::mem::take(&mut run.witnesses);
            run = self.resync(doc, start, parser);
            while run.end() < end {
                self.parsed += run.push(doc.line(run.end()), parser);
            }
            run.witnesses = witnesses;
        }
        let out = run.lines.range(start - run.from..end - run.from).cloned().collect();
        self.run = Some(run);
        out
    }

    /// An empty run at `line`, with the state after the [`RESYNC_LINES`] before it.
    fn resync(&mut self, doc: &TextDoc, line: usize, parser: &mut LineParser) -> Run {
        let mut state = parser.fresh();
        for i in line.saturating_sub(RESYNC_LINES)..line {
            self.parsed += 1;
            parser.spans(&mut state, doc.line(i));
        }
        Run::new(line, state)
    }

    /// Extends `run` to some lines above `start`. The new lines may open a string or
    /// comment that the run did not know of: parsing goes on into the run until the
    /// states match, and when they do not up to `end`, the rest of the run is dropped.
    fn extend_up(&mut self, doc: &TextDoc, mut run: Run, start: usize, end: usize, parser: &mut LineParser) -> Run {
        let mut above = self.resync(doc, start.saturating_sub(RUN_UP_LINES), parser);
        loop {
            let i = above.end();
            if run.states.get(&i).is_some_and(|s| *s == above.state) {
                run.join(above);
                return run;
            }
            if i >= end.max(run.from) {
                return above;
            }
            self.parsed += above.push(doc.line(i), parser);
        }
    }

    /// When the state at the start of line `i` equals the state the same text had
    /// before the edit, takes over the old lines and states from there, as far as
    /// the text is unchanged. Returns whether it did.
    fn adopt_stale(&mut self, doc: &TextDoc, i: usize, delta: isize, state: &State) -> bool {
        let Some(st) = &self.stale else { return false };
        let old = i as isize - delta;
        if i <= st.edit || old <= st.edit as isize {
            return false;
        }
        let old = old as usize;
        match st.states.get(&old) {
            Some(s) if s == state => {}
            _ => return false,
        }
        let st = self.stale.take().expect("checked above");
        let mut n = 0;
        while i + n < doc.len() {
            match st.lines.get(old + n - st.edit) {
                Some(Some(l)) if l.hash == line_hash(doc.line(i + n)) => n += 1,
                _ => break,
            }
        }
        let mut lines = st.lines;
        for k in 0..n {
            if self.lines[i + k].is_none() {
                self.lines[i + k] = lines[old + k - st.edit].take();
            }
        }
        // States at the start of the old lines old+1 ..= old+n follow from verified text.
        for (l, s) in st.states.range(old..=old + n) {
            self.states.entry(l - old + i).or_insert_with(|| s.clone());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::decode;

    /// The names are listed here so that asking does not load the grammars: they
    /// have to be those the grammars say.
    #[test]
    fn xml_names_are_those_of_the_grammar() {
        let by_grammar = |name: &str| detect_syntax(name, "").is_some_and(|s| s.name == "XML");
        let listed = SYNTAXES.syntaxes().iter().flat_map(|s| s.file_extensions.iter().map(String::as_str));
        for ext in listed.chain(XML_EXTENSIONS.iter().copied()).chain(["txt", "XML", "Arxml", "zzz"]) {
            for name in [ext.to_string(), format!("a.{ext}"), format!("dir.xml/a.{ext}")] {
                assert_eq!(is_xml_name(&name), by_grammar(&name), "{name}");
            }
        }
    }

    #[test]
    fn detects_common_languages() {
        let name = |p: &str, first: &str| detect_syntax(p, first).map(|s| s.name.clone());
        assert_eq!(name("src/cart.ts", "").as_deref(), Some("TypeScript"));
        assert_eq!(name("main.rs", "").as_deref(), Some("Rust"));
        assert_eq!(name("Cargo.toml", "").as_deref(), Some("TOML"));
        assert_eq!(name("script", "#!/bin/bash").as_deref(), Some("Bourne Again Shell (bash)"));
        assert_eq!(name("notes.unknownext", ""), None);
        assert_eq!(name("system.arxml", "").as_deref(), Some("XML"));
        assert_eq!(name("ecu.a2l", "").as_deref(), Some("A2L"));
        assert_eq!(name("fw.hex", "").as_deref(), Some("Intel HEX"));
        assert_eq!(name("fw.s19", "").as_deref(), Some("Motorola S-record"));
        assert_eq!(name("can.dbc", "").as_deref(), Some("DBC"));
        assert_eq!(name("mail.ftl", "").as_deref(), Some("HTML (FreeMarker)"));
        assert_eq!(name("page.ftlh", "").as_deref(), Some("HTML (FreeMarker)"));
        assert_eq!(name("feed.ftlx", "").as_deref(), Some("XML (FreeMarker)"));
        assert_eq!(name("app/conanfile.txt", "[requires]").as_deref(), Some("Conan"));
        assert_eq!(name("profiles/linux-gcc", "include(default)").as_deref(), Some("Conan"));
        assert_eq!(name("default", "[settings]").as_deref(), Some("Conan"));
        assert_eq!(name("conan.lock", "{").as_deref(), Some("JSON"));
        assert_eq!(name("conanfile.py", "").as_deref(), Some("Python"));
        assert_eq!(name("stubs/os.pyi", "").as_deref(), Some("Python"));
        assert_eq!(name("run", "#!/usr/bin/env python3").as_deref(), Some("Python"));
        for p in ["Shop/Cart.pm", "build.pl", "t/basic.t", "app.psgi"] {
            assert_eq!(name(p, "").as_deref(), Some("Perl"), "{p}");
        }
        assert_eq!(name("tool", "#!/usr/bin/perl -w").as_deref(), Some("Perl"));
        assert_eq!(name("templates/Root.xpt", "").as_deref(), Some("Xpand"));
        assert_eq!(name("Naming.ext", "").as_deref(), Some("Xtend (oAW)"));
        assert_eq!(name("Checks.chk", "").as_deref(), Some("Check (oAW)"));
        assert_eq!(name("generator.mwe", "").as_deref(), Some("XML"));
        assert_eq!(name("workflow.oaw", "").as_deref(), Some("XML"));
    }

    #[test]
    fn highlights_from_checkpoints() {
        let src: String = (0..1000).map(|i| format!("let x{i} = \"s\"; // c\n")).collect();
        let doc = decode(src.as_bytes());
        let mut h = DocHighlighter::new(detect_syntax("a.rs", ""), ThemeKind::Dark);
        let late = h.highlight(&doc, 900, 902);
        assert_eq!(late.len(), 2);
        assert!(late[0].len() >= 3, "keyword, string and comment are coloured: {:?}", late[0]);
        // Same result when reached from a checkpoint instead of from the top.
        let again = h.highlight(&doc, 900, 902);
        assert_eq!(late, again);
    }

    #[test]
    fn far_jumps_resync_without_parsing_from_the_top() {
        let src: String = (0..10_000).map(|i| format!("let x{i} = \"s\"; // c\n")).collect();
        let doc = decode(src.as_bytes());
        let mut far = DocHighlighter::new(detect_syntax("a.rs", ""), ThemeKind::Dark);
        let jumped = far.highlight(&doc, 9_000, 9_002);
        assert!(far.states.is_empty() && far.lines.iter().all(Option::is_none), "approximate states are not kept");
        let mut exact = DocHighlighter::new(detect_syntax("a.rs", ""), ThemeKind::Dark);
        assert_eq!(jumped, exact.highlight(&doc, 0, 9_002)[9_000..].to_vec());
    }

    /// Code with comments and strings over several lines, so that states differ.
    fn sample(lines: usize) -> TextDoc {
        let block = "/* one\n   two */\nint f(void) {\n  char *s = \"a\";\n  return 0; // x\n}\n\n";
        decode(block.lines().cycle().take(lines).flat_map(|l| [l, "\n"]).collect::<String>().as_bytes())
    }

    /// A view that asks for its rows on every frame parses each line once.
    #[test]
    fn scrolling_down_parses_only_new_lines() {
        let doc = sample(2_000);
        let c = || DocHighlighter::new(detect_syntax("a.c", ""), ThemeKind::Dark);
        let want = c().highlight(&doc, 0, doc.len());
        let mut h = c();
        for start in (0..1_500).step_by(2) {
            assert_eq!(h.highlight(&doc, start, start + 45), want[start..start + 45], "from {start}");
            assert_eq!(h.parsed, start + 45);
        }
    }

    /// Any order of steps, jumps, window sizes and edits far down gives the colours of
    /// a full parse, in code whose strings and comments are short.
    #[test]
    fn far_runs_match_a_full_parse() {
        let mut doc = sample(9_000);
        let c = || DocHighlighter::new(detect_syntax("a.c", ""), ThemeKind::Dark);
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move |m: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % m as u64) as usize
        };
        let mut h = c();
        let mut at = 6_000;
        for _ in 0..4 {
            let want = c().highlight(&doc, 0, doc.len());
            for _ in 0..300 {
                at = match next(20) {
                    0 => 4_000 + next(4_000),
                    1..5 => at + next(500),
                    5..9 => at - next(500),
                    n if n % 2 == 0 => at + next(4),
                    _ => at - next(4),
                }
                .clamp(4_000, 8_500);
                let end = at + 1 + next(250);
                assert_eq!(h.highlight(&doc, at, end), want[at..end], "lines {at}..{end}");
            }
            let line = at - 100 + next(200);
            let pos = doc.lines[line].start;
            doc.splice(pos..pos, "/* new\n */ int y;\n");
            h.invalidate_from(line);
        }
        assert!(h.lines.iter().all(Option::is_none), "never parsed from the top");
    }

    /// A far jump that resyncs inside a string takes its end for a start. Scrolling
    /// on has to notice, rather than colour the rest of the file as a string.
    #[test]
    fn a_wrong_far_state_recovers_when_scrolling_down() {
        let mut lines = vec!["x = 1"; 12_000];
        (lines[4_700], lines[4_850]) = ("s = \"\"\"", "\"\"\"");
        let doc = decode((lines.join("\n") + "\n").as_bytes());
        let c = || DocHighlighter::new(detect_syntax("a.py", ""), ThemeKind::Dark);
        let want = c().highlight(&doc, 0, doc.len());
        let mut h = c();
        let wrong = (5_000..6_002).step_by(2).filter(|&i| h.highlight(&doc, i, i + 45) != want[i..i + 45]);
        assert!(wrong.max().is_none_or(|i| i < 5_000 + RESYNC_LINES));
    }

    /// Lines gained above a run can open a comment that the run did not know of.
    #[test]
    fn a_comment_opened_above_a_far_run_reaches_into_it() {
        let mut lines = vec!["int x = 1;"; 12_000];
        (lines[4_799], lines[5_100]) = ("/*", "*/");
        let doc = decode((lines.join("\n") + "\n").as_bytes());
        let c = || DocHighlighter::new(detect_syntax("a.c", ""), ThemeKind::Dark);
        let want = c().highlight(&doc, 0, doc.len());
        let mut h = c();
        h.highlight(&doc, 5_000, 5_045);
        for start in (4_700..5_000).rev() {
            assert_eq!(h.highlight(&doc, start, start + 45), want[start..start + 45], "from {start}");
        }
        for start in 4_700..4_950 {
            assert_eq!(h.highlight(&doc, start, start + 45), want[start..start + 45], "back down, from {start}");
        }
    }

    /// An edit above where the last pass stopped changes what follows, also when the
    /// lines after that are asked for first.
    #[test]
    fn edits_above_the_last_pass_reach_the_lines_below_it() {
        let mut doc = decode("int x = 1;\n".repeat(500).as_bytes());
        let c = || DocHighlighter::new(detect_syntax("a.c", ""), ThemeKind::Dark);
        let mut h = c();
        h.highlight(&doc, 0, 210);
        let at = doc.lines[205].start;
        doc.splice(at..at, "/*\n");
        h.invalidate_from(205);
        assert_eq!(h.highlight(&doc, 215, 260), c().highlight(&doc, 0, 260)[215..]);
    }

    /// Scrolling after a far jump extends what was parsed there, in both directions.
    #[test]
    fn scrolling_after_a_far_jump_does_not_resync_every_time() {
        let mut doc = sample(20_000);
        let c = || DocHighlighter::new(detect_syntax("a.c", ""), ThemeKind::Dark);
        let want = c().highlight(&doc, 0, doc.len());
        let mut h = c();
        for start in (10_000..10_400).step_by(2) {
            let before = h.parsed;
            assert_eq!(h.highlight(&doc, start, start + 45), want[start..start + 45], "down, from {start}");
            // Two new lines, by the run and two witnesses.
            assert!(start == 10_000 || h.parsed - before <= 6, "{} lines parsed at {start}", h.parsed - before);
        }
        let before = h.parsed;
        for start in (9_600..10_399).rev().step_by(2) {
            assert_eq!(h.highlight(&doc, start, start + 45), want[start..start + 45], "up, from {start}");
        }
        // Each resync is good for RUN_UP_LINES more lines, and stops where it meets the run.
        assert!(h.parsed - before <= 7 * (RESYNC_LINES + RUN_UP_LINES + 2), "{} lines parsed", h.parsed - before);
        assert!(h.states.is_empty() && h.lines.iter().all(Option::is_none), "approximate states are not kept");

        // An edit past the run leaves it alone, one inside or before it does not.
        let edit = |doc: &mut TextDoc, h: &mut DocHighlighter, line: usize| {
            let at = doc.lines[line].start;
            doc.splice(at..at, "/*\n");
            h.invalidate_from(line);
        };
        edit(&mut doc, &mut h, 15_000);
        let before = h.parsed;
        h.highlight(&doc, 10_000, 10_045);
        assert_eq!(h.parsed, before, "still known");
        for line in [10_020, 9_000] {
            edit(&mut doc, &mut h, line);
            assert_eq!(h.highlight(&doc, 10_000, 10_045), c().highlight(&doc, 10_000, 10_045), "edit at {line}");
        }
    }

    /// The scopes FreeMarker constructs get, inside HTML markup and attributes too.
    #[test]
    fn freemarker_inside_html() {
        use syntect::parsing::ScopeStack;
        let ss = &*SYNTAXES;
        let scopes_at = |syntax: &str, line: &str, needle: &str| -> String {
            let mut state = ParseState::new(ss.find_syntax_by_name(syntax).expect("syntax"));
            let ops = state.parse_line(line, ss).expect("parses");
            let at = line.find(needle).expect("needle in line");
            let mut stack = ScopeStack::new();
            for (pos, op) in ops {
                if pos > at {
                    break;
                }
                stack.apply(&op).expect("valid ops");
            }
            format!("{stack:?}")
        };
        let html = "HTML (FreeMarker)";
        let line = r#"<a href="${user.url?html}"><#if (n > 3)>many</#if><@ui.card title="x"/><#-- note --></a>"#;
        assert!(scopes_at(html, line, "href").contains("meta.tag"), "HTML tags still");
        assert!(scopes_at(html, line, "user").contains("meta.interpolation.ftl"), "inside an attribute");
        assert!(scopes_at(html, line, "html}").contains("support.function.builtin.ftl"));
        assert!(scopes_at(html, line, "#if").contains("keyword.control.directive.ftl"));
        // `>` in parentheses is a comparison, not the end of the tag.
        assert!(scopes_at(html, line, "3)").contains("meta.tag.directive.ftl"));
        assert!(!scopes_at(html, line, "many").contains("directive.ftl"));
        assert!(scopes_at(html, line, "ui.card").contains("variable.function.macro.ftl"));
        assert!(scopes_at(html, line, "note").contains("comment.block.ftl"));
        let xml = r#"<item id="${id}">[#list xs as x]${x}[/#list]</item>"#;
        assert!(scopes_at("XML (FreeMarker)", xml, "id}").contains("meta.interpolation.ftl"));
        assert!(scopes_at("XML (FreeMarker)", xml, "#list").contains("keyword.control.directive.ftl"));
        let raw = "<#noparse>${not} <#if></#noparse>";
        assert!(!scopes_at("FreeMarker", raw, "not").contains("interpolation"));

        // Xpand statements with Xtend expressions; the output text stays plain.
        let xpt = "«REM»note«ENDREM»public «type.javaType()» get«name» { «FOREACH xs AS x SEPARATOR \", \"-»";
        assert!(scopes_at("Xpand", xpt, "note").contains("comment.block.xpand"));
        assert!(!scopes_at("Xpand", xpt, "public").contains("meta.embedded"));
        assert!(scopes_at("Xpand", xpt, "type.").contains("meta.embedded.xpand"));
        assert!(scopes_at("Xpand", xpt, "FOREACH").contains("keyword.control.xpand"));
        assert!(scopes_at("Xpand", xpt, ", ").contains("string.quoted.double.xtend-oaw"));
        let ext = "cached String javaType(Type this) : switch (name) { default : 'x' }; // c";
        assert!(scopes_at("Xtend (oAW)", ext, "cached").contains("storage.modifier.xtend-oaw"));
        assert!(scopes_at("Xtend (oAW)", ext, "javaType").contains("entity.name.function.xtend-oaw"));
        assert!(scopes_at("Xtend (oAW)", ext, "switch").contains("keyword.control.xtend-oaw"));
        assert!(scopes_at("Xtend (oAW)", ext, "// c").contains("comment.line"));
        let chk = "context Entity if abstract ERROR \"no name\" : name != null;";
        assert!(scopes_at("Check (oAW)", chk, "Entity").contains("entity.name.type.check-oaw"));
        assert!(scopes_at("Check (oAW)", chk, "ERROR").contains("keyword.other.severity.check-oaw"));
        assert!(scopes_at("Check (oAW)", chk, "no name").contains("string.quoted.double.xtend-oaw"));
    }
    /// After random edits, kept lines give exactly what a fresh highlighter gives,
    /// also for edits that open a comment or string and change everything after.
    #[test]
    fn kept_lines_match_a_fresh_parse_after_edits() {
        let py = "def f(x):\n    \"\"\"Doc.\"\"\"\n    return x  # c\n\nclass A:\n    s = 'q'\n".repeat(80);
        let c = "/* head */\nint main(void) {\n  return 0; // x\n}\nchar *s = \"str\";\n".repeat(120);
        let xml = "<a b=\"1\">\n  <!-- c -->\n  <b>text</b>\n</a>\n".repeat(150);
        let sources =
            [("a.rs", include_str!("convert/ecuc.rs")), ("a.py", &py[..]), ("a.c", &c[..]), ("a.xml", &xml[..])];
        let inserts = ["/*", "*/", "\"", "\"\"\"", "<!--", "-->", "x", "\n", "\n\n", "fn g() {\n", "}"];
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move |m: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % m.max(1) as u64) as usize
        };
        for (name, src) in sources {
            let syntax = detect_syntax(name, "");
            let mut doc = decode(src.as_bytes());
            let mut kept = DocHighlighter::new(syntax, ThemeKind::Dark);
            kept.highlight(&doc, 0, doc.len());
            for round in 0..30 {
                // An edit somewhere: an insert, sometimes over a deleted range.
                let at = doc.lines[next(doc.len())].start.min(doc.text.len());
                let mut del_end = (at + if next(3) == 0 { next(200) } else { 0 }).min(doc.text.len());
                while !doc.text.is_char_boundary(del_end) {
                    del_end += 1;
                }
                let ins = inserts[next(inserts.len())];
                let line = doc.lines.partition_point(|r| r.end < at);
                doc.splice(at..del_end, ins);
                kept.invalidate_from(line);
                // Rows near the edit and further on, as the view would fetch them.
                let len = doc.len();
                let far = next(len);
                let want = DocHighlighter::new(syntax, ThemeKind::Dark).highlight(&doc, 0, len);
                // Every other round scrolls on from the edit and leaves the rest for
                // later, so that the next edit meets a pass that stopped midway.
                let near = line.saturating_sub(50);
                let windows = if round % 2 == 0 {
                    (0..20).map(|k| (near + 3 * k, near + 3 * k + 45)).collect()
                } else {
                    vec![(near, line + 150), (far, far + 200), (0, len)]
                };
                for (a, b) in windows {
                    let (a, b) = (a.min(len), b.min(len));
                    assert_eq!(kept.highlight(&doc, a, b), want[a..b], "{name} round {round} lines {a}..{b}");
                }
            }
        }
    }

    /// An edit re-parses a few lines, not the rest of the file.
    #[test]
    fn edits_reparse_little() {
        let syntax = detect_syntax("a.rs", "");
        let mut doc = decode(include_str!("convert/ecuc.rs").as_bytes());
        let mut h = DocHighlighter::new(syntax, ThemeKind::Light);
        h.highlight(&doc, 0, doc.len());
        let at = doc.lines[1000].start;
        doc.splice(at..at, "    let inserted = 42;\n");
        h.invalidate_from(1000);
        let before = h.parsed;
        h.highlight(&doc, 900, 1300);
        assert!(h.parsed - before <= 2 * CHECKPOINT_EVERY, "{} lines parsed", h.parsed - before);
        let before = h.parsed;
        h.highlight(&doc, 0, doc.len());
        assert_eq!(h.parsed, before, "everything else is kept");
    }
}
