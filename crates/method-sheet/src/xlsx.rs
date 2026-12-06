//! The .xlsx file: Office Open XML's SpreadsheetML (ECMA-376 part 1), a ZIP of these parts:
//!
//! ```text
//! [Content_Types].xml          what each part is
//! _rels/.rels                  the package's parts: workbook, core and app properties
//! docProps/core.xml            the title
//! docProps/app.xml             the application's name
//! xl/workbook.xml              the sheets, in order
//! xl/_rels/workbook.xml.rels   where each sheet, the styles and the strings are
//! xl/styles.xml                fonts and number formats (bold headers, the app's formats)
//! xl/sharedStrings.xml         every text, once
//! xl/worksheets/sheetN.xml     one per sheet
//! ```
//!
//! Each sheet has a bold header row in a frozen pane and column widths from what the
//! columns hold. Text always goes in as a shared string (`t="s"`), never an inline or
//! formula string. A formula is written with its value (`<f>` then `<v>`), so a viewer that
//! doesn't recalculate still shows the number.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::zip::ZipWriter;
use crate::{Cell, Error, Sheet, Workbook};

/// The longest text an Excel cell holds.
pub const MAX_CELL_CHARS: usize = 32_767;

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const NS_MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const NS_REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT_SHEET: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";

/// Style indexes into `cellXfs` (see [`styles`]): the header's, then the workbook's number
/// formats in their order.
const STYLE_HEADER: u32 = 1;
pub(crate) const STYLE_FORMATS: usize = 2;
/// The first number format id a file may define for itself.
const FIRST_FORMAT_ID: usize = 164;

/// Column widths, in characters of the default font.
const MIN_WIDTH: usize = 8;
const MAX_WIDTH: usize = 50;

/// The workbook as .xlsx bytes.
pub fn write(wb: &Workbook) -> Result<Vec<u8>, Error> {
    check_names(wb)?;
    check_formats(wb)?;
    let mut strings = Strings::default();
    let sheets: Vec<String> = wb
        .sheets
        .iter()
        .enumerate()
        .map(|(i, s)| worksheet(s, i == 0, &mut strings))
        .collect();

    let mut zip = ZipWriter::new();
    zip.add(
        "[Content_Types].xml",
        content_types(wb.sheets.len()).as_bytes(),
    )?;
    zip.add("_rels/.rels", package_rels().as_bytes())?;
    zip.add("docProps/core.xml", core_props(&wb.title).as_bytes())?;
    zip.add("docProps/app.xml", app_props(&wb.application).as_bytes())?;
    zip.add("xl/workbook.xml", workbook_xml(wb).as_bytes())?;
    zip.add(
        "xl/_rels/workbook.xml.rels",
        workbook_rels(wb.sheets.len()).as_bytes(),
    )?;
    zip.add("xl/styles.xml", styles(&wb.formats).as_bytes())?;
    zip.add("xl/sharedStrings.xml", strings.xml().as_bytes())?;
    for (i, xml) in sheets.iter().enumerate() {
        zip.add(&format!("xl/worksheets/sheet{}.xml", i + 1), xml.as_bytes())?;
    }
    Ok(zip.finish()?)
}

/// Excel refuses to open a file with a sheet name it doesn't allow.
fn check_names(wb: &Workbook) -> Result<(), Error> {
    let mut seen = HashSet::new();
    for s in &wb.sheets {
        let n = &s.name;
        let ok = !n.trim().is_empty()
            && n.encode_utf16().count() <= 31
            && !n.contains(|c: char| "[]:*?/\\".contains(c) || c.is_control())
            && !n.contains(['\u{FFFE}', '\u{FFFF}'])
            && !n.starts_with('\'')
            && !n.ends_with('\'')
            && seen.insert(n.to_lowercase());
        if !ok {
            return Err(Error::SheetName(n.clone()));
        }
    }
    Ok(())
}

