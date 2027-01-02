//! `parallax` — compare folders, archives, Git revisions and files from the terminal.
//!
//! Exit status follows `diff`: 0 identical, 1 different, 2 error.

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod merge_cmd;

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use parallax_core::arxml_project::{self, Element};
use parallax_core::compare::{self, CompareMode, CompareOptions, Control, Node, Status};
use parallax_core::convert::{self, ArxmlIgnore, View};
use parallax_core::source::{IgnoredFiles, Source, SourceOptions, SourceSpec, open_pair};
use parallax_core::text::{self, TextDoc};
use parallax_core::textdiff::{self, DiffOptions, RowKind, WhitespaceMode};

#[derive(Parser)]
#[command(
    name = "parallax",
    version,
    about = "Compare folders, archives, Git revisions and files",
    after_help = "SOURCES:\n  path/to/folder        a folder or a file\n  release.7z            an archive (zip, 7z, tar.gz/xz/zst/bz2, jar, …)\n  release.7z!/bin       a folder inside an archive\n  repo@main             a Git branch, tag or commit (no checkout needed)\n  repo@v1.4:src/lib     a folder inside a Git revision\n\nEXAMPLES:\n  parallax ~/src/app@main ~/src/app@feature/x --merge-base\n  parallax dist/ release-1.4.7z\n  parallax old.txt new.txt\n\nMERGE:\n  parallax merge BASE LOCAL REMOTE [-o OUT]   3-way merge (parallax merge --help)"
)]
struct Cli {
    left: String,
    right: String,

    /// FlatBuffers .fbs or .bfbs schema for both files (same-name sidecars are automatic).
    #[arg(long, value_name = "SCHEMA", conflicts_with = "raw")]
    schema: Option<String>,

    /// FlatBuffers schema for the left file, overriding --schema.
    #[arg(long, value_name = "SCHEMA", conflicts_with = "raw")]
    left_schema: Option<String>,

    /// FlatBuffers schema for the right file, overriding --schema.
    #[arg(long, value_name = "SCHEMA", conflicts_with = "raw")]
    right_schema: Option<String>,

    /// ELF, linker map or A2L that names the bytes of both firmware images, HEX or
    /// S-record (files with the same name beside them are found by themselves).
    #[arg(long, value_name = "FILE", conflicts_with_all = ["raw", "schema"])]
    symbols: Option<String>,

    /// Symbols of the left firmware image, overriding --symbols.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["raw", "schema"])]
    left_symbols: Option<String>,

    /// Symbols of the right firmware image, overriding --symbols.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["raw", "schema"])]
    right_symbols: Option<String>,

    /// Details of ARXML files that do not count as differences.
    #[arg(long, value_enum, value_name = "DETAILS", value_delimiter = ',')]
    arxml_ignore: Vec<ArxmlDetail>,

