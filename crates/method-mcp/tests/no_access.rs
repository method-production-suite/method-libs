//! The crate has no file, network or process access, and writes to no stream of its own but
//! stderr (README, "No file, network or process access").

const SOURCES: [(&str, &str); 5] = [
    ("lib.rs", include_str!("../src/lib.rs")),
    ("schema.rs", include_str!("../src/schema.rs")),
    ("server.rs", include_str!("../src/server.rs")),
    ("stdio.rs", include_str!("../src/stdio.rs")),
    ("tool.rs", include_str!("../src/tool.rs")),
];

/// What code reaches files, the network, other programs, the environment or stdout by, and
/// the stderr macros, which panic when stderr is closed (`stdio::log` doesn't).
/// `use std::{` is here so that nothing is imported in a way this list can't see.
const BANNED: [&str; 14] = [
    "std::fs",
    "fs::",
    "std::net",
    "net::",
    "std::process",
    "process::",
    "std::env",
    "env::",
    "std::os",
    "use std::{",
    "stdout(",
    "stdin(",
    "println!(",
    "print!(",
];

/// The banned words in `line`, comments aside.
fn banned(line: &str) -> Vec<&'static str> {
    let code = line.split("//").next().unwrap_or_default();
    BANNED.into_iter().filter(|b| code.contains(b)).collect()
}

#[test]
fn nothing_here_reaches_files_the_network_or_programs() {
    // Every source file is in the list above.
    let listed = SOURCES.len();
    let there = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))
        .unwrap()
        .count();
    assert_eq!(there, listed, "src/ has a file SOURCES doesn't list");
    for (file, source) in SOURCES {
        for (i, line) in source.lines().enumerate() {
            let found = banned(line);
            assert!(found.is_empty(), "{file}:{}: {found:?} in {line}", i + 1);
        }
    }
    // The check itself sees what it should.
    for bad in [
        "use std::fs;",
        "    let f = std::fs::read(p);",
        "println!(\"x\");",
    ] {
        assert!(!banned(bad).is_empty(), "{bad}");
    }
    assert!(!banned("eprintln!(\"x\");").is_empty());
    assert!(banned("log(\"x\"); // std::fs").is_empty());
}
