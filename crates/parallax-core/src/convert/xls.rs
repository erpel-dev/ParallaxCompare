//! Excel 97–2003 workbooks (.xls, BIFF8), read with calamine. The text matches
//! what the .xlsx reader shows for the same workbook saved as .xlsx: a header
//! per sheet, a line per row with cells, tab-separated values and `{=…}` formulas.

use std::collections::BTreeMap;
use std::io::Cursor;

use calamine::{Data, Reader, Xls};

use crate::{Error, Result};

pub fn text(data: &[u8]) -> Result<String> {
    if !sheet_sizes_fit(data)? {
        return Err(Error::Unsupported("the .xls file is damaged: a sheet is larger than the format allows".into()));
    }
    // A parser bug on a damaged file must not take the app down.
    std::panic::catch_unwind(|| read(data))
        .map_err(|_| Error::Unsupported("the .xls file could not be parsed".into()))?
}

/// Whether the sheets are of a possible size, in what they declare (the DIMENSIONS
/// record) and by the positions of their cells: calamine allocates the whole
/// rectangle, and an allocation that fails ends the process.
fn sheet_sizes_fit(data: &[u8]) -> Result<bool> {
    use std::io::Read;
    // This also refuses a file whose sector table loops, which calamine would follow
    // until the memory is full.
    let mut file = cfb::CompoundFile::open(Cursor::new(data)).map_err(|e| Error::Unsupported(format!(".xls: {e}")))?;
    let mut stream = Vec::new();
    for name in ["/Workbook", "/Book"] {
        if let Ok(s) = file.open_stream(name) {
            let read = s.take(data.len() as u64).read_to_end(&mut stream);
            read.map_err(|e| Error::Unsupported(format!(".xls: {e}")))?;
            break;
        }
    }
    // Sheets are read from where their BOUNDSHEET record says, which in a damaged
    // file can be anywhere in the stream.
    let globals = records(&stream).take_while(|&(kind, _)| kind != EOF);
    let sheets = globals.filter(|&(kind, _)| kind == 0x0085).filter_map(|(_, r)| r.first_chunk::<4>());
    Ok(sheets.map(|at| u32::from_le_bytes(*at) as usize).all(|at| {
        // Up to the end of the sheet, without what is embedded in it: the numbers of
        // a chart are records like those of cells. As calamine reads it.
        let (mut embedded, mut in_sheet) = (0u32, false);
        for (kind, r) in records(stream.get(at..).unwrap_or_default()) {
            match kind {
                BOF if in_sheet => embedded += 1,
                BOF => in_sheet = true,
                EOF if embedded == 0 => break,
                EOF => embedded -= 1,
                _ if embedded == 0 && !fits(kind, r) => return false,
                _ => {}
            }
        }
        true
    }))
}

const BOF: u16 = 0x0809;
const EOF: u16 = 0x000A;

/// Whether a record of a sheet stays within the rows and columns the format has.
fn fits(kind: u16, r: &[u8]) -> bool {
    const MAX_ROWS: u32 = 65_536;
    const MAX_COLUMNS: u32 = 256;
    let short = |at: usize| u32::from(u16::from_le_bytes([r[at], r[at + 1]]));
    let long = |at: usize| short(at) | short(at + 2) << 16;
    match (kind, r.len()) {
        (0x0200, 10) => short(0) <= short(2) && short(6) <= MAX_COLUMNS,
        (0x0200, 14 | 16) => long(0) <= long(4) && long(4) <= MAX_ROWS && short(10) <= MAX_COLUMNS,
        // MULRK: a row, its first column, 6 bytes per cell, and the last column.
        (0x00BD, len @ 6..) => short(2) + (len as u32 - 6) / 6 <= MAX_COLUMNS && short(len - 2) < MAX_COLUMNS,
        // Other cells: FORMULA, RSTRING, LABELSST, NUMBER, LABEL, BOOLERR and RK,
        // each with its row and column.
        (0x0006 | 0x00D6 | 0x00FD | 0x0203 | 0x0204 | 0x0205 | 0x027E, 4..) => short(2) < MAX_COLUMNS,
        _ => true,
    }
}

