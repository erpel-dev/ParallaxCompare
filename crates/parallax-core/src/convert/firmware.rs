//! Firmware images (Intel HEX, S-record) by symbol: which function, constant or
//! calibration value the bytes belong to.
//!
//! An address map says that bytes differ at 0x0801A2B4; the question is what lives
//! there. The build that made the image knows: its ELF file has every symbol with
//! address and size, its linker map most of them, and the A2L the calibration
//! objects. Such a file with the same name beside the image (`app.elf` for
//! `app.hex`), or one the user selects, names the bytes.
//!
//! The "Firmware by symbol" view lists the symbols by name, each with its bytes
//! in rows of 16 by offset, so a symbol that moved without changing gives the same
//! rows. Addresses follow in a section of their own. Every row starts with what it
//! belongs to and a `│`; the diff pairs rows by that part (see
//! [`crate::textdiff::DiffOptions::keyed`]). Bytes without a symbol are listed by
//! the symbol before them. Nothing in the image is left out.
//!
//! Images hold data where it is stored, so symbols are placed by load address: the
//! start values of RAM variables (`.data`) are found in flash.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol, SymbolKind};

use super::binary::{Segment, firmware_segments};
use super::{a2l, linkmap};
use crate::source::Source;
use crate::vfs::{EntryKind, join, split_parent};
use crate::{Error, Result, text};

/// Extensions of files with symbols, the most exact first.
pub const SYMBOL_FILES: [&str; 5] = ["elf", "axf", "out", "map", "a2l"];
/// Larger symbol files are not read (an ELF with debug info has 100 MB and more).
const MAX_SYMBOL_FILE: u64 = 1 << 30;
/// Between what a row belongs to and its contents.
pub const BAR: &str = " │ ";
const ROW: u64 = 16;
/// This many full rows of one byte value are written as one.
const FILL_ROWS: u64 = 4;
const ADDRESSES: &str = "=== Addresses";

/// Whether a file name is that of a firmware image.
pub fn is_candidate(name: &str) -> bool {
    matches!(
        super::extension(name).as_str(),
        "hex" | "ihex" | "ihx" | "h86" | "mcs" | "a43" | "s19" | "s28" | "s37" | "srec" | "mot" | "sx" | "s"
    )
}

fn sidecars(source: &Source, rel: &str) -> Vec<String> {
    let path = source.path(rel);
    let (dir, name) = split_parent(&path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let file = |p: &String| source.vfs.stat(p).is_ok_and(|s| s.kind == EntryKind::File);
    SYMBOL_FILES.iter().map(|ext| join(dir, &format!("{stem}.{ext}"))).filter(file).collect()
}

/// Whether a file with symbols is beside the image.
pub fn has_symbols(source: &Source, rel: &str) -> bool {
    is_candidate(&source.path(rel)) && !sidecars(source, rel).is_empty()
}

/// Something that takes a range of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Symbol {
    name: String,
    /// `function in .text`, `MAP`.
    what: String,
    address: u64,
    size: u64,
    /// Of several symbols for the same bytes, the lowest names them.
    rank: u8,
}

/// The symbols of a build, and the contents its ELF file has.
#[derive(Default)]
struct Build {
    symbols: Vec<Symbol>,
    /// Start and name of the sections, by load address.
    sections: BTreeMap<u64, String>,
    contents: Vec<(u64, Vec<u8>)>,
    notes: Vec<String>,
}

fn bytes(n: u64) -> String {
    if n == 1 { "1 byte".into() } else { format!("{n} bytes") }
}

