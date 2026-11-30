//! M3 acceptance for the CLI: cache reuse across invocations, redaction leak tests on every
//! command and output mode, strict byte cap with continuation, and exit codes.

use std::io::Write;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const SECRETS: &[&str] = &[
    "SECRETTOKEN123",
    "SECRETBEARER456",
    "SECRETCOOKIE789",
    "SECRETPASS000",
    "SECRETAPIKEY111",
    "SECRETAT222",
    "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
];

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(home: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(args)
        .env("LOGSCOPE_HOME", home)
        // Built-in profiles only, whatever the machine's user profiles.
        .env("LOGSCOPE_PROFILES_DIR", home.join("no-user-profiles"))
        .output()
        .expect("run logscope");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn json(run: &Run) -> Value {
    serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", run.stdout))
}

fn write(dir: &Path, name: &str, content: &str) -> String {
    let path = dir.join(name);
    std::fs::File::create(&path)
        .unwrap()
        .write_all(content.as_bytes())
        .unwrap();
    path.to_string_lossy().into_owned()
}

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

#[test]
fn second_invocation_reuses_the_index() {
    let home = tempfile::tempdir().unwrap();
    let file = fixture("logcat/threadtime.log");
    let first = json(&run(home.path(), &["overview", &file, "--json"]));
    assert_eq!(first["index"]["cache"]["status"], "miss");
    assert_eq!(first["index"]["stored"], true);
    assert!(first["index"]["build_ms"].is_u64());
    let second = json(&run(home.path(), &["search", &file, "-t", "key", "--json"]));
    assert_eq!(second["index"]["cache"]["status"], "hit");
    assert!(second["index"]["build_ms"].is_null(), "no re-indexing");
    assert_eq!(second["stats"]["matched"], 1);

    let fresh = tempfile::tempdir().unwrap();
    let no_cache = json(&run(
        fresh.path(),
        &["overview", &file, "--json", "--no-cache"],
    ));
    assert!(no_cache["index"]["cache"].is_null());
    assert!(
        !fresh.path().join("index").exists(),
        "--no-cache writes nothing"
    );
}

#[test]
fn no_secret_leaks_from_any_command_or_mode() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let logcat = write(
        dir.path(),
        "secrets.log",
        "11-20 10:00:00.000     1     1 I Http    : GET https://api.example.net/v1?token=SECRETTOKEN123&x=1\n\
         11-20 10:00:00.001     1     1 I Http    : Authorization: Bearer SECRETBEARER456\n\
         11-20 10:00:00.002     1     1 I Http    : Cookie: sid=SECRETCOOKIE789; theme=dark\n\
         11-20 10:00:00.003     1     1 W Auth    : login password=SECRETPASS000 user=bob\n\
         11-20 10:00:00.004     1     1 I Jwt     : got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c\n",
    );
    let jsonl = write(
        dir.path(),
        "secrets.jsonl",
        "{\"ts\":\"2026-11-20T10:00:00Z\",\"level\":\"info\",\"logger\":\"api\",\"msg\":\"call\",\"api_key\":\"SECRETAPIKEY111\",\"url\":\"/x?access_token=SECRETAT222\"}\n\
         {\"ts\":\"2026-11-20T10:00:01Z\",\"level\":\"warn\",\"logger\":\"api\",\"msg\":\"Authorization: Bearer SECRETBEARER456\"}\n",
    );
    let mut outputs = Vec::new();
    for file in [&logcat, &jsonl] {
        for mode in [None, Some("--json")] {
            let with_mode = |mut args: Vec<String>| {
                if let Some(m) = mode {
                    args.push(m.to_owned());
                }
                args
            };
            let search_all = with_mode(vec!["search".into(), file.clone()]);
            let search_raw = with_mode(vec![
                "search".into(),
                file.clone(),
                "--raw".into(),
                "-t".into(),
                "SECRET".into(),
            ]);
            let overview = with_mode(vec!["overview".into(), file.clone()]);
            for args in [search_all, search_raw, overview] {
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                let r = run(home.path(), &argv);
                assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
                outputs.push((args.clone(), r.stdout));
            }
            // Evidence of every event, with context.
            let listed = json(&run(home.path(), &["search", file, "--json"]));
            for item in listed["data"].as_array().unwrap() {
                let id = item["id"].as_str().unwrap().to_owned();
                let args = with_mode(vec![
                    "evidence".into(),
                    file.clone(),
                    "-e".into(),
                    id,
                    "--context-lines".into(),
                    "5".into(),
                ]);
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                let r = run(home.path(), &argv);
                assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
                outputs.push((args, r.stdout));
            }
        }
    }
    let mut redacted = 0;
    for (args, out) in &outputs {
        for secret in SECRETS {
            assert!(!out.contains(secret), "{secret} leaked by {args:?}:\n{out}");
        }
        redacted += out.matches("[REDACTED:").count();
    }
    assert!(redacted > 0, "redaction markers expected");
}

