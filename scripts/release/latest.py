#!/usr/bin/env python3
"""Write latest.json, the update manifest installed apps read. Run with python3 -I.

    latest.py --sig FILE.sig --out latest.json

FILE.sig is the update archive's signature, as sign-update.sh makes it. The archive's address
is always this version's release of the app's own repository (values.json), so the manifest
can't point anywhere else. Every platform in values.json gets the same archive. The notes are
notes_file's content, which must exist, or notes_text. It checks the signature's shape and the
version its trusted comment names; sign-update.sh has already checked the signature itself.
"""

import argparse
import base64
import datetime
import importlib.util
import json
import sys
from pathlib import Path

# python3 -I doesn't look for modules beside the script, so this one is named in full.
spec = importlib.util.spec_from_file_location("expected", Path(__file__).resolve().with_name("expected.py"))
expected = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(expected)
Refused = expected.Refused


def signature(path, e):
    text = Path(path).read_text(encoding="ascii")
    box = base64.b64decode(text, validate=True).decode("utf-8").splitlines()
    if len(box) != 4 or not box[0].startswith("untrusted comment: ") or not box[2].startswith("trusted comment: "):
        raise Refused(f"{path} is not a minisign signature")
    fields = box[2][len("trusted comment: "):].split("\t")
    if f"version:{e['version']}" not in fields or f"file:{e['archive']}" not in fields:
        raise Refused(f"{path} is signed for {box[2]!r}, not {e['archive']} {e['version']}")
    return text


def manifest(e, sig, now):
    if "notes_file" in e:
        notes = (expected.ROOT / e["notes_file"]).read_text(encoding="utf-8")
    else:
        notes = e["notes_text"]
    if not notes.strip():
        raise Refused("the release notes are empty")
    url = f"https://github.com/{e['repo']}/releases/download/v{e['version']}/{e['archive']}"
    return {
        "version": e["version"],
        "notes": notes,
        "pub_date": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": {p: {"signature": sig, "url": url} for p in e["platforms"]},
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sig", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    e = expected.load()
    m = manifest(e, signature(a.sig, e), datetime.datetime.now(datetime.timezone.utc))
    Path(a.out).write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    try:
        main()
    except (Refused, OSError, ValueError) as err:
        print(f"::error::latest.py: {err}", file=sys.stderr)
        sys.exit(1)
