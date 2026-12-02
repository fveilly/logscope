//! M10 (ADR-0037): a project mapping file is read only once the user trusts it through the
//! CLI, and only with the content it was trusted with.

use std::path::Path;
use std::process::Command;

struct Out {
    code: i32,
    stdout: String,
}

fn logscope(project: &Path, home: &Path, args: &[&str]) -> Out {
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(args)
        .current_dir(project)
        .env("CLAUDE_PROJECT_DIR", project)
        .env("LOGSCOPE_HOME", home)
        .env("LOGSCOPE_CONFIG", home.join("no-config.toml"))
        .env("LOGSCOPE_PROFILES_DIR", home.join("no-profiles"))
        .env("LOGSCOPE_FORMATS_DIR", home.join("no-formats"))
        .output()
        .expect("run logscope");
    Out {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

/// The format named on the first line of `overview`.
fn format_of(project: &Path, home: &Path) -> String {
    let out = logscope(project, home, &["overview", "service.log"]);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let first = out.stdout.lines().next().unwrap_or_default();
    first
        .split("format ")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn project_mappings_are_read_only_once_trusted() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let home = root.path().join("home");
    let formats = project.join(".logscope").join("formats");
    std::fs::create_dir_all(&formats).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/mapping");
    let mapping = formats.join("acme.toml");
    std::fs::copy(fixtures.join("acme.toml"), &mapping).unwrap();
    std::fs::copy(fixtures.join("acme.log"), project.join("service.log")).unwrap();

    let list = logscope(&project, &home, &["formats"]);
    assert_eq!(list.code, 0);
    assert!(list.stdout.contains("untrusted"), "{}", list.stdout);
    assert_eq!(format_of(&project, &home), "text");

    let trust = logscope(
        &project,
        &home,
        &["formats", "trust", ".logscope/formats/acme.toml"],
    );
    assert_eq!(trust.code, 0, "{}", trust.stdout);
    assert!(trust.stdout.contains("trusted `acme`"), "{}", trust.stdout);
    assert_eq!(format_of(&project, &home), "acme");

    // An edited file is no longer read, and the index built with it is not reused.
    let mut text = std::fs::read_to_string(&mapping).unwrap();
    text.push_str("# edited\n");
    std::fs::write(&mapping, text).unwrap();
    let list = logscope(&project, &home, &["formats", "--json"]);
    let body: serde_json::Value = serde_json::from_str(list.stdout.trim()).unwrap();
    assert_eq!(body["mappings"][0]["status"], "changed", "{body}");
    assert_eq!(format_of(&project, &home), "text");

    // An invalid file cannot be trusted.
    std::fs::write(formats.join("bad.toml"), "schema_version = 1\n").unwrap();
    let bad = logscope(
        &project,
        &home,
        &["formats", "trust", ".logscope/formats/bad.toml"],
    );
    assert_ne!(bad.code, 0);

    let untrust = logscope(
        &project,
        &home,
        &["formats", "untrust", ".logscope/formats/acme.toml"],
    );
    assert!(
        untrust.stdout.contains("no longer trusted"),
        "{}",
        untrust.stdout
    );
}