    /// Compare the models that all .arxml files of each side describe together, element
    /// by element, whatever file each element is in
    #[arg(long, conflicts_with_all = [
        "raw", "schema", "left_schema", "right_schema", "symbols", "left_symbols", "right_symbols", "quick", "bytes",
        "metadata", "strict_eol", "verify_archives", "whitespace", "ignore_case", "histogram",
    ])]
    arxml_project: bool,

    /// Also write the result of --arxml-project to a file: a table to read (.html) or
    /// for a spreadsheet (.csv)
    #[arg(long, value_name = "FILE", requires = "arxml_project")]
    report: Option<String>,

    /// Compare a Git revision on the left against its merge-base with the right revision
    #[arg(long)]
    merge_base: bool,

    /// Compare by size and modification time only
    #[arg(long)]
    quick: bool,

    /// Treat CRLF and LF line endings as different
    #[arg(long)]
    strict_eol: bool,

    /// Compare documents and images by bytes only (no "similar" by text or pixels)
    #[arg(long)]
    bytes: bool,

    /// Decompress and compare archive entries with equal CRC32 byte for byte,
    /// instead of taking the stored CRC32 as proof, and check every entry read
    /// (also one-sided ones) against its stored CRC32 (slower for large archives)
    #[arg(long)]
    verify_archives: bool,

    /// Also compare permissions and modification times: files with equal content
    /// but other permissions or a time more than 2 s apart are different (for backups)
    #[arg(long)]
    metadata: bool,

    /// Exclude names or paths matching a glob (repeatable), e.g. build/ or /build for the one at the top; replaces the default .git/.svn/.hg
    #[arg(long, short = 'x', value_name = "GLOB")]
    exclude: Vec<String>,

    /// Compare only files matching a glob (repeatable), e.g. --include '*.java' --include '*hello*w*c';
    /// a pattern with a slash matches the path, and folders without matching files are left out
    #[arg(long, value_name = "GLOB")]
    include: Vec<String>,

    /// Show archives inside the compared folders as files instead of expanding
    /// them; an archive given as LEFT or RIGHT is still opened
    #[arg(long)]
    no_archives: bool,

    /// Leave out files that .gitignore rules ignore (by default they are compared, marked "ignored")
    #[arg(long, conflicts_with = "no_gitignore")]
    hide_ignored: bool,

    /// Do not read .gitignore rules: nothing is marked or left out as ignored
    #[arg(long)]
    no_gitignore: bool,

    /// Also list identical entries
    #[arg(long, short = 'a')]
    all: bool,

    /// Machine-readable output
    #[arg(long)]
    json: bool,

    /// Print timings and peak memory to stderr, for repeatable before/after measurements
    #[arg(long)]
    stats: bool,

    /// Whitespace handling for file compare
    #[arg(long, value_enum, default_value_t = Ws::Exact)]
    whitespace: Ws,

    /// Ignore case for file compare
    #[arg(long, short = 'i')]
    ignore_case: bool,

    /// Use the histogram diff algorithm instead of Myers for file compare
    #[arg(long)]
    histogram: bool,

    /// Compare files as raw text, without document, executable or firmware views
    #[arg(long)]
    raw: bool,

    /// Lines of context for file compare
    #[arg(long, short = 'U', default_value_t = 3)]
    context: usize,

    /// Colour output
    #[arg(long, value_enum, default_value_t = ColorMode::Auto)]
    color: ColorMode,
}

#[derive(Clone, Copy, ValueEnum)]
enum Ws {
    Exact,
    Normalize,
    IgnoreAll,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum ArxmlDetail {
    /// UUID attributes, timestamps and checksums
    Uuids,
    /// ADMIN-DATA: document revisions and vendor data
    AdminData,
    /// XML comments
    Comments,
    /// The order of lists that hold only references
    ReferenceOrder,
    /// All of these
    All,
}

impl Cli {
    fn arxml(&self) -> ArxmlIgnore {
        let on = |d| self.arxml_ignore.contains(&d) || self.arxml_ignore.contains(&ArxmlDetail::All);
        ArxmlIgnore {
            uuids: on(ArxmlDetail::Uuids),
            admin_data: on(ArxmlDetail::AdminData),
            comments: on(ArxmlDetail::Comments),
            reference_order: on(ArxmlDetail::ReferenceOrder),
        }
    }
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum ColorMode {
    Auto,
    Always,
    Never,
}

struct Paint(bool);

impl Paint {
    fn wrap(&self, code: &str, text: &str) -> String {
        if self.0 { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_string() }
    }
}

fn main() -> ExitCode {
    // `parallax merge …`, unless "merge" is a folder compared with one other source.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "merge") && !(args.len() == 3 && std::path::Path::new("merge").exists()) {
        let cli = merge_cmd::MergeCli::parse_from(&args[1..]);
        return exit(merge_cmd::run(&cli));
    }
    let cli = Cli::parse();
    let started = std::time::Instant::now();
    let result = run(&cli);
    if cli.stats {
        let memory = peak_memory().map_or("unknown".into(), |kb| format!("{:.1} MB", kb as f64 / 1024.0));
        eprintln!("stats: total {} ms, peak memory {memory}", started.elapsed().as_millis());
    }
    exit(result)
}

/// The most memory the process used, in KiB, where the system says (Linux).
fn peak_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn exit(result: Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) => {
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("parallax: {}", chain(&e));
            ExitCode::from(2)
        }
    }
}

/// An error and its causes in one line, like `{:#}`, but without a cause that
/// the message before it already ends with (`path: No such file …` would
/// otherwise repeat it).
fn chain(e: &anyhow::Error) -> String {
    let mut out = String::new();
    for cause in e.chain() {
        let text = cause.to_string();
        if out.ends_with(&text) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(": ");
        }
        out.push_str(&text);
    }
    out
}

