//! Whole workbooks, through the public API.

use method_sheet::check::{FIXED_PARTS, ReadCell, read_cells, verify};
use method_sheet::zip::{crc32, read_entries};
use method_sheet::{Cell, Error, Formula, Number, Sheet, Workbook, write};

const ISO_DATE: &str = "yyyy-mm-dd";
const MONEY: &str = "#,##0.00;(#,##0.00)";

fn sheet(name: &str, columns: &[&str], rows: Vec<Vec<Cell>>) -> Sheet {
    Sheet {
        name: name.into(),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        rows,
    }
}

fn book(application: &str, format: &str, sheets: Vec<Sheet>) -> Workbook {
    Workbook {
        application: application.into(),
        title: "Night & Day <\"pilot\">".into(),
        formats: vec![format.into()],
        sheets,
    }
}

/// Method Schedule's own sample: dates and whole numbers.
fn schedule() -> Workbook {
    let march_1_2027 = Number::date(20_878).unwrap().with_format(0);
    book(
        "Method Schedule",
        ISO_DATE,
        vec![
            sheet(
                "Elements",
                &["Element", "Notes", "Start"],
                vec![
                    vec![
                        Cell::text("TOVE"),
                        Cell::text("Story & rights"),
                        march_1_2027.into(),
                    ],
                    vec![Cell::Empty, Cell::text("Less <credit>"), Cell::Empty],
                ],
            ),
            sheet(
                "Days",
                &["Name", "Eighths", "Count"],
                vec![
                    vec![Cell::text("KIT"), Cell::from(11), Cell::from(3)],
                    vec![Cell::text("=1+2"), Cell::text("1 3/8"), Cell::Empty],
                ],
            ),
            sheet("Empty", &["Only a header"], vec![]),
        ],
    )
}

/// Method Budget's own sample: money and decimals.
fn budget() -> Workbook {
    let money =
        |c: i64, shown: usize| -> Cell { Number::cents(c).with_format(0).with_width(shown).into() };
    let dec = |s: &str| -> Cell { Number::decimal(s).unwrap().into() };
    book(
        "Method Budget",
        MONEY,
        vec![
            sheet(
                "Topsheet",
                &["Code", "Description", "Total"],
                vec![
                    vec![
                        Cell::text("10"),
                        Cell::text("Story & rights"),
                        money(5_000_000, 9),
                    ],
                    vec![Cell::Empty, Cell::text("Less <credit>"), money(-1_234, 7)],
                ],
            ),
            sheet(
                "Globals",
                &["Name", "Value", "Count"],
                vec![
                    vec![Cell::text("SHOOT_DAYS"), dec("25"), Cell::from(3)],
                    vec![Cell::text("THIRD"), dec("0.333333333"), Cell::Empty],
                ],
            ),
            sheet("Empty", &["Only a header"], vec![]),
        ],
    )
}

fn one(rows: Vec<Vec<Cell>>) -> Workbook {
    book("Test", ISO_DATE, vec![sheet("One", &["Text", "n"], rows)])
}

fn part(bytes: &[u8], name: &str) -> String {
    let e = read_entries(bytes).unwrap();
    let e = e.iter().find(|e| e.name == name).unwrap();
    String::from_utf8(e.data.clone()).unwrap()
}

/// The files Method Schedule's and Method Budget's own writers made for these two samples
/// on 2026-12-06, before this crate. A change here changes what the apps export.
#[test]
fn the_apps_samples_keep_their_bytes() {
    for (wb, len, crc) in [
        (schedule(), 9_671, 1_453_208_292),
        (budget(), 9_685, 4_015_954_373),
    ] {
        let bytes = write(&wb).unwrap();
        assert_eq!(
            (bytes.len(), crc32(&bytes)),
            (len, crc),
            "{}",
            wb.application
        );
        assert_eq!(write(&wb).unwrap(), bytes, "the same every time");
    }
}

#[test]
fn every_part_is_there_and_well_formed() {
    for wb in [schedule(), budget()] {
        let bytes = write(&wb).unwrap();
        assert_eq!(verify(&bytes, 3).unwrap().len(), FIXED_PARTS.len() + 3);
        assert!(verify(&bytes, 2).is_err());
        let app = part(&bytes, "docProps/app.xml");
        assert!(app.contains(&format!("<Application>{}<", wb.application)));
        assert!(
            part(&bytes, "docProps/core.xml").contains("Night &amp; Day &lt;&quot;pilot&quot;&gt;")
        );
    }
}

#[test]
fn cells_read_back_as_written() {
    for wb in [schedule(), budget()] {
        let back = read_cells(&write(&wb).unwrap()).unwrap();
        assert_eq!(back.len(), wb.sheets.len());
        for (s, read) in wb.sheets.iter().zip(&back) {
            assert_eq!(read.name, s.name);
            let header: Vec<ReadCell> = s
                .columns
                .iter()
                .map(|c| ReadCell::Text(c.clone()))
                .collect();
            assert_eq!(read.rows[0], header);
            for (row, r) in s.rows.iter().zip(&read.rows[1..]) {
                assert_eq!(&row.iter().map(ReadCell::from).collect::<Vec<_>>(), r);
            }
        }
    }
}

