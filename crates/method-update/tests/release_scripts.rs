//! scripts/release, run as an app's release would run them, in a throwaway
//! copy of an app's repository, with an invented app and a throwaway key.
//! No keychain, certificate or network. What they make must be what this
//! crate accepts; what they must refuse leaves nothing behind.
//!
//! `METHOD_MINISIGN` names the minisign to sign with (CI sets it to the
//! pinned one, scripts/release/install-minisign.sh); without it, the
//! stand-in in examples/ does. The whole chain, Apple's tools included,
//! runs on a Mac.
#![cfg(unix)]

#[allow(unused)]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use common::{CURRENT, EXE, b64, info_plist};
use method_update::manifest::Release;
use method_update::verify::verify_signature;

const VERSION: &str = "1.3.0";
const PASSWORD: &str = "a throwaway password";
const ARCHIVE: &str = "Method-Example_1.3.0_universal.app.tar.gz";
const DMG: &str = "Method-Example-macOS.dmg";
const DEB: &str = "Method-Example-linux-amd64.deb";
const APPLE: [&str; 6] = [
    "DEVELOPER_ID_CERT_P12_BASE64",
    "CERT_PASSWORD",
    "KEYCHAIN_PASSWORD",
    "AC_API_KEY_ID",
    "AC_API_ISSUER_ID",
    "AC_API_KEY_P8_BASE64",
];
const UPDATE: [&str; 2] = [
    "TAURI_SIGNING_PRIVATE_KEY",
    "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
];

/// A throwaway update key as the secrets hold a real one: (base64 of the
/// secret key file, base64 of the public key file).
fn new_key() -> (String, String) {
    let pair = minisign::KeyPair::generate_encrypted_keypair(Some(PASSWORD.into())).unwrap();
    (
        b64(&pair.sk.to_box(None).unwrap().to_string()),
        b64(&pair.pk.to_box().unwrap().to_string()),
    )
}

fn key() -> &'static (String, String) {
    static KEY: OnceLock<(String, String)> = OnceLock::new();
    KEY.get_or_init(new_key)
}

fn minisign_path() -> PathBuf {
    if let Some(real) = std::env::var_os("METHOD_MINISIGN") {
        return real.into();
    }
    // target/debug/deps/this-test, target/debug/examples/minisign-standin.
    let exe = std::env::current_exe().unwrap();
    let path = exe
        .ancestors()
        .nth(2)
        .unwrap()
        .join("examples/minisign-standin");
    assert!(
        path.exists(),
        "run the whole `cargo test`: it builds {path:?}"
    );
    path
}

type Files = Vec<(String, Vec<u8>)>;

/// A universal Mach-O's first bytes: enough for every check but lipo's.
fn fake_code() -> Vec<u8> {
    let mut v = vec![0xca, 0xfe, 0xba, 0xbe];
    v.extend([0; 60]);
    v
}

/// The compiled app's files, as they're named in its tar.
fn app(code: &[u8]) -> Files {
    [
        ("Info.plist", info_plist(EXE, VERSION).into_bytes()),
        ("MacOS/method-example", code.to_vec()),
        ("MacOS/example-helper", code.to_vec()),
        ("Resources/LICENSE", b"An invented licence.\n".to_vec()),
        ("_CodeSignature/CodeResources", b"ad-hoc".to_vec()),
    ]
    .into_iter()
    .map(|(n, d)| (format!("{CURRENT}/Contents/{n}"), d))
    .collect()
}

fn header(name: &str, size: usize) -> tar::Header {
    let mut h = tar::Header::new_ustar();
    h.as_ustar_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
    h.set_mode(0o755);
    h.set_size(size as u64);
    h
}

fn tar_bytes(files: &Files) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, data) in files {
        let mut h = header(name, data.len());
        h.set_cksum();
        b.append(&h, &data[..]).unwrap();
    }
    b.into_inner().unwrap()
}

fn sha256(file: &Path) -> String {
    let out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()[..64].to_string()
}

