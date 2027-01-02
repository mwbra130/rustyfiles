//! Tables and data: CSV, TSV, XLSX, XLS, ODS and JSON into one another, and into an HTML or a Markdown table. Pure Rust (calamine
//! reads the workbooks, rust_xlsxwriter writes XLSX; the CSV, JSON and ODS code is ours).
//!
//! Everything goes through one small model: a [`Workbook`] of [`Sheet`]s of rows of typed [`Cell`]s. A reader fills it, a writer
//! (`table_out`) empties it, so a new pair of formats costs nothing. Types are kept where both ends have them: numbers, booleans and
//! dates stay what they are; a text that merely looks like one (`007`, a phone number) stays text.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::table_out;

/// A table file larger than this is not converted (it is read whole).
pub const MAX_TABLE_BYTES: u64 = 256 * 1024 * 1024;

/// A date, with the time of day when `time` (a date alone is `time == false`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub time: bool,
}

impl Stamp {
    /// `2024-05-01` or `2024-05-01 13:30:00` (`sep` between the two parts: a space, or `T` for JSON and ODS).
    pub fn iso(&self, sep: char) -> String {
        if self.time {
            format!("{:04}-{:02}-{:02}{sep}{:02}:{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute, self.second)
        } else {
            format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
        }
    }

    /// Reads `YYYY-MM-DD` and `YYYY-MM-DD[ T]HH:MM[:SS]` (nothing after it). `None` for anything else or a day that does not exist.
    pub fn parse(s: &str) -> Option<Stamp> {
        let b = s.as_bytes();
        let digits = |r: std::ops::Range<usize>| -> Option<u32> {
            let part = b.get(r)?;
            part.iter().all(u8::is_ascii_digit).then(|| part.iter().fold(0u32, |a, d| a * 10 + (d - b'0') as u32))
        };
        if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let longest = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        if year < 1900 || day < 1 || day > longest {
            return None;
        }
        let mut stamp = Stamp { year: year as u16, month: month as u8, day: day as u8, hour: 0, minute: 0, second: 0, time: false };
        if b.len() == 10 {
            return Some(stamp);
        }
        if !matches!(b[10], b' ' | b'T') || b.len() < 16 || b[13] != b':' {
            return None;
        }
        let (h, m) = (digits(11..13)?, digits(14..16)?);
        let s = match b.len() {
            16 => 0,
            19 if b[16] == b':' => digits(17..19)?,
            _ => return None,
        };
        if h > 23 || m > 59 || s > 59 {
            return None;
        }
        stamp.hour = h as u8;
        stamp.minute = m as u8;
        stamp.second = s as u8;
        stamp.time = true;
        Some(stamp)
    }
}

/// One cell.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Empty,
    Text(String),
    Int(i64),
    Number(f64),
    /// A number of a CSV file whose text ends in zeros after the point, and that text: `19.90` is not to become `19.9` in another text.
    Decimal(f64, String),
    Bool(bool),
    /// A truth value of a CSV file written another way than `TRUE` and `FALSE`, and that text: `true` is not to become `TRUE`.
    BoolAs(bool, String),
    Date(Stamp),
    /// A date and time of a CSV file written another way than `2024-05-01 13:30:00`, and that text.
    DateAs(Stamp, String),
}

/// A number as text: a whole one without a point, any other as the shortest text that reads back the same.
pub fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

impl Cell {
    /// The cell as the text of a CSV file, a Markdown or an HTML table.
    pub fn text(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Text(s) => s.clone(),
            Cell::Int(i) => i.to_string(),
            Cell::Number(n) => number_text(*n),
            Cell::Decimal(_, s) | Cell::BoolAs(_, s) | Cell::DateAs(_, s) => s.clone(),
            Cell::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Cell::Date(d) => d.iso(' '),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Cell::Empty)
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Cell::Int(_) | Cell::Number(_) | Cell::Decimal(..))
    }

    /// What a field of a CSV file stands for: a number, a truth value or a date when it is plainly one, else its text. "Plainly" is
    /// strict on purpose: `007`, `+90 532…`, `1e5` and numbers of more than 15 digits are IDs and stay text (Excel would eat them).
    /// With `comma_decimal` (a `;` file, as Turkish Excel writes) `3,5` is a number as well.
    pub fn infer(field: &str, comma_decimal: bool) -> Cell {
        Self::infer_typed(field, comma_decimal).unwrap_or_else(|| Cell::Text(field.to_string()))
    }

    /// The typed cell `field` stands for, or `None` when it is plain text. Builds no text cell, so a caller that
    /// already owns the field can keep it, and a caller that only asks can ask cheaply.
    fn infer_typed(field: &str, comma_decimal: bool) -> Option<Cell> {
        if field.is_empty() {
            return Some(Cell::Empty);
        }
        for (b, word) in [(true, "TRUE"), (false, "FALSE")] {
            if field.eq_ignore_ascii_case(word) {
                return Some(if field == word { Cell::Bool(b) } else { Cell::BoolAs(b, field.to_string()) });
            }
        }
        if let Some(d) = Stamp::parse(field) {
            return Some(if field == d.iso(' ') { Cell::Date(d) } else { Cell::DateAs(d, field.to_string()) });
        }
        let dotted;
        let s = if comma_decimal && field.matches(',').count() == 1 && !field.contains('.') {
            dotted = field.replace(',', ".");
            dotted.as_str()
        } else {
            field
        };
        let unsigned = s.strip_prefix('-').unwrap_or(s);
        let (whole, frac) = match unsigned.split_once('.') {
            Some((w, f)) => (w, Some(f)),
            None => (unsigned, None),
        };
        let all_digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
        if !all_digits(whole) || frac.is_some_and(|f| !all_digits(f)) || (whole.len() > 1 && whole.starts_with('0')) || whole.len() + frac.map_or(0, str::len) > 15 {
            return None;
        }
        if frac.is_none() && !s.starts_with("-0") {
            if let Ok(i) = s.parse::<i64>() {
                return Some(Cell::Int(i));
            }
        }
        match s.parse::<f64>() {
            // ("-0" and "-0.0" keep their sign as text: a number would lose it)
            Ok(n) if n != 0.0 || !s.starts_with('-') => Some(if frac.is_some_and(|f| f.ends_with('0')) { Cell::Decimal(n, s.to_string()) } else { Cell::Number(n) }),
            _ => None,
        }
    }

    /// [`Cell::infer`] for a field the caller owns: plain text keeps that very string instead of a copy of it.
    pub(crate) fn infer_owned(field: String, comma_decimal: bool) -> Cell {
        Self::infer_typed(&field, comma_decimal).unwrap_or(Cell::Text(field))
    }

    /// Whether a text cell would be read back as a number, a date or a truth value, in either decimal mark.
    pub(crate) fn looks_typed(field: &str) -> bool {
        Self::infer_typed(field, false).is_some() || Self::infer_typed(field, true).is_some()
    }
}