fn run(cli: &Cli) -> Result<bool> {
    let ignored = if cli.no_gitignore {
        IgnoredFiles::Off
    } else if cli.hide_ignored {
        IgnoredFiles::Hide
    } else {
        IgnoredFiles::Mark
    };
    let source_opts = SourceOptions { expand_archives: !cli.no_archives, ignored };
    let (left, right) =
        open_pair(&SourceSpec::parse(&cli.left), &SourceSpec::parse(&cli.right), source_opts, cli.merge_base)?;
    if (cli.schema.is_some() || cli.left_schema.is_some() || cli.right_schema.is_some())
        && (!left.is_file()? || !right.is_file()?)
    {
        anyhow::bail!(
            "--schema, --left-schema and --right-schema apply to file comparisons; use same-name .fbs/.bfbs sidecars inside folder comparisons"
        );
    }
    if cli.symbols.is_some() || cli.left_symbols.is_some() || cli.right_symbols.is_some() {
        let image = |s: &Source| Ok::<_, anyhow::Error>(s.is_file()? && convert::firmware::is_candidate(&s.root));
        if !image(&left)? || !image(&right)? {
            anyhow::bail!(
                "--symbols, --left-symbols and --right-symbols apply to two firmware images (HEX or S-record)"
            );
        }
    }
    let paint = Paint(match cli.color {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
    });
    if cli.arxml_project {
        return compare_arxml_projects(cli, &left, &right, &paint);
    }
    match (left.is_file()?, right.is_file()?) {
        (true, true) => compare_files(cli, &left, &right, &paint),
        (false, false) => compare_folders(cli, &left, &right, &paint),
        _ => anyhow::bail!("cannot compare a file with a folder"),
    }
}

fn compare_folders(cli: &Cli, left: &Source, right: &Source, paint: &Paint) -> Result<bool> {
    let mut opts = CompareOptions {
        mode: if cli.quick { CompareMode::Quick } else { CompareMode::Content },
        ignore_line_endings: !cli.strict_eol,
        compare_contents: !cli.bytes,
        verify_checksums: cli.verify_archives,
        compare_metadata: cli.metadata,
        arxml: cli.arxml(),
        includes: cli.include.clone(),
        ..Default::default()
    };
    if !cli.exclude.is_empty() {
        opts.excludes = cli.exclude.clone();
    }
    let result = compare::compare(left, right, &opts, &Control::default())?;
    // Like `diff`, only differences that count under the active rules make the exit status 1.
    let identical = matches!(result.root.status, Status::Same | Status::Similar);
    // Entries that could not be read make the comparison incomplete: exit status 2,
    // after the result is printed.
    // When the compared roots themselves could not be read, that is the reason.
    let root_error = (result.root.status == Status::Error).then(|| result.root.message().map(str::to_string)).flatten();
    let complete = |errors: u64| match errors {
        0 => Ok(identical),
        _ if root_error.is_some() => anyhow::bail!("{}", root_error.clone().unwrap_or_default()),
        1 => anyhow::bail!("1 entry could not be compared"),
        n => anyhow::bail!("{n} entries could not be compared"),
    };
    let mut out = std::io::stdout().lock();
    if cli.json {
        serde_json::to_writer(&mut out, &result)?;
        writeln!(out)?;
        drop(out);
        return complete(result.summary.errors);
    }
    print_tree(&mut out, &result.root, "", cli.all, paint)?;
    let s = &result.summary;
    writeln!(
        out,
        "\n{} files compared: {} same, {} similar, {} different, {} left only, {} right only{}  ({} ms{})",
        s.files,
        s.same,
        paint.wrap("33", &s.similar.to_string()),
        paint.wrap("31", &s.different.to_string()),
        paint.wrap("35", &s.left_only.to_string()),
        paint.wrap("36", &s.right_only.to_string()),
        if s.errors > 0 { format!(", {} errors", s.errors) } else { String::new() },
        s.elapsed_ms,
        if s.identical_subtrees > 0 {
            format!(", {} identical folders skipped via Git tree ids", s.identical_subtrees)
        } else {
            String::new()
        },
    )?;
    drop(out);
    complete(s.errors)
}

