//! M12 item 1 through the binaries: the read-only ADB source, against `fake-adb` (which
//! refuses every command LogScope must not run). Device listing, explicit selection,
//! capability detection with the fallback to the default buffers, and a dump captured and
//! indexed as logcat with the device's properties as conditions.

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

    fn logscope(&self, args: &[&str], vars: &[(&str, &str)]) -> (i32, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logscope"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("CLAUDE_PROJECT_DIR", &self.project)
            .env("LOGSCOPE_HOME", &self.home)
            .env("LOGSCOPE_CONFIG", self.home.join("no-config.toml"))
            .env("LOGSCOPE_PROFILES_DIR", self.home.join("no-profiles"))
            .env("FAKE_ADB_LOG", &self.argv_log)
            .env_remove("FAKE_ADB_DEVICES")
            .env_remove("FAKE_ADB_NO_ALL")
            .env_remove("FAKE_ADB_LINES")
            .env_remove("ANDROID_SERIAL");
        for (k, v) in vars {
            command.env(k, v);
        }
        let out = command.output().expect("run logscope");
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
                    || call.ends_with(" logcat -d -v threadtime -b all")));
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