/// The records of a BIFF stream, with their type, up to one that is cut.
fn records(mut stream: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let (header, rest) = stream.split_first_chunk::<4>()?;
        let (record, next) = rest.split_at_checked(u16::from_le_bytes([header[2], header[3]]) as usize)?;
        stream = next;
        Some((u16::from_le_bytes([header[0], header[1]]), record))
    })
}

fn read(data: &[u8]) -> Result<String> {
    let mut book = Xls::new(Cursor::new(data)).map_err(|e| Error::Unsupported(format!(".xls: {e}")))?;
    let mut out = String::new();
    for name in book.sheet_names() {
        out.push_str(&format!("=== Sheet: {name} ===\n"));
        let values = book.worksheet_range(&name).map_err(|e| Error::Unsupported(format!(".xls: {e}")))?;
        let formulas = book.worksheet_formula(&name).unwrap_or_default();
        // (row, column) from the sheet's top left; both ranges start at their first used cell.
        let mut cells: BTreeMap<u32, BTreeMap<u32, (String, String)>> = BTreeMap::new();
        let (r0, c0) = values.start().unwrap_or_default();
        for (r, c, value) in values.cells() {
            let shown = shown(value);
            if !shown.is_empty() {
                cells.entry(r0 + r as u32).or_default().entry(c0 + c as u32).or_default().0 = shown;
            }
        }
        let (r0, c0) = formulas.start().unwrap_or_default();
        for (r, c, formula) in formulas.cells() {
            if !formula.is_empty() {
                cells.entry(r0 + r as u32).or_default().entry(c0 + c as u32).or_default().1 = comparisons(formula);
            }
        }
        // Rows without cells are left out, as an .xlsx has no <row> for them.
        for row in cells.values() {
            let mut line: Vec<String> = Vec::new();
            for (&col, (value, formula)) in row {
                line.resize(col as usize, String::new());
                line.push(if formula.is_empty() { value.clone() } else { format!("{value} {{={formula}}}") });
            }
            out.push_str(&line.join("\t"));
            out.push('\n');
        }
    }
    Ok(out)
}