/// A style the file doesn't define would make Excel call it damaged.
fn check_formats(wb: &Workbook) -> Result<(), Error> {
    for cell in wb.sheets.iter().flat_map(|s| s.rows.iter().flatten()) {
        if let Cell::Number(n) = cell
            && let Some(f) = n.format()
            && f >= wb.formats.len()
        {
            return Err(Error::NoSuchFormat(f));
        }
    }
    Ok(())
}

/// `0` is `A`, `25` is `Z`, `26` is `AA`.
pub fn column_name(mut i: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Escapes `& < > " '` for element text and attribute values.
pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Text as a cell can hold it: at most [`MAX_CELL_CHARS`] characters,
/// control characters XML can't carry (and CR, which XML readers turn into
/// LF) as Excel's `_xHHHH_` escapes, and a literal `_xHHHH_` protected by
/// escaping its underscore (`_x005F_`), so Excel shows exactly the text.
pub(crate) fn cell_text(s: &str) -> String {
    let s = match s.char_indices().nth(MAX_CELL_CHARS) {
        Some((at, _)) => &s[..at],
        None => s,
    };
    let bytes = s.as_bytes();
    let looks_escaped = |at: usize| {
        bytes.get(at + 1) == Some(&b'x')
            && bytes.get(at + 6) == Some(&b'_')
            && bytes
                .get(at + 2..at + 6)
                .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
    };
    let mut out = String::with_capacity(s.len());
    for (at, c) in s.char_indices() {
        match c {
            '_' if looks_escaped(at) => out.push_str("_x005F_"),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {
                let _ = write!(out, "_x{:04X}_", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// The shared string table: every distinct text once, in first-use order.
#[derive(Default)]
struct Strings {
    index: HashMap<String, usize>,
    list: Vec<String>,
    /// String cells in all, counting repeats.
    uses: usize,
}

impl Strings {
    fn id(&mut self, s: &str) -> usize {
        self.uses += 1;
        if let Some(&i) = self.index.get(s) {
            return i;
        }
        let i = self.list.len();
        self.index.insert(s.to_string(), i);
        self.list.push(s.to_string());
        i
    }

    fn xml(&self) -> String {
        let mut x = format!(
            "{XML_HEAD}<sst xmlns=\"{NS_MAIN}\" count=\"{}\" uniqueCount=\"{}\">",
            self.uses,
            self.list.len()
        );
        for s in &self.list {
            let _ = write!(
                x,
                "<si><t xml:space=\"preserve\">{}</t></si>",
                esc(&cell_text(s))
            );
        }
        x.push_str("</sst>");
        x
    }
}

/// How wide a cell's value shows, in characters.
fn width(cell: &Cell) -> usize {
    match cell {
        Cell::Empty => 0,
        Cell::Text(s) => s.lines().map(|l| l.chars().count()).max().unwrap_or(0),
        Cell::Number(n) => n.width(),
        Cell::Formula(f) => f.value().to_string().len(),
    }
}

fn widths(sheet: &Sheet) -> Vec<usize> {
    sheet
        .columns
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let data = sheet
                .rows
                .iter()
                .filter_map(|r| r.get(i))
                .map(width)
                .max()
                .unwrap_or(0);
            // Bold header text runs a little wider.
            let head = title.chars().count() + title.chars().count() / 8 + 1;
            (data.max(head) + 2).clamp(MIN_WIDTH, MAX_WIDTH)
        })
        .collect()
}

fn worksheet(sheet: &Sheet, first: bool, strings: &mut Strings) -> String {
    let ncols = sheet.columns.len().max(1);
    let last = format!("{}{}", column_name(ncols - 1), sheet.rows.len() + 1);
    let mut x = format!(
        "{XML_HEAD}<worksheet xmlns=\"{NS_MAIN}\" xmlns:r=\"{NS_REL}\">\
         <dimension ref=\"A1:{last}\"/>\
         <sheetViews><sheetView{} workbookViewId=\"0\">\
         <pane ySplit=\"1\" topLeftCell=\"A2\" activePane=\"bottomLeft\" state=\"frozen\"/>\
         <selection pane=\"bottomLeft\" activeCell=\"A2\" sqref=\"A2\"/>\
         </sheetView></sheetViews>\
         <sheetFormatPr defaultRowHeight=\"15\"/><cols>",
        if first { " tabSelected=\"1\"" } else { "" }
    );
    for (i, w) in widths(sheet).iter().enumerate() {
        let _ = write!(
            x,
            "<col min=\"{n}\" max=\"{n}\" width=\"{w}\" customWidth=\"1\"/>",
            n = i + 1
        );
    }
    x.push_str("</cols><sheetData>");

    x.push_str("<row r=\"1\">");
    for (i, title) in sheet.columns.iter().enumerate() {
        let _ = write!(
            x,
            "<c r=\"{}1\" s=\"{STYLE_HEADER}\" t=\"s\"><v>{}</v></c>",
            column_name(i),
            strings.id(title)
        );
    }
    x.push_str("</row>");
    for (r, row) in sheet.rows.iter().enumerate() {
        let n = r + 2;
        let _ = write!(x, "<row r=\"{n}\">");
        for (i, cell) in row.iter().enumerate() {
            let at = format!("{}{n}", column_name(i));
            match cell {
                Cell::Empty => {}
                Cell::Text(s) => {
                    let _ = write!(x, "<c r=\"{at}\" t=\"s\"><v>{}</v></c>", strings.id(s));
                }
                Cell::Number(n) => {
                    let style = match n.format() {
                        Some(f) => format!(" s=\"{}\"", STYLE_FORMATS + f),
                        None => String::new(),
                    };
                    let _ = write!(x, "<c r=\"{at}\"{style}><v>{}</v></c>", n.digits());
                }
                Cell::Formula(f) => {
                    let _ = write!(
                        x,
                        "<c r=\"{at}\"><f>{}</f><v>{}</v></c>",
                        esc(f.expr()),
                        f.value()
                    );
                }
            }
        }
        x.push_str("</row>");
    }
    x.push_str(
        "</sheetData>\
         <pageMargins left=\"0.7\" right=\"0.7\" top=\"0.75\" bottom=\"0.75\" header=\"0.3\" footer=\"0.3\"/>\
         </worksheet>",
    );
    x
}

fn content_types(sheets: usize) -> String {
    let mut x = format!(
        "{XML_HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>"
    );
    for i in 1..=sheets {
        let _ = write!(
            x,
            "<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"{CT_SHEET}\"/>"
        );
    }
    x.push_str(
        "<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
         <Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>\
         <Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
         <Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>\
         </Types>",
    );
    x
}

fn package_rels() -> String {
    format!(
        "{XML_HEAD}<Relationships xmlns=\"{NS_PKG_REL}\">\
         <Relationship Id=\"rId1\" Type=\"{NS_REL}/officeDocument\" Target=\"xl/workbook.xml\"/>\
         <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
         <Relationship Id=\"rId3\" Type=\"{NS_REL}/extended-properties\" Target=\"docProps/app.xml\"/>\
         </Relationships>"
    )
}

fn core_props(title: &str) -> String {
    format!(
        "{XML_HEAD}<cp:coreProperties \
         xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:dcterms=\"http://purl.org/dc/terms/\" \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
         <dc:title>{}</dc:title></cp:coreProperties>",
        esc(&cell_text(title))
    )
}

fn app_props(application: &str) -> String {
    format!(
        "{XML_HEAD}<Properties \
         xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" \
         xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">\
         <Application>{}</Application></Properties>",
        esc(&cell_text(application))
    )
}

fn workbook_xml(wb: &Workbook) -> String {
    let mut x = format!(
        "{XML_HEAD}<workbook xmlns=\"{NS_MAIN}\" xmlns:r=\"{NS_REL}\">\
         <bookViews><workbookView activeTab=\"0\"/></bookViews><sheets>"
    );
    for (i, s) in wb.sheets.iter().enumerate() {
        let _ = write!(
            x,
            "<sheet name=\"{}\" sheetId=\"{n}\" r:id=\"rId{n}\"/>",
            esc(&s.name),
            n = i + 1
        );
    }
    x.push_str("</sheets></workbook>");
    x
}

fn workbook_rels(sheets: usize) -> String {
    let mut x = format!("{XML_HEAD}<Relationships xmlns=\"{NS_PKG_REL}\">");
    for i in 1..=sheets {
        let _ = write!(
            x,
            "<Relationship Id=\"rId{i}\" Type=\"{NS_REL}/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"
        );
    }
    let _ = write!(
        x,
        "<Relationship Id=\"rId{}\" Type=\"{NS_REL}/styles\" Target=\"styles.xml\"/>\
         <Relationship Id=\"rId{}\" Type=\"{NS_REL}/sharedStrings\" Target=\"sharedStrings.xml\"/>\
         </Relationships>",
        sheets + 1,
        sheets + 2
    );
    x
}

/// Fonts: regular and bold. Cell formats: 0 plain, 1 bold (headers), then one for each of
/// the workbook's number formats.
fn styles(formats: &[String]) -> String {
    let mut num_fmts = String::new();
    let mut xfs = String::new();
    if !formats.is_empty() {
        let _ = write!(num_fmts, "<numFmts count=\"{}\">", formats.len());
        for (i, code) in formats.iter().enumerate() {
            let id = FIRST_FORMAT_ID + i;
            let _ = write!(
                num_fmts,
                "<numFmt numFmtId=\"{id}\" formatCode=\"{}\"/>",
                esc(&cell_text(code))
            );
            let _ = write!(
                xfs,
                "<xf numFmtId=\"{id}\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>"
            );
        }
        num_fmts.push_str("</numFmts>");
    }
    format!(
        "{XML_HEAD}<styleSheet xmlns=\"{NS_MAIN}\">\
         {num_fmts}\
         <fonts count=\"2\">\
         <font><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font>\
         <font><b/><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font>\
         </fonts>\
         <fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill>\
         <fill><patternFill patternType=\"gray125\"/></fill></fills>\
         <borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
         <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
         <cellXfs count=\"{}\">\
         <xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>\
         <xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>\
         {xfs}\
         </cellXfs>\
         <cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>\
         </styleSheet>",
        STYLE_FORMATS + formats.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Number;

    #[test]
    fn column_names() {
        for (i, want) in [
            (0, "A"),
            (25, "Z"),
            (26, "AA"),
            (51, "AZ"),
            (52, "BA"),
            (701, "ZZ"),
            (702, "AAA"),
            (16_383, "XFD"),
        ] {
            assert_eq!(column_name(i), want, "{i}");
        }
    }

    #[test]
    fn widths_follow_the_content() {
        let s = Sheet {
            name: "Days".into(),
            columns: ["Element", "Notes", "Start", "Total", "Long"]
                .map(String::from)
                .to_vec(),
            rows: vec![vec![
                Cell::text("TOVE"),
                Cell::text("Story & rights\nshort"),
                Number::date(0).unwrap().into(),
                // 50,000.00 shows as more than its digits.
                Number::cents(5_000_000).with_width(9).into(),
                Cell::text("x".repeat(500)),
            ]],
        };
        assert_eq!(widths(&s), [MIN_WIDTH + 2, 16, 12, 11, MAX_WIDTH]);
    }

    #[test]
    fn text_survives_xml() {
        for (s, want) in [
            ("plain", "plain"),
            ("a\tb\nc", "a\tb\nc"),
            ("cr\r\nlf", "cr_x000D_\nlf"),
            ("nul\u{0}", "nul_x0000_"),
            ("odd\u{FFFE}", "odd_xFFFE_"),
            // A literal escape-looking text keeps its underscore.
            ("_x0041_", "_x005F_x0041_"),
            ("_x00_", "_x00_"),
            ("my_x_value", "my_x_value"),
        ] {
            assert_eq!(cell_text(s), want);
        }
        // Long text is cut to what a cell holds, on a character boundary.
        let long = "\u{e9}".repeat(MAX_CELL_CHARS + 10);
        assert_eq!(cell_text(&long).chars().count(), MAX_CELL_CHARS);
    }
}
