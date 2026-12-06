# method-sheet

Excel workbooks (.xlsx) written from plain tables, and the small ZIP writer under them. It
joins the writers Method Schedule and Method Budget each had: the same code but for dates on
one side and money on the other.

An app turns its data into a `Workbook` (sheets of a header row and rows of cells) and calls
`write`. What goes in which column stays in the app.

- **Text is never a formula**, whatever it starts with. Only `Formula`'s constructors make
  one, from column and row numbers, so nothing typed into a document can become one.
- **Exact numbers**: whole numbers, cents and decimals as their digits, never a float.
- **Real dates**, as Excel's day numbers; a date Excel can't show (before 1900-03-01) is for
  the app to write as text.
- **Totals carry their value**, so a viewer that doesn't recalculate still shows them.
- **The same workbook gives the same bytes.**
- **No dependencies.** Entries are stored, not compressed, and a file tops out below 4 GB.

A number shows with one of the workbook's own number formats (`Workbook::formats`), named by
its place in the list: Method Schedule's is `yyyy-mm-dd`, Method Budget's
`#,##0.00;(#,##0.00)`. `with_width` says how wide it shows where that differs from its digits.

`check` reads this crate's own files back for tests (`verify`, `read_cells`). It isn't a
general reader; don't give it files from anyone else.

`tests/workbooks.rs` holds the crate to the files the two apps' own writers made before it.