fn compare_arxml_projects(cli: &Cli, left: &Source, right: &Source, paint: &Paint) -> Result<bool> {
    let mut opts = CompareOptions { arxml: cli.arxml(), includes: cli.include.clone(), ..Default::default() };
    if !cli.exclude.is_empty() {
        opts.excludes = cli.exclude.clone();
    }
    let report = match &cli.report {
        Some(path) => match arxml_project::report::Format::of(path) {
            Some(format) => Some((path, format)),
            None => anyhow::bail!("a report is a .html or a .csv file, not {path}"),
        },
        None => None,
    };
    let p = arxml_project::compare(left, right, &opts, cli.all, &Control::default())?;
    if p.files.iter().all(Vec::is_empty) && p.problems.is_empty() {
        anyhow::bail!("there are no .arxml files to compare");
    }
    let sides = [left.info.label(), right.info.label()];
    if let Some((path, format)) = report {
        let text = arxml_project::report::write(&p, [&sides[0], &sides[1]], &opts.arxml.describe(), format);
        arxml_project::report::save(path.as_ref(), &text, false).map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
    }
    // A single file given as a side has no name below it.
    let name = |side: usize, file: u32| match p.files[side][file as usize].as_str() {
        "" => sides[side].clone(),
        name => name.to_owned(),
    };
    let names = |side: usize, files: &[u32]| files.iter().map(|&f| name(side, f)).collect::<Vec<_>>();
    let side_name = |side: usize| ["left", "right"][side];
    let mut out = std::io::stdout().lock();
    if cli.json {
        let element = |e: &Element| {
            serde_json::json!({
                "status": e.status, "type": e.tag, "leftPath": e.paths[0], "rightPath": e.paths[1],
                "leftFiles": names(0, &e.files[0]), "rightFiles": names(1, &e.files[1]),
                "movedFile": e.moved_file, "movedPackage": e.moved_package, "renamed": e.renamed,
                "variant": e.variant, "differences": e.brief,
                "left": e.structure(0), "right": e.structure(1),
            })
        };
        let value = serde_json::json!({
            "identical": p.same_model(),
            "kind": "arxmlProject",
            "summary": p.summary,
            "leftFiles": names(0, &(0..p.files[0].len() as u32).collect::<Vec<_>>()),
            "rightFiles": names(1, &(0..p.files[1].len() as u32).collect::<Vec<_>>()),
            "renamedFiles": p.renamed.iter().map(|&(l, r)| [name(0, l), name(1, r)]).collect::<Vec<_>>(),
            "packageMoves": p.package_moves,
            "elements": p.elements.iter().map(element).collect::<Vec<_>>(),
            "conflicts": p.conflicts.iter().map(|c| serde_json::json!({
                "side": side_name(c.side), "path": c.path, "type": c.tag, "files": names(c.side, &c.files),
            })).collect::<Vec<_>>(),
            "problems": p.problems.iter().map(|e| serde_json::json!({
                "side": side_name(e.side), "path": if e.path.is_empty() { &sides[e.side] } else { &e.path }, "message": e.message,
            })).collect::<Vec<_>>(),
        });
        writeln!(out, "{value}")?;
    } else {
        let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let side = |i: usize| {
            format!("{} in {}", plural(p.summary.elements[i] as usize, "element"), plural(p.files[i].len(), "file"))
        };
        writeln!(out, "Comparing ARXML projects: {} with {}", side(0), side(1))?;
        for &(l, r) in &p.renamed {
            writeln!(out, "Renamed file: {} → {}", visible(&name(0, l)), visible(&name(1, r)))?;
        }
        writeln!(out)?;
        // Elements that did nothing but go with their package are one line.
        let grouped = |e: &Element| {
            let moved = &p.package_moves[e.package_move? as usize];
            (!cli.all && !e.moved_file && moved.elements > 1).then_some(moved)
        };
        for (i, m) in p.package_moves.iter().enumerate() {
            let n = p.elements.iter().filter(|e| e.package_move == Some(i as u32) && grouped(e).is_some()).count();
            if n > 0 {
                let line = format!("  ⇄ {} → {}  {}", visible(&m.from), visible(&m.to), plural(n, "element"));
                writeln!(out, "{}", paint.wrap("34", &line))?;
            }
        }
        for e in p.elements.iter().filter(|e| grouped(e).is_none()) {
            print_element(&mut out, e, &names, cli, paint)?;
        }
        for c in &p.conflicts {
            let line = format!(
                "  ! {}  {}  has contradicting definitions on the {}: {}",
                visible(&c.path),
                c.tag,
                side_name(c.side),
                names(c.side, &c.files).join(", ")
            );
            writeln!(out, "{}", paint.wrap("33", &visible(&line)))?;
        }
        for e in &p.problems {
            let path = if e.path.is_empty() { &sides[e.side] } else { &e.path };
            let line = format!("  ! {path} ({}): {}", side_name(e.side), e.message);
            writeln!(out, "{}", paint.wrap("1;31", &visible(&line)))?;
        }
        let s = &p.summary;
        writeln!(
            out,
            "\n{} same, {} changed, {} moved, {} renamed, {} with only references following a move, {} left only, {} right only",
            s.same,
            paint.wrap("31", &s.changed.to_string()),
            paint.wrap("34", &s.moved.to_string()),
            paint.wrap("34", &s.renamed.to_string()),
            paint.wrap("33", &s.references.to_string()),
            paint.wrap("35", &s.left_only.to_string()),
            paint.wrap("36", &s.right_only.to_string()),
        )?;
        if s.only_ids > 0 {
            writeln!(
                out,
                "{} of the changed differ only in UUIDs, timestamps or checksums (--arxml-ignore uuids leaves them out).",
                s.only_ids
            )?;
        }
        if p.same_model() && !p.elements.is_empty() && p.problems.is_empty() && s.moved > 0 {
            writeln!(out, "Both sides describe the same model, in other files.")?;
        }
    }
    drop(out);
    match p.problems.len() {
        0 => Ok(p.same_model()),
        1 => anyhow::bail!("1 ARXML file or folder could not be read; its elements are missing"),
        n => anyhow::bail!("{n} ARXML files or folders could not be read; their elements are missing"),
    }
}

