//! The writers of the table converter (`table`): a sheet or a workbook as CSV/TSV, JSON, an HTML table, a Markdown table, XLSX or ODS.

use anyhow::{Result, bail};

use crate::table::{Cell, Sheet, Workbook};

/// CSV (`sep` a comma or a semicolon) or TSV (`sep` a tab), UTF-8 with its mark (so that Excel reads Turkish letters right) and Windows
/// line ends. A field is quoted when it must be, and when it is text that a reader would take for a number, a date or a truth value
/// (`"007"` stays text for the next conversion). With semicolons a number has a decimal comma, as in the CSV files of the Excel that
/// wants them (Turkish, German): it reads `3.5` as the third of May.
pub fn csv(sheet: &Sheet, sep: char) -> Vec<u8> {
    let width = sheet.width();
    let mut out = String::with_capacity(3 + sheet.rows.len().saturating_mul(width.saturating_mul(8).saturating_add(2)));
    out.push('\u{feff}');
    for row in &sheet.rows {
        for i in 0..width {
            if i > 0 {
                out.push(sep);
            }
            let Some(cell) = row.get(i) else { continue };
            // (a text cell is written from the string it already holds, not a copy of it)
            let mut text: std::borrow::Cow<'_, str> = match cell {
                Cell::Text(t) | Cell::Decimal(_, t) | Cell::BoolAs(_, t) | Cell::DateAs(_, t) => std::borrow::Cow::Borrowed(t),
                Cell::Empty => std::borrow::Cow::Borrowed(""),
                Cell::Bool(b) => std::borrow::Cow::Borrowed(if *b { "TRUE" } else { "FALSE" }),
                other => std::borrow::Cow::Owned(other.text()),
            };
            // (alone in its row, its comma would be taken for the separator: quoted, Excel still reads the number)
            let mut alone = false;
            if sep == ';' && matches!(cell, Cell::Number(_) | Cell::Decimal(..)) && text.contains('.') {
                text = std::borrow::Cow::Owned(text.replace('.', ","));
                alone = width == 1;
            }
            let looks_typed = matches!(cell, Cell::Text(t) if Cell::looks_typed(t));
            if looks_typed || alone || text.contains([sep, '"', '\r', '\n']) || text.starts_with(' ') || text.ends_with(' ') {
                out.push('"');
                // (quotes are doubled in place; a field with none is copied once, as it stands)
                let mut rest = &*text;
                while let Some(at) = rest.find('"') {
                    out.push_str(&rest[..=at]);
                    out.push('"');
                    rest = &rest[at + 1..];
                }
                out.push_str(rest);
                out.push('"');
            } else {
                out.push_str(&text);
            }
        }
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// A JSON array of objects: the first row's cells are the keys (an empty or repeated one is made `column N` / `name (2)`), every
/// other row an object. Numbers, truth values and null stay what they are; a date is its ISO text.
pub fn json(sheet: &Sheet, compact: bool) -> Vec<u8> {
    let width = sheet.width();
    let mut keys: Vec<String> = Vec::with_capacity(width);
    let mut used = std::collections::HashSet::new();
    for i in 0..width {
        let mut key = sheet.rows.first().and_then(|r| r.get(i)).map(Cell::text).unwrap_or_default();
        if key.is_empty() {
            key = format!("column {}", i + 1);
        }
        let base = key.clone();
        let mut n = 2;
        while used.contains(&key) {
            key = format!("{base} ({n})");
            n += 1;
        }
        used.insert(key.clone());
        keys.push(key);
    }
    let value = |c: &Cell, out: &mut String| {
        use std::fmt::Write as _;
        match c {
            Cell::Empty => out.push_str("null"),
            Cell::Text(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
            Cell::Int(i) => {
                let _ = write!(out, "{i}");
            }
            Cell::Number(n) | Cell::Decimal(n, _) => match serde_json::Number::from_f64(*n) {
                Some(n) => {
                    let _ = write!(out, "{n}");
                }
                None => out.push_str("null"),
            },
            Cell::Bool(b) | Cell::BoolAs(b, _) => {
                let _ = write!(out, "{b}");
            }
            Cell::Date(d) | Cell::DateAs(d, _) => {
                let _ = write!(out, "\"{}\"", d.iso('T'));
            }
        }
    };
    let quoted_keys: Vec<String> = keys.iter().map(|k| serde_json::to_string(k).unwrap_or_default()).collect();
    let rows = sheet.rows.iter().skip(1);
    let mut out = String::new();
    let (nl, ind1, ind2) = if compact { ("", "", "") } else { ("\n", "  ", "    ") };
    out.push('[');
    out.push_str(nl);
    let mut first = true;
    for row in rows {
        if !first {
            out.push(',');
            out.push_str(nl);
        }
        first = false;
        out.push_str(ind1);
        out.push('{');
        out.push_str(nl);
        for (i, key) in quoted_keys.iter().enumerate() {
            if i > 0 {
                out.push(',');
                out.push_str(nl);
            }
            out.push_str(ind2);
            out.push_str(key);
            out.push_str(if compact { ":" } else { ": " });
            match row.get(i) {
                Some(c) => value(c, &mut out),
                None => out.push_str("null"),
            }
        }
        out.push_str(nl);
        out.push_str(ind1);
        out.push('}');
    }
    out.push_str(nl);
    out.push(']');
    out.push_str(nl);
    out.into_bytes()
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => {}
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

/// A whole HTML page with the sheet as a table: the first row is the header, numbers sit to the right.
pub fn html(sheet: &Sheet, title: &str) -> Vec<u8> {
    let width = sheet.width();
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str(&format!("<title>{}</title>\n", html_escape(title)));
    out.push_str("<style>\nbody { font-family: system-ui, sans-serif; margin: 2rem; }\ntable { border-collapse: collapse; }\nth, td { border: 1px solid #ccc; padding: 4px 10px; text-align: left; vertical-align: top; }\nth { background: #f3f3f3; }\ntd.num { text-align: right; }\n</style>\n</head>\n<body>\n<table>\n");
    for (r, row) in sheet.rows.iter().enumerate() {
        if r == 0 {
            out.push_str("<thead>\n");
        } else if r == 1 {
            out.push_str("<tbody>\n");
        }
        out.push_str("<tr>");
        for i in 0..width {
            let cell = row.get(i).unwrap_or(&Cell::Empty);
            let text = html_escape(&cell.text());
            if r == 0 {
                out.push_str(&format!("<th>{text}</th>"));
            } else if cell.is_number() {
                out.push_str(&format!("<td class=\"num\">{text}</td>"));
            } else {
                out.push_str(&format!("<td>{text}</td>"));
            }
        }
        out.push_str("</tr>\n");
        if r == 0 {
            out.push_str("</thead>\n");
        }
    }
    if sheet.rows.len() > 1 {
        out.push_str("</tbody>\n");
    }
    out.push_str("</table>\n</body>\n</html>\n");
    out.into_bytes()
}

/// A GitHub-flavoured Markdown table: the first row is the header, a column of numbers is aligned right.
pub fn markdown(sheet: &Sheet) -> Vec<u8> {
    let width = sheet.width().max(1);
    let cell = |c: &Cell| {
        let escaped = crate::text::escape_markdown(&c.text());
        if !escaped.contains(['\r', '\n']) {
            return escaped;
        }
        let mut out = String::with_capacity(escaped.len());
        for ch in escaped.chars() {
            match ch {
                '\r' => {}
                '\n' => out.push_str("<br>"),
                ch => out.push(ch),
            }
        }
        out
    };
    let line = |row: &[Cell]| -> String {
        let cells: Vec<String> = (0..width).map(|i| row.get(i).map(&cell).unwrap_or_default()).collect();
        format!("| {} |\n", cells.join(" | "))
    };
    let mut out = String::new();
    let empty: Vec<Cell> = Vec::new();
    out.push_str(&line(sheet.rows.first().unwrap_or(&empty)));
    // (one pass over the body rows settles every column: seen a cell, and every cell seen a number)
    let mut seen = vec![false; width];
    let mut all_number = vec![true; width];
    for row in sheet.rows.iter().skip(1) {
        for (i, c) in row.iter().enumerate().take(width) {
            if !c.is_empty() {
                seen[i] = true;
                all_number[i] &= c.is_number();
            }
        }
    }
    let aligns: Vec<&str> = (0..width).map(|i| if seen[i] && all_number[i] { "---:" } else { "---" }).collect();
    out.push_str(&format!("| {} |\n", aligns.join(" | ")));
    for row in sheet.rows.iter().skip(1) {
        out.push_str(&line(row));
    }
    out.into_bytes()
}

/// Names for the sheets of a workbook that Excel takes: at most 31 characters, none of `[]:*?/\`, no apostrophe at either end,
/// not empty, and each one different from the others (without regard to case).
fn sheet_names(sheets: &[Sheet]) -> Vec<String> {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    sheets
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let clean: String = s.name.chars().map(|c| if "[]:*?/\\".contains(c) || c.is_control() { '_' } else { c }).collect();
            let no_edge = |c: char| c == '\'' || c.is_whitespace();
            let clean = clean.trim_matches(no_edge);
            let base: String = if clean.is_empty() || clean.eq_ignore_ascii_case("history") { format!("Sheet{}", i + 1) } else { clean.chars().take(31).collect::<String>().trim_end_matches(no_edge).into() };
            let mut name = base.clone();
            let mut n = 2;
            while !used.insert(name.to_lowercase()) {
                let tail = format!(" ({n})");
                name = format!("{}{tail}", base.chars().take(31 - tail.chars().count()).collect::<String>());
                n += 1;
            }
            name
        })
        .collect()
}

/// The workbook as an XLSX file. Dates are real dates (shown as `yyyy-mm-dd` or with the time), numbers are numbers.
pub fn xlsx(workbook: &Workbook) -> Result<Vec<u8>> {
    use rust_xlsxwriter::{ExcelDateTime, Format, Workbook as Book};
    let mut book = Book::new();
    let date = Format::new().set_num_format("yyyy-mm-dd");
    let date_time = Format::new().set_num_format("yyyy-mm-dd hh:mm:ss");
    // (a column's width in pixels, as Excel counts it: 7 a digit, 5 around them)
    let chars = |n: u32| n * 7 + 5;
    let names = sheet_names(workbook);
    for (sheet, name) in workbook.iter().zip(&names) {
        anyhow::ensure!(sheet.rows.len() <= 1_048_576 && sheet.width() <= 16_384, "{name}: more rows or columns than an Excel sheet holds");
        let ws = book.add_worksheet();
        ws.set_name(name)?;
        // the columns with dates, and whether one of them has a time
        let mut dates = std::collections::BTreeMap::<u16, bool>::new();
        for (r, row) in sheet.rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let (r, c) = (r as u32, c as u16);
                match cell {
                    Cell::Empty => {}
                    Cell::Text(s) => {
                        anyhow::ensure!(s.chars().count() <= 32_767, "{name}: a cell is longer than Excel allows (32767 characters)");
                        ws.write_string(r, c, s)?;
                    }
                    // (Excel keeps 15 digits: a longer whole number would be cut, so it goes in as the text it is)
                    Cell::Int(i) if i.unsigned_abs() > 999_999_999_999_999 => {
                        ws.write_string(r, c, i.to_string())?;
                    }
                    Cell::Int(i) => {
                        ws.write_number(r, c, *i as f64)?;
                    }
                    Cell::Number(n) | Cell::Decimal(n, _) => {
                        ws.write_number(r, c, *n)?;
                    }
                    Cell::Bool(b) | Cell::BoolAs(b, _) => {
                        ws.write_boolean(r, c, *b)?;
                    }
                    Cell::Date(d) | Cell::DateAs(d, _) => {
                        let made = ExcelDateTime::from_ymd(d.year, d.month, d.day).and_then(|x| if d.time { x.and_hms(d.hour as u16, d.minute, d.second) } else { Ok(x) });
                        match made {
                            Ok(x) => {
                                ws.write_datetime_with_format(r, c, &x, if d.time { &date_time } else { &date })?;
                                *dates.entry(c).or_default() |= d.time;
                            }
                            Err(_) => {
                                ws.write_string(r, c, d.iso(' '))?;
                            }
                        }
                    }
                }
            }
        }
        // (Excel shows a date that does not fit as `#######`, and the fitting below takes every date for `mm/dd/yyyy`: this is the least)
        for (&c, &time) in &dates {
            ws.set_column_width_pixels(c, chars(if time { 19 } else { 10 }))?;
        }
        // (fitting every column reads every cell once more: only for the sheets that are not huge)
        if sheet.rows.len() * sheet.width().max(1) <= 200_000 {
            ws.set_autofit_max_width(chars(60)).autofit();
        }
    }
    if workbook.is_empty() {
        bail!("no sheet to write");
    }
    Ok(book.save_to_buffer()?)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // (a control character is not allowed in XML at all)
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// Text for a `text:p`: a run of spaces and a tab are written the way ODS keeps them.
fn ods_text(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut first = true;
    while let Some(c) = chars.next() {
        match c {
            '\t' => out.push_str("<text:tab/>"),
            ' ' => {
                let mut run = 1usize;
                while chars.peek() == Some(&' ') {
                    chars.next();
                    run += 1;
                }
                // (one space between words is plain; any other run, or a space at the start, is counted)
                if run == 1 && !first {
                    out.push(' ');
                } else {
                    use std::fmt::Write as _;
                    let _ = write!(out, "<text:s text:c=\"{run}\"/>");
                }
            }
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
        first = false;
    }
    out
}

fn ods_cell(cell: &Cell, out: &mut String) {
    let paragraphs = |text: &str| -> String { text.split('\n').map(|l| format!("<text:p>{}</text:p>", ods_text(l.trim_end_matches('\r')))).collect() };
    match cell {
        Cell::Empty => out.push_str("<table:table-cell/>"),
        Cell::Text(s) => out.push_str(&format!("<table:table-cell office:value-type=\"string\" calcext:value-type=\"string\">{}</table:table-cell>", paragraphs(s))),
        // (a spreadsheet keeps 15 digits: a longer whole number would be cut, so it goes in as the text it is, as in `xlsx`)
        Cell::Int(i) if i.unsigned_abs() > 999_999_999_999_999 => ods_cell(&Cell::Text(i.to_string()), out),
        Cell::Int(_) | Cell::Number(_) | Cell::Decimal(..) => {
            let v = cell.text();
            out.push_str(&format!("<table:table-cell office:value-type=\"float\" office:value=\"{v}\" calcext:value-type=\"float\"><text:p>{v}</text:p></table:table-cell>"));
        }
        Cell::Bool(b) | Cell::BoolAs(b, _) => {
            out.push_str(&format!("<table:table-cell office:value-type=\"boolean\" office:boolean-value=\"{b}\" calcext:value-type=\"boolean\"><text:p>{}</text:p></table:table-cell>", if *b { "TRUE" } else { "FALSE" }));
        }
        Cell::Date(d) | Cell::DateAs(d, _) => {
            let style = if d.time { "ce-datetime" } else { "ce-date" };
            out.push_str(&format!(
                "<table:table-cell table:style-name=\"{style}\" office:value-type=\"date\" office:date-value=\"{}\" calcext:value-type=\"date\"><text:p>{}</text:p></table:table-cell>",
                d.iso('T'),
                d.iso(' ')
            ));
        }
    }
}

const ODS_NS: &str = "xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" xmlns:number=\"urn:oasis:names:tc:opendocument:xmlns:datastyle:1.0\" xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" xmlns:calcext=\"urn:org:documentfoundation:names:experimental:calc:xmlns:calcext:1.0\"";

/// The workbook as an ODS file (a zip of XML: the mimetype stored first, a manifest, the content).
pub fn ods(workbook: &Workbook) -> Result<Vec<u8>> {
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};
    if workbook.is_empty() {
        bail!("no sheet to write");
    }
    let names = sheet_names(workbook);
    let mut content = String::new();
    content.push_str(&format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<office:document-content {ODS_NS} office:version=\"1.3\">\n"));
    content.push_str("<office:automatic-styles>\n");
    content.push_str("<number:date-style style:name=\"N-date\"><number:year number:style=\"long\"/><number:text>-</number:text><number:month number:style=\"long\"/><number:text>-</number:text><number:day number:style=\"long\"/></number:date-style>\n");
    content.push_str("<number:date-style style:name=\"N-datetime\"><number:year number:style=\"long\"/><number:text>-</number:text><number:month number:style=\"long\"/><number:text>-</number:text><number:day number:style=\"long\"/><number:text> </number:text><number:hours number:style=\"long\"/><number:text>:</number:text><number:minutes number:style=\"long\"/><number:text>:</number:text><number:seconds number:style=\"long\"/></number:date-style>\n");
    content.push_str("<style:style style:name=\"ce-date\" style:family=\"table-cell\" style:data-style-name=\"N-date\"/>\n");
    content.push_str("<style:style style:name=\"ce-datetime\" style:family=\"table-cell\" style:data-style-name=\"N-datetime\"/>\n");
    content.push_str("</office:automatic-styles>\n<office:body><office:spreadsheet>\n");
    for (sheet, name) in workbook.iter().zip(&names) {
        let width = sheet.width().max(1);
        content.push_str(&format!("<table:table table:name=\"{}\"><table:table-column table:number-columns-repeated=\"{width}\"/>\n", xml_escape(name)));
        if sheet.rows.is_empty() {
            content.push_str("<table:table-row><table:table-cell/></table:table-row>\n");
        }
        for row in &sheet.rows {
            content.push_str("<table:table-row>");
            for i in 0..width {
                ods_cell(row.get(i).unwrap_or(&Cell::Empty), &mut content);
            }
            content.push_str("</table:table-row>\n");
        }
        content.push_str("</table:table>\n");
    }
    content.push_str("</office:spreadsheet></office:body></office:document-content>\n");
    let manifest = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.3\">\n<manifest:file-entry manifest:full-path=\"/\" manifest:version=\"1.3\" manifest:media-type=\"application/vnd.oasis.opendocument.spreadsheet\"/>\n<manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/>\n</manifest:manifest>\n";
    let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    // (the mimetype first and stored, as the standard asks: programs sniff the type from the first bytes)
    zip.start_file("mimetype", SimpleFileOptions::default().compression_method(CompressionMethod::Stored))?;
    zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")?;
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("META-INF/manifest.xml", deflated)?;
    zip.write_all(manifest.as_bytes())?;
    zip.start_file("content.xml", deflated)?;
    zip.write_all(content.as_bytes())?;
    Ok(zip.finish()?.into_inner())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(rows: Vec<Vec<Cell>>) -> Sheet {
        Sheet { name: "S".into(), rows }
    }

    fn t(s: &str) -> Cell {
        Cell::Text(s.into())
    }

    #[test]
    fn csv_quotes_what_it_must() {
        let s = sheet(vec![vec![t("a,b"), t("007"), t("say \"x\""), t("ç"), Cell::Number(2.5)], vec![Cell::Empty, t("plain")]]);
        let out = String::from_utf8(csv(&s, ',')).unwrap();
        assert_eq!(out, "\u{feff}\"a,b\",007,\"say \"\"x\"\"\",ç,2.5\r\n,plain,,,\r\n");
        assert!(csv(&s, '\t').starts_with(&[0xEF, 0xBB, 0xBF]));
        let typed = sheet(vec![vec![t("123"), t("2024-01-01"), t("true")]]);
        assert_eq!(String::from_utf8(csv(&typed, ',')).unwrap(), "\u{feff}\"123\",\"2024-01-01\",\"true\"\r\n");
    }

    #[test]
    fn a_csv_with_semicolons_has_decimal_commas() {
        let s = sheet(vec![vec![t("a"), t("b"), t("c")], vec![Cell::Number(3.5), Cell::Int(-2), t("1.5")], vec![Cell::Number(-0.25), Cell::Number(1e300), t("3,5")]]);
        let out = csv(&s, ';');
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(text.contains("\r\n3,5;-2;\"1.5\"\r\n-0,25;1000") && text.ends_with(";\"3,5\"\r\n"), "{text}");
        let back = crate::table::parse_csv(&out, None).unwrap();
        assert_eq!(back[1], [Cell::Number(3.5), Cell::Int(-2), t("1.5")], "it reads back the same");
        assert_eq!(String::from_utf8(csv(&s, ',')).unwrap().lines().nth(1), Some("3.5,-2,\"1.5\""));
        assert_eq!(String::from_utf8(csv(&sheet(vec![vec![t("n")], vec![Cell::Number(3.5)]]), ';')).unwrap(), "\u{feff}n\r\n\"3,5\"\r\n");
    }

    #[test]
    fn a_price_keeps_its_last_zeros() {
        let read = |csv: &str| sheet(crate::table::parse_csv(csv.as_bytes(), None).unwrap());
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        let s = read("Item,Price\nTea,19.90\nBun,5.00\n");
        assert_eq!(text(csv(&s, '\t')), "\u{feff}Item\tPrice\r\nTea\t19.90\r\nBun\t5.00\r\n");
        assert!(text(markdown(&s)).ends_with("| --- | ---: |\n| Tea | 19.90 |\n| Bun | 5.00 |\n"));
        assert!(text(html(&s, "")).contains("<td class=\"num\">19.90</td>"));
        assert!(text(json(&s, true)).contains("\"Price\":19.9}"), "still a number");
        assert_eq!(read("Item;Price\nTea;19,90\n").rows[1][1].text(), "19.90");
        assert_eq!(text(csv(&s, ';')), "\u{feff}Item;Price\r\nTea;19,90\r\nBun;5,00\r\n");
    }

    #[test]
    fn a_truth_value_and_a_time_stay_as_the_file_writes_them() {
        let read = |csv: &str| sheet(crate::table::parse_csv(csv.as_bytes(), None).unwrap());
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        let s = read("on,at\ntrue,2024-05-01T13:30\nFalse,2024-05-01 13:30:05\nTRUE,2024-05-01\n");
        assert_eq!(text(csv(&s, '\t')), "\u{feff}on\tat\r\ntrue\t2024-05-01T13:30\r\nFalse\t2024-05-01 13:30:05\r\nTRUE\t2024-05-01\r\n");
        assert!(text(markdown(&s)).contains("| true | 2024-05-01T13:30 |\n| False | 2024-05-01 13:30:05 |\n"));
        assert!(text(html(&s, "")).contains("<td>true</td><td>2024-05-01T13:30</td>"));
        // (where a cell has a type, they still have theirs)
        assert!(text(json(&s, true)).starts_with("[{\"on\":true,\"at\":\"2024-05-01T13:30:00\"},{\"on\":false,"));
        let mut cells = String::new();
        s.rows[1].iter().for_each(|c| ods_cell(c, &mut cells));
        assert!(cells.contains("office:boolean-value=\"true\"") && cells.contains("office:date-value=\"2024-05-01T13:30:00\""), "{cells}");
    }

    #[test]
    fn json_is_a_list_of_objects() {
        let s = sheet(vec![
            vec![t("name"), t(""), t("name")],
            vec![t("a"), Cell::Int(1), Cell::Bool(true)],
            vec![Cell::Empty, Cell::Number(1.5)],
        ]);
        let v: serde_json::Value = serde_json::from_slice(&json(&s, false)).unwrap();
        assert_eq!(v, serde_json::json!([{"name": "a", "column 2": 1, "name (2)": true}, {"name": null, "column 2": 1.5, "name (2)": null}]));
        assert_eq!(json(&s, true).iter().filter(|&&b| b == b'\n').count(), 0, "compact: one line");
    }

    #[test]
    fn html_and_markdown_tables_escape_their_cells() {
        let s = sheet(vec![vec![t("Name"), t("Qty")], vec![t("a|b <i>\nnext"), Cell::Int(3)], vec![t("x"), Cell::Int(4)]]);
        let h = String::from_utf8(html(&s, "T & co")).unwrap();
        assert!(h.contains("<title>T &amp; co</title>"));
        assert!(h.contains("<th>Name</th><th>Qty</th>"));
        assert!(h.contains("<td>a|b &lt;i&gt;<br>next</td><td class=\"num\">3</td>"));
        let m = String::from_utf8(markdown(&s)).unwrap();
        assert_eq!(m, "| Name | Qty |\n| --- | ---: |\n| a\\|b \\<i\\><br>next | 3 |\n| x | 4 |\n");
    }

    #[test]
    fn a_date_fits_its_column_in_excel() {
        // (the widths Excel is given, in characters, by column)
        let widths = |rows: Vec<Vec<Cell>>| -> Vec<f64> {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx(&vec![sheet(rows)]).unwrap())).unwrap();
            let mut xml = String::new();
            std::io::Read::read_to_string(&mut zip.by_name("xl/worksheets/sheet1.xml").unwrap(), &mut xml).unwrap();
            let value = |col: &str, name: &str| col.split(&format!(" {name}=\"")).nth(1).unwrap().split('"').next().unwrap().parse::<f64>().unwrap();
            xml.split("<col ").skip(1).map(|c| format!(" {c}")).flat_map(|c| vec![value(&c, "width"); (value(&c, "max") - value(&c, "min")) as usize + 1]).collect()
        };
        let (day, moment) = (Cell::infer("2026-12-01", false), Cell::infer("2026-12-01 13:30:00", false));
        let w = widths(vec![vec![day.clone(), moment, t(&"a word ".repeat(30)), Cell::Int(1)]]);
        assert!(w[0] >= 10.0 && w[1] >= 19.0, "{w:?}");
        assert!((50.0..61.0).contains(&w[2]), "a long text gets a wide column, not an endless one: {w:?}");
        assert!(w[3] < 5.0, "{w:?}");
        // (a sheet too large to be fitted)
        assert!(widths(vec![vec![day]; 200_001])[0] >= 10.0);
    }

    #[test]
    fn sheet_names_are_ones_excel_takes() {
        let named = |n: &str| Sheet { name: n.into(), rows: vec![] };
        let got = sheet_names(&[named("a/b"), named("A_B"), named(""), named("History"), named(&"x".repeat(40)), named("'q'")]);
        assert_eq!(got[0], "a_b");
        assert_eq!(got[1], "A_B (2)");
        assert_eq!(got[2], "Sheet3");
        assert_eq!(got[3], "Sheet4");
        assert_eq!(got[4].chars().count(), 31);
        assert_eq!(got[5], "q");
    }

    #[test]
    fn a_sheet_name_cut_at_an_apostrophe_is_one_excel_takes() {
        // (the 31st character of the first one is the apostrophe)
        for name in ["Monthly sales of the customers' orders", "Sales' ", "'Sales'"] {
            let sheet = Sheet { name: name.into(), ..sheet(vec![vec![t("a")]]) };
            assert!(!sheet_names(std::slice::from_ref(&sheet))[0].ends_with('\''), "{name}");
            if let Err(e) = xlsx(&vec![sheet]) {
                panic!("{name}: {e:#}");
            }
        }
    }

    #[test]
    fn ods_text_keeps_spaces_and_escapes() {
        assert_eq!(ods_text("a  b <c>"), "a<text:s text:c=\"2\"/>b &lt;c&gt;");
        assert_eq!(ods_text(" x"), "<text:s text:c=\"1\"/>x");
        assert_eq!(ods_text("a\tb"), "a<text:tab/>b");
    }
}