fn from_elf(data: &[u8]) -> Result<Build> {
    let file = object::File::parse(data).map_err(|e| Error::Unsupported(format!("symbols: {e}")))?;
    let mut build = Build::default();
    // Virtual address, size in the file, load address.
    let mut segments = Vec::new();
    if let object::File::Elf32(elf) = &file {
        use object::read::elf::ProgramHeader;
        let endian = elf.endian();
        for h in elf.elf_program_headers().iter().filter(|h| h.p_type(endian) == object::elf::PT_LOAD) {
            segments.push((h.p_vaddr(endian).into(), h.p_filesz(endian).into(), h.p_paddr(endian).into()));
        }
    } else if let object::File::Elf64(elf) = &file {
        use object::read::elf::ProgramHeader;
        let endian = elf.endian();
        for h in elf.elf_program_headers().iter().filter(|h| h.p_type(endian) == object::elf::PT_LOAD) {
            segments.push((h.p_vaddr(endian), h.p_filesz(endian), h.p_paddr(endian)));
        }
    } else {
        return Err(Error::Unsupported("symbols: not an ELF file".into()));
    }
    let load = |address: u64| -> Option<u64> {
        let (vaddr, _, paddr) =
            segments.iter().find(|(v, size, _): &&(u64, u64, u64)| address >= *v && address - v < *size)?;
        Some(paddr.wrapping_add(address - vaddr))
    };
    for s in file.segments() {
        if let (Some(at), Ok(data)) = (load(s.address()), s.data())
            && !data.is_empty()
        {
            build.contents.push((at, data.to_vec()));
        }
    }
    let mut names = HashMap::new();
    let mut ends = HashMap::new();
    for s in file.sections().filter(|s| s.size() > 0) {
        let name = s.name().unwrap_or("?").to_string();
        let nobits = matches!(s.kind(), object::SectionKind::UninitializedData | object::SectionKind::UninitializedTls);
        // Debug sections are at address 0 without being loaded, code can be there too.
        let object::SectionFlags::Elf { sh_flags, .. } = s.flags() else { continue };
        if sh_flags.contains(object::elf::SHF_ALLOC)
            && !nobits
            && let Some(at) = load(s.address())
        {
            build.sections.insert(at, name.clone());
            names.insert(s.index(), name);
            ends.insert(s.index(), s.address() + s.size());
        }
    }
    // Bit 0 of a Thumb function's address is the instruction set, not a place.
    let thumb = matches!(file.architecture(), object::Architecture::Arm);
    // The file symbol before local ones says where they are from.
    let mut unit = "";
    // Functions without a size (from assembler files), and where any symbol starts.
    let mut open = Vec::new();
    let mut starts = BTreeSet::new();
    for s in file.symbols() {
        let name = s.name().unwrap_or("");
        if s.kind() == SymbolKind::File {
            unit = name;
            continue;
        }
        // `$t`, `$d`, `$x`: ARM's marks for code and data.
        let mark = name.starts_with('$') && name.as_bytes().get(2).is_none_or(|c| *c == b'.');
        let Some(section) = s.section_index().filter(|_| !name.is_empty() && !mark) else { continue };
        let Some(section_name) = names.get(&section) else { continue };
        let kind = match s.kind() {
            SymbolKind::Text => "function",
            SymbolKind::Data | SymbolKind::Unknown | SymbolKind::Label => "data",
            _ => continue,
        };
        let address = if thumb && s.kind() == SymbolKind::Text { s.address() & !1 } else { s.address() };
        starts.insert(address);
        let mut name = rustc_demangle::try_demangle(name).map_or(name.to_string(), |d| format!("{d:#}"));
        if s.is_local() && !unit.is_empty() {
            let _ = write!(name, " ({})", unit.rsplit(['/', '\\']).next().unwrap_or(unit));
        }
        let rank = if s.is_local() { 2 } else { u8::from(s.is_weak()) };
        let symbol = Symbol { name, what: format!("{kind} in {section_name}"), address, size: s.size(), rank };
        if symbol.size > 0 {
            build.symbols.push(symbol);
        } else if s.kind() == SymbolKind::Text {
            open.push((symbol, ends[&section]));
        }
    }
    for (mut s, end) in open {
        let next = starts.range(s.address + 1..).next().copied().unwrap_or(end).min(end);
        s.size = next.saturating_sub(s.address);
        build.symbols.push(s);
    }
    build.symbols.retain_mut(|s| match load(s.address) {
        Some(at) => {
            s.address = at;
            true
        }
        None => false,
    });
    Ok(build)
}

fn from_map(data: &[u8]) -> Result<Build> {
    let mut build = Build::default();
    for p in linkmap::placed(&text::decode(data).text)? {
        // An input section named only by its kind says no more than its object.
        let name = if p.symbol { p.name } else { format!("{} ({})", p.name, p.object) };
        let what = format!("in {}, {}", p.section, p.object);
        build.symbols.push(Symbol { name, what, address: p.address, size: p.size, rank: u8::from(!p.symbol) });
    }
    Ok(build)
}

fn from_a2l(data: &[u8]) -> Result<Build> {
    let (objects, unknown) = a2l::placed(&text::decode(data).text)?;
    let mut build = Build::default();
    for o in objects {
        build.symbols.push(Symbol { name: o.name, what: o.kind, address: o.address, size: o.size, rank: 0 });
    }
    if unknown > 0 {
        build.notes.push(format!("{unknown} objects of the A2L are left out: their record layout gives no size"));
    }
    Ok(build)
}

fn read_build(name: &str, data: &[u8]) -> Result<Build> {
    let build = if data.starts_with(b"\x7FELF") {
        from_elf(data)?
    } else if linkmap::detect(data).is_some() {
        from_map(data)?
    } else if super::extension(name) == "a2l" {
        from_a2l(data)?
    } else {
        return Err(Error::Unsupported(format!("{name} is not an ELF file, a GNU ld or lld map, or an A2L")));
    };
    if build.symbols.is_empty() {
        return Err(Error::Unsupported(format!("{name} has no symbols with contents")));
    }
    Ok(build)
}

