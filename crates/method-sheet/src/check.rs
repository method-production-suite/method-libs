//! Reads back what [`crate::write`] made, for tests and an app's own checks. Not a general
//! Excel or XML reader: it knows only this crate's files. Don't give it files from anyone
//! else.

use crate::Cell;
use crate::xlsx::STYLE_FORMATS;
use crate::zip::read_entries;

/// The parts every workbook this crate writes has, besides its sheets.
pub const FIXED_PARTS: [&str; 8] = [
    "[Content_Types].xml",
    "_rels/.rels",
    "docProps/core.xml",
    "docProps/app.xml",
    "xl/workbook.xml",
    "xl/_rels/workbook.xml.rels",
    "xl/styles.xml",
    "xl/sharedStrings.xml",
];

/// Reads an .xlsx this crate wrote back and checks its structure: the ZIP
/// (signatures, sizes, CRCs), every expected part present, one sheet part
/// per sheet, and every part well-formed XML. Returns the part names in
/// order. A self-check for tests; Excel is the real judge.
pub fn verify(bytes: &[u8], sheets: usize) -> Result<Vec<String>, String> {
    let entries = read_entries(bytes)?;
    let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
    let mut expected: Vec<String> = FIXED_PARTS.iter().map(|s| s.to_string()).collect();
    expected.extend((1..=sheets).map(|i| format!("xl/worksheets/sheet{i}.xml")));
    if names != expected {
        return Err(format!("parts {names:?}, expected {expected:?}"));
    }
    for e in &entries {
        let text = std::str::from_utf8(&e.data).map_err(|err| format!("{}: {err}", e.name))?;
        well_formed(text).map_err(|err| format!("{}: {err}", e.name))?;
    }
    Ok(names)
}

/// A small well-formedness check: one root element, every tag closed in
/// order, quoted attributes with no duplicates, only the five predefined
/// entities and character references, and only characters XML 1.0 allows.
/// Enough to catch an escaping or nesting mistake; not a full XML parser.
pub fn well_formed(xml: &str) -> Result<(), String> {
    fn name_at(s: &str, at: usize) -> Result<(&str, usize), String> {
        let end = s[at..]
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '-' | '.')))
            .map_or(s.len(), |n| at + n);
        let name = &s[at..end];
        match name.chars().next() {
            Some(c) if c.is_alphabetic() || c == '_' || c == ':' => Ok((name, end)),
            _ => Err(format!("bad name at byte {at}")),
        }
    }
    fn check_text(t: &str, at: usize) -> Result<(), String> {
        let mut rest = t;
        while let Some(i) = rest.find('&') {
            let after = &rest[i + 1..];
            let semi = after
                .find(';')
                .ok_or(format!("unterminated entity near byte {at}"))?;
            let ent = &after[..semi];
            let ok = matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos")
                || ent
                    .strip_prefix("#x")
                    .is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()))
                || ent
                    .strip_prefix('#')
                    .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()));
            if !ok {
                return Err(format!("unknown entity &{ent}; near byte {at}"));
            }
            rest = &after[semi + 1..];
        }
        Ok(())
    }

    if let Some(c) = xml.chars().find(|&c| {
        ((c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
            || c == '\u{FFFE}'
            || c == '\u{FFFF}'
    }) {
        return Err(format!(
            "character U+{:04X} is not allowed in XML",
            c as u32
        ));
    }
    let mut i = 0;
    if xml.starts_with("<?xml") {
        i = xml.find("?>").ok_or("unterminated declaration")? + 2;
    }
    let mut stack: Vec<&str> = Vec::new();
    let mut roots = 0;
    while i < xml.len() {
        let rest = &xml[i..];
        if rest.starts_with("</") {
            let (name, end) = name_at(xml, i + 2)?;
            let gt = xml[end..].find('>').ok_or("unterminated end tag")? + end;
            if !xml[end..gt].trim().is_empty() {
                return Err(format!("junk in end tag </{name}"));
            }
            match stack.pop() {
                Some(open) if open == name => {}
                other => return Err(format!("</{name}> closes {other:?}")),
            }
            i = gt + 1;
        } else if rest.starts_with("<!--") {
            i += rest.find("-->").ok_or("unterminated comment")? + 3;
        } else if rest.starts_with("<?") {
            i += rest
                .find("?>")
                .ok_or("unterminated processing instruction")?
                + 2;
        } else if rest.starts_with("<!") {
            return Err(format!("unexpected <! at byte {i}"));
        } else if rest.starts_with('<') {
            let (name, mut j) = name_at(xml, i + 1)?;
            if stack.is_empty() {
                roots += 1;
                if roots > 1 {
                    return Err(format!("second root element <{name}>"));
                }
            }
            let mut attrs: Vec<&str> = Vec::new();
            loop {
                let after = &xml[j..];
                let trimmed = after.trim_start();
                j += after.len() - trimmed.len();
                if trimmed.starts_with("/>") {
                    j += 2;
                    break;
                }
                if trimmed.starts_with('>') {
                    stack.push(name);
                    j += 1;
                    break;
                }
                if j == i + 1 + name.len() {
                    return Err(format!("no space before attribute in <{name}"));
                }
                let (attr, end) = name_at(xml, j)?;
                if attrs.contains(&attr) {
                    return Err(format!("duplicate attribute {attr} in <{name}>"));
                }
                attrs.push(attr);
                let eq = xml[end..].trim_start();
                let eq_at = xml.len() - eq.len();
                let value = eq
                    .strip_prefix('=')
                    .ok_or(format!("attribute {attr} without a value in <{name}>"))?
                    .trim_start();
                let q_at = xml.len() - value.len();
                let quote = value
                    .chars()
                    .next()
                    .filter(|c| matches!(c, '"' | '\''))
                    .ok_or(format!("unquoted attribute {attr} in <{name}>"))?;
                let close = value[1..]
                    .find(quote)
                    .ok_or(format!("unterminated attribute {attr}"))?;
                let v = &value[1..1 + close];
                if v.contains('<') {
                    return Err(format!("< in attribute {attr}"));
                }
                check_text(v, eq_at)?;
                j = q_at + 1 + close + 1;
            }
            i = j;
        } else {
            let end = rest.find('<').map_or(xml.len(), |n| i + n);
            let text = &xml[i..end];
            if stack.is_empty() && !text.trim().is_empty() {
                return Err(format!("text outside the root element at byte {i}"));
            }
            check_text(text, i)?;
            i = end;
        }
    }
    if let Some(open) = stack.last() {
        return Err(format!("<{open}> is never closed"));
    }
    if roots != 1 {
        return Err("no root element".into());
    }
    Ok(())
}

/// A cell read back by [`read_cells`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadCell {
    Empty,
    Text(String),
    /// A number's digits, and its format's place in [`crate::Workbook::formats`].
    Number {
        digits: String,
        format: Option<usize>,
    },
    Formula {
        expr: String,
        value: String,
    },
}

