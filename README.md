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
- `deny.toml` (advisories, licenses, sources) and a 48-hour minimum age for every new
  crate from crates.io (`scripts/check-crate-ages.py`) run in CI.
- MIT OR Apache-2.0. No GPL code: Method Reader's AZW3 writer stays in that app.

## The crate-age check

`scripts/check-crate-ages.py` is the suite's one copy of the 48-hour crate-age check; its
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

## The release scripts

`scripts/release/` signs an app's release in jobs of their own: one job compiles and holds no
key, and the jobs that hold a key compile nothing and run nothing the first one made. Each app
keeps the same files, byte for byte, at `scripts/release/`, with its own `values.json` beside
them.

| File | Runs in | Does |
|---|---|---|
| `sign-mac.sh` | a Mac job with the Apple secrets | signs, notarizes and staples the app; makes the disk image and the update archive |
| `sign-update.sh` | a Linux job with the update key | signs the update archive, writes `latest.json`, `SHA256SUMS` and its signature |
| `install-minisign.sh` | the same Linux job | gets minisign, pinned by SHA-256 |
| `latest.py` | from `sign-update.sh` | writes `latest.json` |
| `expected.py` | from all of them | holds the files to `values.json` |

Files pass between jobs as one tar and its SHA-256, which goes by job output, not inside the
artifact. Compile packs its app on a Mac with
`COPYFILE_DISABLE=1 tar --no-xattrs -cf app.tar -C <folder> "<Name>.app"`, and its installers with
`python3 -I scripts/release/expected.py pack <tar> <folder>`, which prints the SHA-256. Each
script's opening comment has its arguments. The draft job unpacks the finished release with
`expected.py release`.

A job that holds a key or can write to the repository downloads each artifact by ID into a new,
empty folder under RUNNER_TEMP, never into the checkout, RUNNER_TEMP itself or minisign's folder,
and passes the scripts the tar by name. Set `merge-multiple: true`, so that files land in that
folder whatever an artifact is called. Each app's `release_workflow` test holds its workflow to
that.

`values.json` has these keys, and any other is refused. `{version}` is the version in
`cargo_toml`, and a tag being built must be that version's.

| Key | Is |
|---|---|
| `name`, `repo` | the app's name (and its disk image's), and `owner/repository` on GitHub |
| `cargo_toml` | the Cargo.toml with the version, from the repository's root |
| `public_key_file` | the file with the app's update public key, as `PUBKEY: &str = "..."` in Rust or `"pubkey": "..."` in JSON |
| `notes_file` or `notes_text` | the release notes `latest.json` carries |
| `app`, `bundle_id`, `executable` | the bundle's folder name, identifier and main executable |
| `helpers` | other executables in it, in signing order (`Contents/MacOS/...`) |
| `files` | every file in it, except its signature. No links |
| `archs` | what every executable is built for, as `lipo -archs` names them |
| `dmg`, `archive`, `app_zip` | the names of the Mac files; `app_zip` may be left out |
| `other_files` | the Windows and Linux files |
| `platforms` | `latest.json`'s keys for the update archive |

`crates/method-update/tests/release_scripts.rs` tests them. On a Mac that includes a whole
rehearsal with an invented app and a throwaway key: `sign-mac.sh --rehearse` signs ad hoc, with
no keychain and no notarizing, and method-update installs the result.
