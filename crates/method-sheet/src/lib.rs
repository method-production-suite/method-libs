//! Excel workbooks (.xlsx) from plain tables, and the ZIP writer under them.
//!
//! An app turns its own data into a [`Workbook`]: sheets of a header row and rows of
//! [`Cell`]s. [`write`] makes the file. The crate knows nothing about budgets or schedules;
//! what goes in which column, and what a number means, stays in the app.
//!
//! What it promises:
//!
//! - **Text is never a formula.** A [`Cell::Text`] is always a shared string, whatever it
//!   starts with (`=`, `+`, `-`, `@`). Only [`Formula`]'s constructors make a formula, from
//!   column and row numbers.
//! - **Numbers are exact.** A [`Number`] is a whole number or a decimal kept as its digits;
//!   nothing goes through a float.
//! - **Real dates.** [`Number::date`] is Excel's own day number, so a date sorts and adds.
//! - **Totals show without recalculating.** Every formula carries its value.
//! - **The same workbook gives the same bytes.** No clock, no random order.
//! - **No dependencies.**
//!
//! ```
//! use method_sheet::{Cell, Formula, Number, Sheet, Workbook, write};
//!
//! let book = Workbook {
//!     application: "Method Example".into(),
//!     title: "Field Station".into(),
//!     // Cell styles numbers may use, by their place in this list.
//!     formats: vec!["yyyy-mm-dd".into()],
//!     sheets: vec![Sheet {
//!         name: "Days".into(),
//!         columns: vec!["Date".into(), "Scenes".into()],
//!         rows: vec![
//!             vec![
//!                 Cell::Number(Number::date(20_878).unwrap().with_format(0)), // 2027-03-01
//!                 Cell::from(4),
//!             ],
//!             vec![Cell::text("Total"), Formula::sum(1, 0..1, 4)],
//!         ],
//!     }],
//! };
//! let bytes = write(&book).unwrap();
//! assert_eq!(bytes, write(&book).unwrap());
//! ```

pub mod check;
mod xlsx;
pub mod zip;

use std::fmt;
use std::ops::Range;

pub use xlsx::{MAX_CELL_CHARS, column_name, write};

/// Every table of one file, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workbook {
    /// The app that made it, in the file's properties.
    pub application: String,
    /// The document's title, in the file's properties.
    pub title: String,
    /// Excel number format codes (`yyyy-mm-dd`, `#,##0.00`) that [`Number::with_format`]
    /// names by their place here. Written in this order, used or not.
    pub formats: Vec<String>,
    pub sheets: Vec<Sheet>,
}

/// One table: a bold header row that stays put when scrolling, then the data rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sheet {
    /// The tab's name: 1 to 31 characters, none of `[ ] : * ? / \`, not starting or ending
    /// with `'`, and no other sheet's name in any case.
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

/// One cell's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    Empty,
    /// Always text, whatever it starts with.
    Text(String),
    Number(Number),
    /// A total with its value, made only by [`Formula`]'s constructors.
    Formula(Formula),
}

impl Cell {
    /// Text, or an empty cell for empty text.
    pub fn text(s: impl Into<String>) -> Cell {
        let s = s.into();
        if s.is_empty() {
            Cell::Empty
        } else {
            Cell::Text(s)
        }
    }
}

impl From<Number> for Cell {
    fn from(n: Number) -> Cell {
        Cell::Number(n)
    }
}

impl From<u64> for Cell {
    fn from(n: u64) -> Cell {
        Cell::Number(n.into())
    }
}

/// Excel's day number for 1970-01-01. Day numbers count from 1899-12-30 for every date
/// from 1900-03-01 on (Excel counts a 29 February 1900 that never was, so earlier ones are
/// off by one).
const SERIAL_1970: i32 = 25_569;
/// The day numbers of 1900-03-01 and 9999-12-31, the dates Excel shows correctly.
const SERIAL_FIRST: i32 = 61;
const SERIAL_LAST: i32 = 2_958_465;

/// Excel's day number for the day `days` after 1970-01-01, or `None` for a date Excel can't
/// show (before 1900-03-01 or after 9999-12-31): write that one as text.
pub fn date_serial(days: i32) -> Option<u32> {
    let serial = days.checked_add(SERIAL_1970)?;
    (SERIAL_FIRST..=SERIAL_LAST)
        .contains(&serial)
        .then_some(serial as u32)
}

/// The days after 1970-01-01 an Excel day number stands for (the reverse of
/// [`date_serial`]).
pub fn serial_date(serial: u32) -> Option<i32> {
    let s = i32::try_from(serial).ok()?;
    (SERIAL_FIRST..=SERIAL_LAST)
        .contains(&s)
        .then_some(s - SERIAL_1970)
}

