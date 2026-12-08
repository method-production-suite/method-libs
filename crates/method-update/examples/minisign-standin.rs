//! The two minisign commands scripts/release/sign-update.sh runs, for
//! tests/release_scripts.rs on a machine without minisign. Never used in a
//! release: there, and in CI, the script gets the real, pinned one.

use std::collections::HashMap;
use std::fs::File;

use minisign::{PublicKey, SecretKeyBox, SignatureBox};

fn main() {
    let mut given: HashMap<String, String> = HashMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let value = match a.as_str() {
            "-S" | "-V" | "-Q" => String::new(),
            _ => args.next().expect("a value"),
        };
        given.insert(a, value);
    }
    let file = File::open(&given["-m"]).expect("the file");
    if given.contains_key("-S") {
        let mut password = String::new();
        std::io::stdin().read_line(&mut password).unwrap();
        let key = std::fs::read_to_string(&given["-s"]).expect("the key");
        let key = SecretKeyBox::from_string(&key)
            .and_then(|b| b.into_secret_key(Some(password.trim_end_matches('\n').into())))
            .expect("the key opens");
        let signature = minisign::sign(None, &key, file, Some(&given["-t"]), Some(&given["-c"]));
        std::fs::write(&given["-x"], signature.unwrap().to_string()).unwrap();
    } else {
        let key = PublicKey::from_base64(&given["-P"]).expect("the public key");
        let signature = SignatureBox::from_file(&given["-x"]).expect("the signature");
        minisign::verify(&key, &signature, file, true, false, false).expect("it verifies");
        println!("{}", signature.trusted_comment().unwrap());
    }
}
