//! The result of an ARXML project comparison as a file to pass on.

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::Path;

use super::{Element, Project, Status};
use crate::convert::arxml::PACKAGE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// One row per element that differs, for a spreadsheet.
    Csv,
    /// One page to read, which needs no other file.
    Html,
}

impl Format {
    /// By the ending of a file name.
    pub fn of(path: &str) -> Option<Format> {
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "csv" => Some(Format::Csv),
            "html" | "htm" => Some(Format::Html),
            _ => None,
        }
    }
}

/// `sides` are the names of what was compared, `ignored` the details left out of it.
pub fn write(project: &Project, sides: [&str; 2], ignored: &str, format: Format) -> String {
    match format {
        Format::Csv => csv(project, sides),
        Format::Html => html(project, sides, ignored),
    }
}

/// Publish a complete report in the chosen directory. When the dialog appended
/// an extension, the user did not confirm replacement of the resulting path.
pub fn save(path: &Path, text: &str, fresh: bool) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !fresh {
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() || meta.permissions().readonly() => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "expected a writable regular file"));
            }
            Ok(_) => return crate::vfs::local::replace_file(path, text.as_bytes(), None, None),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Err(_) => {}
        }
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn status(e: &Element) -> &'static str {
    match e.status {
        Status::Same => "Same",
        Status::Changed => "Changed",
        Status::Moved => "Moved",
        Status::Renamed => "Renamed",
        Status::References => "References",
        Status::LeftOnly => "Left only",
        Status::RightOnly => "Right only",
    }
}

/// What the report calls an element and what became of it, one entry per column.
struct Line {
    path: String,
    was: String,
    files: [String; 2],
}

/// A single-file source has an empty relative path.
fn file_name<'a>(sides: [&'a str; 2], side: usize, path: &'a str) -> &'a str {
    if path.is_empty() { sides[side] } else { path }
}

fn describe(p: &Project, sides: [&str; 2], e: &Element) -> Line {
    let files = |side: usize| match e.paths[side].as_deref() {
        // Everything outside the packages is of all files.
        Some("") => String::new(),
        _ => e.files[side]
            .iter()
            .map(|&f| file_name(sides, side, &p.files[side][f as usize]))
            .collect::<Vec<_>>()
            .join("; "),
    };
    let path = if e.path().is_empty() { "(outside the packages)" } else { e.path() };
    let was = match &e.paths {
        [Some(l), Some(r)] if l != r => l.clone(),
        _ => String::new(),
    };
    Line { path: path.into(), was, files: [files(0), files(1)] }
}