/// An exact number: its digits as the file writes them, never a float.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
    digits: String,
    format: Option<usize>,
    width: Option<usize>,
}

impl Number {
    fn of(digits: String) -> Number {
        Number {
            digits,
            format: None,
            width: None,
        }
    }

    /// A decimal from its digits: `12`, `-0.333333333`. `None` for anything else (an
    /// exponent, a plus sign, grouping, a point with no digit on one side).
    pub fn decimal(s: &str) -> Option<Number> {
        let body = s.strip_prefix('-').unwrap_or(s);
        let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        let ok = match body.split_once('.') {
            Some((whole, part)) => digits(whole) && digits(part),
            None => digits(body),
        };
        ok.then(|| Number::of(s.to_string()))
    }

    /// Money held in cents: `-1234` is `-12.34`, always with two places.
    pub fn cents(c: i64) -> Number {
        let a = c.unsigned_abs();
        let sign = if c < 0 { "-" } else { "" };
        Number::of(format!("{sign}{}.{:02}", a / 100, a % 100))
    }

    /// The date `days` after 1970-01-01, as wide as `yyyy-mm-dd`; `None` for one Excel can't
    /// show ([`date_serial`]). Give it a date format, or it shows as a plain number.
    pub fn date(days: i32) -> Option<Number> {
        date_serial(days).map(|n| Number::of(n.to_string()).with_width(10))
    }

    /// Shown with the workbook's format at this place in [`Workbook::formats`].
    pub fn with_format(mut self, format: usize) -> Number {
        self.format = Some(format);
        self
    }

    /// How many characters it shows as, for the column's width, where its format makes that
    /// differ from its digits (`1,234.50` for `1234.50`).
    pub fn with_width(mut self, chars: usize) -> Number {
        self.width = Some(chars);
        self
    }

    /// The digits, as the file writes them.
    pub fn digits(&self) -> &str {
        &self.digits
    }

    /// Its format's place in [`Workbook::formats`].
    pub fn format(&self) -> Option<usize> {
        self.format
    }

    /// How many characters it shows as.
    pub fn width(&self) -> usize {
        self.width.unwrap_or(self.digits.len())
    }
}

impl From<u64> for Number {
    fn from(n: u64) -> Number {
        Number::of(n.to_string())
    }
}

/// A formula over other cells, with its value worked out by the app. Only the constructors
/// below make one, from column and row numbers and the app's own fixed words, so no text
/// from a document ever reaches a formula.
///
/// Columns and data rows count from zero, as in [`Sheet::rows`]; the header is the sheet's
/// first row, so data row `r` is row `r + 2` in the formula.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formula {
    expr: String,
    value: u64,
}

impl Formula {
    /// `SUM(H2:H9)`: data rows `rows` of column `col` on the same sheet. An empty range is a
    /// plain 0.
    pub fn sum(col: usize, rows: Range<usize>, value: u64) -> Cell {
        Formula::sum_in(None, col, rows, value)
    }

    /// `SUM('One-Line'!H2:H9)`: the same over another sheet (`None`: this one).
    pub fn sum_in(sheet: Option<&'static str>, col: usize, rows: Range<usize>, value: u64) -> Cell {
        match range(sheet, col, rows) {
            Some(r) => Cell::Formula(Formula {
                expr: format!("SUM({r})"),
                value,
            }),
            None => Cell::from(0),
        }
    }

    /// `COUNTIF('One-Line'!C2:C9,"scene")`: how many of those cells hold `word`, one of the
    /// app's own fixed words (ASCII letters, digits and `_`; anything else in it is left
    /// out). An empty range is a plain 0.
    pub fn count_if_in(
        sheet: Option<&'static str>,
        col: usize,
        rows: Range<usize>,
        word: &'static str,
        value: u64,
    ) -> Cell {
        let word: String = word
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        match range(sheet, col, rows) {
            Some(r) => Cell::Formula(Formula {
                expr: format!("COUNTIF({r},\"{word}\")"),
                value,
            }),
            None => Cell::from(0),
        }
    }

    /// `D2+E2`: columns `cols` of data row `row`, added. No columns is a plain 0.
    pub fn add(cols: &[usize], row: usize, value: u64) -> Cell {
        if cols.is_empty() {
            return Cell::from(0);
        }
        let expr = cols
            .iter()
            .map(|c| format!("{}{}", column_name(*c), row + 2))
            .collect::<Vec<_>>()
            .join("+");
        Cell::Formula(Formula { expr, value })
    }

