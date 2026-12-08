#!/usr/bin/env python3
"""What a release's files must be, and the check that they are. Run with python3 -I.

The expected values are the app's own, in values.json beside this script (README.md has the
list). A file from another job is only data: a tar is hashed and compared with its expected
list in memory, and nothing is written unless all of it matches.

    expected.py version                         the version in this checkout's Cargo.toml
    expected.py value KEY                       one value, {version} filled in
    expected.py public-key                      the app's public key, as minisign -P takes it
    expected.py app --tar T --sha256 H --out D      unpack the compiled app
    expected.py incoming (--tar T --sha256 H)... --out D    unpack what sign-update signs
    expected.py release --tar T --sha256 H --out D  unpack the finished release folder
    expected.py archive FILE [--stapled]        the update archive holds the signed app only
    expected.py notarized                       notarytool's JSON, on stdin, says Accepted
    expected.py sums FOLDER                     write FOLDER/SHA256SUMS
    expected.py pack TAR FOLDER                 pack FOLDER's files, print the tar's SHA-256
"""

import argparse
import base64
import hashlib
import io
import json
import os
import plistlib
import re
import sys
import tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent

TEXT = ["name", "repo", "cargo_toml", "public_key_file", "app", "bundle_id", "executable", "dmg", "archive"]
LISTS = ["helpers", "files", "archs", "platforms", "other_files"]
OPTIONAL = ["app_zip", "notes_file", "notes_text"]
SEAL = "Contents/_CodeSignature/CodeResources"
TICKET = "Contents/CodeResources"
MACHO = {bytes.fromhex(m) for m in ("feedface", "feedfacf", "cefaedfe", "cffaedfe", "cafebabe", "bebafeca", "cafebabf", "bfbafeca")}


class Refused(Exception):
    pass


def no_repeats(pairs):
    keys = [k for k, _ in pairs]
    if len(set(keys)) != len(keys):
        raise Refused("values.json gives a key twice")
    return dict(pairs)


def version(cargo_toml):
    """[workspace.package] version, or [package]'s; a tag being built must be its v<version>."""
    found, section = {}, ""
    for line in (ROOT / cargo_toml).read_text(encoding="utf-8").splitlines():
        if m := re.match(r"\s*\[([^\[\]]+)\]", line):
            section = m[1].strip()
        elif m := re.match(r'\s*version\s*=\s*"([^"]+)"', line):
            found.setdefault(section, m[1])
    v = found.get("workspace.package") or found.get("package") or ""
    if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", v):
        raise Refused(f"{cargo_toml} gives no usable version ({v!r})")
    ref = os.environ.get("GITHUB_REF", "")
    if ref.startswith("refs/tags/") and ref != f"refs/tags/v{v}":
        raise Refused(f"{ref} is not v{v}, the version in {cargo_toml}")
    return v


def load():
    """values.json, every key checked, {version} filled in, and "version" added."""
    raw = json.loads((HERE / "values.json").read_text(encoding="utf-8"), object_pairs_hook=no_repeats)
    unknown, missing = set(raw) - {*TEXT, *LISTS, *OPTIONAL}, {*TEXT, *LISTS} - set(raw)
    if unknown or missing:
        raise Refused(f"values.json: unknown {sorted(unknown)}, missing {sorted(missing)}")
    for k, v in raw.items():
        items = v if k in LISTS and isinstance(v, list) else [v]
        if (k in LISTS) != isinstance(v, list) or not all(isinstance(i, str) and i for i in items):
            raise Refused(f"values.json: {k} must be {'a list of text' if k in LISTS else 'text'}")
        if len(set(items)) != len(items):
            raise Refused(f"values.json: {k} repeats itself")
    if ("notes_file" in raw) == ("notes_text" in raw):
        raise Refused("values.json: give notes_file or notes_text, one of them")
    ver = version(raw["cargo_toml"])
    fill = lambda v: [fill(i) for i in v] if isinstance(v, list) else v.replace("{version}", ver)
    e = {k: fill(v) for k, v in raw.items()}
    e["version"] = ver
    for name in incoming_files(e):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", name):
            raise Refused(f"values.json: {name!r} is not a plain file name")
    if len(set(release_files(e))) != len(release_files(e)):
        raise Refused("values.json: two release files share a name")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 ._-]*\.app", e["app"]):
        raise Refused(f"values.json: {e['app']!r} is not an app's name")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 ._-]*", e["name"]) or not re.fullmatch(r"[\w.-]+/[\w.-]+", e["repo"]):
        raise Refused("values.json: name or repo is malformed")
    for f in e["files"]:
        if not f.startswith("Contents/") or any(p in ("", ".", "..") for p in f.split("/")) or f in (SEAL, TICKET):
            raise Refused(f"values.json: {f!r} can't be one of the app's files")
    if not {"Contents/Info.plist", *executables(e)} <= set(e["files"]):
        raise Refused("values.json: files must list Info.plist, the executable and every helper")
    if not e["archs"] or not e["platforms"]:
        raise Refused("values.json: archs and platforms can't be empty")
    return e