/// An app's repository: its copy of the scripts, its values, its notes.
struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/release");
        std::fs::create_dir_all(repo.path("scripts/release")).unwrap();
        for script in ["expected.py", "latest.py", "sign-mac.sh", "sign-update.sh"] {
            std::fs::copy(from.join(script), repo.path("scripts/release").join(script)).unwrap();
        }
        std::fs::create_dir_all(repo.path("docs/releases")).unwrap();
        repo.write("docs/releases/1.3.0.md", b"Invented notes.\n");
        repo.write(
            "Cargo.toml",
            b"[workspace.package]\nversion = \"1.3.0\"\n[workspace.dependencies]\n",
        );
        repo.write(
            "updates.rs",
            format!("const PUBKEY: &str = \"{}\";\n", key().1).as_bytes(),
        );
        repo.write(
            "scripts/release/values.json",
            values().to_string().as_bytes(),
        );
        repo
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.path(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn run(&self, script: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new("/bin/bash");
        c.arg(self.path("scripts/release").join(script)).args(args);
        for name in
            APPLE
                .iter()
                .chain(&UPDATE)
                .chain(&["GITHUB_REF", "GITHUB_OUTPUT", "GITHUB_ACTIONS"])
        {
            c.env_remove(name);
        }
        // A folder of this repository's own, so nothing outlives the test.
        c.envs(env.iter().copied()).env("TMPDIR", self.0.path());
        c.output().unwrap()
    }

    fn out(&self) -> PathBuf {
        self.path("out")
    }

    /// sign-mac.sh --rehearse on `tar`, whose SHA-256 is said to be `sha`.
    fn sign_mac_as(&self, tar: &Path, sha: &str) -> Output {
        let out = self.out();
        let args = [
            "--rehearse",
            "--tar",
            tar.to_str().unwrap(),
            "--sha256",
            sha,
            "--out",
            out.to_str().unwrap(),
        ];
        self.run("sign-mac.sh", &args, &[])
    }

    fn sign_mac(&self, tar: &[u8]) -> Output {
        let tar = self.write("app.tar", tar);
        self.sign_mac_as(&tar, &sha256(&tar))
    }

    /// sign-update.sh on these tars, each with its own SHA-256.
    fn sign_update(&self, tars: &[&Path], env: &[(&str, &str)]) -> Output {
        let pairs: Vec<_> = tars.iter().map(|t| (*t, sha256(t))).collect();
        self.sign_update_as(&pairs, env)
    }

    fn sign_update_as(&self, tars: &[(&Path, String)], env: &[(&str, &str)]) -> Output {
        let (minisign, out) = (minisign_path(), self.out());
        let mut args = vec![
            "--minisign",
            minisign.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ];
        for (tar, sha) in tars {
            args.extend(["--tar", tar.to_str().unwrap(), "--sha256", sha]);
        }
        self.run("sign-update.sh", &args, env)
    }

    /// The finished release, unpacked as the draft job unpacks it.
    fn unpack(&self, out: &Output) -> PathBuf {
        ok(out);
        let said = String::from_utf8_lossy(&out.stdout);
        let sum = said.trim_end().strip_suffix("  release.tar").unwrap();
        let tar = self.out().join("release.tar");
        assert_eq!(sum.lines().last().unwrap(), sha256(&tar));
        let dir = self.path("release");
        std::fs::create_dir(&dir).unwrap();
        tar::Archive::new(std::fs::File::open(tar).unwrap())
            .unpack(&dir)
            .unwrap();
        dir
    }

    fn other_tar(&self) -> PathBuf {
        self.write(
            "linux.tar",
            &tar_bytes(&vec![(DEB.into(), b"deb".to_vec())]),
        )
    }

    fn fake_mac_tar(&self) -> PathBuf {
        let files = vec![
            (ARCHIVE.into(), b"an archive".to_vec()),
            (DMG.into(), b"an image".to_vec()),
        ];
        self.write("mac.tar", &tar_bytes(&files))
    }
}

fn values() -> serde_json::Value {
    serde_json::json!({
        "name": "Method Example",
        "repo": "example/method-example",
        "cargo_toml": "Cargo.toml",
        "public_key_file": "updates.rs",
        "notes_file": "docs/releases/{version}.md",
        "app": CURRENT,
        "bundle_id": "org.example.method-example",
        "executable": EXE,
        "helpers": ["Contents/MacOS/example-helper"],
        "files": [
            "Contents/Info.plist",
            "Contents/MacOS/method-example",
            "Contents/MacOS/example-helper",
            "Contents/Resources/LICENSE"
        ],
        "archs": ["arm64", "x86_64"],
        "platforms": ["darwin-aarch64", "darwin-x86_64"],
        "dmg": DMG,
        "archive": "Method-Example_{version}_universal.app.tar.gz",
        "other_files": [DEB]
    })
}

