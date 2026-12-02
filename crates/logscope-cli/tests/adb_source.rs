//! M12 item 1 through the binaries: the read-only ADB source, against `fake-adb` (which
//! refuses every command LogScope must not run). Device listing, explicit selection,
//! capability detection with the fallback to the default buffers, and a dump captured and
//! indexed as logcat with the device's properties as conditions. M12 item 2: live sessions
//! with rotation, markers and stop from other processes, reconnection without duplicates,
//! and a device lost for good.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// `fake-adb`, built next to `logscope` by a workspace build.
fn fake_adb() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_BIN_EXE_logscope"))
        .with_file_name(format!("fake-adb{}", std::env::consts::EXE_SUFFIX));
    if path.exists() {
        Some(path)
    } else {
        eprintln!("skipped: fake-adb is not built (run the workspace tests)");
        None
    }
}

struct Env {
    _root: tempfile::TempDir,
    project: PathBuf,
    home: PathBuf,
    argv_log: PathBuf,
    adb: String,
}

impl Env {
    fn new() -> Option<Env> {
        let adb = fake_adb()?.to_string_lossy().into_owned();
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let home = root.path().join("home");
        std::fs::create_dir_all(&project).unwrap();
        Some(Env {
            argv_log: root.path().join("argv.txt"),
            project,
            home,
            adb,
            _root: root,
        })
    }

    fn command(&self, args: &[&str], vars: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("CLAUDE_PROJECT_DIR", &self.project)
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_CONFIG", self.home.join("no-config.toml"))
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"))
            .env("FAKE_ADB_LOG", &self.argv_log)
            .env_remove("ANDROID_SERIAL");
        for (k, _) in std::env::vars() {
            if k.starts_with("FAKE_ADB_") && k != "FAKE_ADB_LOG" {
                command.env_remove(k);
            }
        }
        for (k, v) in vars {
            command.env(k, v);
        }
        command
    }