def executables(e):
    """Every Mach-O file in the app, in signing order: helpers first."""
    return [*e["helpers"], f"Contents/MacOS/{e['executable']}"]


def mac_files(e):
    return [e["dmg"], e["archive"], *([e["app_zip"]] if "app_zip" in e else [])]


def incoming_files(e):
    return [*mac_files(e), *e["other_files"]]


def release_files(e):
    return [*incoming_files(e), e["archive"] + ".sig", "latest.json", "SHA256SUMS", "SHA256SUMS.minisig"]


def same(what, got, want):
    got, want = set(got), set(want)
    if got != want:
        raise Refused(f"{what}: not expected {sorted(got - want)}, missing {sorted(want - got)}")


def read_tar(path, sha256=None):
    """{name: bytes} and the folder names in a tar of plain files and folders."""
    data = Path(path).read_bytes()
    if sha256 is not None:
        got = hashlib.sha256(data).hexdigest()
        if not re.fullmatch(r"[0-9a-f]{64}", sha256) or got != sha256:
            raise Refused(f"{Path(path).name} has SHA-256 {got}, not {sha256!r}")
    files, folders = {}, set()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as tar:
        for m in tar:
            name = m.name[2:] if m.name.startswith("./") else m.name
            name = name.rstrip("/")
            if m.isdir():
                if name not in ("", "."):
                    folders.add(name)
                continue
            if m.type not in (tarfile.REGTYPE, tarfile.AREGTYPE):
                raise Refused(f"{Path(path).name}: {name!r} is a link or a special file")
            if name.startswith("/") or any(p in ("", ".", "..") for p in name.split("/")):
                raise Refused(f"{Path(path).name}: {name!r} is not a plain path")
            if name in files:
                raise Refused(f"{Path(path).name}: {name!r} is there twice")
            files[name] = tar.extractfile(m).read()
    parents = {"/".join(p[:i]) for p in (f.split("/") for f in files) for i in range(1, len(p))}
    if folders - parents:
        raise Refused(f"{Path(path).name}: empty folders {sorted(folders - parents)}")
    return files


def write(folder, files, executable=()):
    folder = Path(folder)
    if folder.exists() and any(folder.iterdir()):
        raise Refused(f"{folder} is not empty")
    for name, data in files.items():
        p = folder / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data)
        p.chmod(0o755 if name in executable else 0o644)


def check_app(e, tar, sha256):
    files = read_tar(tar, sha256)
    # The ad-hoc signature from the compile job is left behind: sign-mac makes a new one.
    files.pop(f"{e['app']}/{SEAL}", None)
    same("the app", files, [f"{e['app']}/{f}" for f in e["files"]])
    code = [f"{e['app']}/{f}" for f in executables(e)]
    same("the app's executables", [n for n, d in files.items() if d[:4] in MACHO], code)
    info = plistlib.loads(files[f"{e['app']}/Contents/Info.plist"])
    for key, want in (("CFBundleIdentifier", e["bundle_id"]), ("CFBundleShortVersionString", e["version"]), ("CFBundleExecutable", e["executable"])):
        if info.get(key) != want:
            raise Refused(f"Info.plist: {key} is {info.get(key)!r}, not {want!r}")
    return files, code


