//! M5.1 acceptance for the capture engine (`logscope-process`), driven by the deterministic
//! fixtures: captured bytes match the frozen digests of a native run, the wrapper exit code
//! matches the native one, and limits (quota, timeout, cancellation, signals, descendants)
//! never deadlock nor fake a success.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use logscope_model::CancelToken;
use logscope_model::process::ProcessOutcome;
use logscope_process::{RunOptions, RunResult, run};
use sha2::{Digest, Sha256};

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

fn expected() -> BTreeMap<String, (String, u64, String, u64)> {
    let text = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("expected-sha256.txt"),
    )
    .unwrap();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (
                f[0].to_owned(),
                (
                    f[1].to_owned(),
                    f[2].parse().unwrap(),
                    f[3].to_owned(),
                    f[4].parse().unwrap(),
                ),
            )
        })
        .collect()
}

fn sha256_file(path: &PathBuf) -> String {
    Sha256::digest(std::fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn options(dir: &tempfile::TempDir, args: &[&str]) -> RunOptions {
    RunOptions {
        program: env!("CARGO_BIN_EXE_fixture-cmd").into(),
        args: args.iter().map(Into::into).collect(),
        spool_dir: dir.path().to_path_buf(),
        timeout: None,
        max_stream_bytes: 64 << 20,
        grace: Duration::from_millis(500),
    }
}

fn capture(args: &[&str]) -> (tempfile::TempDir, RunResult) {
    let dir = tempfile::tempdir().unwrap();
    let result = run(&options(&dir, args), &CancelToken::new()).unwrap();
    (dir, result)
}

#[test]
fn captured_bytes_and_exit_codes_match_native_runs() {
    let expected = expected();
    for (name, args, code) in CASES {
        let (_dir, r) = capture(args);
        let (out_sha, out_len, err_sha, err_len) = &expected[*name];
        assert_eq!(r.exit_code(), *code, "{name}");
        assert_eq!(r.outcome, ProcessOutcome::Exited { code: *code }, "{name}");
        assert_eq!(r.stdout.captured, *out_len, "{name} stdout");
        assert_eq!(r.stderr.captured, *err_len, "{name} stderr");
        assert_eq!(&sha256_file(&r.stdout.path), out_sha, "{name} stdout bytes");
        assert_eq!(&sha256_file(&r.stderr.path), err_sha, "{name} stderr bytes");
        assert!(r.stdout.complete() && r.stderr.complete(), "{name}");
    }
}

#[test]
fn interleaved_streams_share_one_receive_sequence() {
    let (_dir, r) = capture(&["interleave", "--lines", "200"]);
    let (o, e) = (&r.stdout, &r.stderr);
    assert!(o.chunks > 0 && e.chunks > 0);
    let total = o.chunks + e.chunks;
    let last = o.last_receive_seq.unwrap().max(e.last_receive_seq.unwrap());
    assert_eq!(last + 1, total, "one global sequence across both streams");
}

#[test]
fn missing_program_is_127_and_nothing_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(&dir, &[]);
    o.program = "logscope-no-such-program-for-tests".into();
    let r = run(&o, &CancelToken::new()).unwrap();
    assert_eq!(r.exit_code(), 127);
    assert!(matches!(r.outcome, ProcessOutcome::FailedToStart { .. }));
}

#[test]
fn spool_failure_prevents_the_launch() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(&dir, &["exit", "--code", "0"]);
    o.spool_dir = dir.path().join("does-not-exist");
    assert!(run(&o, &CancelToken::new()).is_err());
}

#[test]
fn timeout_stops_the_process_and_keeps_what_was_captured() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(&dir, &["slow", "--lines", "200", "--interval-ms", "50"]);
    o.timeout = Some(Duration::from_millis(400));
    let started = Instant::now();
    let r = run(&o, &CancelToken::new()).unwrap();
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(r.exit_code(), 124);
    assert!(matches!(
        r.outcome,
        ProcessOutcome::TimedOut { after_ms: 400 }
    ));
    assert!(
        r.stdout.captured > 0,
        "ticks written before the timeout are kept"
    );
}

#[test]
fn cancellation_is_130() {
    let dir = tempfile::tempdir().unwrap();
    let o = options(&dir, &["slow", "--lines", "200", "--interval-ms", "50"]);
    let cancel = CancelToken::new();
    let c = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c.cancel();
    });
    let r = run(&o, &cancel).unwrap();
    assert_eq!(r.outcome, ProcessOutcome::Cancelled);
    assert_eq!(r.exit_code(), 130);
}

#[test]
fn quota_drains_without_blocking_and_reports_the_loss() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(&dir, &["flood", "--bytes", "1048576", "--stream", "both"]);
    o.max_stream_bytes = 100_000;
    let r = run(&o, &CancelToken::new()).unwrap();
    assert_eq!(r.exit_code(), 0, "the command itself succeeded");
    for s in [&r.stdout, &r.stderr] {
        assert_eq!(s.captured, 100_000);
        assert_eq!(s.emitted, 1_048_576);
        assert!(!s.complete());
        assert_eq!(s.missing[0].start, 100_000);
        assert_eq!(std::fs::metadata(&s.path).unwrap().len(), 100_000);
    }
}

#[cfg(unix)]
#[test]
fn signals_give_128_plus_n() {
    let (_dir, r) = capture(&["abort"]);
    assert!(
        matches!(&r.outcome, ProcessOutcome::Signaled { signal: 6, description } if description == "SIGABRT"),
        "{:?}",
        r.outcome
    );
    assert_eq!(r.exit_code(), 134);
    assert!(r.stdout.captured > 0);
}

#[cfg(windows)]
#[test]
fn windows_abort_is_reported_with_its_status() {
    let (_dir, r) = capture(&["abort"]);
    let ProcessOutcome::Exited { code } = r.outcome else {
        panic!("{:?}", r.outcome)
    };
    assert_eq!(code as u32, 0xC000_0409);
    assert_eq!(
        logscope_process::windows_status_name(code),
        Some("STATUS_STACK_BUFFER_OVERRUN (fail fast, abort)")
    );
    assert!(r.stdout.captured > 0);
}

fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }
}

#[test]
fn no_descendant_survives_the_run() {
    let dir = tempfile::tempdir().unwrap();
    // The descendant would write for a minute.
    let o = options(&dir, &["orphan", "--lines", "600"]);
    let r = run(&o, &CancelToken::new()).unwrap();
    let stderr = std::fs::read_to_string(&r.stderr.path).unwrap();
    let pid: u32 = stderr
        .trim()
        .strip_prefix("orphan pid ")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("{stderr:?}"));
    // A killed process may take a moment to disappear (zombie reaping on Unix).
    let gone = (0..30).any(|_| {
        if alive(pid) {
            std::thread::sleep(Duration::from_millis(100));
            false
        } else {
            true
        }
    });
    assert!(gone, "descendant {pid} outlived the run");
    let len = std::fs::metadata(&r.stdout.path).unwrap().len();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        std::fs::metadata(&r.stdout.path).unwrap().len(),
        len,
        "nothing writes to the spool after the run"
    );
}

#[test]
fn descendants_holding_the_output_never_block() {
    let dir = tempfile::tempdir().unwrap();
    let o = options(&dir, &["orphan", "--lines", "40"]);
    let started = Instant::now();
    let r = run(&o, &CancelToken::new()).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(r.exit_code(), 0);
    assert!(
        !r.stdout.complete(),
        "a capture cut by descendants is not presented as complete"
    );
}