fn print_element(
    out: &mut impl Write,
    e: &Element,
    names: &impl Fn(usize, &[u32]) -> Vec<String>,
    cli: &Cli,
    paint: &Paint,
) -> Result<()> {
    use arxml_project::Status::*;
    let (color, glyph) = match e.status {
        Same => ("0", '='),
        Changed => ("31", '≠'),
        Moved | Renamed => ("34", '⇄'),
        References => ("33", '≈'),
        LeftOnly => ("35", '←'),
        RightOnly => ("36", '→'),
    };
    let path = if e.path().is_empty() { "(outside the packages)" } else { e.path() };
    let files = [names(0, &e.files[0]).join(", "), names(1, &e.files[1]).join(", ")];
    let mut line = format!("  {glyph} {path}  {}", e.tag);
    if let Some(variant) = &e.variant {
        line += &format!("  (variant {variant})");
    }
    if !e.path().is_empty() {
        let place = match e.status {
            LeftOnly => files[0].clone(),
            _ if e.moved_file => format!("{} → {}", files[0], files[1]),
            _ => files[1].clone(),
        };
        line += &format!("  [{place}]");
    }
    if let (true, Some(from)) = (e.moved_package || e.renamed, &e.paths[0]) {
        line += &format!("  {} from {from}", if e.renamed { "renamed" } else { "moved" });
    }
    if e.status == References {
        line += "  (only references that follow a move)";
    }
    let line = visible(&line).into_owned();
    writeln!(out, "{}", if e.status == Same { line } else { paint.wrap(color, &line) })?;
    if e.status == Changed
        && let (Some(l), Some(r)) = (e.text(0), e.text(1))
    {
        let (l, r) = (text::decode(l.as_bytes()), text::decode(r.as_bytes()));
        let diff = textdiff::diff_docs(&l, &r, &DiffOptions { outline: true, ..Default::default() });
        let mut hunks = Vec::new();
        print_hunks(&mut hunks, &l, &r, &diff, cli.context, paint)?;
        for line in String::from_utf8_lossy(&hunks).lines() {
            writeln!(out, "      {line}")?;
        }
    }
    Ok(())
}

/// Control characters as their visible symbols (␊, ␉ …): a line break in a name
/// would otherwise split its line, and a tab look like spaces.
fn visible(name: &str) -> std::borrow::Cow<'_, str> {
    if !name.chars().any(char::is_control) {
        return name.into();
    }
    name.chars()
        .map(|c| match c as u32 {
            n @ 0..=0x1f => char::from_u32(0x2400 + n).unwrap_or(c),
            0x7f => '\u{2421}',
            _ => c,
        })
        .collect::<String>()
        .into()
}