/// One sheet: a name and rows of cells (rows may differ in length; the writers pad them).
#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<Cell>>,
}

impl Sheet {
    /// The widest row.
    pub fn width(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(|r| r.iter().all(Cell::is_empty))
    }
}

pub type Workbook = Vec<Sheet>;

/// The formats a table can be written as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableFormat {
    Csv,
    Tsv,
    Xlsx,
    Ods,
    Json,
    Html,
    Markdown,
}

impl TableFormat {
    pub const ALL: [TableFormat; 7] = [TableFormat::Csv, TableFormat::Tsv, TableFormat::Xlsx, TableFormat::Ods, TableFormat::Json, TableFormat::Html, TableFormat::Markdown];

    /// The format of a file extension (lower case, no dot) the converter READS as a table (`csv`, `xlsx`...; not `html` or `md`:
    /// those are text files to the converter), and the targets' own names.
    pub fn of_ext(ext: &str) -> Option<TableFormat> {
        match ext {
            "csv" => Some(TableFormat::Csv),
            "tsv" | "tab" => Some(TableFormat::Tsv),
            "xlsx" | "xlsm" => Some(TableFormat::Xlsx),
            "ods" => Some(TableFormat::Ods),
            "json" => Some(TableFormat::Json),
            _ => None,
        }
    }

    /// Whether a file with this extension is read as a table: `of_ext`'s and the Excel files that cannot be written (XLS, XLSB).
    pub fn reads(ext: &str) -> bool {
        Self::of_ext(ext).is_some() || matches!(ext, "xls" | "xlsb")
    }

    /// The target by the name a command line gives it (`--to`): extensions and `md`, `markdown`, `htm`.
    pub fn of_target_name(name: &str) -> Option<TableFormat> {
        match name {
            "md" | "markdown" => Some(TableFormat::Markdown),
            "html" | "htm" => Some(TableFormat::Html),
            other => Self::of_ext(other),
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            TableFormat::Csv => "csv",
            TableFormat::Tsv => "tsv",
            TableFormat::Xlsx => "xlsx",
            TableFormat::Ods => "ods",
            TableFormat::Json => "json",
            TableFormat::Html => "html",
            TableFormat::Markdown => "md",
        }
    }

    /// The row of the "Convert" menu.
    pub fn label(self) -> &'static str {
        match self {
            TableFormat::Csv => "CSV",
            TableFormat::Tsv => "TSV",
            TableFormat::Xlsx => "XLSX",
            TableFormat::Ods => "ODS",
            TableFormat::Json => "JSON",
            TableFormat::Html => "HTML",
            TableFormat::Markdown => "Markdown",
        }
    }

    /// Whether one file holds every sheet (a workbook); the others get a file a sheet.
    pub fn holds_sheets(self) -> bool {
        matches!(self, TableFormat::Xlsx | TableFormat::Ods)
    }
}

/// What the writers can be told. The defaults are what the menu's plain click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableOptions {
    /// The separator of a CSV file: `;` (what Excel in Turkish and German wants) instead of `,`.
    pub semicolon: bool,
    /// JSON on one line, not indented.
    pub compact_json: bool,
}

impl Default for TableOptions {
    fn default() -> Self {
        TableOptions { semicolon: false, compact_json: false }
    }
}

/// The targets to offer for a selection of files with these extensions (lower case, no dot): empty when one of the files is no table
/// the converter reads (the entry is for a selection that converts whole); a format that every file already is is left out.
pub fn table_targets<'a>(exts: impl IntoIterator<Item = &'a str>) -> Vec<TableFormat> {
    let mut any = false;
    let mut all_are: Option<Option<TableFormat>> = None;
    for ext in exts {
        if !TableFormat::reads(ext) {
            return Vec::new();
        }
        any = true;
        let f = TableFormat::of_ext(ext);
        all_are = Some(match all_are {
            None => f,
            Some(prev) if prev == f => prev,
            Some(_) => None,
        });
    }
    if !any {
        return Vec::new();
    }
    let same = all_are.flatten();
    TableFormat::ALL.into_iter().filter(|&f| Some(f) != same).collect()
}

// ---------------------------------------------------------------------------------------------------------------------------------
// reading

/// The table file `source` read: by its extension, as a workbook (a CSV or JSON file is a workbook of one sheet).
pub fn read_table(source: &Path) -> Result<Workbook> {
    let size = std::fs::metadata(source).with_context(|| format!("{} cannot be read", source.display()))?.len();
    anyhow::ensure!(size <= MAX_TABLE_BYTES, "the file is larger than {} MB", MAX_TABLE_BYTES / 1024 / 1024);
    let ext = crate::ext_of(source);
    let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    match ext.as_str() {
        "csv" => Ok(vec![Sheet { name: stem, rows: parse_csv(&std::fs::read(source)?, None)? }]),
        "tsv" | "tab" => Ok(vec![Sheet { name: stem, rows: parse_csv(&std::fs::read(source)?, Some('\t'))? }]),
        "json" => parse_json(&std::fs::read(source)?, &stem),
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => read_workbook(source),
        _ => bail!("{} is no table file the converter takes", source.display()),
    }
}