impl From<&Cell> for ReadCell {
    /// What a written cell reads back as.
    fn from(c: &Cell) -> ReadCell {
        match c {
            Cell::Empty => ReadCell::Empty,
            Cell::Text(s) => ReadCell::Text(s.clone()),
            Cell::Number(n) => ReadCell::Number {
                digits: n.digits().to_string(),
                format: n.format(),
            },
            Cell::Formula(f) => ReadCell::Formula {
                expr: f.expr().to_string(),
                value: f.value().to_string(),
            },
        }
    }
}

/// The most columns an Excel sheet has.
const MAX_COLUMNS: usize = 16_384;

/// One sheet read back by [`read_cells`]: its name and every row, the header row first,
/// each as wide as the sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSheet {
    pub name: String,
    pub rows: Vec<Vec<ReadCell>>,
}

/// Reads the cells of an .xlsx this crate wrote, after checking it with [`verify`], so they
/// can be compared with what was written.
pub fn read_cells(bytes: &[u8]) -> Result<Vec<ReadSheet>, String> {
    let entries = read_entries(bytes)?;
    let part = |name: &str| -> Result<String, String> {
        let e = entries
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| format!("no part {name}"))?;
        String::from_utf8(e.data.clone()).map_err(|err| format!("{name}: {err}"))
    };
    let names: Vec<String> = tags(&part("xl/workbook.xml")?, "sheet")
        .iter()
        .map(|t| attr(t, "name").map(unesc).ok_or("a sheet without a name"))
        .collect::<Result<_, _>>()?;
    verify(bytes, names.len())?;

    let sst = part("xl/sharedStrings.xml")?;
    let strings: Vec<String> = sst
        .split("<si>")
        .skip(1)
        .map(|si| {
            let t = si.split_once('>').map_or("", |(_, rest)| rest);
            let t = t.split_once("</t>").map_or("", |(text, _)| text);
            from_cell_text(&unesc(t))
        })
        .collect();

    let mut out = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let xml = part(&format!("xl/worksheets/sheet{}.xml", i + 1))?;
        let dim = tags(&xml, "dimension")
            .first()
            .and_then(|t| attr(t, "ref"))
            .ok_or("no dimension")?;
        let (_, last) = dim.split_once(':').ok_or("bad dimension")?;
        let (width, height) = cell_ref(last).ok_or("bad dimension")?;
        // As many rows as the file says it has, so a wrong dimension can't ask for more.
        if width >= MAX_COLUMNS || xml.matches("<row ").count() != height + 1 {
            return Err("the dimension doesn't match the rows".into());
        }
        let mut rows = vec![vec![ReadCell::Empty; width + 1]; height + 1];
        for c in xml.split("<c ").skip(1) {
            let (head, rest) = c.split_once('>').ok_or("unterminated cell")?;
            // Put back the space the split took, so every attribute follows one.
            let head = format!(" {head}");
            let head = head.as_str();
            let at = attr(head, "r").ok_or("a cell without a reference")?;
            let (col, row) = cell_ref(at).ok_or_else(|| format!("bad cell reference {at}"))?;
            let (formula, rest) = match rest.strip_prefix("<f>") {
                Some(f) => {
                    let (f, rest) = f
                        .split_once("</f>")
                        .ok_or_else(|| format!("{at}: unterminated formula"))?;
                    (Some(unesc(f)), rest)
                }
                None => (None, rest),
            };
            let v = rest
                .strip_prefix("<v>")
                .and_then(|v| v.split_once("</v>"))
                .map(|(v, _)| v)
                .ok_or_else(|| format!("{at}: no value"))?;
            if !number(v) {
                return Err(format!("{at}: bad number {v}"));
            }
            let cell = match (attr(head, "t"), attr(head, "s"), formula) {
                (None, None, Some(expr)) => ReadCell::Formula {
                    expr,
                    value: v.to_string(),
                },
                (_, _, Some(_)) => {
                    return Err(format!("{at}: a formula this crate doesn't write"));
                }
                (Some("s"), _, None) => {
                    let n: usize = v.parse().map_err(|_| format!("{at}: bad string index"))?;
                    let s = strings.get(n).ok_or(format!("{at}: no string {n}"))?;
                    if s.is_empty() {
                        ReadCell::Empty
                    } else {
                        ReadCell::Text(s.clone())
                    }
                }
                (None, style, None) => ReadCell::Number {
                    digits: v.to_string(),
                    format: match style {
                        None => None,
                        Some(s) => Some(
                            s.parse::<usize>()
                                .ok()
                                .and_then(|s| s.checked_sub(STYLE_FORMATS))
                                .ok_or_else(|| format!("{at}: bad style {s}"))?,
                        ),
                    },
                },
                _ => return Err(format!("{at}: a cell this crate doesn't write")),
            };
            *rows
                .get_mut(row)
                .and_then(|r| r.get_mut(col))
                .ok_or_else(|| format!("{at} is outside the sheet"))? = cell;
        }
        out.push(ReadSheet { name, rows });
    }
    Ok(out)
}