fn print_tree(out: &mut impl Write, node: &Node, prefix: &str, all: bool, paint: &Paint) -> Result<()> {
    for child in node.children() {
        if child.status == Status::Same && !all {
            continue;
        }
        let path = if prefix.is_empty() { child.name().to_string() } else { format!("{prefix}/{}", child.name()) };
        let is_dir = child.is_container();
        let ignored = [child.left(), child.right()].into_iter().flatten().any(|s| s.ignored);
        let shown =
            format!("{}{}{}", visible(&path), if is_dir { "/" } else { "" }, if ignored { "  [ignored]" } else { "" });
        let line = match child.status {
            Status::Same => format!("  = {shown}"),
            Status::Similar => paint
                .wrap("33", &format!("  ≈ {shown}{}", child.message().map(|m| format!("  ({m})")).unwrap_or_default())),
            Status::Different => paint.wrap("31", &format!("  ≠ {shown}")),
            Status::LeftOnly => paint.wrap("35", &format!("  ← {shown}")),
            Status::RightOnly => paint.wrap("36", &format!("  → {shown}")),
            Status::Error => paint.wrap("1;31", &format!("  ! {shown}: {}", child.message().unwrap_or("error"))),
        };
        writeln!(out, "{line}")?;
        // Orphan folders are summarised by their top entry.
        if matches!(child.status, Status::Different | Status::Similar | Status::Error)
            || (all && child.status == Status::Same)
        {
            print_tree(out, child, &path, all, paint)?;
        }
    }
    Ok(())
}

/// The line terminators of `text` in order (`\n`, `\r\n` or `\r`; none for a last
/// line without one).
fn terminators(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                out.push("\r\n");
                i += 1;
            }
            b'\r' => out.push("\r"),
            b'\n' => out.push("\n"),
            _ => {}
        }
        i += 1;
    }
    out
}

