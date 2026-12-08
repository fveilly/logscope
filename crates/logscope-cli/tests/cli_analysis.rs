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
    "a1b2c3d4e5f6a7b8",
    "356938035643809",
    "jane.doe@example.com",
    "00:1A:7D:DA:71:13",
];

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(home: &Path, args: &[&str]) -> Run {
    run_with(home, args, None, None)
}

/// Runs with an optional configuration file and working directory.
fn run_with(home: &Path, args: &[&str], config: Option<&Path>, cwd: Option<&Path>) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
    command
        .args(args)
        .env("LOGSCOPE_HOME", home)
        // Built-in profiles and default configuration, whatever the machine's own.
        .env("LOGSCOPE_PROFILES_DIR", home.join("no-user-profiles"))
        .env(
            "LOGSCOPE_CONFIG",
            config.map_or_else(|| home.join("no-config.toml"), Path::to_path_buf),
        );
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    let out = command.output().expect("run logscope");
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
         11-20 10:00:00.004     1     1 I Jwt     : got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c\n\
         11-20 10:00:00.005     1     1 E Drm     : onKeyStatusChange kid=a1b2c3d4e5f6a7b8 status=EXPIRED\n\
         11-20 10:00:00.006     1     1 I Device  : imei=356938035643809 owner jane.doe@example.com\n\
         11-20 10:00:00.007     1     1 W bt_hci  : connect to 00:1A:7D:DA:71:13 failed\n",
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
            let rank = with_mode(vec![
                "rank".into(),
                file.clone(),
                "-t".into(),
                "SECRET,kid,imei".into(),
            ]);
            let activity = with_mode(vec!["activity".into(), file.clone()]);
            let anomalies = with_mode(vec!["anomalies".into(), file.clone()]);
            let mut commands = vec![search_all, search_raw, overview, rank, activity, anomalies];
            // Timelines in every mode around the first event that has a time.
            let first = json(&run(
                home.path(),
                &["search", file, "--json", "--limit", "1"],
            ));
            let anchor = first["data"][0]["id"].as_str().unwrap().to_owned();
            for tl_mode in ["raw", "compact", "summary"] {
                commands.push(with_mode(vec![
                    "timeline".into(),
                    file.clone(),
                    "--anchor".into(),
                    anchor.clone(),
                    "--before".into(),
                    "1m".into(),
                    "--after".into(),
                    "1m".into(),
                    "--mode".into(),
                    tl_mode.into(),
                ]));
            }
            for args in commands {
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
    // Stable markers by default: the same secret gets the same tag everywhere.
    let all: String = outputs.iter().map(|(_, o)| o.as_str()).collect();
    assert!(
        all.contains("[REDACTED:credential#"),
        "stable markers expected"
    );
}

#[test]
fn timeline_command_groups_and_summarises() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for i in 0..300u32 {
        content.push_str(&format!(
            "11-20 10:{:02}:{:02}.000   100   101 D Player  : doSomeWork bufferedDurationUs={}\n",
            i / 60,
            i % 60,
            (300 - i) * 1000
        ));
    }
    content
        .push_str("11-20 10:05:00.500   100   101 I Player  : state change READY -> BUFFERING\n");
    let file = write(dir.path(), "player.log", &content);
    let anchor = json(&run(
        home.path(),
        &["search", &file, "-t", "BUFFERING", "--json"],
    ))["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let compact = json(&run(
        home.path(),
        &[
            "timeline", &file, "--anchor", &anchor, "--before", "10m", "--json",
        ],
    ));
    assert_eq!(compact["window"]["events"], 301);
    assert_eq!(compact["entries_total"], 2, "{compact}");
    let group = &compact["data"][0];
    assert_eq!(group[8]["n"], 300);
    assert!(group[8]["values"].to_string().contains("\"min\":[1000.0"));
    let summary = json(&run(
        home.path(),
        &[
            "timeline", &file, "--anchor", &anchor, "--before", "10m", "--mode", "summary",
            "--json",
        ],
    ));
    let kinds: Vec<&str> = summary["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"metric") && kinds.contains(&"transition"),
        "{kinds:?}"
    );
    let text = run(
        home.path(),
        &["timeline", &file, "--anchor", &anchor, "--before", "10m"],
    );
    assert_eq!(text.code, 0);
    assert!(text.stdout.contains("x300"), "{}", text.stdout);
    assert!(text.stdout.contains(">> "), "anchor marked");
    let bad = run(
        home.path(),
        &["timeline", &file, "--anchor", "000000000000:0"],
    );
    assert_eq!(bad.code, 2, "{}", bad.stderr);
}

