# Clean-room rules

method-libs holds shared libraries for the Method Production Suite apps. The rules for each
app (its own `CLEAN-ROOM.md`) apply to any code here that an app uses, plus the ones below.

**Allowed sources**
- Public specifications and standards: RFCs (iCalendar is RFC 5545), the ZIP and PDF
  specifications, minisign's documented format, Apple's and Microsoft's public platform
  documentation.
- Open formats and their public specs, such as Fountain and Final Draft `.fdx` (readable XML).
- Open-source crates used as ordinary dependencies, under MIT, Apache-2.0 or another licence
  `deny.toml` allows.
- Whole crates copied in from open-source projects under MIT OR Apache-2.0, as SUITE-STANDARDS
  section 9 allows: the copy keeps its copyright lines, gets an entry in `NOTICE`, and is
  checked against its source before it merges. Today: method-atomic, method-sniff, method-csv
  and method-ical.

**Never**
- Decompile, disassemble, debug or trace another vendor's binaries.
- Reverse engineer a proprietary native or exchange file, or research its layout.
- Copy code from software that isn't open source, or from an open-source project whose licence
  isn't MIT or Apache-2.0. Method Reader's AZW3 writer (GPL) stays in that app.
- Copy another vendor's help text, icons, images, sample data or bundled lists.
- Open anything named `mmb-decomp`.

**Habits**
- Every research note opens with a `Source:` line and a `Clean-room:` line (behavior in our own
  words, no copied text, the source stays outside the repo).
- Test fixtures are small and synthetic: invented productions, people and scripts.