/// The file with symbols: the one selected, else the first beside the image that has any.
fn open_build(source: &Source, rel: &str, selected: Option<&str>) -> Result<(String, Build)> {
    let too_large = |name: &str| Error::Unsupported(format!("{name} is larger than 1 GiB"));
    if let Some(path) = selected {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
        let io = |e| Error::io(path, e);
        if std::fs::metadata(path).map_err(io)?.len() > MAX_SYMBOL_FILE {
            return Err(too_large(&name));
        }
        let build = read_build(&name, &std::fs::read(path).map_err(io)?)?;
        return Ok((name, build));
    }
    let mut failed = None;
    for path in sidecars(source, rel) {
        let name = split_parent(&path).1.to_string();
        let build = source.vfs.stat(&path).and_then(|s| match s.size > MAX_SYMBOL_FILE {
            true => Err(too_large(&name)),
            false => read_build(&name, &source.vfs.read(&path)?),
        });
        match build {
            Ok(build) => return Ok((name, build)),
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    Err(failed.unwrap_or_else(|| {
        Error::Unsupported(
            "no symbols found. Put the .elf, .map or .a2l of the build beside the image under the same name, or select it"
                .into(),
        )
    }))
}

/// A part of the image: a symbol, or bytes between symbols.
struct Piece {
    name: String,
    what: Option<String>,
    /// Bytes without a symbol at the start of a section.
    section: bool,
    /// Where offsets count from, and the bytes from there on.
    start: u64,
    from: u64,
    to: u64,
}

/// Tells pieces of the same name apart, in the order of their addresses: static
/// symbols of two files with one name, say. The first keeps its name.
fn number<'a>(pieces: impl Iterator<Item = &'a mut Piece>) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for p in pieces {
        let n = seen.entry(p.name.clone()).or_default();
        *n += 1;
        if *n > 1 {
            let _ = write!(p.name, " #{n}");
        }
    }
}

/// Divides the image among the symbols. Returns the pieces of symbols and those without one.
fn divide(image: &[Segment], build: &Build) -> (Vec<Piece>, Vec<Piece>) {
    let mut symbols: Vec<&Symbol> = build.symbols.iter().filter(|s| s.size > 0).collect();
    symbols.sort_by(|a, b| {
        (a.address, std::cmp::Reverse(a.size), a.rank, &a.name).cmp(&(
            b.address,
            std::cmp::Reverse(b.size),
            b.rank,
            &b.name,
        ))
    });
    let mut pieces: Vec<Piece> = Vec::new();
    let mut aliases: HashMap<usize, Vec<&str>> = HashMap::new();
    let mut sizes = Vec::new();
    let mut end = 0;
    for s in symbols {
        let to = s.address.saturating_add(s.size);
        match pieces.last() {
            Some(p) if p.from == s.address && end == to => {
                if p.name != s.name {
                    aliases.entry(pieces.len() - 1).or_default().push(&s.name);
                }
                continue;
            }
            // Inside another symbol: its bytes are listed there.
            Some(_) if to <= end => continue,
            _ => {}
        }
        pieces.push(Piece {
            name: s.name.clone(),
            what: Some(s.what.clone()),
            section: false,
            start: s.address,
            from: s.address.max(end),
            to,
        });
        sizes.push(s.size);
        end = to;
    }
    for (i, p) in pieces.iter_mut().enumerate() {
        let what = p.what.as_mut().expect("symbol");
        let _ = write!(what, ", {}", bytes(sizes[i]));
        if let Some(also) = aliases.get(&i) {
            let _ = write!(what, ", also {}", also.join(", "));
        }
    }

    let shown = |p: &Piece| image.iter().any(|s| s.start < p.to && p.from < s.end());
    number(pieces.iter_mut().filter(|p| shown(p)));

    let mut unnamed = Vec::new();
    let mut gap = |from: u64, to: u64, before: Option<&Piece>| {
        // Up to the next section: what follows belongs to that one.
        let mut from = from;
        while from < to {
            let next = build.sections.range(from + 1..to).next().map_or(to, |(a, _)| *a);
            let name = match (build.sections.get(&from), before.filter(|p| p.to == from)) {
                (Some(section), _) => format!("(start of {section})"),
                (None, Some(p)) => format!("(after {})", p.name),
                (None, None) => format!("(0x{from:08X})"),
            };
            let section = build.sections.contains_key(&from);
            unnamed.push(Piece { name, what: None, section, start: from, from, to: next });
            from = next;
        }
    };
    let mut p = 0;
    for seg in image {
        let mut at = seg.start;
        while p < pieces.len() && pieces[p].to <= at {
            p += 1;
        }
        let mut i = p;
        while at < seg.end() {
            let before = i.checked_sub(1).map(|b| &pieces[b]);
            match pieces.get(i).filter(|n| n.from < seg.end()) {
                Some(next) => {
                    if next.from > at {
                        gap(at, next.from, before);
                    }
                    at = at.max(next.to);
                    i += 1;
                }
                None => {
                    gap(at, seg.end(), before);
                    at = seg.end();
                }
            }
        }
    }
    pieces.retain(shown);
    number(unnamed.iter_mut());
    (pieces, unnamed)
}