#[test]
fn text_is_never_a_formula() {
    let risky = [
        "=1+2",
        "+SUM(A1)",
        "-CAST",
        "@cmd",
        "=HYPERLINK(\"x\")",
        "-5",
        "</t><f>1</f>",
    ];
    let mut rows: Vec<Vec<Cell>> = risky
        .iter()
        .map(|s| vec![Cell::text(*s), Cell::from(1)])
        .collect();
    rows.push(vec![
        Cell::text("total"),
        Formula::sum(1, 0..risky.len(), risky.len() as u64),
    ]);
    let wb = one(rows);
    let bytes = write(&wb).unwrap();
    let s = part(&bytes, "xl/worksheets/sheet1.xml");
    for r in 2..=risky.len() + 2 {
        assert!(s.contains(&format!("<c r=\"A{r}\" t=\"s\">")), "A{r}");
    }
    // The one formula is ours, with its value beside it.
    assert_eq!(s.matches("<f>").count(), 1);
    assert!(
        s.contains("<c r=\"B9\"><f>SUM(B2:B8)</f><v>7</v></c>"),
        "{s}"
    );
    assert!(!s.contains("t=\"str\"") && !s.contains("inlineStr"));
    let sst = part(&bytes, "xl/sharedStrings.xml");
    assert!(!sst.contains("<f>"));
    let back = read_cells(&bytes).unwrap();
    for (s, row) in risky.iter().zip(&back[0].rows[1..]) {
        assert_eq!(row[0], ReadCell::Text(s.to_string()));
    }
}

#[test]
fn hostile_text_reads_back_intact() {
    let hostile = "]]><!-- & \"'<x/>\u{1}\r\n_x0041_\u{FFFE}\u{1f3ac}";
    let mut wb = one(vec![vec![Cell::text(hostile)]]);
    wb.title = hostile.into();
    wb.application = hostile.into();
    wb.formats.push(hostile.into());
    let bytes = write(&wb).unwrap();
    verify(&bytes, 1).unwrap();
    let back = read_cells(&bytes).unwrap();
    assert_eq!(back[0].rows[1][0], ReadCell::Text(hostile.into()));
}

#[test]
fn numbers_use_the_workbooks_formats() {
    let mut wb = one(vec![vec![
        Number::from(1).with_format(0).into(),
        Number::cents(150).with_format(1).into(),
    ]]);
    wb.formats.push(MONEY.into());
    let bytes = write(&wb).unwrap();
    let s = part(&bytes, "xl/worksheets/sheet1.xml");
    assert!(s.contains("<c r=\"A2\" s=\"2\"><v>1</v></c>"), "{s}");
    assert!(s.contains("<c r=\"B2\" s=\"3\"><v>1.50</v></c>"), "{s}");
    let st = part(&bytes, "xl/styles.xml");
    assert!(st.contains("<numFmts count=\"2\"><numFmt numFmtId=\"164\" formatCode=\"yyyy-mm-dd\"/><numFmt numFmtId=\"165\""));
    assert!(st.contains("<cellXfs count=\"4\">"));
    // One the workbook lacks is refused.
    wb.formats.pop();
    assert_eq!(write(&wb), Err(Error::NoSuchFormat(1)));
    // None at all: no list of them.
    let mut plain = one(vec![vec![Cell::from(1)]]);
    plain.formats.clear();
    let bytes = write(&plain).unwrap();
    verify(&bytes, 1).unwrap();
    let st = part(&bytes, "xl/styles.xml");
    assert!(!st.contains("numFmts") && st.contains("<cellXfs count=\"2\">"));
}

#[test]
fn sheet_names_excel_refuses_are_refused() {
    let named = |names: &[&str]| {
        let sheets = names.iter().map(|n| sheet(n, &["a"], vec![])).collect();
        write(&book("Test", ISO_DATE, sheets))
    };
    assert!(named(&["Cost Report", "One-Line", "Bo's", &"x".repeat(31)]).is_ok());
    for bad in [
        "",
        "  ",
        "a/b",
        "a\\b",
        "a[b",
        "a]b",
        "a:b",
        "a*b",
        "a?b",
        "'a",
        "a'",
        "a\u{7}",
        "a\u{FFFE}",
        &"x".repeat(32),
    ] {
        assert_eq!(named(&[bad]), Err(Error::SheetName(bad.into())), "{bad:?}");
    }
    assert_eq!(
        named(&["Days", "DAYS"]),
        Err(Error::SheetName("DAYS".into()))
    );
}