fn csv(p: &Project, sides: [&str; 2]) -> String {
    let field = |text: &str| {
        // A spreadsheet would run such a cell as a formula.
        let text = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{text}") } else { text.into() };
        if text.contains([',', ';', '"', '\n', '\r']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text }
    };
    // With a byte order mark, spreadsheets read it as UTF-8.
    let mut out =
        String::from("\u{feff}Status,Element,Type,Variant,Differences,Previous path,Left files,Right files\r\n");
    let mut row = |cells: [&str; 8]| {
        out.push_str(&cells.map(field).join(","));
        out.push_str("\r\n");
    };
    for e in &p.elements {
        let l = describe(p, sides, e);
        let (variant, brief) = (e.variant.as_deref().unwrap_or_default(), e.brief.as_deref().unwrap_or_default());
        row([status(e), &l.path, &e.tag, variant, brief, &l.was, &l.files[0], &l.files[1]]);
    }
    for c in &p.conflicts {
        let mut files = [String::new(), String::new()];
        files[c.side] = c
            .files
            .iter()
            .map(|&f| file_name(sides, c.side, &p.files[c.side][f as usize]))
            .collect::<Vec<_>>()
            .join("; ");
        row(["Defined differently", &c.path, &c.tag, "", "", "", &files[0], &files[1]]);
    }
    for e in &p.problems {
        let mut files = ["", ""];
        files[e.side] = file_name(sides, e.side, &e.path);
        row(["Not read", "", "", "", &e.message, "", files[0], files[1]]);
    }
    out
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

const STYLE: &str = "\
:root{color-scheme:light dark;--line:#8884;--dim:#777}\
body{font:14px/1.5 system-ui,sans-serif;margin:2em auto;max-width:1500px;padding:0 1.5em}\
h1{font-size:1.4em}h2{font-size:1.1em;margin-top:2em}\
table{border-collapse:collapse;width:100%}\
th,td{text-align:left;vertical-align:top;padding:.35em .7em;border-bottom:1px solid var(--line);overflow-wrap:anywhere}\
th{position:sticky;top:0;background:Canvas}\
code{font:12.5px ui-monospace,Consolas,monospace}\
small{color:var(--dim)}ul.sum{display:flex;flex-wrap:wrap;gap:.4em 1.6em;padding:0;list-style:none}\
td.s{white-space:nowrap;font-weight:600}\
.changed .s{color:#d33}.moved .s,.renamed .s{color:#36c}.references .s{color:#a70}.left-only .s{color:#83c}.right-only .s{color:#088}\
@media print{body{margin:0;max-width:none}th{position:static}}";

fn html(p: &Project, sides: [&str; 2], ignored: &str) -> String {
    let [left, right] = sides.map(escape);
    let mut out = String::new();
    let s = &p.summary;
    let _ = write!(
        out,
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>ARXML projects: {left} ↔ {right}</title>\n<style>{STYLE}</style></head>\n<body>\n<h1>ARXML projects compared</h1>\n"
    );
    for (i, (side, name)) in [("Left", &left), ("Right", &right)].into_iter().enumerate() {
        let (elements, files) = (s.elements[i], p.files[i].len());
        let _ = writeln!(
            out,
            "<div><b>{side}</b> <code>{name}</code> <small>{elements} elements in {files} files</small></div>"
        );
    }
    let verdict = match (p.problems.is_empty(), p.same_model()) {
        (false, _) => "Incomplete: some files could not be read.",
        (true, true) => "Both sides describe the same model.",
        (true, false) => "The models differ.",
    };
    let _ = writeln!(
        out,
        "<p>{verdict}{}</p>",
        if ignored.is_empty() { String::new() } else { format!(" Ignored: {}.", escape(ignored)) }
    );
    out.push_str("<ul class=\"sum\">");
    for (what, n) in [
        ("same", s.same),
        ("changed", s.changed),
        ("moved", s.moved),
        ("renamed", s.renamed),
        ("with only references that follow", s.references),
        ("left only", s.left_only),
        ("right only", s.right_only),
    ] {
        let _ = write!(out, "<li><b>{n}</b> {what}</li>");
    }
    out.push_str("</ul>\n");
    if !p.package_moves.is_empty() {
        out.push_str("<h2>Moved packages</h2>\n<ul>\n");
        for m in &p.package_moves {
            let plural = if m.elements == 1 { "" } else { "s" };
            let _ = writeln!(
                out,
                "<li><code>{}</code> → <code>{}</code>, {} element{plural}</li>",
                escape(&m.from),
                escape(&m.to),
                m.elements
            );
        }
        out.push_str("</ul>\n");
    }
    if !p.problems.is_empty() || !p.conflicts.is_empty() {
        out.push_str("<h2>Problems</h2>\n<ul>\n");
        for e in &p.problems {
            let side = ["Left", "Right"][e.side];
            let _ = writeln!(
                out,
                "<li>{side}: <code>{}</code> could not be read: {}</li>",
                escape(file_name(sides, e.side, &e.path)),
                escape(&e.message)
            );
        }
        for c in &p.conflicts {
            let side = ["Left", "Right"][c.side];
            let files = c
                .files
                .iter()
                .map(|&f| escape(file_name(sides, c.side, &p.files[c.side][f as usize])))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "<li>{side}: <code>{}</code> ({}) is defined differently in {files}</li>",
                escape(&c.path),
                escape(&c.tag)
            );
        }
        out.push_str("</ul>\n");
    }
    out.push_str("<h2>Elements that differ</h2>\n<table>\n<thead><tr><th>Status</th><th>Element</th><th>Type</th><th>Differences</th><th>Files</th></tr></thead>\n<tbody>\n");
    for e in &p.elements {
        let l = describe(p, sides, e);
        let variant =
            e.variant.as_deref().map(|v| format!("<br><small>variant {}</small>", escape(v))).unwrap_or_default();
        let was = if l.was.is_empty() {
            String::new()
        } else {
            format!("<br><small>was <code>{}</code></small>", escape(&l.was))
        };
        let files = match &l.files {
            [l, r] if l == r || r.is_empty() => escape(l),
            [l, r] if l.is_empty() || !e.moved_file && e.tag != PACKAGE => escape(r),
            [l, r] => format!("{} → {}", escape(l), escape(r)),
        };
        let status = status(e);
        let _ = writeln!(
            out,
            "<tr class=\"{}\"><td class=\"s\">{status}</td><td><code>{}</code>{variant}{was}</td><td><small>{}</small></td><td>{}</td><td><small>{files}</small></td></tr>",
            status.to_lowercase().replace(' ', "-"),
            escape(&l.path),
            escape(&e.tag),
            escape(e.brief.as_deref().unwrap_or_default()),
        );
    }
    out.push_str("</tbody>\n</table>\n</body></html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_reports_never_overwrite_an_unconfirmed_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.html");
        save(&path, "first", true).unwrap();
        assert_eq!(save(&path, "second", true).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        save(&path, "third", false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "third");
        assert!(save(&dir.path().join("missing/model.csv"), "x", false).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}