    fn logscope(&self, args: &[&str], vars: &[(&str, &str)]) -> (i32, String) {
        let out = self.command(args, vars).output().expect("run logscope");
        (
            out.status.code().expect("exit code"),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    fn adb_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.argv_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn json_of(stdout: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"))
}

/// Every device command names the device, and only the documented read-only commands run.
fn assert_read_only(calls: &[String]) {
    for call in calls {
        let allowed = call == "devices -l"
            || (call.starts_with("-s ")
                && (call.contains(" shell getprop ro.")
                    || call.ends_with(" logcat -d -v threadtime")
                    || call.ends_with(" logcat -d -v threadtime -b all")
                    || call.ends_with(" logcat -v threadtime")
                    || call.ends_with(" logcat -v threadtime -b all")));
        assert!(allowed, "unexpected adb call: {call}");
        assert!(!call.contains(" -c"), "buffers cleared: {call}");
    }
}

#[test]
fn devices_are_listed_with_their_state() {
    let Some(env) = Env::new() else { return };
    let vars = [(
        "FAKE_ADB_DEVICES",
        "emulator-5554=device=sdk_gphone64,R5CT=unauthorized",
    )];
    let (code, out) = env.logscope(&["adb", "devices", "--adb", &env.adb, "--json"], &vars);
    assert_eq!(code, 0, "{out}");
    let page = json_of(&out);
    assert_eq!(page["kind"], "adb_devices");
    let data = page["data"].as_array().unwrap();
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["serial"], "emulator-5554");
    assert_eq!(data[0]["model"], "sdk_gphone64");
    assert_eq!(data[1]["serial"], "R5CT");
    assert_eq!(data[1]["state"], "unauthorized");

    let (code, out) = env.logscope(&["adb", "devices", "--adb", &env.adb], &vars);
    assert_eq!(code, 0);
    assert!(out.contains("2 device(s) attached"), "{out}");
    assert!(
        out.contains("R5CT") && out.contains("unauthorized"),
        "{out}"
    );
    assert_eq!(env.adb_calls(), ["devices -l", "devices -l"]);
}

#[test]
fn selection_is_explicit() {
    let Some(env) = Env::new() else { return };
    let two = [("FAKE_ADB_DEVICES", "a1=device=pixel,b2=device=tablet")];
    let (code, out) = env.logscope(&["adb", "dump", "--adb", &env.adb, "--json"], &two);
    assert_eq!(code, 1, "{out}");
    let error = &json_of(&out)["error"];
    assert_eq!(error["code"], "INVALID_QUERY");
    assert!(error["message"].as_str().unwrap().contains("--serial"));
    assert_eq!(
        env.adb_calls(),
        ["devices -l"],
        "nothing read before a choice"
    );

    let (code, out) = env.logscope(
        &["adb", "dump", "--adb", &env.adb, "-s", "c3", "--json"],
        &two,
    );
    assert_eq!(code, 2, "{out}");
    let error = &json_of(&out)["error"];
    assert_eq!(error["code"], "NOT_FOUND");
    assert!(error["message"].as_str().unwrap().contains("a1"), "{error}");

    let state = [("FAKE_ADB_DEVICES", "a1=device=pixel,b2=unauthorized")];
    let (code, out) = env.logscope(
        &["adb", "dump", "--adb", &env.adb, "-s", "b2", "--json"],
        &state,
    );
    assert_eq!(code, 1, "{out}");
    let error = &json_of(&out)["error"];
    assert_eq!(error["code"], "INVALID_QUERY");
    assert!(error["message"].as_str().unwrap().contains("unauthorized"));

    let none = [("FAKE_ADB_DEVICES", "none")];
    let (code, out) = env.logscope(&["adb", "dump", "--adb", &env.adb, "--json"], &none);
    assert_eq!(code, 2, "{out}");
    assert_eq!(json_of(&out)["error"]["code"], "NOT_FOUND");
    assert!(env.adb_calls().iter().all(|c| c == "devices -l"));
}

#[test]
fn a_missing_adb_is_reported() {
    let Some(env) = Env::new() else { return };
    let missing = env.project.join("no-adb-here");
    let missing = missing.to_string_lossy();
    let (code, out) = env.logscope(&["adb", "devices", "--adb", &missing, "--json"], &[]);
    assert_ne!(code, 0, "{out}");
    let error = &json_of(&out)["error"];
    assert_eq!(error["code"], "NOT_FOUND");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("platform tools")
    );
}

#[test]
fn dump_is_captured_as_logcat_with_the_device_conditions() {
    let Some(env) = Env::new() else { return };
    let (code, out) = env.logscope(
        &[
            "adb",
            "dump",
            "--adb",
            &env.adb,
            "--condition",
            "build=1.3.0",
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let page = json_of(&out);
    let id = page["capture_id"].as_str().unwrap().to_owned();
    assert!(
        page["command"]
            .as_str()
            .unwrap()
            .ends_with("-s emulator-5554 logcat -d -v threadtime -b all")
    );
    let stdout = &page["data"][0];
    assert_eq!(stdout["backend"], "logcat");
    assert_eq!(stdout["events"], 41);
    assert_eq!(stdout["severity"]["error"], 2, "the crash buffer's errors");

    let (code, out) = env.logscope(&["captures", "status", &id, "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    let conditions = &json_of(&out)["data"][0]["conditions"];
    assert_eq!(conditions["manufacturer"], "Google");
    assert_eq!(conditions["model"], "sdk_gphone64");
    assert_eq!(conditions["android"], "15");
    assert_eq!(conditions["sdk"], "35");
    assert_eq!(conditions["build_type"], "user");
    assert_eq!(conditions["buffers"], "all");
    assert_eq!(conditions["build"], "1.3.0");

    let calls = env.adb_calls();
    assert_read_only(&calls);
    assert_eq!(
        calls.iter().filter(|c| c.contains("getprop")).count(),
        5,
        "{calls:?}"
    );
}

#[test]
fn without_all_buffers_the_default_ones_are_dumped() {
    let Some(env) = Env::new() else { return };
    let (code, out) = env.logscope(
        &["adb", "dump", "--adb", &env.adb, "--json"],
        &[("FAKE_ADB_NO_ALL", "1")],
    );
    assert_eq!(code, 0, "{out}");
    let page = json_of(&out);
    assert!(
        page["command"]
            .as_str()
            .unwrap()
            .ends_with("logcat -d -v threadtime")
    );
    assert_eq!(page["data"][0]["severity"]["error"], Value::Null);
    let id = page["capture_id"].as_str().unwrap().to_owned();
    let (_, out) = env.logscope(&["captures", "status", &id, "--json"], &[]);
    assert_eq!(json_of(&out)["data"][0]["conditions"]["buffers"], "default");
    let calls = env.adb_calls();
    assert_read_only(&calls);
    assert_eq!(
        calls.last().unwrap(),
        "-s emulator-5554 logcat -d -v threadtime"
    );
}

#[test]
fn a_large_dump_is_captured_whole_and_previewed_bounded() {
    let Some(env) = Env::new() else { return };
    let (code, out) = env.logscope(
        &[
            "adb",
            "dump",
            "--adb",
            &env.adb,
            "--json",
            "--max-tokens",
            "500",
        ],
        &[("FAKE_ADB_LINES", "60000")],
    );
    assert_eq!(code, 0, "{}", &out[..out.len().min(400)]);
    let page = json_of(&out);
    assert_eq!(page["capture_completeness"]["kind"], "complete");
    assert!(out.len() <= 1500, "preview of {} bytes", out.len());
    let id = page["capture_id"].as_str().unwrap().to_owned();
    let (_, out) = env.logscope(&["captures", "status", &id, "--json"], &[]);
    let stdout = &json_of(&out)["data"][0]["streams"][0];
    assert_eq!(stdout["events"], 60001);
    assert_eq!(stdout["index_status"], "ready");
    assert_read_only(&env.adb_calls());
}

// M12 item 2: live sessions.

impl Env {
    fn session_dir(&self, journal: &Value) -> PathBuf {
        self.home
            .join("live")
            .join(journal["session"].as_str().unwrap())
    }

    /// The kept segments, in order.
    fn kept(&self, journal: &Value) -> String {
        let dir = self.session_dir(journal);
        journal["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| std::fs::read_to_string(dir.join(s["file"].as_str().unwrap())).unwrap())
            .collect()
    }
}

/// A line of `fake-adb`'s followed stream.
fn tick(i: u64) -> String {
    let ms = i * 10;
    format!(
        "11-20 10:{:02}:{:02}.{:03}  2000  2001 I Live    : tick {i}\n",
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[test]
fn follow_rotates_segments_within_the_quota() {
    let Some(env) = Env::new() else { return };
    let vars = [
        ("FAKE_ADB_FOLLOW_LINES", "800"),
        ("FAKE_ADB_FOLLOW_MS", "1"),
    ];
    let args = [
        "adb",
        "follow",
        "--adb",
        &env.adb,
        "--duration",
        "3s",
        "--segment-size",
        "8k",
        "--max-size",
        "20k",
        "--condition",
        "build=1.3.0",
        "--json",
    ];
    let (code, out) = env.logscope(&args, &vars);
    assert_eq!(code, 0, "{out}");
    let j = json_of(&out);
    assert_eq!(j["state"], "stopped");
    assert_eq!(j["end_reason"], "duration reached");
    assert_eq!(j["conditions"]["buffers"], "all");
    assert_eq!(j["conditions"]["build"], "1.3.0");
    assert_eq!(j["conditions"]["sdk"], "35");
    let all: String =
        String::from("--------- beginning of main\n") + &(0..800).map(tick).collect::<String>();
    assert_eq!(j["written"], all.len());
    assert!(j["kept_bytes"].as_u64().unwrap() <= 20 * 1024 + 8 * 1024 + 64 * 1024);
    // The rotated ranges, then the kept segments, cover the stream in order.
    let mut position = 0;
    for gap in j["gaps"].as_array().unwrap() {
        assert_eq!(gap["kind"], "rotated");
        assert_eq!(gap["offset"], position);
        position += gap["bytes"].as_u64().unwrap();
    }
    assert!(position > 0, "nothing rotated");
    let segments = j["segments"].as_array().unwrap();
    assert_eq!(segments[0]["start"], position);
    assert!(segments.iter().all(|s| s["sealed"] == true));
    let kept = env.kept(&j);
    assert!(kept.ends_with(&tick(799)));
    assert_eq!(&all[position as usize..], kept);
    assert!(!env.session_dir(&j).join("seg-000001.log").exists());
    assert_read_only(&env.adb_calls());

    // M12 item 3: the snapshot lists the rotated ranges, then the segments, every one
    // indexed while the session ran.
    let session = j["session"].as_str().unwrap();
    let (code, out) = env.logscope(&["adb", "snapshot", session, "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    let snap = json_of(&out);
    assert_eq!(snap["snapshot"], "snap-0001");
    assert_eq!(snap["missing_bytes"]["rotated"], position);
    let data = snap["data"].as_array().unwrap();
    let gaps = data.iter().take_while(|i| i["kind"] == "gap").count();
    assert_eq!(gaps, j["gaps"].as_array().unwrap().len());
    let frozen: Vec<&Value> = data[gaps..].iter().collect();
    assert_eq!(frozen.len(), segments.len());
    for item in &frozen {
        assert_eq!(item["kind"], "segment");
        assert_eq!(item["cache"]["status"], "hit", "{item}");
        assert_eq!(item["partial"], false);
    }
    let events: u64 = frozen.iter().map(|i| i["events"].as_u64().unwrap()).sum();
    assert_eq!(events as usize, kept.lines().count());
    // A frozen segment is a source of the analysis commands, through the same index.
    let last = frozen.last().unwrap()["source"].as_str().unwrap();
    let (code, out) = env.logscope(&["search", last, "--term", "tick 799", "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    let found = json_of(&out);
    assert_eq!(found["source"]["format"], "logcat");
    assert_eq!(found["returned"], 1);
    let (code, out) = env.logscope(
        &[
            "overview",
            &format!("{session}/snap-1/seg-000004.log"),
            "--json",
        ],
        &[],
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(json_of(&out)["error"]["code"], "INVALID_QUERY");
    // A stopped session can be purged.
    let (code, out) = env.logscope(&["adb", "purge", session], &[]);
    assert_eq!(code, 0, "{out}");
    assert!(!env.session_dir(&j).exists());
    let (code, _) = env.logscope(&["adb", "status", session], &[]);
    assert_eq!(code, 2);
}

#[test]
fn markers_and_stop_come_from_other_processes() {
    use std::io::{BufRead, BufReader};
    let Some(env) = Env::new() else { return };
    let vars = [
        ("FAKE_ADB_FOLLOW_LINES", "100000"),
        ("FAKE_ADB_FOLLOW_MS", "2"),
    ];
    let mut child = env
        .command(&["adb", "follow", "--adb", &env.adb, "--json"], &vars)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Kept open until the end: the collector may still write diagnostics.
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut first = String::new();
    errors.read_line(&mut first).unwrap();
    let session = first
        .split_whitespace()
        .find(|w| w.starts_with("live_"))
        .unwrap_or_else(|| panic!("{first}"))
        .to_owned();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let (code, out) = env.logscope(&["adb", "status", &session, "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json_of(&out)["state"], "running");
    let (code, out) = env.logscope(&["adb", "mark", &session, "repro start"], &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("marker requested"));
    // The journal is saved every second: wait for one that holds the marker.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    // A snapshot of the running session: the open segment is copied up to its last line,
    // and the marker becomes an event id.
    let (code, out) = env.logscope(&["adb", "snapshot", &session, "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    let snap = json_of(&out);
    assert_eq!(snap["state"], "running");
    let tail = snap["data"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(tail["partial"], true);
    let marker = &tail["markers"][0];
    assert_eq!(marker["label"], "repro start");
    let event = marker["event"].as_str().unwrap();
    let source = tail["source"].as_str().unwrap();
    let (code, out) = env.logscope(&["evidence", source, "-e", event, "--json"], &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("tick "), "{out}");
    let (code, out) = env.logscope(&["adb", "purge", &session, "--json"], &[]);
    assert_eq!(code, 10, "{out}");
    assert_eq!(json_of(&out)["error"]["code"], "CONFLICT");
    let (code, _) = env.logscope(&["adb", "stop", &session], &[]);
    assert_eq!(code, 0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(std::time::Instant::now() < deadline, "follow did not stop");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut out).unwrap();
    let j = json_of(&out);
    assert_eq!(j["end_reason"], "stop requested");
    let marker = &j["markers"][0];
    assert_eq!(marker["label"], "repro start");
    let offset = marker["offset"].as_u64().unwrap();
    assert!(offset > 0 && offset <= j["written"].as_u64().unwrap());
    // A stopped session takes no more requests.
    let (code, out) = env.logscope(&["adb", "stop", &session, "--json"], &[]);
    assert_eq!(code, 10, "{out}");
    assert_eq!(json_of(&out)["error"]["code"], "CONFLICT");
    let (code, out) = env.logscope(&["adb", "status", &session], &[]);
    assert_eq!(code, 0);
    assert!(out.contains("stopped (stop requested)"), "{out}");
    assert!(out.contains("marker \"repro start\""), "{out}");
    assert_read_only(&env.adb_calls());
}

#[test]
fn a_disconnected_device_is_followed_again_without_duplicates() {
    let Some(env) = Env::new() else { return };
    let state = env.home.join("fake-adb-state");
    std::fs::create_dir_all(&env.home).unwrap();
    let state = state.to_string_lossy().into_owned();
    let vars = [
        ("FAKE_ADB_FOLLOW_LINES", "60"),
        ("FAKE_ADB_FOLLOW_MS", "2"),
        ("FAKE_ADB_DISCONNECT_AT", "20"),
        ("FAKE_ADB_GONE_MS", "1500"),
        ("FAKE_ADB_STATE", state.as_str()),
    ];
    let args = [
        "adb",
        "follow",
        "--adb",
        &env.adb,
        "--duration",
        "6s",
        "--json",
    ];
    let (code, out) = env.logscope(&args, &vars);
    assert_eq!(code, 0, "{out}");
    let j = json_of(&out);
    assert_eq!(j["connections"], 2);
    let gap = &j["gaps"][0];
    assert_eq!(gap["kind"], "disconnected");
    assert!(gap["until_ms"].as_i64().unwrap() > gap["at_ms"].as_i64().unwrap());
    // The replayed header and 20 lines were already captured.
    assert_eq!(j["replay_skipped_lines"], 21);
    let expected =
        String::from("--------- beginning of main\n") + &(0..60).map(tick).collect::<String>();
    assert_eq!(env.kept(&j), expected);
    // The snapshot places the disconnection inside the segment, after the 20th line.
    let (code, out) = env.logscope(
        &["adb", "snapshot", j["session"].as_str().unwrap(), "--json"],
        &[],
    );
    assert_eq!(code, 0, "{out}");
    let snap = json_of(&out);
    assert_eq!(snap["disconnections"], 1);
    let gap = snap["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "gap")
        .unwrap()
        .clone();
    assert_eq!(gap["gap"], "disconnected");
    let before =
        "--------- beginning of main\n".len() + (0..20).map(tick).map(|t| t.len()).sum::<usize>();
    assert_eq!(gap["inside"]["at_byte"], before);
    assert!(
        gap["inside"]["source"]
            .as_str()
            .unwrap()
            .ends_with("/snap-0001/seg-000001.log")
    );
    let calls = env.adb_calls();
    assert_read_only(&calls);
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.ends_with("logcat -v threadtime -b all"))
            .count(),
        2
    );
}

#[test]
fn a_device_that_does_not_come_back_ends_the_session() {
    let Some(env) = Env::new() else { return };
    std::fs::create_dir_all(&env.home).unwrap();
    let state = env
        .home
        .join("fake-adb-state")
        .to_string_lossy()
        .into_owned();
    let vars = [
        ("FAKE_ADB_DISCONNECT_AT", "5"),
        ("FAKE_ADB_GONE_MS", "600000"),
        ("FAKE_ADB_STATE", state.as_str()),
    ];
    let args = [
        "adb",
        "follow",
        "--adb",
        &env.adb,
        "--reconnect-timeout",
        "2s",
    ];
    let (code, out) = env.logscope(&args, &vars);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("device_lost"), "{out}");
    assert!(out.contains("gap Disconnected"), "{out}");
    let (code, out) = env.logscope(&["adb", "status", "live_zz", "--json"], &[]);
    assert_eq!(code, 1);
    assert_eq!(json_of(&out)["error"]["code"], "INVALID_QUERY");
    let (code, out) = env.logscope(&["adb", "status", "live_0123456789abcdef", "--json"], &[]);
    assert_eq!(code, 2);
    assert_eq!(json_of(&out)["error"]["code"], "NOT_FOUND");
}