/// The start tags (up to `>`) of every `<name ...>` element in `xml`.
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name} ");
    xml.match_indices(&open)
        .filter_map(|(at, _)| xml[at..].split_once('>').map(|(t, _)| t))
        .collect()
}

/// The value of attribute `name` in a start tag (as written, still escaped).
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let at = tag.find(&key)? + key.len();
    tag[at..].split_once('"').map(|(v, _)| v)
}

/// `B12` as (column 1, row 11), counting from zero.
fn cell_ref(s: &str) -> Option<(usize, usize)> {
    let split = s.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = s.split_at(split);
    if letters.is_empty() || !letters.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let col = letters.bytes().try_fold(0usize, |n, b| {
        Some(n.checked_mul(26)? + usize::from(b - b'A') + 1)
    })?;
    let row: usize = digits.parse().ok()?;
    Some((col - 1, row.checked_sub(1)?))
}

/// Undoes [`esc`].
fn unesc(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Undoes [`cell_text`]'s `_xHHHH_` escapes (a cut-off text stays cut off).
fn from_cell_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("_x") {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let code = tail
            .get(2..6)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .filter(|_| tail.as_bytes().get(6) == Some(&b'_'))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32);
        match code {
            Some(c) => {
                out.push(c);
                rest = &tail[7..];
            }
            None => {
                out.push('_');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Digits with at most one point and a leading `-`, as [`crate::Number`] writes them.
fn number(s: &str) -> bool {
    crate::Number::decimal(s).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlsx::cell_text;

    #[test]
    fn cell_references() {
        assert_eq!(cell_ref("A7"), Some((0, 6)));
        assert_eq!(cell_ref("XFD1"), Some((16_383, 0)));
        for bad in ["A0", "7", "a1", "A", ""] {
            assert_eq!(cell_ref(bad), None, "{bad}");
        }
    }

    #[test]
    fn reading_undoes_the_text_escapes() {
        for s in [
            "cr\r\nlf",
            "bell\u{7}",
            "_x0041_",
            "_x00_",
            "my_x_value",
            "a_x",
        ] {
            assert_eq!(from_cell_text(&cell_text(s)), s, "{s:?}");
        }
    }

    #[test]
    fn the_checker_catches_mistakes() {
        assert!(well_formed("<a><b/></a>").is_ok());
        assert!(
            well_formed("<?xml version=\"1.0\"?>\n<a x='1' y=\"&amp;\">t &lt; &#65;&#x41;</a>")
                .is_ok()
        );
        for bad in [
            "<a><b></a>",
            "<a>",
            "<a></a><b/>",
            "<a x=1/>",
            "<a x=\"1\" x=\"2\"/>",
            "<a>&nbsp;</a>",
            "<a>& </a>",
            "<a x=\"<\"/>",
            "text<a/>",
            "<a>\u{1}</a>",
            "",
        ] {
            assert!(well_formed(bad).is_err(), "{bad:?} passed");
        }
    }
}