/// The rows of a piece, indented below it: `name+0010 │ 00 01 … │ text │`.
fn rows(out: &mut String, image: &[Segment], piece: &Piece) {
    let first = image.partition_point(|s| s.end() <= piece.from);
    let segments = &image[first..];
    let byte = |a: u64| {
        let s = segments.iter().find(|s| a < s.end())?;
        (a >= s.start && a >= piece.from && a < piece.to).then(|| s.bytes[(a - s.start) as usize])
    };
    let mut at = piece.from - (piece.from - piece.start) % ROW;
    while at < piece.to {
        // On to the next bytes the image has.
        match segments.iter().find(|s| at.max(piece.from) < s.end()) {
            Some(s) if s.start >= at + ROW => {
                at = s.start - (s.start - piece.start) % ROW;
                continue;
            }
            Some(_) => {}
            None => break,
        }
        let cells: Vec<Option<u8>> = (at..at + ROW).map(byte).collect();
        let offset = at - piece.start;
        if let Some(fill) = cells[0].filter(|_| cells.iter().all(|c| *c == cells[0])) {
            let segment = segments.iter().find(|s| at < s.end()).expect("has bytes");
            let rest =
                &segment.bytes[(at - segment.start) as usize..(piece.to.min(segment.end()) - segment.start) as usize];
            let run = rest.iter().position(|b| *b != fill).unwrap_or(rest.len()) as u64 / ROW;
            if run >= FILL_ROWS {
                let _ = writeln!(out, "  {}+{offset:04X}{BAR}{fill:02X} × {}", piece.name, run * ROW);
                at += run * ROW;
                continue;
            }
        }
        let _ = write!(out, "  {}+{offset:04X}{BAR}", piece.name);
        // Short symbols need no full row, longer ones line up.
        let width = (piece.to - piece.start).min(ROW) as usize;
        for c in &cells[..width] {
            match c {
                Some(b) => {
                    let _ = write!(out, "{b:02X} ");
                }
                None => out.push_str("   "),
            }
        }
        out.push_str("│ ");
        for c in &cells[..width] {
            out.push(match c {
                Some(b) if b.is_ascii_graphic() || *b == b' ' => *b as char,
                Some(_) => '.',
                None => ' ',
            });
        }
        out.push('\n');
        at += ROW;
    }
}

/// How many bytes the image and the ELF file it should come from do not share, and
/// the address of the first.
fn mismatch(image: &[Segment], contents: &[(u64, Vec<u8>)]) -> Option<(u64, u64)> {
    let mut found: Option<(u64, u64)> = None;
    for (start, data) in contents {
        for s in image.iter().filter(|s| s.start < start + data.len() as u64 && *start < s.end()) {
            let (from, to) = (s.start.max(*start), s.end().min(start + data.len() as u64));
            let a = &s.bytes[(from - s.start) as usize..(to - s.start) as usize];
            let b = &data[(from - start) as usize..(to - start) as usize];
            for (i, _) in a.iter().zip(b).enumerate().filter(|(_, (a, b))| a != b) {
                let at = from + i as u64;
                found = Some(found.map_or((1, at), |(n, first)| (n + 1, first.min(at))));
            }
        }
    }
    found
}

/// The "Firmware by symbol" view of an image, with the symbols of `selected` or of
/// a file beside it.
pub fn by_symbol(source: &Source, rel: &str, data: &[u8], selected: Option<&str>) -> Result<String> {
    let (image, notes) = firmware_segments(data)?;
    let (file, build) = open_build(source, rel, selected)?;
    render(&image, &notes, &file, &build)
}

fn render(image: &[Segment], notes: &[String], file: &str, build: &Build) -> Result<String> {
    let (mut pieces, mut unnamed) = divide(image, build);
    if pieces.is_empty() {
        return Err(Error::Unsupported(format!("no symbol of {file} is in the address range of the image")));
    }
    pieces.sort_by(|a, b| (&a.name, a.from).cmp(&(&b.name, b.from)));
    unnamed.sort_by(|a, b| (&a.name, a.from).cmp(&(&b.name, b.from)));
    let total: u64 = image.iter().map(|s| s.bytes.len() as u64).sum();
    let loose: u64 = unnamed.iter().map(|p| p.to - p.from).sum();
    let mut out = String::with_capacity(total as usize * 6 + 4096);
    let _ = writeln!(out, "Symbols from{BAR}{file}");
    let _ = writeln!(out, "Contents{BAR}{}, {} without a symbol", bytes(total), bytes(loose));
    let _ = writeln!(out, "Symbols{BAR}{}", pieces.len());
    for n in notes.iter().chain(&build.notes) {
        // The header and start address are facts, the rest is wrong with the file.
        let mark = if n.starts_with("start address: ") || n.starts_with("header: ") { "Record │ " } else { "! " };
        let _ = writeln!(out, "{mark}{n}");
    }
    if let Some((n, first)) = mismatch(image, &build.contents) {
        let verb = if n == 1 { "differs" } else { "differ" };
        let _ = writeln!(
            out,
            "! {} {verb} from {file}, the first at 0x{first:08X}: changed after linking (checksum, calibration), or another build's symbols",
            bytes(n)
        );
    }
    // Headings and blank lines are the same on both sides, whatever the image holds.
    let _ = writeln!(out, "\n=== Symbols ===");
    for p in &pieces {
        let _ = writeln!(out, "{}{BAR}{}", p.name, p.what.as_deref().unwrap_or(""));
        rows(&mut out, image, p);
    }
    let _ = writeln!(out, "\n=== Bytes without a symbol ===");
    for p in &unnamed {
        rows(&mut out, image, p);
    }
    let _ = writeln!(out, "\n{ADDRESSES} ===");
    // What follows a symbol, or is named by its address, has its place already.
    for p in pieces.iter().chain(unnamed.iter().filter(|p| p.section)) {
        let _ = writeln!(out, "{}{BAR}0x{:08X}", p.name, p.from);
    }
    Ok(out)
}