    /// The formula as the file stores it (no leading `=`).
    pub fn expr(&self) -> &str {
        &self.expr
    }

    /// Its value.
    pub fn value(&self) -> u64 {
        self.value
    }
}

/// `'Sheet'!H2:H9` (or `H2:H9`), or `None` for an empty range.
fn range(sheet: Option<&'static str>, col: usize, rows: Range<usize>) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let c = column_name(col);
    let r = format!("{c}{}:{c}{}", rows.start + 2, rows.end + 1);
    Some(match sheet {
        Some(name) => format!("'{}'!{r}", name.replace('\'', "''")),
        None => r,
    })
}

/// Why a workbook could not be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Too big for a plain ZIP file (4 GB or more).
    Zip(zip::ZipError),
    /// A sheet name Excel refuses, or one used twice.
    SheetName(String),
    /// A number names a format the workbook doesn't have.
    NoSuchFormat(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Zip(e) => write!(f, "the workbook is {e}"),
            Error::SheetName(n) => write!(f, "a sheet can't be named {n:?}"),
            Error::NoSuchFormat(n) => write!(f, "the workbook has no number format {n}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<zip::ZipError> for Error {
    fn from(e: zip::ZipError) -> Error {
        Error::Zip(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_exact_and_nothing_else_is_a_number() {
        for s in ["0", "12", "-12", "0.333333333", "-0.5", "1000000", "007"] {
            assert_eq!(Number::decimal(s).unwrap().digits(), s);
        }
        for s in [
            "", "-", "--1", "+1", "1.", ".5", "1.2.3", "1e5", "1,000", " 1", "NaN", "inf", "1<f>",
            "\u{661}",
        ] {
            assert_eq!(Number::decimal(s), None, "{s:?}");
        }
        for (c, s) in [
            (0, "0.00"),
            (5, "0.05"),
            (-5, "-0.05"),
            (123_456_789, "1234567.89"),
            (i64::MAX, "92233720368547758.07"),
            (i64::MIN, "-92233720368547758.08"),
        ] {
            assert_eq!(Number::cents(c).digits(), s);
        }
        assert_eq!(Number::from(u64::MAX).digits(), "18446744073709551615");
        assert_eq!(Number::cents(100_000).width(), 7);
        assert_eq!(Number::cents(100_000).with_width(8).width(), 8);
    }

    #[test]
    fn dates_are_excel_day_numbers() {
        // Days after 1970-01-01: 1900-03-01, 1970-01-01, 2000-02-29, 2027-03-01, 9999-12-31.
        for (days, serial) in [
            (-25_508, 61),
            (0, 25_569),
            (11_016, 36_585),
            (20_878, 46_447),
            (2_932_896, 2_958_465),
        ] {
            assert_eq!(date_serial(days), Some(serial));
            assert_eq!(serial_date(serial), Some(days));
            assert_eq!(Number::date(days).unwrap().width(), 10);
        }
        // Dates Excel can't show.
        for days in [-25_509, 2_932_897, i32::MIN, i32::MAX] {
            assert_eq!(date_serial(days), None);
            assert_eq!(Number::date(days), None);
        }
        assert_eq!(serial_date(60), None);
        assert_eq!(serial_date(u32::MAX), None);
    }

    #[test]
    fn formulas_name_cells_only() {
        let expr = |c: Cell| match c {
            Cell::Formula(f) => (f.expr, f.value),
            other => panic!("{other:?}"),
        };
        assert_eq!(expr(Formula::sum(7, 0..3, 9)), ("SUM(H2:H4)".into(), 9));
        assert_eq!(
            expr(Formula::sum_in(Some("Bo's"), 7, 2..5, 4)).0,
            "SUM('Bo''s'!H4:H6)"
        );
        assert_eq!(
            expr(Formula::count_if_in(
                Some("One-Line"),
                2,
                0..2,
                "sce\"ne",
                2
            ))
            .0,
            "COUNTIF('One-Line'!C2:C3,\"scene\")"
        );
        assert_eq!(expr(Formula::add(&[3, 4], 0, 5)).0, "D2+E2");
        // Nothing to add up is a plain zero.
        assert_eq!(Formula::sum(7, 3..3, 0), Cell::from(0));
        assert_eq!(Formula::count_if_in(None, 1, 0..0, "x", 0), Cell::from(0));
        assert_eq!(Formula::add(&[], 0, 0), Cell::from(0));
    }

    #[test]
    fn empty_text_is_an_empty_cell() {
        assert_eq!(Cell::text(""), Cell::Empty);
        assert_eq!(Cell::text("KIT"), Cell::Text("KIT".into()));
    }
}