/// calamine 0.37 swaps PtgGe (0x0C) and PtgGt (0x0D) when it decodes a formula;
/// swap `>` and `>=` back outside string literals and quoted sheet names.
fn comparisons(formula: &str) -> String {
    let mut out = String::with_capacity(formula.len() + 2);
    let mut quote: Option<char> = None;
    let mut chars = formula.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            (None, '>') if !out.ends_with('<') => {
                if chars.next_if_eq(&'=').is_some() {
                    out.push('>');
                } else {
                    out.push_str(">=");
                }
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

fn shown(value: &Data) -> String {
    match value {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => number(*f),
        // Dates are serial day numbers, as in the <v> of an .xlsx cell.
        Data::DateTime(d) => number(d.as_f64()),
        Data::Bool(b) => (if *b { "TRUE" } else { "FALSE" }).to_string(),
        Data::Error(e) => e.to_string(),
    }
}

/// A number as spreadsheet applications store it in .xlsx: 15 significant digits,
/// exponent notation for very large and very small values (`1E+020`, `2.5E-005`).
fn number(f: f64) -> String {
    if !f.is_finite() {
        return f.to_string();
    }
    if f == 0.0 {
        return "0".into();
    }
    let sci = format!("{f:.14e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |s: String| {
        if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
    };
    if (-4..15).contains(&exp) {
        trim(format!("{:.*}", (14 - exp).max(0) as usize, mantissa.parse::<f64>().unwrap_or(0.0) * 10f64.powi(exp)))
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}E{sign}{:03}", trim(mantissa.to_string()), exp.abs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XLS: &[u8] =
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/legacy-office/xls-workbook.xls"));
    const XLSX: &[u8] =
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/legacy-office/xls-workbook.xlsx"));

    #[test]
    fn impossible_sheet_sizes_are_refused() {
        let good: &[u8] = include_bytes!("../../tests/fixtures/legacy-office/xls-workbook.xls");
        assert!(sheet_sizes_fit(good).unwrap());
        let at = good.windows(4).position(|w| w == [0x00, 0x02, 14, 0]).expect("a DIMENSIONS record") + 4;
        for (first, end, columns) in [(0u32, u32::MAX, 9u16), (5, 1, 9), (0, 9, u16::MAX)] {
            let mut bad = good.to_vec();
            bad[at..at + 4].copy_from_slice(&first.to_le_bytes());
            bad[at + 4..at + 8].copy_from_slice(&end.to_le_bytes());
            bad[at + 10..at + 12].copy_from_slice(&columns.to_le_bytes());
            assert!(text(&bad).unwrap_err().to_string().contains("larger than"), "{first} {end} {columns}");
        }
    }

    /// The numbers of an embedded chart are no cells, and neither is what follows a sheet.
    #[test]
    fn only_the_cells_of_a_sheet_count() {
        let record =
            |kind: u16, data: &[u8]| [&kind.to_le_bytes()[..], &(data.len() as u16).to_le_bytes(), data].concat();
        let number = record(0x0203, &[0, 0, 0xF4, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let (bof, eof) = (record(BOF, &[0; 16]), record(EOF, &[]));
        let book = |sheet: &[Vec<u8>]| {
            let globals = [bof.clone(), record(0x0085, &(20u32 + 8 + 4).to_le_bytes()), eof.clone()].concat();
            let stream = [globals, sheet.concat()].concat();
            let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
            std::io::Write::write_all(&mut file.create_stream("/Workbook").unwrap(), &stream).unwrap();
            file.into_inner().into_inner()
        };
        let fits = |sheet: &[Vec<u8>]| sheet_sizes_fit(&book(sheet)).unwrap();
        let n = || number.clone();
        assert!(!fits(&[bof.clone(), n(), eof.clone()]), "a cell in column 500");
        assert!(fits(&[bof.clone(), bof.clone(), n(), eof.clone(), eof.clone()]), "in a chart");
        assert!(fits(&[bof.clone(), eof.clone(), bof.clone(), n(), eof.clone()]), "after the sheet");
        assert!(!fits(&[bof.clone(), bof.clone(), eof.clone(), n(), eof.clone()]), "after a chart");
    }

    /// A sheet's rows of numbers: as many cells as the record is long.
    #[test]
    fn rows_of_numbers_end_within_the_sheet() {
        let good: &[u8] = include_bytes!("../../tests/fixtures/legacy-office/xls-workbook.xls");
        let at = good.windows(4).position(|w| w == [0x00, 0x02, 14, 0]).expect("a DIMENSIONS record");
        // In its place, a MULRK record of the same 14 bytes: one cell, in the last
        // column or, by its first or its last column, past it.
        for (first, last, fits) in [(255u16, 255u16, true), (256, 256, false), (0, 999, false)] {
            let mut file = good.to_vec();
            file[at..at + 2].copy_from_slice(&0x00BDu16.to_le_bytes());
            file[at + 4 + 2..at + 4 + 4].copy_from_slice(&first.to_le_bytes());
            file[at + 4 + 12..at + 4 + 14].copy_from_slice(&last.to_le_bytes());
            assert_eq!(sheet_sizes_fit(&file).unwrap(), fits, "{first} {last}");
        }
    }

    #[test]
    fn looping_sector_chains_are_refused() {
        let good: &[u8] = include_bytes!("../../tests/fixtures/legacy-office/xls-workbook.xls");
        // The table is in the first sector the header names: the chain of the folder
        // of streams is led back to its start.
        let number = |at: usize| u32::from_le_bytes(good[at..at + 4].try_into().unwrap()) as usize;
        let (table, folder) = ((number(0x4C) + 1) * 512, number(0x30));
        let mut looped = good.to_vec();
        looped[table + 4 * folder..][..4].copy_from_slice(&(folder as u32).to_le_bytes());
        assert!(text(&looped).is_err());
    }

    #[test]
    fn numbers() {
        for (f, s) in [
            (12.0, "12"),
            (-7.0, "-7"),
            (0.1, "0.1"),
            (1.0 / 3.0, "0.333333333333333"),
            (-7.0 / 3.0, "-2.33333333333333"),
            (1e20, "1E+020"),
            (2.5e-5, "2.5E-005"),
            (123456789.0, "123456789"),
            (0.0001, "0.0001"),
            (46314.0, "46314"),
        ] {
            assert_eq!(number(f), s);
        }
    }

    #[test]
    fn workbook() {
        let v = text(XLS).unwrap();
        for expected in [
            "=== Sheet: Parts ===\nPart\tCount\tPrice\tIn stock\tTotal\n",
            "Bolt M3\t12\t0.1\tTRUE {=TRUE}\t1.2\n",
            "Nut\t-7\t0.333333333333333\t",
            "Sum\t8 {=SUM(B2:B4)}\t\t\t3.36666666666667 {=SUM(E2:E4)}\n",
            "\tBolt M3 x12 {=A2&\" x\"&B2}\t#DIV/0! {=1/0}\tTRUE {=B2>10}\ta>=b {=IF(B3>=3,\"a>=b\",\"\")}\n",
            "Released\t46314\n1E+020\t123456789\t2.5E-005\n",
            "=== Sheet: Notes ü ===\nGrüße aus Köln – €\n\t\tfar away\t",
            "\t42\nline one\nline two\n",
        ] {
            assert!(v.contains(expected), "{expected}\n---\n{v}");
        }
    }

    #[test]
    fn same_as_xlsx() {
        let native = text(XLS).unwrap();
        let ooxml = super::super::office::ooxml_text("xlsx", XLSX).unwrap();
        let (native, ooxml): (Vec<_>, Vec<_>) = (native.lines().collect(), ooxml.lines().collect());
        assert_eq!(native.len(), ooxml.len(), "{native:#?}\n{ooxml:#?}");
        let differ: Vec<_> = native.iter().zip(&ooxml).filter(|(a, b)| a != b).map(|(a, b)| (*a, *b)).collect();
        // LibreOffice writes the constant TRUE as the function TRUE(), stores a filled-down
        // formula once for the range (calamine leaves those out), and turns the boolean
        // result of a comparison into a number.
        assert_eq!(
            differ,
            [
                ("Bolt M3\t12\t0.1\tTRUE {=TRUE}\t1.2", "Bolt M3\t12\t0.1\tTRUE {=TRUE()}\t1.2 {=B2*C2}"),
                ("Washer, heavy\t3\t1.5\tFALSE {=FALSE}\t4.5", "Washer, heavy\t3\t1.5\tFALSE {=FALSE()}\t4.5 {=B3*C3}"),
                (
                    "Nut\t-7\t0.333333333333333\tTRUE {=TRUE}\t-2.33333333333333",
                    "Nut\t-7\t0.333333333333333\tTRUE {=TRUE()}\t-2.33333333333333 {=B4*C4}"
                ),
                (
                    "Label\tBolt M3 x12 {=A2&\" x\"&B2}\t#DIV/0! {=1/0}\tTRUE {=B2>10}\ta>=b {=IF(B3>=3,\"a>=b\",\"\")}",
                    "Label\tBolt M3 x12 {=A2&\" x\"&B2}\t#DIV/0! {=1/0}\t1 {=B2>10}\ta>=b {=IF(B3>=3,\"a>=b\",\"\")}"
                ),
            ]
        );
    }

    #[test]
    fn comparison_operators() {
        assert_eq!(comparisons("A1>=1"), "A1>1");
        assert_eq!(comparisons("A1>1"), "A1>=1");
        assert_eq!(comparisons("A1<>1&\">\"&'a>b'!A1"), "A1<>1&\">\"&'a>b'!A1");
    }

    #[test]
    fn damaged() {
        assert!(text(b"").is_err());
        assert!(text(&XLS[..XLS.len() / 2]).is_err());
        assert!(text(b"\xD0\xCF\x11\xE0 not a compound file").is_err());
        let mut seed = 7u64;
        for _ in 0..300 {
            let mut data = XLS.to_vec();
            for _ in 0..8 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let at = (seed >> 33) as usize % data.len();
                data[at] = (seed >> 13) as u8;
            }
            let _ = text(&data);
        }
    }
}