/// A symbol as the view shows it.
#[derive(Default, PartialEq, Eq)]
struct Shown<'a> {
    /// Kind, section, size and other names.
    what: &'a str,
    size: &'a str,
    /// The bytes by offset.
    rows: BTreeMap<&'a str, Vec<&'a str>>,
    address: &'a str,
}

/// The symbols of a view, and the lines about bytes without one.
fn read_view(view: &str) -> (BTreeMap<&str, Shown<'_>>, Vec<&str>) {
    let mut out: BTreeMap<&str, Shown> = BTreeMap::new();
    let mut unnamed = Vec::new();
    let (mut symbols, mut addresses) = (false, false);
    let mut heading = false;
    let mut current = None;
    for line in view.lines() {
        if line.starts_with("=== ") {
            symbols = line == "=== Symbols ===";
            addresses = line.starts_with(ADDRESSES);
            heading = true;
            current = None;
        } else if let Some((key, rest)) = line.split_once(BAR) {
            if addresses {
                match out.get_mut(key) {
                    Some(shown) => shown.address = rest,
                    None => unnamed.push(line),
                }
            } else if symbols {
                match current.filter(|_| line.starts_with(' ')) {
                    None => {
                        current = Some(key);
                        let size = rest.split(", ").find(|p| p.ends_with(" bytes") || *p == "1 byte");
                        let shown = out.entry(key).or_default();
                        (shown.what, shown.size) = (rest, size.unwrap_or(""));
                    }
                    Some(name) => {
                        let cells = rest.split('│').next().unwrap_or(rest);
                        let shown = out.entry(name).or_default();
                        let offset = key.rsplit_once('+').map_or(key, |(_, o)| o);
                        shown.rows.insert(offset, cells.split_whitespace().collect());
                    }
                }
            } else if heading {
                unnamed.push(line);
            }
        }
    }
    (out, unnamed)
}

