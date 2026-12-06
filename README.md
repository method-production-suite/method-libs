# method-libs

Shared Rust libraries for the Method Production Suite apps (Method Storyteller, Method
Reader, Method Schedule, Method Budget and Method Launcher).

## Crates

- [`method-update`](crates/method-update/README.md): the suite's updater. Tauri's
  `latest.json` format, minisign signatures, the Mac bundle swap and restart, and the
  suite's update behaviour: checks 2 minutes after launch and every 6 hours, with a switch
  to turn checking off. It grew out of Method Reader's `sp-update`, and any app can use
  it, whatever its UI framework.
- [`method-atomic`](crates/method-atomic/README.md): crash-safe file saves (same-folder
  staging, fsync, `F_FULLFSYNC` on Apple systems), so a failed save never leaves a document
  cut short.
- `method-sniff`: what a file is from its first bytes (format, media type, extension). No
  dependencies.
- [`method-csv`](crates/method-csv/README.md): CSV and TSV with encoding and delimiter
  detection, a bounded record parser, field quoting, and SYLK reading.
- [`method-ical`](crates/method-ical/README.md): iCalendar (RFC 5545) content lines, values,
  recurrence rules and time zones, read and written.
- [`method-sheet`](crates/method-sheet/README.md): Excel workbooks (.xlsx) written from plain
  tables, and the ZIP writer under them. From Method Schedule's and Method Budget's own
  exports. No dependencies.
- [`method-mcp`](crates/method-mcp/README.md): a small Model Context Protocol server over
  stdio, for the apps' own tools. From Method Budget, Method Schedule and Method Reader. It
  has no file access, and none is to be added.

method-atomic, -sniff, -csv and -ical are copies of general-purpose crates from another
open-source project (see `NOTICE`); the suite owns and fixes them here.

Planned next: the PDF-to-script crates (model, PDF reading, parsing, Fountain and .fdx
output) from Method Reader, shared with Method Storyteller's Import PDF and Method
Schedule.

## Rules

- One crate per library under `crates/`; apps depend on a tagged release (`git` + `tag`).
- Rust 1.96.1 (`rust-toolchain.toml`), edition 2024, `cargo fmt`, `cargo clippy -D warnings`.
- `deny.toml` (advisories, licenses, sources) and a 14-day minimum age for every new
  crate from crates.io (`scripts/check-crate-ages.py`) run in CI.
- MIT OR Apache-2.0. No GPL code: Method Reader's AZW3 writer stays in that app.

## The crate-age check

`scripts/check-crate-ages.py` is the suite's one copy of the 14-day crate-age check; its
opening comment says what it checks and how the two lists beside it are written. Each app
keeps the same file, byte for byte, at `scripts/check-crate-ages.py`, with its own
`crate-age-exceptions.txt` and `crate-age-git-allow.txt`, and its `cooldown` job compares the
copy with this repository's at a pinned commit on `main` before running it:

```yaml
- name: The crate-age script is method-libs' own
  env:
    METHOD_LIBS: <full commit on method-libs' main>
    GH_TOKEN: ${{ github.token }}
  run: |
    set -euo pipefail
    libs=method-production-suite/method-libs
    # On main: GitHub also serves a fork's commits under this repository's name.
    status="$(gh api "repos/$libs/compare/$METHOD_LIBS...main" --jq .status)"
    case "$status" in ahead | identical) ;; *) echo "::error::$METHOD_LIBS is not on method-libs' main"; exit 1 ;; esac
    curl -fsSL --retry 5 "https://raw.githubusercontent.com/$libs/$METHOD_LIBS/scripts/check-crate-ages.py" | cmp - scripts/check-crate-ages.py
- name: Check crate ages
  run: python3 -I scripts/check-crate-ages.py
```

Always run it with `python3 -I`. Without that, Python looks for modules beside the script
first, so a file such as `scripts/tomllib.py` would run in the standard one's place and could
end the check before it starts, with the comparison still passing.

To take a newer one, copy the file and move that commit in the same pull request. Every job
that can reach a signing key, rehearsals included, runs the check with `--release` over every
lock file it builds, before the key is in reach.