fn secrets() -> [(&'static str, &'static str); 2] {
    [(UPDATE[0], &key().0), (UPDATE[1], PASSWORD)]
}

fn ok(out: &Output) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    // No secret in what the script says.
    let said = format!("{err}{}", String::from_utf8_lossy(&out.stdout));
    assert!(!said.contains(PASSWORD) && !said.contains(&key().0));
}

/// Stopped, for the reason it should be, with nothing handed on.
fn refused(repo: &Repo, out: &Output, why: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "not refused ({why})");
    assert!(err.contains(why), "refused, but not for {why:?}: {err}");
    for made in ["mac.tar", "release.tar"] {
        assert!(!repo.out().join(made).exists(), "{made} left after {why:?}");
    }
}

#[test]
fn a_wrong_sha256_stops_both_scripts() {
    let repo = Repo::new();
    let tar = repo.write("app.tar", &tar_bytes(&app(&fake_code())));
    let wrong = "0".repeat(64);
    refused(&repo, &repo.sign_mac_as(&tar, &wrong), "has SHA-256");
    refused(&repo, &repo.sign_mac_as(&tar, ""), "all needed");

    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    let tars = [(&*mac, sha256(&mac)), (&*other, wrong)];
    refused(
        &repo,
        &repo.sign_update_as(&tars, &secrets()),
        "has SHA-256",
    );
}

#[test]
fn an_app_that_is_not_the_expected_one_is_refused() {
    let repo = Repo::new();
    let at = |name: &str| format!("{CURRENT}/Contents/{name}");
    let code = fake_code();

    let mut extra = app(&code);
    extra.push((at("Resources/._LICENSE"), b"x".to_vec()));
    refused(&repo, &repo.sign_mac(&tar_bytes(&extra)), "not expected");

    let mut missing = app(&code);
    missing.remove(3);
    refused(&repo, &repo.sign_mac(&tar_bytes(&missing)), "LICENSE");

    let mut twice = app(&code);
    twice.push(twice[1].clone());
    refused(&repo, &repo.sign_mac(&tar_bytes(&twice)), "there twice");

    let mut outside = app(&code);
    outside.push((format!("{CURRENT}/../outside"), b"x".to_vec()));
    refused(
        &repo,
        &repo.sign_mac(&tar_bytes(&outside)),
        "not a plain path",
    );

    let mut hidden = app(&code);
    hidden[3].1 = code.clone();
    refused(&repo, &repo.sign_mac(&tar_bytes(&hidden)), "executables");

    for kind in [tar::EntryType::Symlink, tar::EntryType::Link] {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = header(&at("Resources/LICENSE"), 0);
        h.set_entry_type(kind);
        h.set_link_name("/etc/hosts").unwrap();
        h.set_cksum();
        b.append(&h, std::io::empty()).unwrap();
        refused(
            &repo,
            &repo.sign_mac(&b.into_inner().unwrap()),
            "link or a special",
        );
    }

    for (plist, why) in [
        (info_plist(EXE, "1.2.9"), "CFBundleShortVersionString"),
        (info_plist("other", VERSION), "CFBundleIdentifier"),
    ] {
        let mut other = app(&code);
        other[0].1 = plist.into_bytes();
        refused(&repo, &repo.sign_mac(&tar_bytes(&other)), why);
    }
}

#[test]
fn release_files_that_are_not_the_expected_ones_are_refused() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    refused(&repo, &repo.sign_update(&[&mac], &secrets()), DEB);
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other, &other], &secrets()),
        "came twice",
    );
    let extra = repo.write(
        "extra.tar",
        &tar_bytes(&vec![("latest.json".into(), b"{}".to_vec())]),
    );
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other, &extra], &secrets()),
        "not expected",
    );
}