/// What differs between two images, from their views: `2 symbols changed: kRate
/// (2 bytes), Can_Init (64 → 68 bytes); 1 added: Can_Stop; 40 moved only`.
pub fn changes(left: &str, right: &str) -> String {
    const NAMED: usize = 6;
    let ((l, l_unnamed), (r, r_unnamed)) = (read_view(left), read_view(right));
    let (mut changed, mut added, mut removed, mut moved) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for (name, a) in &l {
        let Some(b) = r.get(name) else {
            removed.push(name.to_string());
            continue;
        };
        if a.size != b.size {
            let from = a.size.split(' ').next().unwrap_or_default();
            changed.push(format!("{name} ({from} → {})", b.size));
        } else if a.rows != b.rows {
            // Fill rows make the rows uneven; then only the rows can be counted.
            let keys: BTreeSet<_> = a.rows.keys().chain(b.rows.keys()).collect();
            let plain = |v: &Option<&Vec<&str>>| v.is_some_and(|v| !v.contains(&"×"));
            let mut n = 0;
            let mut exact = true;
            for k in keys {
                let (x, y) = (a.rows.get(*k), b.rows.get(*k));
                if x != y {
                    exact &= plain(&x) && plain(&y);
                    if let (Some(x), Some(y)) = (x, y) {
                        n += x.iter().zip(y).filter(|(x, y)| x != y).count() as u64;
                    }
                }
            }
            changed.push(if exact && n > 0 { format!("{name} ({})", bytes(n)) } else { name.to_string() });
        } else if a.what != b.what {
            changed.push(name.to_string());
        } else if a.address != b.address {
            moved += 1;
        }
    }
    added.extend(r.keys().filter(|k| !l.contains_key(*k)).map(|k| k.to_string()));
    let list = |names: &[String]| {
        let more = names.len().saturating_sub(NAMED);
        let shown = names[..names.len() - more].join(", ");
        if more > 0 { format!("{shown} and {more} more") } else { shown }
    };
    let symbols = |n: usize| if n == 1 { "1 symbol".to_string() } else { format!("{n} symbols") };
    let mut parts = Vec::new();
    if !changed.is_empty() {
        parts.push(format!("{} changed: {}", symbols(changed.len()), list(&changed)));
    }
    if !added.is_empty() {
        parts.push(format!("{} added: {}", added.len(), list(&added)));
    }
    if !removed.is_empty() {
        parts.push(format!("{} removed: {}", removed.len(), list(&removed)));
    }
    if moved > 0 {
        parts.push(format!("{moved} moved without a change"));
    }
    if l_unnamed != r_unnamed {
        parts.push("bytes without a symbol differ".into());
    }
    if parts.is_empty() {
        return "No symbol changed or moved.".into();
    }
    let text = parts.join("; ");
    format!("{}{}.", text[..1].to_uppercase(), &text[1..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{SourceOptions, SourceSpec};
    use crate::textdiff::{DiffOptions, diff_docs};

    macro_rules! fixture {
        ($name:literal) => {
            include_bytes!(concat!("../../tests/fixtures/firmware/", $name))
        };
    }
    const HEX: [&[u8]; 2] = [fixture!("v1/ecu.hex"), fixture!("v2/ecu.hex")];
    const SREC: &[u8] = fixture!("v1/ecu.s19");
    const ELF: [&[u8]; 2] = [fixture!("v1/ecu.elf"), fixture!("v2/ecu.elf")];
    const MAP: [&[u8]; 2] = [fixture!("v1/ecu.map"), fixture!("v2/ecu.map")];
    const A2L: [&[u8]; 2] = [fixture!("v1/ecu.a2l"), fixture!("v2/ecu.a2l")];

    fn view(image: &[u8], name: &str, symbols: &[u8]) -> String {
        let (segments, notes) = firmware_segments(image).unwrap();
        render(&segments, &notes, name, &read_build(name, symbols).unwrap()).unwrap()
    }

    /// The image as the view shows it: every byte by its address.
    fn shown_bytes(view: &str) -> BTreeMap<u64, u8> {
        let mut starts = HashMap::new();
        for line in view.lines().skip_while(|l| !l.starts_with(ADDRESSES)).skip(1) {
            let (name, address) = line.split_once(BAR).unwrap();
            starts.insert(name, u64::from_str_radix(&address[2..], 16).unwrap());
        }
        let mut out = BTreeMap::new();
        for line in view.lines().filter(|l| l.starts_with("  ") && !l.starts_with("  (")) {
            let (key, cells) = line.trim_start().split_once(BAR).unwrap();
            let (name, offset) = key.rsplit_once('+').unwrap();
            let at = starts[name] + u64::from_str_radix(offset, 16).unwrap();
            for (i, b) in cells.split('│').next().unwrap().split_whitespace().enumerate() {
                assert_eq!(out.insert(at + i as u64, u8::from_str_radix(b, 16).unwrap()), None, "{line}");
            }
        }
        out
    }

    #[test]
    fn bytes_go_to_the_symbols_of_the_elf_file() {
        let text = view(HEX[0], "ecu.elf", ELF[0]);
        for expected in [
            "K_IdleSpeed │ data in .calib, 2 bytes\n  K_IdleSpeed+0000 │ EE 02 │ ..\n",
            "Engine_Version │ data in .text, 13 bytes\n  Engine_Version+0000 │ 45 4E 47",
            // The start value of a RAM variable, found where flash holds it.
            "Engine_TargetSpeed │ data in .data, 2 bytes\n  Engine_TargetSpeed+0000 │ EE 02 │",
            "Engine_TargetSpeed │ 0x08000174\n",
            // Thumb functions start at an even address; the strong name comes first.
            "Default_Handler │ function in .text, 2 bytes, also HardFault_Handler, NMI_Handler\n",
            "Default_Handler │ 0x08000010\n",
            "  (after Default_Handler)+0000 │ 00 00",
        ] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
        // RAM variables without contents are not part of the image, nor ARM's marks.
        assert!(!text.contains("Can_Registers") && !text.contains("$t"), "{text}");
        assert!(!text.contains("! "), "{text}");
    }

    #[test]
    fn every_byte_is_shown_once_and_where_it_is() {
        for (image, name, symbols) in [
            (HEX[0], "ecu.elf", ELF[0]),
            (HEX[1], "ecu.elf", ELF[1]),
            (HEX[1], "ecu.map", MAP[1]),
            (HEX[0], "ecu.a2l", A2L[0]),
            // Symbols of another build still leave nothing out.
            (HEX[1], "ecu.elf", ELF[0]),
        ] {
            let text = view(image, name, symbols);
            let (segments, _) = firmware_segments(image).unwrap();
            let shown = shown_bytes(&text);
            for (a, b) in &shown {
                let s = segments.iter().find(|s| *a >= s.start && *a < s.end()).unwrap();
                assert_eq!(s.bytes[(a - s.start) as usize], *b, "0x{a:08X}");
            }
            let loose: usize = text
                .lines()
                .filter(|l| l.starts_with("  ("))
                .map(|l| l.split('│').nth(1).unwrap().split_whitespace().count())
                .sum();
            assert_eq!(shown.len() + loose, segments.iter().map(|s| s.bytes.len()).sum::<usize>(), "{name}\n{text}");
        }
    }

    #[test]
    fn records_and_symbol_files_agree() {
        let without_records =
            |v: String| v.lines().filter(|l| !l.starts_with("Record")).map(str::to_string).collect::<Vec<_>>();
        assert_eq!(without_records(view(HEX[0], "ecu.elf", ELF[0])), without_records(view(SREC, "ecu.elf", ELF[0])));
        let map = view(HEX[0], "ecu.map", MAP[0]);
        assert!(
            map.contains("Engine_TargetSpeed │ in .data, engine.o, 2 bytes\n  Engine_TargetSpeed+0000 │ EE 02 │"),
            "{map}"
        );
        assert!(map.contains("Can_Config │ 0x08010000\n"), "{map}");
        let a2l = view(HEX[0], "ecu.a2l", A2L[0]);
        assert!(a2l.contains("KL_IgnitionAdvance │ CURVE, 16 bytes\n"), "{a2l}");
        assert!(a2l.contains("KF_FuelMap │ MAP, 32 bytes\n"), "{a2l}");
        assert!(a2l.contains("K_IdleSpeed │ VALUE, 2 bytes\n"), "{a2l}");
    }

    #[test]
    fn moved_code_lines_up_and_changes_are_named() {
        let (l, r) = (view(HEX[0], "ecu.elf", ELF[0]), view(HEX[1], "ecu.elf", ELF[1]));
        let summary = changes(&l, &r);
        for expected in [
            "Can_Config (2 bytes)",
            "KL_IgnitionAdvance (1 byte)",
            "Engine_TargetSpeed (2 bytes)",
            "1 added: Can_BusOff",
            "moved without a change",
        ] {
            assert!(summary.contains(expected), "{expected}: {summary}");
        }
        assert!(!summary.contains("K_IdleSpeed") && !summary.contains("removed"), "{summary}");
        assert_eq!(changes(&l, &l), "No symbol changed or moved.");
        // The rows of a function that only moved are equal, and a changed row pairs with its own.
        let (l, r) = (crate::text::decode(l.as_bytes()), crate::text::decode(r.as_bytes()));
        let diff = diff_docs(&l, &r, &DiffOptions { keyed: true, ..Default::default() });
        let mut paired = 0;
        for row in &diff.rows {
            if let (Some(a), Some(b)) = (row.left, row.right) {
                let key = |t: &str| t.split_once(BAR).map(|(k, _)| k.to_string());
                assert_eq!(key(l.line(a as usize)), key(r.line(b as usize)));
                paired += 1;
            }
        }
        assert!(paired > 60);
        let kind_of = |start: &str| {
            let n = (0..l.len()).find(|n| l.line(*n).starts_with(start)).unwrap() as u32;
            diff.rows.iter().find(|r| r.left == Some(n)).unwrap().kind
        };
        use crate::textdiff::RowKind;
        assert_eq!(kind_of("  Engine_Version+0000"), RowKind::Equal);
        assert_eq!(kind_of("Engine_Version │ 0x"), RowKind::Changed);
        assert_eq!(kind_of("  Can_Config+0000"), RowKind::Changed);
    }

    /// [code at 0, `.payload` moved, the first of two `state` changed]
    const EDGE: [(&[u8], &[u8]); 3] = [
        (fixture!("edge/base/ecu.hex"), fixture!("edge/base/ecu.elf")),
        (fixture!("edge/moved/ecu.hex"), fixture!("edge/moved/ecu.elf")),
        (fixture!("edge/changed/ecu.hex"), fixture!("edge/changed/ecu.elf")),
    ];

    #[test]
    fn sections_at_address_zero_have_symbols() {
        let text = view(EDGE[0].0, "ecu.elf", EDGE[0].1);
        assert!(text.contains("entry │ function in .text, 4 bytes\n  entry+0000 │ 00 BF 70 47 │"), "{text}");
        assert!(text.contains("\nentry │ 0x00000000\n"), "{text}");
    }

    #[test]
    fn bytes_without_a_symbol_that_move_are_a_difference() {
        let [l, r] = [EDGE[0], EDGE[1]].map(|(image, elf)| view(image, "ecu.elf", elf));
        assert!(l.contains("  (start of .payload)+0000 │ 01 02 03 04 │"), "{l}");
        let (l_lines, r_lines): (Vec<_>, Vec<_>) = l.lines().zip(r.lines()).filter(|(a, b)| a != b).unzip();
        assert_eq!(l_lines, ["(start of .payload) │ 0x00002000"]);
        assert_eq!(r_lines, ["(start of .payload) │ 0x00003000"]);
        assert_eq!(changes(&l, &r), "Bytes without a symbol differ.");
    }

    #[test]
    fn symbols_of_one_name_stay_apart() {
        let [l, r] = [EDGE[0], EDGE[2]].map(|(image, elf)| view(image, "ecu.elf", elf));
        assert!(l.contains("\nstate (driver.c) │ 0x00001000\nstate (driver.c) #2 │ 0x00001001\n"), "{l}");
        assert_eq!(changes(&l, &r), "1 symbol changed: state (driver.c) (1 byte).");
        assert_eq!(changes(&r, &l), "1 symbol changed: state (driver.c) (1 byte).");
    }

    #[test]
    fn symbols_of_another_build_are_noticed() {
        let text = view(HEX[1], "ecu.elf", ELF[0]);
        assert!(text.contains("differ from ecu.elf, the first at 0x"), "{text}");
        let none = render(
            &firmware_segments(b":0400000001020304F2\n").unwrap().0,
            &[],
            "ecu.elf",
            &read_build("ecu.elf", ELF[0]).unwrap(),
        );
        assert!(none.unwrap_err().to_string().contains("no symbol of ecu.elf"));
        for (name, data) in [("x.elf", b"\x7FELF".as_slice()), ("x.map", b"not a map"), ("x.a2l", b"")] {
            assert!(read_build(name, data).is_err(), "{name}");
        }
    }

    #[test]
    fn long_fills_are_one_row_and_short_gaps_split_symbols() {
        let segment = |start, bytes: Vec<u8>| Segment { start, bytes };
        let symbol =
            |name: &str, address, size| Symbol { name: name.into(), what: "data".into(), address, size, rank: 0 };
        let build = Build {
            symbols: vec![symbol("table", 0x100, 0x100), symbol("nested", 0x110, 4), symbol("overlap", 0x1F8, 0x10)],
            ..Default::default()
        };
        let mut bytes = vec![0xFF; 0x100];
        bytes[0] = 1;
        let image = [segment(0x100, bytes), segment(0x204, vec![7; 8])];
        let text = render(&image, &[], "x.map", &build).unwrap();
        assert!(text.contains("  table+0000 │ 01 FF"), "{text}");
        assert!(text.contains("  table+0010 │ FF × 240\n"), "{text}");
        assert!(!text.contains("nested"), "{text}");
        // Partly under another symbol and partly absent from the image: offsets still count from its start.
        assert!(text.contains("  overlap+0000 │                                     07 07 07 07 │"), "{text}");
        assert!(text.contains("  (after overlap)+0000 │ 07 07 07 07 │"), "{text}");
        let far = [segment(0x100, vec![1; 4]), segment(0xF000_0000, vec![2; 4])];
        assert!(render(&far, &[], "x.map", &build).unwrap().contains("  (0xF0000000)+0000 │ 02 02"));
    }

    #[test]
    fn symbol_files_are_found_beside_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, data: &[u8]| std::fs::write(dir.path().join(name), data).unwrap();
        write("ecu.hex", HEX[0]);
        let source = SourceSpec::Local { path: dir.path().to_string_lossy().into_owned() }
            .open(SourceOptions::default())
            .unwrap();
        assert!(!has_symbols(&source, "ecu.hex"));
        assert!(by_symbol(&source, "ecu.hex", HEX[0], None).unwrap_err().to_string().contains("no symbols found"));
        write("ecu.map", b"another linker's map");
        assert!(has_symbols(&source, "ecu.hex"));
        assert!(by_symbol(&source, "ecu.hex", HEX[0], None).is_err());
        // One that has no symbols does not hide the next.
        write("ecu.a2l", A2L[0]);
        assert!(by_symbol(&source, "ecu.hex", HEX[0], None).unwrap().starts_with("Symbols from │ ecu.a2l\n"));
        write("ecu.elf", ELF[0]);
        assert!(by_symbol(&source, "ecu.hex", HEX[0], None).unwrap().starts_with("Symbols from │ ecu.elf\n"));
        let other = dir.path().join("ecu.a2l");
        let selected = by_symbol(&source, "ecu.hex", HEX[0], other.to_str()).unwrap();
        assert!(selected.starts_with("Symbols from │ ecu.a2l\n"));
        assert!(!has_symbols(&source, "ecu.elf") && !is_candidate("ecu.bin"));
    }

    #[test]
    fn damaged_symbol_files_do_not_panic() {
        let (segments, _) = firmware_segments(HEX[0]).unwrap();
        for (name, data) in [("x.elf", ELF[0]), ("x.map", MAP[0]), ("x.a2l", A2L[0])] {
            for at in (0..data.len()).step_by(data.len() / 400 + 1) {
                let mut changed = data.to_vec();
                changed[at] ^= 0x7F;
                for damaged in [&changed[..], &data[..at]] {
                    if let Ok(build) = read_build(name, damaged) {
                        let _ = render(&segments, &[], name, &build);
                    }
                }
            }
        }
    }
}
