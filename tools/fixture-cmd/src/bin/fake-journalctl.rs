//! `fake-journalctl`: a deterministic stand-in for `journalctl` in the M12 tests. It answers
//! only `--follow --output=json --since=now --quiet`, and refuses any other arguments with
//! exit code 2, so that a test can prove nothing else was attempted.
//!
//! - `FAKE_JOURNAL_LINES` entries (default 20), one every `FAKE_JOURNAL_MS` ms (default 5),
//!   then it waits until it is killed, as `journalctl --follow` does. Entry 7 is an error.
//! - `FAKE_JOURNAL_EXIT=1`: it exits with code 1 after the entries instead.
//! - `FAKE_JOURNAL_LOG`: a file every invocation's arguments are appended to.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// One entry of `journalctl -o json`; times 250 ms apart.
fn entry(i: u64) -> String {
    let (priority, message) = if i == 7 {
        ("3", format!("worker crashed: job {i} failed"))
    } else {
        ("6", format!("job {i} done"))
    };
    format!(
        "{{\"MESSAGE\":\"{message}\",\"PRIORITY\":\"{priority}\",\"SYSLOG_IDENTIFIER\":\"worker\",\"_PID\":\"4100\",\"_SYSTEMD_UNIT\":\"worker.service\",\"__REALTIME_TIMESTAMP\":\"{}\"}}",
        1_795_165_800_000_000u64 + i * 250_000
    )
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_JOURNAL_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
    {
        let _ = writeln!(file, "{}", args.join(" "));
    }
    if args != ["--follow", "--output=json", "--since=now", "--quiet"] {
        let _ = writeln!(std::io::stderr(), "fake-journalctl: refused: {args:?}");
        return ExitCode::from(2);
    }
    let lines = env_number("FAKE_JOURNAL_LINES", 20);
    let pause = Duration::from_millis(env_number("FAKE_JOURNAL_MS", 5));
    let mut out = std::io::stdout().lock();
    for i in 0..lines {
        if writeln!(out, "{}", entry(i))
            .and_then(|()| out.flush())
            .is_err()
        {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(pause);
    }
    drop(out);
    if std::env::var("FAKE_JOURNAL_EXIT").is_ok_and(|v| v == "1") {
        return ExitCode::from(1);
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