#[test]
fn a_missing_secret_stops_both_scripts() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    for left_out in UPDATE {
        let env: Vec<_> = secrets()
            .into_iter()
            .filter(|(n, _)| *n != left_out)
            .collect();
        let why = format!("{left_out} is not set");
        refused(&repo, &repo.sign_update(&[&mac, &other], &env), &why);
        let mut empty = env.clone();
        empty.push((left_out, ""));
        refused(&repo, &repo.sign_update(&[&mac, &other], &empty), &why);
    }

    // A wrong SHA-256 as well, so that not even a broken check gets to a
    // keychain.
    let args = [
        "--tar",
        "/dev/null",
        "--sha256",
        "0",
        "--out",
        "/nonexistent",
    ];
    for left_out in APPLE {
        let mut env: Vec<_> = APPLE
            .iter()
            .filter(|n| **n != left_out)
            .map(|n| (*n, "x"))
            .collect();
        env.push(("GITHUB_ACTIONS", "true"));
        let out = repo.run("sign-mac.sh", &args, &env);
        refused(&repo, &out, &format!("{left_out} is not set"));
    }
    // All six, but not on a GitHub runner.
    let all = APPLE.map(|n| (n, "x"));
    refused(
        &repo,
        &repo.run("sign-mac.sh", &args, &all),
        "GitHub runner only",
    );
}

#[test]
fn a_rehearsal_never_runs_with_a_secret_or_on_a_tag() {
    let repo = Repo::new();
    let args = [
        "--rehearse",
        "--tar",
        "/dev/null",
        "--sha256",
        "0",
        "--out",
        "/nonexistent",
    ];
    let out = repo.run("sign-mac.sh", &args, &[("CERT_PASSWORD", "x")]);
    refused(&repo, &out, "must not have CERT_PASSWORD");
    let out = repo.run("sign-mac.sh", &args, &[("GITHUB_REF", "refs/tags/v1.3.0")]);
    refused(&repo, &out, "never rehearsed");
}

#[test]
fn a_tag_that_is_not_the_version_is_refused() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    let mut env = secrets().to_vec();
    env.push(("GITHUB_REF", "refs/tags/v1.3.1"));
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other], &env),
        "is not v1.3.0",
    );
}

#[test]
fn a_key_the_app_does_not_trust_is_refused() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    let wrong_password = [(UPDATE[0], &*key().0), (UPDATE[1], "not it")];
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other], &wrong_password),
        "could not sign",
    );
    let another = new_key().0;
    let wrong_key = [(UPDATE[0], &*another), (UPDATE[1], PASSWORD)];
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other], &wrong_key),
        "not the one the app checks",
    );
}