fn compare_files(cli: &Cli, left: &Source, right: &Source, paint: &Paint) -> Result<bool> {
    let mut out = std::io::stdout().lock();
    // Every result, identical ones included, is one JSON document with `--json`.
    let json = |out: &mut std::io::StdoutLock, value: serde_json::Value| writeln!(out, "{value}");
    let (left_entry, right_entry) = (left.stat("")?, right.stat("")?);
    if left_entry.kind != right_entry.kind {
        if cli.json {
            json(
                &mut out,
                serde_json::json!({
                    "identical": false, "kind": "type", "leftKind": left_entry.kind, "rightKind": right_entry.kind,
                }),
            )?;
        } else {
            writeln!(out, "File types differ ({:?} vs {:?})", left_entry.kind, right_entry.kind)?;
        }
        return Ok(false);
    }
    let left_data = left.vfs.read(&left.root).with_context(|| format!("reading {}", left.root))?;
    let right_data = right.vfs.read(&right.root).with_context(|| format!("reading {}", right.root))?;
    // As in a folder comparison: content that is the same or only similar, but other
    // permissions or times. Checked wherever the content is found equal.
    let metadata_differs = |out: &mut std::io::StdoutLock| -> Result<bool> {
        if !cli.metadata {
            return Ok(false);
        }
        let Some(change) = compare::metadata_change(&left_entry, &right_entry) else { return Ok(false) };
        if cli.json {
            json(out, serde_json::json!({ "identical": false, "kind": "metadata", "reason": change }))?;
        } else {
            writeln!(out, "Files differ: {change}")?;
        }
        Ok(true)
    };
    let schemas =
        [cli.left_schema.as_deref().or(cli.schema.as_deref()), cli.right_schema.as_deref().or(cli.schema.as_deref())];
    let symbols = [
        cli.left_symbols.as_deref().or(cli.symbols.as_deref()),
        cli.right_symbols.as_deref().or(cli.symbols.as_deref()),
    ];
    let companions = [schemas[0].or(symbols[0]), schemas[1].or(symbols[1])];
    if *left_data == *right_data
        && companions.iter().all(Option::is_none)
        && !convert::flatbuffers::has_schema(left, "")
        && !convert::flatbuffers::has_schema(right, "")
    {
        if metadata_differs(&mut out)? {
            return Ok(false);
        }
        if cli.json {
            json(&mut out, serde_json::json!({ "identical": true, "kind": "bytes" }))?;
        }
        return Ok(true);
    }
    // Documents, executables, firmware and images are compared through their content view.
    let name = left.root.rsplit('/').next().unwrap_or_default();
    let (views, names) = convert::shared_views([left, right], "", name, [&left_data, &right_data], companions);
    let mut view = if cli.raw { View::Text } else { views.first().copied().unwrap_or(View::Hex) };
    let image = (view == View::Image).then(|| convert::image_diff(name, Some(&left_data), Some(&right_data)));
    if let Some(Err(e)) = &image {
        eprintln!("parallax: {e}; comparing the bytes");
        view = View::Hex;
    }
    if let Some(Ok(d)) = image {
        let same = d.note.is_none() && d.different_pixels == 0;
        if same && metadata_differs(&mut out)? {
            return Ok(false);
        }
        if cli.json {
            let mut value = serde_json::to_value(&d)?;
            value["identical"] = same.into();
            value["kind"] = "image".into();
            json(&mut out, value)?;
            return Ok(same);
        }
        match (&d.note, d.different_pixels) {
            (Some(note), _) => writeln!(out, "Images differ: {note}")?,
            (None, 0) => writeln!(out, "Images have identical pixels; the files differ in encoding")?,
            (None, n) => writeln!(out, "Images differ in {n} of {} pixels, area {:?}", d.total_pixels, d.bounds)?,
        }
        return Ok(same);
    }
    let binary = text::is_binary(&left_data) || text::is_binary(&right_data);
    let binary_differs = |out: &mut std::io::StdoutLock| -> Result<bool> {
        if cli.json {
            let value = serde_json::json!({
                "identical": false,
                "kind": "binary",
                "leftSize": left_data.len(),
                "rightSize": right_data.len(),
            });
            json(out, value)?;
        } else {
            writeln!(out, "Binary files differ ({} vs {} bytes)", left_data.len(), right_data.len())?;
        }
        Ok(false)
    };
    if view == View::Hex || (view == View::Text && binary) {
        return binary_differs(&mut out);
    }
    let (a, b) = if view == View::Text {
        (text::decode(&left_data), text::decode(&right_data))
    } else {
        let render = |view: View, side: usize, data: &[u8]| {
            convert::render_source(view, [left, right][side], "", &names[side], data, companions[side], cli.arxml())
                .with_context(|| format!("{} view", view.label()))
        };
        let both = |view| -> Result<_> {
            Ok((
                text::decode(render(view, 0, &left_data)?.as_bytes()),
                text::decode(render(view, 1, &right_data)?.as_bytes()),
            ))
        };
        match both(view) {
            // Files beside the images that turn out to have no symbols for them (another
            // linker's map, say) do not stand in the way of the comparison.
            Err(e) if view == View::FirmwareSymbols && symbols.iter().all(Option::is_none) => {
                eprintln!("parallax: {e:#}; comparing by address");
                view = View::Firmware;
                both(view)?
            }
            // As in the apps: a file its view cannot read (minified JSON with a trailing
            // comma, a cut document) is compared as it is. Not with files given for
            // the view, which ask for it.
            Err(e) if companions.iter().all(Option::is_none) => {
                if binary {
                    eprintln!("parallax: {e:#}; comparing the bytes");
                    return binary_differs(&mut out);
                }
                eprintln!("parallax: {e:#}; comparing the text");
                view = View::Text;
                (text::decode(&left_data), text::decode(&right_data))
            }
            texts => texts?,
        }
    };
    if view != View::Text && !cli.json {
        writeln!(out, "Comparing as: {}", view.label())?;
    }
    let summary = (view == View::FirmwareSymbols).then(|| convert::firmware::changes(&a.text, &b.text));
    if let Some(summary) = summary.as_ref().filter(|_| !cli.json) {
        writeln!(out, "{summary}")?;
    }
    let opts = DiffOptions {
        whitespace: match cli.whitespace {
            Ws::Exact => WhitespaceMode::Exact,
            Ws::Normalize => WhitespaceMode::Normalize,
            Ws::IgnoreAll => WhitespaceMode::IgnoreAll,
        },
        ignore_case: cli.ignore_case,
        histogram: cli.histogram,
        keyed: convert::keyed_view(view),
        outline: false,
    };
    let diff = textdiff::diff_docs(&a, &b, &opts);
    // With --strict-eol, as in a folder comparison, other line endings in the file's
    // own text are a difference; a content view has no line endings of its own.
    let eol_differs = view == View::Text && terminators(&a.text) != terminators(&b.text);
    let same = diff.sections.is_empty() && !(cli.strict_eol && eol_differs);
    if same && metadata_differs(&mut out)? {
        return Ok(false);
    }
    if cli.json {
        let mut value = serde_json::json!({
            "identical": same,
            "kind": "text",
            "view": view.label(),
            "stats": diff.stats,
            "sections": diff.sections,
            "rows": diff.rows,
            "left": { "encoding": a.encoding, "lineEnding": a.line_ending },
            "right": { "encoding": b.encoding, "lineEnding": b.line_ending },
        });
        if let Some(summary) = summary {
            value["summary"] = summary.into();
        }
        json(&mut out, value)?;
        return Ok(same);
    }
    if diff.sections.is_empty() {
        if eol_differs {
            writeln!(out, "Files differ only in line endings ({:?} vs {:?})", a.line_ending, b.line_ending)?;
        }
        return Ok(same);
    }
    writeln!(out, "{}", paint.wrap("1", &format!("--- {}", left.info.label())))?;
    writeln!(out, "{}", paint.wrap("1", &format!("+++ {}", right.info.label())))?;
    print_hunks(&mut out, &a, &b, &diff, cli.context, paint)?;
    Ok(false)
}