#[test]
fn output_never_exceeds_the_byte_cap_and_pages_continue() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut content = String::from("--------- beginning of main\n");
    for i in 0..400 {
        content.push_str(&format!(
            "11-20 10:00:{:02}.{:03}  1000  1000 W Player  : stall number {i} while buffering segment {}\n",
            (i / 1000) % 60,
            i % 1000,
            i * 7
        ));
    }
    let file = write(dir.path(), "many.log", &content);
    for mode in [None, Some("--json")] {
        let mut args = vec![
            "search",
            &file,
            "-t",
            "stall",
            "--max-bytes",
            "1200",
            "--limit",
            "100",
        ];
        args.extend(mode);
        let r = run(home.path(), &args);
        assert_eq!(r.code, 0);
        assert!(
            r.stdout.len() <= 1201,
            "{} bytes:\n{}",
            r.stdout.len(),
            r.stdout
        );
    }
    // A budget too small for a single result: nothing is skipped and a warning says why.
    let tiny = json(&run(
        home.path(),
        &[
            "search",
            &file,
            "-t",
            "stall",
            "--max-bytes",
            "300",
            "--json",
        ],
    ));
    assert_eq!(tiny["returned"], 0);
    assert_eq!(tiny["complete"], false);
    assert!(
        tiny["next_cursor"].is_null(),
        "the cursor must not move past unseen results"
    );
    assert!(tiny["warnings"][0].as_str().unwrap().contains("too small"));
    // The JSON page is cut by the budget; its cursor continues right after the last item.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..3 {
        let mut args = vec![
            "search".to_owned(),
            file.clone(),
            "-t".into(),
            "stall".into(),
            "--max-bytes".into(),
            "1200".into(),
            "--json".into(),
        ];
        if let Some(c) = &cursor {
            args.push("--cursor".into());
            args.push(c.clone());
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let page = json(&run(home.path(), &argv));
        assert_eq!(page["stats"]["matched"], 400);
        let ids: Vec<u64> = page["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                i["id"]
                    .as_str()
                    .unwrap()
                    .split(':')
                    .nth(1)
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect();
        assert!(!ids.is_empty());
        assert!(
            seen.last().is_none_or(|last| ids[0] > *last),
            "pages continue without gap or repeat"
        );
        seen.extend(ids);
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        assert!(cursor.is_some());
    }
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn rank_profiles_and_relevance_search() {
    let home = tempfile::tempdir().unwrap();
    let file = fixture("logcat/threadtime.log");

    let profiles = run(home.path(), &["profiles", "--json"]);
    assert_eq!(profiles.code, 0, "{}", profiles.stderr);
    let ids: Vec<String> = json(&profiles)["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_owned())
        .collect();
    for id in [
        "android.playback",
        "android.drm",
        "android.hdmi",
        "android.network",
    ] {
        assert!(ids.iter().any(|i| i == id), "{id}");
    }

    let ranked = run(
        home.path(),
        &[
            "rank",
            &file,
            "-t",
            "no key,codec",
            "-p",
            "android.drm",
            "--top",
            "4",
            "--json",
        ],
    );
    assert_eq!(ranked.code, 0, "{}", ranked.stderr);
    let v = json(&ranked);
    let groups = v["data"].as_array().unwrap();
    assert_eq!(groups.len(), 4);
    assert_eq!(groups[0]["key"], "MediaDrmBridge", "{v}");
    assert!(groups[0]["refs"][0].as_str().unwrap().contains(':'));
    assert!(
        v["stats"]["profiles_used"]
            .to_string()
            .contains("android.drm")
    );

    let text = run(home.path(), &["rank", &file, "-t", "no key", "--top", "3"]);
    assert_eq!(text.code, 0);
    assert!(text.stdout.contains("matched"));

    let bad = run(home.path(), &["rank", &file, "-p", "nope"]);
    assert_eq!(bad.code, 1);

    // Relevance order puts the fatal crash before the earlier warnings.
    let search = json(&run(
        home.path(),
        &[
            "search",
            &file,
            "--severity-min",
            "warn",
            "--sort",
            "relevance",
            "--limit",
            "1",
            "--json",
        ],
    ));
    assert_eq!(search["data"][0]["severity"], "fatal", "{search}");
    // Terms match component names unless the target says otherwise.
    let by_name = json(&run(
        home.path(),
        &["search", &file, "-t", "MediaDrmBridge", "--json"],
    ));
    assert_eq!(by_name["stats"]["matched"], 1);
    let message_only = json(&run(
        home.path(),
        &[
            "search",
            &file,
            "-t",
            "MediaDrmBridge",
            "--target",
            "message",
            "--json",
        ],
    ));
    assert_eq!(message_only["stats"]["matched"], 0);
}

#[test]
fn exit_codes_follow_the_spec() {
    let home = tempfile::tempdir().unwrap();
    let file = fixture("logcat/threadtime.log");
    assert_eq!(
        run(home.path(), &["search", &file, "--bogus"]).code,
        1,
        "usage error"
    );
    assert_eq!(
        run(home.path(), &["search", &file, "--regex", "-t", "("]).code,
        1,
        "invalid query"
    );
    assert_eq!(
        run(home.path(), &["evidence", &file, "-e", "nonsense"]).code,
        1,
        "invalid id"
    );
    assert_eq!(
        run(home.path(), &["search", "does-not-exist.log"]).code,
        2,
        "unreadable source"
    );
    assert_eq!(
        run(home.path(), &["search", &file, "--format", "nope"]).code,
        2,
        "unsupported format"
    );
    let err = json(&run(
        home.path(),
        &["search", &file, "--format", "nope", "--json"],
    ));
    assert_eq!(err["error"]["code"], "UNSUPPORTED_FORMAT");
    assert_eq!(run(home.path(), &["--help"]).code, 0);
    assert_eq!(
        run(home.path(), &["search", &file, "-t", "zzz-not-there"]).code,
        0,
        "empty result is a success"
    );
}