#[test]
fn a_file_apple_rejects_is_refused_by_its_submission_id() {
    use std::io::Write;
    let repo = Repo::new();
    let id = "01234567-89ab-cdef-0123-456789abcdef";
    let answered = |answer: &str| {
        let mut child = Command::new("/usr/bin/python3")
            .arg("-I")
            .arg(repo.path("scripts/release/expected.py"))
            .arg("notarized")
            .env_remove("GITHUB_REF")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Ends its input too.
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(answer.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    let says = |status: &str| format!(r#"{{"id":"{id}","status":"{status}","message":"hidden"}}"#);
    ok(&answered(&says("Accepted")));
    for status in ["Invalid", "Rejected", "In Progress"] {
        let out = answered(&says(status));
        refused(
            &repo,
            &out,
            &format!("says {status}, not Accepted (submission {id})"),
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("hidden"));
    }
    let odd = answered(r#"{"id":"x y","status":"Invalid"}"#);
    refused(&repo, &odd, "(submission unknown)");
    for nothing in ["", "{}", "[]"] {
        assert!(!answered(nothing).status.success());
    }
}

#[test]
fn values_and_notes_must_be_complete() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    for (key, value, why) in [
        ("surprise", serde_json::json!("x"), "unknown"),
        ("archs", serde_json::json!([]), "can't be empty"),
        ("dmg", serde_json::json!("../x.dmg"), "plain file name"),
        (
            "files",
            serde_json::json!(["Contents/Info.plist"]),
            "must list",
        ),
    ] {
        let mut v = values();
        v[key] = value;
        repo.write("scripts/release/values.json", v.to_string().as_bytes());
        refused(&repo, &repo.sign_update(&[&mac, &other], &secrets()), why);
    }
    repo.write(
        "scripts/release/values.json",
        values().to_string().as_bytes(),
    );
    std::fs::remove_file(repo.path("docs/releases/1.3.0.md")).unwrap();
    refused(
        &repo,
        &repo.sign_update(&[&mac, &other], &secrets()),
        "latest.py",
    );
}

/// The finished folder: this crate's checks accept it, and so does the
/// checksum list.
fn check_release(dir: &Path) -> Release {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let sig = format!("{ARCHIVE}.sig");
    let mut want = [
        DMG,
        ARCHIVE,
        &sig,
        DEB,
        "latest.json",
        "SHA256SUMS",
        "SHA256SUMS.minisig",
    ];
    want.sort_unstable();
    assert_eq!(names, want);

    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let release = Release::parse(&read("latest.json")).unwrap();
    assert_eq!(release.version.to_string(), VERSION);
    assert_eq!(release.notes.as_deref(), Some("Invented notes.\n"));
    for platform in ["darwin-aarch64", "darwin-x86_64"] {
        let p = release.platform(platform).unwrap();
        let base = "https://github.com/example/method-example/releases/download/v1.3.0";
        assert_eq!(p.url, format!("{base}/{ARCHIVE}"));
        assert_eq!(p.signature, read(&sig));
        let bytes = std::fs::read(dir.join(ARCHIVE)).unwrap();
        // As an installed app checks it: the version must be signed too.
        let said = verify_signature(&bytes, &p.signature, &key().1, VERSION, true).unwrap();
        assert!(
            said.ends_with(&format!("\tfile:{ARCHIVE}\tversion:{VERSION}")),
            "{said}"
        );
        assert!(verify_signature(b"other", &p.signature, &key().1, VERSION, true).is_err());
    }

    let sums = read("SHA256SUMS");
    let listed: Vec<_> = sums.lines().map(|l| l.split_once("  ").unwrap()).collect();
    assert_eq!(listed.len(), want.len() - 2);
    for (sum, name) in listed {
        assert_eq!(sum, sha256(&dir.join(name)), "{name}");
    }
    // As the launcher checks it: prehashed signatures only.
    let key = method_update::verify::decode_public_key(&key().1).unwrap();
    let signature = minisign_verify::Signature::decode(&read("SHA256SUMS.minisig")).unwrap();
    key.verify(sums.as_bytes(), &signature, false).unwrap();
    release
}

#[test]
fn the_signed_release_is_one_installed_apps_accept() {
    let repo = Repo::new();
    let (mac, other) = (repo.fake_mac_tar(), repo.other_tar());
    let output = repo.path("github-output");
    let mut env = secrets().to_vec();
    env.push(("GITHUB_OUTPUT", output.to_str().unwrap()));
    let out = repo.sign_update(&[&mac, &other], &env);
    check_release(&repo.unpack(&out));
    let sum = sha256(&repo.out().join("release.tar"));
    assert_eq!(
        std::fs::read_to_string(output).unwrap(),
        format!("sha256={sum}\n")
    );
}

#[cfg(target_os = "macos")]
mod on_a_mac {
    use super::*;
    use common::{Answer, Server, names};
    use method_update::install::{InstallError, install_app};
    use method_update::target::Installer;
    use method_update::{AppConfig, Baked, check, download};
    use semver::Version;

    fn tool(program: &str, args: &[&str]) -> String {
        let out = Command::new(program).args(args).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{program} {args:?}: {said}");
        said
    }

    /// A program that does nothing, compiled for these chips.
    fn compiled(archs: &[&str]) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let (c, exe) = (dir.path().join("x.c"), dir.path().join("x"));
        std::fs::write(&c, "int main(void) { return 0; }\n").unwrap();
        let mut args: Vec<&str> = archs.iter().flat_map(|a| ["-arch", *a]).collect();
        args.extend([c.to_str().unwrap(), "-o", exe.to_str().unwrap()]);
        tool("/usr/bin/cc", &args);
        std::fs::read(exe).unwrap()
    }

    fn codesign_ok(app: &Path) {
        tool(
            "/usr/bin/codesign",
            &["--verify", "--deep", "--strict", app.to_str().unwrap()],
        );
    }

    #[test]
    fn an_app_for_the_wrong_chips_is_refused() {
        let repo = Repo::new();
        let tar = tar_bytes(&app(&compiled(&["arm64"])));
        refused(&repo, &repo.sign_mac(&tar), "is built for 'arm64'");
    }

    /// The design's rehearsal: compile, sign-mac, sign-update, then an
    /// installed app finds, downloads, verifies and installs the result.
    #[test]
    fn a_whole_release_rehearsed_updates_an_installed_app() {
        let repo = Repo::new();
        let mut v = values();
        v["app_zip"] = "Method-Example-macOS.app.zip".into();
        v["other_files"] = serde_json::json!([]);
        // Once with the app's zip too, then as the checks below expect.
        repo.write("scripts/release/values.json", v.to_string().as_bytes());
        let compiled_tar = tar_bytes(&app(&compiled(&["arm64", "x86_64"])));
        ok(&repo.sign_mac(&compiled_tar));
        let listed = tool(
            "/usr/bin/tar",
            &["-tf", repo.out().join("mac.tar").to_str().unwrap()],
        );
        assert!(listed.contains("Method-Example-macOS.app.zip"), "{listed}");
        std::fs::remove_dir_all(repo.out()).unwrap();
        repo.write(
            "scripts/release/values.json",
            values().to_string().as_bytes(),
        );

        ok(&repo.sign_mac(&compiled_tar));
        let mac = repo.write(
            "mac.tar",
            &std::fs::read(repo.out().join("mac.tar")).unwrap(),
        );
        std::fs::remove_dir_all(repo.out()).unwrap();
        let out = repo.sign_update(&[&mac, &repo.other_tar()], &secrets());
        let dir = repo.unpack(&out);
        let release = check_release(&dir);

        // The disk image holds the same signed app and the link.
        let mount = repo.path("mount");
        std::fs::create_dir(&mount).unwrap();
        let (dmg, at) = (dir.join(DMG), mount.to_str().unwrap());
        tool(
            "/usr/bin/codesign",
            &["--verify", "--strict", dmg.to_str().unwrap()],
        );
        tool(
            "/usr/bin/hdiutil",
            &[
                "attach",
                "-quiet",
                "-nobrowse",
                "-readonly",
                "-mountpoint",
                at,
                dmg.to_str().unwrap(),
            ],
        );
        let inside = std::panic::catch_unwind(|| {
            codesign_ok(&mount.join(CURRENT));
            assert_eq!(
                std::fs::read_link(mount.join("Applications")).unwrap(),
                Path::new("/Applications")
            );
        });
        tool("/usr/bin/hdiutil", &["detach", "-quiet", at]);
        inside.unwrap();

        // The release as GitHub would serve it, on this machine.
        let server = Server::start();
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("latest.json")).unwrap()).unwrap();
        for p in json["platforms"].as_object_mut().unwrap().values_mut() {
            p["url"] = server.url("/archive").into();
        }
        server.route("/latest.json", Answer::json(&json.to_string()));
        server.route(
            "/archive",
            Answer::bytes(std::fs::read(dir.join(ARCHIVE)).unwrap()),
        );
        let endpoint: &'static str = server.url("/latest.json").leak();
        let baked = Baked::resolve(true, "", "", Some(endpoint), Some(&key().1), Some("1"));
        let app = AppConfig::new(
            "Method Example",
            CURRENT,
            "method-example-update/1.1.0",
            baked,
        );
        let config = app.transport(Some(Installer::App));

        // An older copy, installed, updates itself.
        let apps = tempfile::tempdir().unwrap();
        let installed = apps.path().join(CURRENT);
        common::make_bundle(&installed, EXE, "1.1.0");
        let update = check(&config, &Version::new(1, 1, 0)).unwrap().unwrap();
        assert_eq!(update.version, release.version.to_string());
        let bytes = download(&config, &update, |_, _| {}, || {}).unwrap();
        let no_admin = |_: &Path, _: &Path| -> Result<(), InstallError> { panic!("no admin") };
        install_app(&bytes, &installed, &names(), &no_admin).unwrap();

        // What is installed now is the signed app, whole.
        codesign_ok(&installed);
        let shown = tool("/usr/bin/codesign", &["-dv", installed.to_str().unwrap()]);
        assert!(
            shown.contains("Identifier=org.example.method-example"),
            "{shown}"
        );
        assert!(shown.contains("adhoc,runtime"), "{shown}");
        let plist = std::fs::read_to_string(installed.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains(VERSION));
        for exe in [EXE, "example-helper"] {
            let path = installed.join("Contents/MacOS").join(exe);
            tool(path.to_str().unwrap(), &[]);
        }
    }
}