/// An Excel or OpenDocument workbook, every sheet that holds cells (a chart sheet has none and is left out).
fn read_workbook(source: &Path) -> Result<Workbook> {
    use calamine::{Data, Reader};
    let mut wb = calamine::open_workbook_auto(source).map_err(|e| anyhow::anyhow!("not a workbook rustyfiles can read: {e}"))?;
    let mut sheets = Vec::new();
    for name in wb.sheet_names() {
        let Ok(range) = wb.worksheet_range(&name) else { continue };
        let rows = range
            .rows()
            .map(|row| {
                row.iter()
                    .map(|d| match d {
                        Data::Empty => Cell::Empty,
                        Data::String(s) if s.is_empty() => Cell::Empty,
                        Data::String(s) => Cell::Text(s.clone()),
                        // (beyond 2^53 a number would lose digits: it stays the text it is)
                        Data::Int(i) => Cell::Int(*i),
                        Data::Float(f) if f.is_finite() => float_cell(without_noise(*f)),
                        Data::Float(f) => Cell::Text(f.to_string()),
                        Data::Bool(b) => Cell::Bool(*b),
                        Data::DateTime(dt) => excel_date(dt),
                        // (`=NOW()` in LibreOffice has the parts of a second too, `2024-05-01T13:30:15.26`: left out, as for Excel: issue #8667)
                        Data::DateTimeIso(s) => Stamp::parse(s.split('.').next().unwrap_or(s).trim_end_matches('Z')).map(Cell::Date).unwrap_or_else(|| Cell::Text(s.clone())),
                        Data::DurationIso(s) => Cell::Text(iso_duration(s).unwrap_or_else(|| s.clone())),
                        Data::Error(e) => Cell::Text(e.to_string()),
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        sheets.push(Sheet { name, rows });
    }
    anyhow::ensure!(!sheets.is_empty(), "the workbook has no sheet with cells");
    Ok(sheets)
}

/// A number of a workbook. (Excel keeps every number as a float: a whole one is the integer it shows)
fn float_cell(f: f64) -> Cell {
    if f.fract() == 0.0 && f.abs() < 1e15 { Cell::Int(f as i64) } else { Cell::Number(f) }
}

/// `1.1 + 2.2` is stored as 3.3000000000000003, and Excel shows its first 15 digits: 3.3. The same here when that drops a tail of
/// zeros or nines; a number that uses its digits (a third, pi) and a whole one (a long ID) keep them all.
pub fn without_noise(f: f64) -> f64 {
    if f.fract() == 0.0 {
        return f;
    }
    // (the short form written into a stack buffer: no string is built for a cell that keeps its digits)
    let mut buf = [0u8; 32];
    let mut len = 0usize;
    {
        use std::fmt::Write as _;
        struct Stack<'a> {
            buf: &'a mut [u8],
            len: &'a mut usize,
        }
        impl std::fmt::Write for Stack<'_> {
            fn write_str(&mut self, text: &str) -> std::fmt::Result {
                let end = *self.len + text.len();
                if end > self.buf.len() {
                    return Err(std::fmt::Error);
                }
                self.buf[*self.len..end].copy_from_slice(text.as_bytes());
                *self.len = end;
                Ok(())
            }
        }
        let mut stack = Stack { buf: &mut buf, len: &mut len };
        if write!(stack, "{f:.14e}").is_err() {
            len = 0;
        }
    }
    let short = std::str::from_utf8(&buf[..len]).ok().and_then(|t| t.parse().ok()).unwrap_or(f);
    if number_text_len(short) + 2 < number_text_len(f) { short } else { f }
}

/// How long [`number_text`] would be, counted without building it.
fn number_text_len(n: f64) -> usize {
    struct Count(usize);
    impl std::fmt::Write for Count {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0 += text.len();
            Ok(())
        }
    }
    use std::fmt::Write as _;
    let mut count = Count(0);
    if n.fract() == 0.0 && n.abs() < 1e15 {
        let _ = write!(count, "{}", n as i64);
    } else {
        let _ = write!(count, "{n}");
    }
    count.0
}

/// The time of an ODS cell (`PT13H30M00S`) as `excel_date` writes one: `13:30:00`, hours past 24 counted. `None` for what is no such text.
fn iso_duration(s: &str) -> Option<String> {
    let (sign, s) = s.strip_prefix('-').map_or(("", s), |rest| ("-", rest));
    let mut rest = s.strip_prefix('P').filter(|r| !r.is_empty())?;
    let (mut secs, mut in_time) = (0.0, false);
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('T').filter(|r| !r.is_empty()) {
            (rest, in_time) = (r, true);
            continue;
        }
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let n: f64 = rest[..end].parse().ok()?;
        secs += n * match (rest.as_bytes()[end], in_time) {
            (b'D', false) => 86400.0,
            (b'H', true) => 3600.0,
            (b'M', true) => 60.0,
            (b'S', true) => 1.0,
            _ => return None,
        };
        rest = &rest[end + 1..];
    }
    let secs = secs.round() as i64;
    Some(format!("{sign}{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60))
}

/// An Excel date or time as a cell: a date (with its time when it has one), a time of day alone or a duration as text.
fn excel_date(dt: &calamine::ExcelDateTime) -> Cell {
    let v = dt.as_f64();
    // (below zero there are no dates, and calamine gives its first one for all of it)
    if dt.is_duration() || v < 1.0 {
        // (a time of day or a length of time: `hh:mm:ss`, hours past 24 counted)
        let secs = (v * 86400.0).round() as i64;
        // (one minus in front, not one in each part: `-01:30:00`, not `-1:-30:00`)
        let (sign, secs) = (if secs < 0 { "-" } else { "" }, secs.unsigned_abs());
        return Cell::Text(format!("{sign}{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60));
    }
    let (year, month, day, hour, minute, second, _) = dt.to_ymd_hms_milli();
    let time = v.fract() != 0.0 && (hour, minute, second) != (0, 0, 0);
    Cell::Date(Stamp { year, month, day, hour, minute, second, time })
}

/// The rows of a CSV or TSV file, its text as `text::decode_text` reads it (Windows-1254, the Turkish ANSI Excel used to write,
/// when it is no UTF-8); the separator is `forced` or guessed from the first lines (`;` `,` tab `|`); an Excel `sep=;` first line is
/// honoured and dropped.
pub fn parse_csv(bytes: &[u8], forced: Option<char>) -> Result<Vec<Vec<Cell>>> {
    let text = crate::text::decode_text(bytes);
    let mut text = text.as_str();
    let mut sep = forced;
    if let Some(rest) = text.strip_prefix("sep=") {
        let mut chars = rest.chars();
        if let (Some(c), Some('\r' | '\n')) = (chars.next(), chars.next()) {
            sep = sep.or(Some(c));
            text = text[4 + c.len_utf8()..].trim_start_matches(['\r', '\n']);
        }
    }
    let sep = sep.unwrap_or_else(|| guess_separator(text));
    let comma_decimal = sep == ';';
    let records = split_csv(text, sep);
    // `1.234` in a `;` file is 1234 where the comma is the decimal mark, and Excel would get a thousandth of it. It is a number only
    // when the file shows that its decimal mark is the point (`2.5`); else it stays the text it is, as `1.234,56` does.
    let decimals = |mark: char| records.iter().flatten().any(|(f, quoted)| !*quoted && f.contains(mark) && !is_grouped(f) && Cell::infer_typed(f, true).is_some_and(|c| c.is_number()));
    let grouped_is_text = comma_decimal && (decimals(',') || !decimals('.'));
    let mut rows: Vec<Vec<Cell>> = records
        .into_iter()
        .map(|r| {
            r.into_iter()
                .map(|(f, quoted)| {
                    if quoted {
                        if f.is_empty() { Cell::Empty } else { Cell::Text(f) }
                    } else if grouped_is_text && is_grouped(&f) {
                        Cell::Text(f)
                    } else {
                        Cell::infer_owned(f, comma_decimal)
                    }
                })
                .collect()
        })
        .collect();
    // (the blank lines at the end are no rows)
    while rows.last().is_some_and(|r| r.iter().all(Cell::is_empty)) {
        rows.pop();
    }
    Ok(rows)
}

/// Can the point of `f` be a thousands mark? One to three digits, no zero first, and three after it: `1.234`, `-12.500`.
fn is_grouped(f: &str) -> bool {
    let digits = |x: &str| x.bytes().all(|c| c.is_ascii_digit());
    f.strip_prefix('-').unwrap_or(f).split_once('.').is_some_and(|(w, g)| (1..=3).contains(&w.len()) && !w.starts_with('0') && g.len() == 3 && digits(w) && digits(g))
}

/// The separator the first lines use most, evenly: the one with the highest count that is the same in the first lines.
fn guess_separator(text: &str) -> char {
    // (`1,5;2,5`: the commas are decimal ones when each stands between two digits and there are semicolons too)
    let head_end = text.char_indices().nth(64 * 1024).map_or(text.len(), |(i, _)| i);
    let head = &text[..head_end];
    let b = head.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let decimals = head.contains(';') && head.match_indices(',').all(|(i, _)| i > 0 && digit(i - 1) && digit(i + 1));
    let mut best = (',', 0usize);
    // the same for a file with a title above its table: the lines after the ones it does not split
    let mut below_title = (',', 0usize);
    for sep in [',', ';', '\t', '|'] {
        if sep == ',' && decimals {
            continue;
        }
        let counts: Vec<usize> = csv_field_counts(text.get(..text.len().min(64 * 1024)).unwrap_or(text), sep, 20);
        let first = counts.first().copied().unwrap_or(1);
        // (a separator splits every line into the same number of fields)
        let even = counts.iter().filter(|&&c| c == first).count();
        let score = if first > 1 { even * first } else { 0 };
        if score > best.1 {
            best = (sep, score);
        }
        // (every one of them, and more than one: a sentence with a semicolon is no table)
        let table = &counts[counts.iter().position(|&c| c > 1).unwrap_or(counts.len())..];
        if table.len() > 1 && table.iter().all(|&c| c == table[0]) && table.len() * table[0] > below_title.1 {
            below_title = (sep, table.len() * table[0]);
        }
    }
    if best.1 > 0 { best.0 } else { below_title.0 }
}

/// How many fields each of the first `most` records of `text` has, split as [`split_csv`] splits them, without
/// building any field. The separator guess only ever counts.
fn csv_field_counts(text: &str, sep: char, most: usize) -> Vec<usize> {
    let mut counts = Vec::new();
    let mut fields = 1usize;
    let mut field_empty = true;
    let mut quoted = false;
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field_empty = false;
                } else {
                    in_quotes = false;
                }
            } else {
                field_empty = false;
            }
            continue;
        }
        match c {
            '"' if field_empty && !quoted => {
                in_quotes = true;
                quoted = true;
            }
            c if c == sep => {
                fields += 1;
                field_empty = true;
                quoted = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                counts.push(fields);
                if counts.len() >= most {
                    return counts;
                }
                fields = 1;
                field_empty = true;
                quoted = false;
            }
            _ => field_empty = false,
        }
    }
    if !field_empty || quoted || fields > 1 {
        counts.push(fields);
    }
    counts
}