fn print_hunks(
    out: &mut impl Write,
    a: &TextDoc,
    b: &TextDoc,
    diff: &textdiff::TextDiff,
    context: usize,
    paint: &Paint,
) -> Result<()> {
    // Merge sections whose context overlaps, like `diff -u`.
    let rows = &diff.rows;
    let ctx = u32::try_from(context).unwrap_or(u32::MAX);
    let mut groups: Vec<(u32, u32)> = Vec::new();
    for s in &diff.sections {
        let (start, end) = (s.start.saturating_sub(ctx), s.end.saturating_add(ctx).min(rows.len() as u32));
        match groups.last_mut() {
            Some(last) if start <= last.1 => last.1 = end,
            _ => groups.push((start, end)),
        }
    }
    for (start, end) in groups {
        let slice = &rows[start as usize..end as usize];
        let count_l = slice.iter().filter(|r| r.left.is_some()).count();
        let count_r = slice.iter().filter(|r| r.right.is_some()).count();
        // Like `diff -u`: a side without lines in the hunk names the line before it.
        let before_l = rows[..start as usize].iter().filter(|r| r.left.is_some()).count();
        let before_r = rows[..start as usize].iter().filter(|r| r.right.is_some()).count();
        let first_l = before_l + usize::from(count_l > 0);
        let first_r = before_r + usize::from(count_r > 0);
        writeln!(out, "{}", paint.wrap("36", &format!("@@ -{first_l},{count_l} +{first_r},{count_r} @@")))?;
        // Within a section, print removed lines before added ones.
        let mut i = 0;
        while i < slice.len() {
            if matches!(slice[i].kind, RowKind::Equal | RowKind::Minor) {
                write_diff_line(out, a, slice[i].left.unwrap(), ' ', paint)?;
                i += 1;
                continue;
            }
            let j = slice[i..]
                .iter()
                .position(|r| matches!(r.kind, RowKind::Equal | RowKind::Minor))
                .map_or(slice.len(), |p| i + p);
            for row in &slice[i..j] {
                if let Some(l) = row.left {
                    write_diff_line(out, a, l, '-', paint)?;
                }
            }
            for row in &slice[i..j] {
                if let Some(r) = row.right {
                    write_diff_line(out, b, r, '+', paint)?;
                }
            }
            i = j;
        }
    }
    Ok(())
}

fn write_diff_line(out: &mut impl Write, doc: &TextDoc, line: u32, prefix: char, paint: &Paint) -> Result<()> {
    let line = line as usize;
    let body = format!("{prefix}{}", doc.line(line));
    let body = match prefix {
        '-' => paint.wrap("31", &body),
        '+' => paint.wrap("32", &body),
        _ => body,
    };
    writeln!(out, "{body}")?;
    if line + 1 == doc.len() && !doc.ends_with_newline() {
        writeln!(out, "\\ No newline at end of file")?;
    }
    Ok(())
}