def public_key(e):
    """The app's public key, in public_key_file as `PUBKEY: &str = "..."` or `"pubkey": "..."`."""
    text = (ROOT / e["public_key_file"]).read_text(encoding="utf-8")
    found = set(re.findall(r'(?:\bPUBKEY\s*:\s*&str\s*=|"pubkey"\s*:)\s*"([A-Za-z0-9+/=]+)"', text))
    if len(found) != 1:
        raise Refused(f"{e['public_key_file']} holds {len(found)} public keys, not one")
    line = base64.b64decode(found.pop(), validate=True).decode().splitlines()[1].strip()
    if not re.fullmatch(r"RW[A-Za-z0-9+/]{54}", line):
        raise Refused(f"{e['public_key_file']}: not a minisign public key")
    return line


def pack(out, folder):
    """A tar of the folder's files, names in order, nothing of this machine in it."""
    with tarfile.open(out, "w", format=tarfile.USTAR_FORMAT) as tar:
        for p in sorted(Path(folder).iterdir()):
            if p.is_symlink() or not p.is_file():
                raise Refused(f"{p.name} is not a plain file")
            t = tarfile.TarInfo(p.name)
            t.size, t.mode = p.stat().st_size, 0o644
            with p.open("rb") as f:
                tar.addfile(t, f)
    return hashlib.sha256(Path(out).read_bytes()).hexdigest()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="do", required=True)
    for do in ("version", "public-key", "notarized"):
        sub.add_parser(do)
    sub.add_parser("value").add_argument("key")
    for do in ("app", "incoming", "release"):
        p = sub.add_parser(do)
        p.add_argument("--tar", action="append", required=True)
        p.add_argument("--sha256", action="append", required=True)
        p.add_argument("--out", required=True)
    p = sub.add_parser("archive")
    p.add_argument("file")
    p.add_argument("--stapled", action="store_true")
    sub.add_parser("sums").add_argument("folder")
    p = sub.add_parser("pack")
    p.add_argument("tar")
    p.add_argument("folder")
    a = ap.parse_args()
    e = load()
    if a.do == "version":
        print(e["version"])
    elif a.do == "public-key":
        print(public_key(e))
    elif a.do == "value":
        v = executables(e) if a.key == "executables" else e.get(a.key, "") if a.key in OPTIONAL else e[a.key]
        print("\n".join(v) if isinstance(v, list) else v)
    elif a.do in ("app", "incoming", "release"):
        if len(a.tar) != len(a.sha256) or (a.do != "incoming" and len(a.tar) != 1):
            raise Refused("give every --tar its --sha256")
        if a.do == "app":
            files, code = check_app(e, a.tar[0], a.sha256[0])
            write(a.out, files, code)
            return
        files = {}
        for tar, sha256 in zip(a.tar, a.sha256):
            for name, data in read_tar(tar, sha256).items():
                if name in files:
                    raise Refused(f"{name} came twice")
                files[name] = data
        same("the release files", files, incoming_files(e) if a.do == "incoming" else release_files(e))
        write(a.out, files)
    elif a.do == "archive":
        want = [*e["files"], SEAL, *([TICKET] if a.stapled else [])]
        same("the update archive", read_tar(a.file), [f"{e['app']}/{f}" for f in want])
    elif a.do == "notarized":
        answer = json.load(sys.stdin)
        status, ident = answer.get("status"), str(answer.get("id"))
        if status != "Accepted":
            if not re.fullmatch(r"[0-9A-Fa-f-]{36}", ident):
                ident = "unknown"
            raise Refused(f"Apple's notary says {status}, not Accepted (submission {ident})")
    elif a.do == "sums":
        folder = Path(a.folder)
        names = sorted(p.name for p in folder.iterdir())
        same("the files to list", names, [f for f in release_files(e) if not f.startswith("SHA256SUMS")])
        lines = [f"{hashlib.sha256((folder / n).read_bytes()).hexdigest()}  {n}\n" for n in names]
        (folder / "SHA256SUMS").write_text("".join(lines))
    elif a.do == "pack":
        print(pack(a.tar, a.folder))


if __name__ == "__main__":
    try:
        main()
    except Exception as err:  # a malformed tar or plist can raise almost anything: all refusals
        print(f"::error::expected.py: {err if isinstance(err, Refused) else repr(err)}", file=sys.stderr)
        sys.exit(1)