/// The records of `text` split at `sep` outside quotes: each field and whether it was quoted. A quote inside a quoted field is
/// doubled; a stray quote in an unquoted field is kept as it is.
fn split_csv(text: &str, sep: char) -> Vec<Vec<(String, bool)>> {
    let mut rows = Vec::new();
    let mut row: Vec<(String, bool)> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() && !quoted => {
                in_quotes = true;
                quoted = true;
            }
            c if c == sep => {
                row.push((std::mem::take(&mut field), quoted));
                quoted = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push((std::mem::take(&mut field), quoted));
                quoted = false;
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || quoted || !row.is_empty() {
        row.push((field, quoted));
        rows.push(row);
    }
    rows
}

/// What a JSON value is, with the order of an object's keys kept (serde_json's own map sorts them, which would shuffle the columns).
#[derive(Debug)]
enum Node {
    Null,
    Bool(bool),
    Int(i64),
    Number(f64),
    /// A number too large for the others, as written.
    Big(String),
    Str(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

impl<'de> serde::Deserialize<'de> for Node {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Node, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Node;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_unit<E>(self) -> std::result::Result<Node, E> {
                Ok(Node::Null)
            }
            fn visit_bool<E>(self, v: bool) -> std::result::Result<Node, E> {
                Ok(Node::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> std::result::Result<Node, E> {
                Ok(Node::Int(v))
            }
            fn visit_u64<E>(self, v: u64) -> std::result::Result<Node, E> {
                Ok(i64::try_from(v).map(Node::Int).unwrap_or_else(|_| Node::Big(v.to_string())))
            }
            fn visit_f64<E>(self, v: f64) -> std::result::Result<Node, E> {
                Ok(Node::Number(v))
            }
            fn visit_str<E>(self, v: &str) -> std::result::Result<Node, E> {
                Ok(Node::Str(v.to_string()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> std::result::Result<Node, A::Error> {
                let mut v = Vec::new();
                while let Some(n) = a.next_element()? {
                    v.push(n);
                }
                Ok(Node::Array(v))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> std::result::Result<Node, A::Error> {
                let mut v = Vec::new();
                while let Some((k, n)) = a.next_entry::<String, Node>()? {
                    v.push((k, n));
                }
                Ok(Node::Object(v))
            }
        }
        d.deserialize_any(V)
    }
}

impl Node {
    /// The value written as JSON again (a nested array or object in a cell keeps its shape as text).
    /// The value written as JSON again into `out`, in one pass however deep it nests.
    fn write_json(&self, out: &mut String) {
        use std::fmt::Write as _;
        match self {
            Node::Null => out.push_str("null"),
            Node::Bool(b) => {
                let _ = write!(out, "{b}");
            }
            Node::Int(i) => {
                let _ = write!(out, "{i}");
            }
            Node::Number(n) => match serde_json::Number::from_f64(*n) {
                Some(n) => {
                    let _ = write!(out, "{n}");
                }
                None => out.push_str("null"),
            },
            Node::Big(s) => out.push_str(s),
            Node::Str(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
            Node::Array(v) => {
                out.push('[');
                for (i, n) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    n.write_json(out);
                }
                out.push(']');
            }
            Node::Object(v) => {
                out.push('{');
                for (i, (k, n)) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push(':');
                    n.write_json(out);
                }
                out.push('}');
            }
        }
    }

    fn cell(self) -> Cell {
        match self {
            Node::Null => Cell::Empty,
            Node::Bool(b) => Cell::Bool(b),
            Node::Int(i) => Cell::Int(i),
            Node::Number(n) if n.is_finite() => Cell::Number(n),
            Node::Number(n) => Cell::Text(n.to_string()),
            Node::Big(s) => Cell::Text(s),
            // (a string stays text, even when it reads like a number: JSON said so; an ISO date is the one exception, JSON has no date
            // type and this is how a date goes through it)
            Node::Str(s) => match Stamp::parse(&s) {
                Some(d) => Cell::Date(d),
                None if s.is_empty() => Cell::Empty,
                None => Cell::Text(s),
            },
            nested => {
                let mut text = String::new();
                nested.write_json(&mut text);
                Cell::Text(text)
            }
        }
    }
}

/// A JSON file as a workbook. An array of objects is a table whose columns are the keys (in the order they first appear); an array
/// of arrays is the rows; an array of plain values is one column; one object is one row; an object whose values are all arrays is
/// a workbook, a sheet to a key.
pub fn parse_json(bytes: &[u8], stem: &str) -> Result<Workbook> {
    let text = crate::text::decode_text(bytes);
    let root: Node = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| anyhow::anyhow!("not JSON: {e}"))?;
    match root {
        Node::Object(entries) if !entries.is_empty() && entries.iter().all(|(_, n)| matches!(n, Node::Array(_))) => entries
            .into_iter()
            .map(|(name, n)| Ok(Sheet { name, rows: rows_of(n)? }))
            .collect(),
        other => Ok(vec![Sheet { name: stem.to_string(), rows: rows_of(other)? }]),
    }
}

fn rows_of(node: Node) -> Result<Vec<Vec<Cell>>> {
    let items = match node {
        Node::Array(items) => items,
        one @ Node::Object(_) => vec![one],
        _ => bail!("the JSON is no table: it is not a list of rows"),
    };
    if items.iter().all(|n| matches!(n, Node::Array(_))) {
        return Ok(items.into_iter().map(|n| if let Node::Array(v) = n { v.into_iter().map(Node::cell).collect() } else { Vec::new() }).collect());
    }
    if items.iter().all(|n| matches!(n, Node::Object(_))) {
        // (each distinct key is copied once, for the heading row it ends in; the sets only borrow)
        let mut keys: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for n in &items {
            if let Node::Object(fields) = n {
                for (k, _) in fields {
                    if seen.insert(k.as_str()) {
                        keys.push(k.clone());
                    }
                }
            }
        }
        let index: std::collections::HashMap<&str, usize> = keys.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        let mut rows = vec![Vec::new()];
        for n in items {
            let mut row = vec![Cell::Empty; keys.len()];
            if let Node::Object(fields) = n {
                for (k, v) in fields {
                    row[index[k.as_str()]] = v.cell();
                }
            }
            rows.push(row);
        }
        rows[0] = keys.into_iter().map(Cell::Text).collect();
        return Ok(rows);
    }
    if items.iter().any(|n| matches!(n, Node::Array(_) | Node::Object(_))) {
        bail!("the JSON list mixes rows of different kinds (objects, lists and plain values)");
    }
    // plain values: one column
    let mut rows = vec![vec![Cell::Text("value".into())]];
    rows.extend(items.into_iter().map(|n| vec![n.cell()]));
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------------------------------------
// converting

/// A file name's part made of a sheet's name: the characters Windows does not allow in a name become `_`.
fn safe_part(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').trim();
    if s.is_empty() { "sheet".into() } else { s.chars().take(80).collect() }
}

/// `source` converted to `to`, next to it, never over a file. A workbook of several sheets becomes one workbook for XLSX and ODS and a
/// file a sheet (`name - Sheet.csv`) for the other formats; the sheets with nothing in them are left out of those. Gives the new files.
pub fn convert_table_file(source: &Path, to: TableFormat, options: &TableOptions) -> Result<Vec<PathBuf>> {
    let mut workbook = read_table(source)?;
    // (the first row is the headings of these: the blank lines above a table are not)
    if matches!(to, TableFormat::Json | TableFormat::Html | TableFormat::Markdown) {
        for sheet in &mut workbook {
            let blank = sheet.rows.iter().take_while(|r| r.iter().all(Cell::is_empty)).count();
            sheet.rows.drain(..blank);
        }
    }
    let dir = source.parent().ok_or_else(|| anyhow::anyhow!("{} has no folder", source.display()))?;
    let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if to.holds_sheets() {
        let bytes = if to == TableFormat::Xlsx { table_out::xlsx(&workbook)? } else { table_out::ods(&workbook)? };
        return Ok(vec![crate::write_new(dir, &crate::target_name(source, to.ext()), &bytes)?]);
    }
    let sheets: Vec<&Sheet> = workbook.iter().filter(|s| !s.is_empty()).collect();
    anyhow::ensure!(!sheets.is_empty(), "the file holds no data");
    let many = sheets.len() > 1;
    let mut made = Vec::new();
    for sheet in sheets {
        let title = if sheet.name.is_empty() { stem.as_str() } else { sheet.name.as_str() };
        let bytes = match to {
            TableFormat::Csv => table_out::csv(sheet, if options.semicolon { ';' } else { ',' }),
            TableFormat::Tsv => table_out::csv(sheet, '\t'),
            TableFormat::Json => table_out::json(sheet, options.compact_json),
            TableFormat::Html => table_out::html(sheet, title),
            TableFormat::Markdown => table_out::markdown(sheet),
            TableFormat::Xlsx | TableFormat::Ods => unreachable!("handled above"),
        };
        let name = if many { format!("{stem} - {}.{}", safe_part(&sheet.name), to.ext()) } else { crate::target_name(source, to.ext()) };
        match crate::write_new(dir, &name, &bytes) {
            Ok(path) => made.push(path),
            Err(e) => {
                // (what was made of this file stays: the files are the user's to look at; the error names the one that failed)
                return Err(anyhow::Error::from(e).context(format!("{name} could not be written")));
            }
        }
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_lines_above_a_table_do_not_hide_its_headings() {
        let dir = tmp("topblank");
        let src = dir.join("data.csv");
        std::fs::write(&src, "\n,\nname,qty\ntea,3\n\nbun,4\n").unwrap();
        let made = |to| std::fs::read_to_string(&convert_table_file(&src, to, &TableOptions { compact_json: true, ..Default::default() }).unwrap()[0]).unwrap();
        assert_eq!(made(TableFormat::Json), r#"[{"name":"tea","qty":3},{"name":null,"qty":null},{"name":"bun","qty":4}]"#);
        assert_eq!(made(TableFormat::Markdown), "| name | qty |\n| --- | ---: |\n| tea | 3 |\n|  |  |\n| bun | 4 |\n");
        assert!(made(TableFormat::Html).contains("<th>name</th><th>qty</th>"));
        assert_eq!(made(TableFormat::Tsv), "\u{feff}\t\r\n\t\r\nname\tqty\r\ntea\t3\r\n\t\r\nbun\t4\r\n", "a file of lines keeps them");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_number_keeps_every_digit_in_an_ods_file() {
        let dir = tmp("longods");
        let src = dir.join("data.json");
        std::fs::write(&src, r#"[{"id":1234567890123456789},{"id":-9007199254740993}]"#).unwrap();
        let made = convert_table_file(&src, TableFormat::Ods, &TableOptions::default()).unwrap();
        let read = read_table(&made[0]).unwrap();
        let ids: Vec<String> = read[0].rows.iter().skip(1).map(|r| r[0].text()).collect();
        assert_eq!(ids, ["1234567890123456789", "-9007199254740993"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sum_in_a_workbook_reads_as_excel_shows_it() {
        let numbers = [
            (1.1 + 2.2, "3.3"),
            (-(1.1 + 2.2), "-3.3"),
            (0.1 + 0.2, "0.3"),
            (19.99 * 3.0, "59.97"),
            (1.0 - 0.9, "0.1"),
            (2.9999999999999996, "3"),
            (1e-7 * 3.0, "0.0000003"),
            // these use all their digits
            (1.0 / 3.0, "0.3333333333333333"),
            (std::f64::consts::PI, "3.141592653589793"),
            (9007199254740991.0, "9007199254740991"),
            (123456789.12, "123456789.12"),
            (0.0, "0"),
        ];
        let dir = tmp("noise");
        let workbook = vec![Sheet { name: "S".into(), rows: numbers.iter().map(|(n, _)| vec![Cell::Number(*n)]).collect() }];
        for (name, bytes) in [("a.xlsx", table_out::xlsx(&workbook).unwrap()), ("a.ods", table_out::ods(&workbook).unwrap())] {
            std::fs::write(dir.join(name), bytes).unwrap();
            let read = read_table(&dir.join(name)).unwrap();
            let read: Vec<String> = read[0].rows.iter().map(|r| r[0].text()).collect();
            assert_eq!(read, numbers.map(|(_, shown)| shown), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_time_in_an_ods_file_reads_as_a_time() {
        use std::io::Write as _;
        assert_eq!(iso_duration("PT13H30M00S").as_deref(), Some("13:30:00"));
        assert_eq!(iso_duration("PT07H05M09.6S").as_deref(), Some("07:05:10"));
        assert_eq!(iso_duration("P1DT2H").as_deref(), Some("26:00:00"));
        assert_eq!(iso_duration("-PT90M").as_deref(), Some("-01:30:00"));
        for s in ["", "P", "PT", "P1DT", "P2Y", "PT5", "13:30"] {
            assert_eq!(iso_duration(s), None, "{s}");
        }
        let path = std::env::temp_dir().join(format!("rf-convert-odstime-{}.ods", std::process::id()));
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        z.start_file("mimetype", o).unwrap();
        z.write_all(b"application/vnd.oasis.opendocument.spreadsheet").unwrap();
        z.start_file("META-INF/manifest.xml", o).unwrap();
        z.write_all(b"<m:manifest xmlns:m=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"/>").unwrap();
        z.start_file("content.xml", o).unwrap();
        z.write_all(br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S"><table:table-row><table:table-cell office:value-type="time" office:time-value="PT13H30M00S"><text:p>13:30</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#).unwrap();
        z.finish().unwrap();
        let book = read_table(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(book.unwrap()[0].rows, [[Cell::Text("13:30:00".into())]]);
    }

    #[test]
    fn a_time_below_zero_in_an_excel_file_keeps_one_minus() {
        use rust_xlsxwriter::{Format, Workbook as Book};
        let dir = tmp("minus");
        let times = [(-0.0625, "-01:30:00"), (-1.25, "-30:00:00"), (-1.0 / 86400.0, "-00:00:01"), (-1e-9, "00:00:00"), (0.0625, "01:30:00")];
        for shown_as in ["[h]:mm:ss", "h:mm"] {
            let mut book = Book::new();
            let format = Format::new().set_num_format(shown_as);
            let sheet = book.add_worksheet();
            for (row, (days, _)) in times.iter().enumerate() {
                sheet.write_number_with_format(row as u32, 0, *days, &format).unwrap();
            }
            let path = dir.join("times.xlsx");
            book.save(&path).unwrap();
            let read = read_table(&path).unwrap();
            let read: Vec<String> = read[0].rows.iter().map(|r| r[0].text()).collect();
            assert_eq!(read, times.map(|(_, text)| text), "{shown_as}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-table-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text_rows(rows: &[Vec<Cell>]) -> Vec<Vec<String>> {
        rows.iter().map(|r| r.iter().map(Cell::text).collect()).collect()
    }

    #[test]
    fn what_a_field_stands_for() {
        assert_eq!(Cell::infer("42", false), Cell::Int(42));
        assert_eq!(Cell::infer("-3.5", false), Cell::Number(-3.5));
        assert_eq!(Cell::infer("3,5", true), Cell::Number(3.5));
        assert_eq!(Cell::infer("3,5", false), Cell::Text("3,5".into()));
        assert_eq!(Cell::infer("TRUE", false), Cell::Bool(true));
        assert_eq!(Cell::infer("", false), Cell::Empty);
        // IDs stay text
        for id in ["007", "+905321234567", "1e5", "1234567890123456", "1.2.3", "0x10", "-0", " 5"] {
            assert_eq!(Cell::infer(id, false), Cell::Text(id.into()), "{id}");
        }
        assert_eq!(Cell::infer("0.5", false), Cell::Number(0.5));
        assert_eq!(Cell::infer("0", false), Cell::Int(0));
        match Cell::infer("2024-02-29 13:05:09", false) {
            Cell::Date(d) => assert_eq!((d.year, d.month, d.day, d.hour, d.minute, d.second, d.time), (2024, 2, 29, 13, 5, 9, true)),
            other => panic!("{other:?}"),
        }
        assert_eq!(Cell::infer("2023-02-29", false), Cell::Text("2023-02-29".into()), "a day that does not exist");
        assert_eq!(Cell::infer("2024-05-01", false).text(), "2024-05-01");
    }

    #[test]
    fn decimal_commas_do_not_make_a_semicolon_file_a_comma_file() {
        assert_eq!(parse_csv(b"1,5;2,5\n3,5;-4,25\n", None).unwrap(), [[Cell::Number(1.5), Cell::Number(2.5)], [Cell::Number(3.5), Cell::Number(-4.25)]]);
        assert_eq!(guess_separator("a,b\n1,x;y\n"), ',');
        assert_eq!(guess_separator("1,2\n3,4\n"), ',');
    }

    /// The dates are as LibreOffice writes them, the first and the last from `=NOW()`.
    #[test]
    fn a_date_of_an_ods_file_with_parts_of_a_second_stays_a_date() {
        use std::io::Write as _;
        let cells = ["2026-12-31T16:06:26.26065", "2026-05-01T13:30:15", "2026-05-01", "2026-12-31T00:00:00.5"].map(|d| format!("<table:table-cell office:value-type=\"date\" office:date-value=\"{d}\"><text:p>x</text:p></table:table-cell>")).concat();
        let ns = ["office", "text", "table"].map(|n| format!("xmlns:{n}=\"urn:oasis:names:tc:opendocument:xmlns:{n}:1.0\"")).join(" ");
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in [
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet".to_string()),
            ("META-INF/manifest.xml", "<m:manifest xmlns:m=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"/>".to_string()),
            ("content.xml", format!("<office:document-content {ns}><office:body><office:spreadsheet><table:table table:name=\"S\"><table:table-row>{cells}</table:table-row></table:table></office:spreadsheet></office:body></office:document-content>")),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        let dir = tmp("odsnow");
        std::fs::write(dir.join("a.ods"), zip.finish().unwrap().into_inner()).unwrap();
        let read = read_table(&dir.join("a.ods")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(read[0].rows[0].iter().all(|c| matches!(c, Cell::Date(_))), "{:?}", read[0].rows);
        assert_eq!(text_rows(&read[0].rows), [["2026-12-31 16:06:26", "2026-05-01 13:30:15", "2026-05-01", "2026-12-31 00:00:00"]]);
    }

    #[test]
    fn the_targets_of_a_selection() {
        use TableFormat::*;
        assert_eq!(table_targets(["csv"]), [Tsv, Xlsx, Ods, Json, Html, Markdown]);
        assert_eq!(table_targets(["xls"]), TableFormat::ALL, "an XLS is no format we write");
        assert_eq!(table_targets(["csv", "csv"]), [Tsv, Xlsx, Ods, Json, Html, Markdown]);
        assert_eq!(table_targets(["csv", "xlsx"]), TableFormat::ALL, "a mixed selection");
        assert!(table_targets(["csv", "png"]).is_empty());
        assert!(table_targets(["md"]).is_empty(), "Markdown is a text file here");
        assert!(table_targets([]).is_empty());
        assert_eq!(TableFormat::of_target_name("md"), Some(Markdown));
    }

    #[test]
    fn a_thousands_point_in_a_semicolon_file_is_no_decimal_point() {
        let row = |csv: &str| parse_csv(csv.as_bytes(), None).unwrap()[1].clone();
        let t = |s: &str| Cell::Text(s.into());
        // (the comma is the decimal mark, or nothing tells which one it is)
        assert_eq!(row("Item;Pieces;Price\nScrew;1.234;0,05\n")[1..], [t("1.234"), Cell::Number(0.05)]);
        assert_eq!(row("Item;Pieces;Change\nNut;12.500;-1.234\n")[1..], [t("12.500"), t("-1.234")]);
        assert_eq!(row("Item;Version;Pieces;Price\nNut;2.5;1.234;0,05\n")[2], t("1.234"), "one point elsewhere does not outweigh a decimal comma");
        // (the point is)
        assert_eq!(row("x;y\n1.234;2.5\n"), [Cell::Number(1.234), Cell::Number(2.5)]);
        assert_eq!(row("x;y\n1.234;0.125\n"), [Cell::Number(1.234), Cell::Number(0.125)]);
        assert_eq!(row("x,y\n1.234,2\n"), [Cell::Number(1.234), Cell::Int(2)], "with commas between the fields the point is always the decimal mark");
    }

    #[test]
    fn csv_is_read_whatever_its_separator_and_quoting() {
        let rows = parse_csv("a;b;c\r\n1;\"x;y\";3,5\r\n\"he said \"\"hi\"\"\";;\r\n\r\n".as_bytes(), None).unwrap();
        assert_eq!(text_rows(&rows), [["a", "b", "c"], ["1", "x;y", "3.5"], ["he said \"hi\"", "", ""]]);
        assert_eq!(rows[1][2], Cell::Number(3.5), "a decimal comma in a ; file");
        let rows = parse_csv(b"sep=|\nname|n\nx|1\n", None).unwrap();
        assert_eq!(text_rows(&rows), [["name", "n"], ["x", "1"]]);
        let rows = parse_csv("\u{feff}a,b\n\"multi\nline\",2".as_bytes(), None).unwrap();
        assert_eq!(text_rows(&rows), [["a", "b"], ["multi\nline", "2"]]);
        let rows = parse_csv(b"a\tb\n1,5\t2\n", None).unwrap();
        assert_eq!(rows[1][0], Cell::Text("1,5".into()), "a tab file keeps its commas");
        // Windows-1254: İ ş ğ ı
        let rows = parse_csv(&[0xDD, b';', 0xFE, b'\n', 0xF0, b';', 0xFD], None).unwrap();
        assert_eq!(text_rows(&rows), [["İ", "ş"], ["ğ", "ı"]]);
    }

    #[test]
    fn a_title_above_the_table_does_not_hide_its_separator() {
        let rows = parse_csv(b"Bank statement\n\nDate;Text;Amount\n2026-12-01;Rent;-950,00\n2026-12-02;Pay;2500,5\n", None).unwrap();
        assert_eq!(rows[2], [Cell::Text("Date".into()), Cell::Text("Text".into()), Cell::Text("Amount".into())]);
        assert_eq!(rows[4][2], Cell::Number(2500.5));
        assert_eq!(guess_separator("Title\na\tb\n1\t2\n"), '\t');
        // (what the first line is split by still comes first, and prose is not split)
        assert_eq!(guess_separator("id,tags\n1,a;b;c;d\n2,e;f;g;h\n"), ',');
        assert_eq!(guess_separator("Notes\nmilk; bread\neggs\n"), ',');
        assert_eq!(guess_separator("Notes\nmilk; bread\n"), ',');
    }

    #[test]
    fn a_windows_1254_csv_keeps_its_euro_sign_and_curly_quotes() {
        let rows = parse_csv(&[0x80, b'5', b';', 0x93, b'a', 0x94, b'\n', 0x96, b';', 0x92, b's', b'\n'], None).unwrap();
        assert_eq!(text_rows(&rows), [["\u{20ac}5", "\u{201c}a\u{201d}"], ["\u{2013}", "\u{2019}s"]]);
    }

    #[test]
    fn json_tables_keep_their_column_order() {
        let wb = parse_json(br#"[{"z":1,"a":"x","n":null},{"a":"y","extra":true,"z":2.5}]"#, "f").unwrap();
        assert_eq!(text_rows(&wb[0].rows), [vec!["z", "a", "n", "extra"], vec!["1", "x", "", ""], vec!["2.5", "y", "", "TRUE"]]);
        assert_eq!(wb[0].rows[1][0], Cell::Int(1));
        let wb = parse_json(br#"{"One":[[1,2]],"Two":[{"k":"007"}]}"#, "f").unwrap();
        assert_eq!(wb.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
        assert_eq!(wb[1].rows[1][0], Cell::Text("007".into()));
        let wb = parse_json(br#"[{"o":{"b":1,"a":[1,2]}}]"#, "f").unwrap();
        assert_eq!(wb[0].rows[1][0], Cell::Text(r#"{"b":1,"a":[1,2]}"#.into()), "a nested value keeps its shape and order");
        assert!(parse_json(b"[{\"a\":1}, 5]", "f").is_err());
        assert!(parse_json(b"12", "f").is_err());
        assert!(parse_json(b"{not json", "f").is_err());
        let wb = parse_json(b"[3,4]", "f").unwrap();
        assert_eq!(text_rows(&wb[0].rows), [["value"], ["3"], ["4"]]);
    }

    /// The pairs round trip: a table with every kind of cell goes through every format that has them and comes back equal.
    #[test]
    fn every_pair_keeps_the_cells() {
        let dir = tmp("pairs");
        let src = dir.join("data.csv");
        std::fs::write(&src, "name,qty,price,ok,day,note\nçay,3,2.5,TRUE,2024-05-01,\"a, \"\"b\"\"\"\nkahve,10,0.75,FALSE,2024-05-02 08:30:00,007\n").unwrap();
        let expect = read_table(&src).unwrap();
        for via in [TableFormat::Xlsx, TableFormat::Ods, TableFormat::Json, TableFormat::Tsv] {
            let mid = convert_table_file(&src, via, &TableOptions::default()).unwrap();
            assert_eq!(mid.len(), 1);
            let back = read_table(&mid[0]).unwrap();
            assert_eq!(back.len(), 1, "{via:?}");
            assert_eq!(text_rows(&back[0].rows), text_rows(&expect[0].rows), "{via:?}");
            assert_eq!(back[0].rows[1][1], Cell::Int(3), "{via:?}: a number stays one");
            assert_eq!(back[0].rows[1][3], Cell::Bool(true), "{via:?}: a truth value stays one");
            assert!(matches!(back[0].rows[1][4], Cell::Date(_)), "{via:?}: a date stays one");
            assert_eq!(back[0].rows[2][5], Cell::Text("007".into()), "{via:?}: an ID stays text");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sheets_become_files_and_nothing_is_replaced() {
        let dir = tmp("sheets");
        let wb = vec![
            Sheet { name: "Sales".into(), rows: vec![vec![Cell::Text("a".into())], vec![Cell::Int(1)]] },
            Sheet { name: "Empty".into(), rows: vec![] },
            Sheet { name: "Q1/Q2".into(), rows: vec![vec![Cell::Text("b".into())], vec![Cell::Number(2.5)]] },
        ];
        let book = dir.join("book.xlsx");
        std::fs::write(&book, table_out::xlsx(&wb).unwrap()).unwrap();
        std::fs::write(dir.join("book - Sales.csv"), "taken").unwrap();
        let made = convert_table_file(&book, TableFormat::Csv, &TableOptions::default()).unwrap();
        let names: Vec<String> = made.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["book - Sales (2).csv", "book - Q1_Q2.csv"]);
        assert_eq!(std::fs::read_to_string(dir.join("book - Sales.csv")).unwrap(), "taken");
        let bytes = std::fs::read(&made[1]).unwrap();
        assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "UTF-8 with its mark, for Excel");
        // a workbook into a workbook keeps every sheet, empty ones too
        let ods = convert_table_file(&book, TableFormat::Ods, &TableOptions::default()).unwrap();
        let back = read_table(&ods[0]).unwrap();
        assert_eq!(back.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Sales", "Empty", "Q1/Q2"].map(|n| n.replace('/', "_")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_no_table_is_an_error_not_a_crash() {
        let dir = tmp("bad");
        for (name, body) in [("a.xlsx", &b"PK\x03\x04 not really"[..]), ("b.ods", b"nope"), ("c.xls", b"\xD0\xCF\x11\xE0 broken"), ("d.json", b"[1,"), ("e.csv", b"")] {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            assert!(convert_table_file(&p, TableFormat::Json, &TableOptions::default()).is_err(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
