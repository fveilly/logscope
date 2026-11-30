//! Les fixtures de commandes doivent être reproductibles octet pour octet sur toutes les
//! plateformes : leurs empreintes SHA-256 sont figées dans `expected-sha256.txt`.
//!
//! Pour régénérer après un changement intentionnel :
//! `FIXTURE_CMD_UPDATE=1 cargo test -p fixture-cmd`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use sha2::{Digest, Sha256};

/// Cas de référence : (nom, arguments, code de sortie attendu).
/// `slow` est exclu (dépend du temps) ; `interleave` n'est comparé que flux par flux.
const CASES: &[(&str, &[&str], i32)] = &[
    ("interleave", &["interleave", "--lines", "1000"], 0),
    ("flood-stdout-1mib", &["flood", "--bytes", "1048576"], 0),
    (
        "flood-stderr-64k",
        &["flood", "--bytes", "65536", "--stream", "stderr"],
        0,
    ),
    (
        "flood-both-1mib",
        &["flood", "--bytes", "1048576", "--stream", "both"],
        0,
    ),
    ("exit-3", &["exit", "--code", "3"], 3),
    ("exit-0", &["exit", "--code", "0", "--lines", "0"], 0),
    ("binary-4k", &["binary"], 0),
    ("stderr-info", &["stderr-info"], 0),
    ("failing-test", &["failing-test"], 101),
];

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn expected_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("expected-sha256.txt")
}

fn run_case(args: &[&str]) -> (i32, Vec<u8>, Vec<u8>) {
    let output = Command::new(env!("CARGO_BIN_EXE_fixture-cmd"))
        .args(args)
        .output()
        .expect("run fixture-cmd");
    let code = output.status.code().expect("exit code");
    (code, output.stdout, output.stderr)
}

#[test]
fn fixtures_are_byte_deterministic_and_match_expected_digests() {
    let mut actual = BTreeMap::new();
    for (name, args, code) in CASES {
        let first = run_case(args);
        let second = run_case(args);
        assert_eq!(first, second, "{name}: two runs differ");
        assert_eq!(first.0, *code, "{name}: exit code");
        actual.insert(
            (*name).to_owned(),
            format!(
                "{} {} {} {}",
                sha256_hex(&first.1),
                first.1.len(),
                sha256_hex(&first.2),
                first.2.len()
            ),
        );
    }

    let rendered: String = actual
        .iter()
        .map(|(name, line)| format!("{name} {line}\n"))
        .collect();
    if std::env::var_os("FIXTURE_CMD_UPDATE").is_some() {
        std::fs::write(expected_path(), &rendered).expect("write expected digests");
        return;
    }
    let expected = std::fs::read_to_string(expected_path())
        .expect("expected-sha256.txt missing; run with FIXTURE_CMD_UPDATE=1");
    assert_eq!(
        expected.replace("\r\n", "\n"),
        rendered,
        "fixture output changed; regenerate intentionally with FIXTURE_CMD_UPDATE=1"
    );
}

#[test]
fn flood_writes_exact_byte_count() {
    for bytes in [0u64, 1, 99, 4096, 100_003] {
        let (code, out, err) = run_case(&["flood", "--bytes", &bytes.to_string()]);
        assert_eq!(code, 0);
        assert_eq!(out.len() as u64, bytes);
        assert!(err.is_empty());
    }
}

#[test]
fn binary_contains_nul_and_invalid_utf8() {
    let (_, out, _) = run_case(&["binary", "--bytes", "256"]);
    assert!(out.contains(&0));
    assert!(std::str::from_utf8(&out).is_err());
}