#[test]
fn timeline_command_takes_a_record_order_window() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let content: String = (0..40).map(|i| format!("step {i} done\n")).collect();
    let file = write(dir.path(), "build.txt", &content);
    let anchor = json(&run(
        home.path(),
        &["search", &file, "-t", "step 20 done", "--json"],
    ))["data"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let untimed = run(home.path(), &["timeline", &file, "--anchor", &anchor]);
    assert_ne!(untimed.code, 0);
    assert!(
        untimed.stderr.contains("record-order"),
        "{}",
        untimed.stderr
    );
    let out = json(&run(
        home.path(),
        &[
            "timeline",
            &file,
            "--anchor",
            &anchor,
            "--before-events",
            "3",
            "--after-events",
            "2",
            "--mode",
            "raw",
            "--json",
        ],
    ));
    assert_eq!(out["window"]["axis"], "records", "{out}");
    assert_eq!(out["window"]["events"], 6);
    assert_eq!(out["window"]["from"][1], 18);
    assert_eq!(out["window"]["to"][1], 23);
    assert_eq!(out["window"]["before_events"], 3);
    let text = run(
        home.path(),
        &[
            "timeline",
            &file,
            "--anchor",
            &anchor,
            "--after-events",
            "1",
        ],
    );
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(
        text.stdout.contains("record order -30/+1) L1 -> L22"),
        "{}",
        text.stdout
    );
    for time_option in [["--before", "5s"], ["--max-gap", "1s"]] {
        let both = run(
            home.path(),
            &[
                "timeline",
                &file,
                "--anchor",
                &anchor,
                "--before-events",
                "3",
                time_option[0],
                time_option[1],
            ],
        );
        assert_ne!(both.code, 0);
        assert!(
            both.stderr.contains("cannot be used with"),
            "{}",
            both.stderr
        );
    }
}

#[test]
fn configuration_and_project_rules() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = write(
        dir.path(),
        "app.log",
        &(0..200)
            .map(|i| {
                format!(
                    "11-20 10:00:{:02}.{:03}     1     1 I App     : handled TICKET-{i} password=hunter{i} padding padding padding\n",
                    i / 10,
                    (i % 10) * 100
                )
            })
            .collect::<String>(),
    );
    // An invalid configuration is a usage error, never ignored.
    let bad = write(
        dir.path(),
        "bad.toml",
        "[budget]\ncall_target_tokens = 99999\n",
    );
    let r = run_with(
        home.path(),
        &["search", &file, "--json"],
        Some(Path::new(&bad)),
        None,
    );
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert!(r.stdout.contains("call_target_tokens"));

    // The configured call target lowers the default output.
    let small = write(
        dir.path(),
        "small.toml",
        "[budget]\ncall_target_tokens = 500\n[redaction]\nstable_substitutions = false\n",
    );
    let r = run_with(
        home.path(),
        &["search", &file, "--json", "--limit", "100"],
        Some(Path::new(&small)),
        None,
    );
    assert_eq!(r.code, 0);
    assert!(r.stdout.trim().len() <= 1_500, "{}", r.stdout.len());
    assert!(
        r.stdout.contains("[REDACTED:credential]"),
        "plain markers when disabled"
    );

    // Project rules (cwd/.logscope/redaction.toml) add masking.
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".logscope")).unwrap();
    std::fs::write(
        project.path().join(".logscope/redaction.toml"),
        "[[rules]]\nname = \"ticket\"\npattern = 'TICKET-[0-9]+'\n",
    )
    .unwrap();
    let r = run_with(
        home.path(),
        &["search", &file, "--json", "--limit", "5"],
        None,
        Some(project.path()),
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(!r.stdout.contains("TICKET-"), "{}", r.stdout);
    assert!(r.stdout.contains("[REDACTED:ticket#"));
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
    // The footer says what the cursor would return.
    let r = run(
        home.path(),
        &["search", &file, "-t", "stall", "--limit", "10"],
    );
    assert!(
        r.stdout
            .contains("remaining: 390 event(s); W 390; 1 component(s): Player 390; from "),
        "{}",
        r.stdout
    );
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

#[test]
fn index_cache_status_and_purge() {
    let home = tempfile::tempdir().unwrap();
    let file = fixture("logcat/threadtime.log");
    assert_eq!(run(home.path(), &["overview", &file]).code, 0);
    let status = json(&run(home.path(), &["cache", "status", "--json"]));
    assert_eq!(status["usage"]["files"], 1, "{status}");
    assert!(status["usage"]["bytes"].as_u64().unwrap() > 0);
    // Recently used: kept by a one-day purge, removed by a purge of everything.
    let kept = json(&run(
        home.path(),
        &["cache", "purge", "--older-than", "1d", "--json"],
    ));
    assert_eq!(kept["purged"]["removed"], 0);
    let r = run(home.path(), &["cache", "purge", "--older-than", "0d"]);
    assert!(r.stdout.contains("1 index file(s) removed"), "{}", r.stdout);
    let status = json(&run(home.path(), &["cache", "status", "--json"]));
    assert_eq!(status["usage"]["files"], 0);
    // The next call rebuilds it.
    let again = json(&run(home.path(), &["overview", &file, "--json"]));
    assert_eq!(again["index"]["cache"]["status"], "miss");
    assert_eq!(
        run(home.path(), &["cache", "purge", "--older-than", "soon"]).code,
        1
    );
}

/// A good and a failing run of the same scenario, as logcat.
fn runs(dir: &Path) -> (String, String) {
    let mut good = String::new();
    let mut bad = String::new();
    for i in 0..300u32 {
        let t = format!(
            "11-20 10:{:02}:{:02}.{:03}",
            i / 600,
            (i / 10) % 60,
            (i % 10) * 100
        );
        let common = format!(
            "{t}  100  200 I Net: segment {i} downloaded\n{t}  100  200 D Heartbeat: alive {i}\n{t}  100  200 I Player: position {i}\n"
        );
        good.push_str(&common);
        bad.push_str(&common);
        good.push_str(&format!("{t}  100  200 I Decoder: frame {i} rendered\n"));
        if i < 50 {
            bad.push_str(&format!("{t}  100  200 I Decoder: frame {i} rendered\n"));
        }
        if i == 100 {
            bad.push_str(&format!(
                "{t}  100  200 E MediaDrm: key request failed status=403 password=SECRETPASS000\n"
            ));
        }
    }
    (write(dir, "good.log", &good), write(dir, "bad.log", &bad))
}

#[test]
fn compare_two_runs() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (good, bad) = runs(dir.path());
    let out = json(&run(&home, &["compare", &good, &bad, "--json"]));
    assert_eq!(out["kind"], "compare");
    assert_eq!(
        out["changes_by_kind"],
        serde_json::json!({"fewer": 1, "new": 1}),
        "{out}"
    );
    let first = &out["data"][0];
    assert_eq!(first["kind"], "new");
    assert_eq!(first["component"], "MediaDrm");
    assert_eq!(first["baseline"], Value::Null);
    let id = first["target"]["first"].as_str().unwrap().to_owned();
    assert_eq!(out["first_new_problem"], id.as_str());
    // The DRM error is also the first divergence: the earliest point change in the target.
    assert_eq!(out["first_divergence"]["rank"], 1, "{out}");
    assert_eq!(out["first_divergence"]["component"], "MediaDrm");
    assert_eq!(out["first_divergence"]["target_at"], id.as_str());
    assert!(out["divergence_alternatives"].is_array(), "{out}");
    assert!(out["landmarks"].is_u64(), "{out}");
    assert!(
        !out.to_string().contains("SECRETPASS000"),
        "redacted: {out}"
    );
    assert_eq!(out["data"][1]["kind"], "fewer");
    assert_eq!(out["data"][1]["component"], "Decoder");
    assert_eq!(out["scale"]["from_shared_patterns"], true);

    // The evidence of a change reads back with the target file.
    let ev = run(&home, &["evidence", &bad, "-e", &id]);
    assert_eq!(ev.code, 0, "{}", ev.stderr);
    assert!(ev.stdout.contains("key request failed"), "{}", ev.stdout);

    let text = run(&home, &["compare", &good, &bad]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(
        text.stdout.contains("first new problem in the target"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout
            .contains(&format!("first divergence: #1 new at {id}")),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("differences, not causes"),
        "{}",
        text.stdout
    );

    // Filters apply to both sides; the same file twice is refused.
    let errors = json(&run(
        &home,
        &["compare", &good, &bad, "--json", "--severity-min", "error"],
    ));
    assert_eq!(
        errors["changes_by_kind"],
        serde_json::json!({"new": 1}),
        "{errors}"
    );
    assert_eq!(run(&home, &["compare", &good, &good]).code, 1);
}

#[test]
fn compare_reports_value_changes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let log = |drain: bool| -> String {
        (0..60u32)
            .map(|i| {
                let level = if drain && i >= 30 {
                    60 - 2 * i.min(30)
                } else {
                    40 + i % 5
                };
                format!(
                    "11-20 10:00:{:02}.000  100  200 I Player: buffer level {level}\n",
                    i % 60
                )
            })
            .collect()
    };
    let good = write(dir.path(), "good.log", &log(false));
    let bad = write(dir.path(), "bad.log", &log(true));
    let out = run(&home, &["compare", &good, &bad]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("reaches_zero"), "{}", out.stdout);
    assert!(
        out.stdout.contains("number 0: baseline 40.0..44.0"),
        "{}",
        out.stdout
    );
    let json = json(&run(&home, &["compare", &good, &bad, "--json"]));
    let v = &json["data"][0]["values"];
    assert_eq!(v["target"]["min"], 0.0, "{json}");
    let at = v["target_at"].as_str().unwrap();
    let ev = run(&home, &["evidence", &bad, "-e", at]);
    assert!(ev.stdout.contains("buffer level 0"), "{}", ev.stdout);
}

/// A device and a server whose clock is 3.2 s ahead, sharing request ids.
fn device_and_server(dir: &Path) -> (String, String) {
    let t = |ms: i64| {
        format!(
            "11-20 10:{:02}:{:02}.{:03}",
            ms / 60_000,
            (ms / 1000) % 60,
            ms % 1000
        )
    };
    let mut device = String::new();
    let mut server = String::new();
    for i in 0..10i64 {
        let x = 1_000 + i * 2_000;
        device.push_str(&format!(
            "{}  100  200 I Http: send req-7f3a{i:04} password=SECRETPASS000\n",
            t(x)
        ));
        server.push_str(&format!(
            "{}  900  901 I Api: handled req-7f3a{i:04}\n",
            t(x + 3_240)
        ));
    }
    (
        write(dir, "device.log", &device),
        write(dir, "server.log", &server),
    )
}

#[test]
fn merge_aligns_clocks_with_a_justification() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (device, server) = device_and_server(dir.path());
    let out = json(&run(&home, &["merge", &device, &server, "--json"]));
    assert_eq!(out["kind"], "merge");
    assert_eq!(out["sources"][1]["alignment"]["method"], "ids", "{out}");
    assert_eq!(out["sources"][1]["alignment"]["pairs"], 10);
    assert_eq!(out["rows_total"], 20);
    assert!(!out.to_string().contains("SECRETPASS000"));
    let order: Vec<&str> = out["data"]
        .as_array()
        .unwrap()
        .iter()
        .take(4)
        .map(|r| r["source"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["s1", "s2", "s1", "s2"]);

    // Without identifiers the server is not aligned; an explicit offset aligns it.
    let apart = json(&run(
        &home,
        &["merge", &device, &server, "--json", "--no-ids"],
    ));
    assert_eq!(apart["sources"][1]["alignment"]["method"], "unaligned");
    assert_eq!(apart["rows_total"], 10);
    let text = run(
        &home,
        &[
            "merge",
            &device,
            &server,
            "--no-ids",
            "--offset",
            "2=-3240ms",
        ],
    );
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(
        text.stdout.contains("explicit offset -3.240 s"),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("20 row(s) on the axis"),
        "{}",
        text.stdout
    );

    // A pair of simultaneous events, and a window around one event.
    let first = apart["data"][0]["id"].as_str().unwrap().to_owned();
    let server_id = out["data"][1]["id"].as_str().unwrap().to_owned();
    let paired = json(&run(
        &home,
        &[
            "merge",
            &device,
            &server,
            "--json",
            "--no-ids",
            "--pair",
            &format!("{first}={server_id}"),
        ],
    ));
    assert_eq!(
        paired["sources"][1]["alignment"]["method"], "anchors",
        "{paired}"
    );
    let window = json(&run(
        &home,
        &[
            "merge", &device, &server, "--json", "--around", &first, "--before", "0", "--after",
            "1s",
        ],
    ));
    assert_eq!(window["rows_total"], 2, "{window}");
    assert_eq!(
        run(&home, &["merge", &device, &server, "--offset", "1=+1s"]).code,
        1
    );

    // A filter of the server only: one request there, every device row.
    let filtered = json(&run(
        &home,
        &[
            "merge",
            &device,
            &server,
            "--json",
            "--filter",
            "2:term=req-7f3a0001",
        ],
    ));
    assert_eq!(filtered["rows_total"], 11, "{filtered}");
    assert_eq!(
        run(&home, &["merge", &device, &server, "--filter", "3:term=x"]).code,
        1
    );
}

#[test]
fn code_locates_statements_and_searches_literals() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("native");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("codec.cpp"),
        "#define LOG_TAG \"MediaCodec\"\n\
         void Codec::dequeue(int64_t ms) {\n\
         \x20   ALOGW(\"dequeueOutputBuffer timed out after %\" PRId64 \"ms (no input queued)\", ms);\n\
         \x20   ALOGE(\"login failed password=SECRETPASS000\");\n\
         }\n",
    )
    .unwrap();
    let message = "dequeueOutputBuffer timed out after 1000ms (no input queued)";
    let r = run_with(
        home.path(),
        &["code", message, "--tag", "MediaCodec", "--level", "warn"],
        None,
        Some(dir.path()),
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(r.stdout.contains("resolution unique"), "{}", r.stdout);
    assert!(
        r.stdout.contains("high   native/codec.cpp:3:"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("full_template"), "{}", r.stdout);

    let r = run_with(
        home.path(),
        &[
            "code",
            "--literal",
            "login failed",
            "--json",
            "--root",
            "native",
            "--revision",
            "abc1234",
        ],
        None,
        Some(dir.path()),
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    let page = json(&r);
    assert_eq!(page["kind"], "code");
    assert_eq!(page["roots"][0]["root"], "native");
    assert_eq!(page["roots"][0]["revision"], "unknown");
    assert_eq!(page["data"][0]["path"], "codec.cpp");
    assert_eq!(page["data"][0]["lines"][0][0], 4);
    assert!(!r.stdout.contains("SECRETPASS000"), "{}", r.stdout);

    for (args, code) in [
        (vec!["code", "x", "--revision", "HEAD"], 1),
        (vec!["code", "--literal", "x", "--root", "missing"], 2),
        (vec!["code", "x", "--literal", "y"], 1),
    ] {
        let r = run_with(home.path(), &args, None, Some(dir.path()));
        assert_eq!(r.code, code, "{args:?}: {}", r.stderr);
    }
}
