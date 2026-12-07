//! `fake-ssh`: a deterministic stand-in for OpenSSH's `ssh` in the M12.1 tests. It accepts
//! only LogScope's fixed options, a host and one of the remote scripts of ADR-0055, and
//! refuses anything else with exit code 2, so that a test can prove nothing else was sent.
//!
//! - A remote file `/a/b.log` is `FAKE_SSH_ROOT/a/b.log`, followed from its end by name, as
//!   `tail -F` does: an open file that shrank below the position read was truncated (read
//!   again from its start), and a path that now holds a smaller file than the one open was
//!   replaced (the new file is read from its start); `tail`'s notices go to stderr. The open
//!   file's size is read before the path's, so that an append in between is never taken for
//!   a replacement. The journal
//!   prints `FAKE_SSH_LINES` entries (default 20), one every 5 ms, then waits. Each entry has
//!   a `__CURSOR`; `--after-cursor` starts after the entry it names.
//! - The end of stdin ends the remote command, as the script's watchdog does: exit code 143.
//! - The clock probe answers with this machine's time plus `FAKE_SSH_CLOCK_MS` (default 0),
//!   to the nanosecond, and the UTC offset `FAKE_SSH_ZONE` (default `+0000`). Probes are not
//!   counted as calls below.
//! - `FAKE_SSH_EXIT=255`: the connection is refused before any output (exit code 255).
//! - `FAKE_SSH_DENY=1`: authentication fails, as with `BatchMode=yes` and no usable key
//!   (`Permission denied (publickey).`, exit code 255), the clock probe included.
//! - `FAKE_SSH_REFUSE=2,3`: these calls (counted in `FAKE_SSH_LOG` from 1) are refused;
//!   `FAKE_SSH_REFUSE_FROM=N`: every call from the Nth is.
//! - `FAKE_SSH_DROP_AFTER=N`: the connection is lost after N lines (exit code 255).
//! - `FAKE_SSH_EXIT_AFTER=N`: the remote command exits with code 1 after N lines.
//! - `FAKE_SSH_LOG`: a file every invocation's arguments are appended to, one line each,
//!   separated by tabs; then `opened` once a remote file is opened at its end.
//! - `FAKE_SSH_ENDED`: a file `ended` is appended to when stdin closes (the watchdog).
//! - `FAKE_SSH_SHELL=1`: the remote command runs through `sh -c`, as `sshd` runs it through
//!   the login shell, so the real script runs (POSIX systems).

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const OPTIONS: [&str; 9] = [
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=3",
];
const HEAD: &str = "sh -c 'exec 3<&0; ";
const TAIL: &str = " & p=$!; { cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; } 2>/dev/null & w=$!; exec 3<&-; wait $p; s=$?; kill $w 2>/dev/null; exit $s'";
const JOURNAL: &str = "journalctl --follow --output=json ";
const PROBE: &str = "sh -c 'date -u +%s.%N; read x; date -u +%s.%N; date +%z'";

/// The host's `date -u +%s.%N`.
fn host_time() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i128;
    let ms: i128 = std::env::var("FAKE_SSH_CLOCK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let t = now + ms * 1_000_000;
    format!("{}.{:09}", t / 1_000_000_000, t % 1_000_000_000)
}

fn env_number(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// One entry of `journalctl -o json`, as `fake-journalctl` prints it.
fn entry(i: u64) -> String {
    let (priority, message) = if i == 7 {
        ("3", format!("worker crashed: job {i} failed"))
    } else {
        ("6", format!("job {i} done"))
    };
    format!(
        "{{\"MESSAGE\":\"{message}\",\"__CURSOR\":\"s=1a2b;i={i:x};b=3c\",\"PRIORITY\":\"{priority}\",\"SYSLOG_IDENTIFIER\":\"worker\",\"_PID\":\"4100\",\"_SYSTEMD_UNIT\":\"worker.service\",\"__REALTIME_TIMESTAMP\":\"{}\"}}",
        1_795_165_800_000_000u64 + i * 250_000
    )
}

enum Remote {
    File(String),
    /// The journal, after the entry of this index.
    Journal {
        after: Option<u64>,
    },
}

/// The entry index in a cursor of `entry`.
fn cursor_index(cursor: &str) -> Option<u64> {
    let i = cursor.split(';').find_map(|part| part.strip_prefix("i="))?;
    u64::from_str_radix(i, 16).ok()
}

/// The remote command inside the fixed script, if the script is one of ADR-0055's.
fn remote(command: &str) -> Option<Remote> {
    let inner = command.strip_prefix(HEAD)?.strip_suffix(TAIL)?;
    if let Some(path) = inner
        .strip_prefix("tail -F -n 0 -- \"")
        .and_then(|p| p.strip_suffix('"'))
    {
        return (path.starts_with('/') && !path.contains(['"', '$', '`', '\\', '\'']))
            .then(|| Remote::File(path.into()));
    }
    let rest = inner.strip_prefix(JOURNAL)?;
    let (after, rest) = match rest.strip_prefix("--since=now --quiet") {
        Some(rest) => (None, rest),
        None => {
            let rest = rest.strip_prefix("--after-cursor=\"")?;
            let (cursor, rest) = rest.split_once('"')?;
            (Some(cursor_index(cursor)?), rest.strip_prefix(" --quiet")?)
        }
    };
    if rest.is_empty() {
        return Some(Remote::Journal { after });
    }
    let unit = rest.strip_prefix(" --unit=\"")?.strip_suffix('"')?;
    (!unit.is_empty() && !unit.contains(['"', '$', '`', '\\', '\'']))
        .then_some(Remote::Journal { after })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_SSH_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
    {
        let _ = writeln!(file, "{}", args.join("\t"));
    }
    let refuse = |why: &str| {
        let _ = writeln!(std::io::stderr(), "fake-ssh: refused ({why}): {args:?}");
        ExitCode::from(2)
    };
    if args.len() != 11 || args[..9] != OPTIONS {
        return refuse("options");
    }
    let host = &args[9];
    if std::env::var("FAKE_SSH_DENY").is_ok_and(|v| v == "1") {
        let _ = writeln!(std::io::stderr(), "{host}: Permission denied (publickey).");
        return ExitCode::from(255);
    }
    if args[10] == PROBE {
        if std::env::var("FAKE_SSH_EXIT").is_ok_and(|v| v == "255") {
            return ExitCode::from(255);
        }
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{}", host_time()).and_then(|()| out.flush());
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let zone = std::env::var("FAKE_SSH_ZONE").unwrap_or_else(|_| "+0000".into());
        let _ = writeln!(out, "{}\n{zone}", host_time()).and_then(|()| out.flush());
        return ExitCode::SUCCESS;
    }
    let Some(target) = remote(&args[10]) else {
        return refuse("remote command");
    };
    // This call's number, from 1.
    let call = std::env::var("FAKE_SSH_LOG")
        .ok()
        .and_then(|log| std::fs::read_to_string(log).ok())
        .map_or(1, |text| {
            text.lines()
                .filter(|l| l.starts_with("-T") && !l.ends_with(PROBE))
                .count()
        });
    let refused = std::env::var("FAKE_SSH_REFUSE")
        .is_ok_and(|v| v.split(',').any(|n| n.parse() == Ok(call)))
        || env_number("FAKE_SSH_REFUSE_FROM").is_some_and(|n| call as u64 >= n);
    if refused || std::env::var("FAKE_SSH_EXIT").is_ok_and(|v| v == "255") {
        let _ = writeln!(
            std::io::stderr(),
            "ssh: connect to host {host} port 22: Connection refused"
        );
        return ExitCode::from(255);
    }
    if std::env::var("FAKE_SSH_SHELL").is_ok_and(|v| v == "1") {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(&args[10])
            .status();
        return match status.ok().and_then(|s| s.code()) {
            Some(code) => ExitCode::from(code as u8),
            None => ExitCode::from(255),
        };
    }

    // The watchdog: the end of stdin ends the remote command.
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        if let Ok(path) = std::env::var("FAKE_SSH_ENDED")
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        {
            let _ = writeln!(file, "ended");
        }
        flag.store(true, Ordering::SeqCst);
    });
    let drop_after = env_number("FAKE_SSH_DROP_AFTER");
    let exit_after = env_number("FAKE_SSH_EXIT_AFTER");
    let mut out = std::io::stdout();
    let mut lines = 0u64;
    // Counts a written line; returns the exit code once the connection or the command ends.
    let mut counted = |n: u64| -> Option<ExitCode> {
        lines += n;
        if drop_after.is_some_and(|d| lines >= d) {
            let _ = writeln!(
                std::io::stderr(),
                "Connection to {host} closed by remote host."
            );
            return Some(ExitCode::from(255));
        }
        if exit_after.is_some_and(|d| lines >= d) {
            return Some(ExitCode::from(1));
        }
        None
    };
    match target {
        Remote::Journal { after } => {
            let total = env_number("FAKE_SSH_LINES").unwrap_or(20);
            for i in after.map_or(0, |a| a + 1)..total {
                if closed.load(Ordering::SeqCst) {
                    return ExitCode::from(143);
                }
                if writeln!(out, "{}", entry(i))
                    .and_then(|()| out.flush())
                    .is_err()
                {
                    return ExitCode::from(141);
                }
                if let Some(code) = counted(1) {
                    return code;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Remote::File(path) => {
            let root = PathBuf::from(std::env::var_os("FAKE_SSH_ROOT").unwrap_or_default());
            let local = root.join(path.trim_start_matches('/'));
            let mut file = loop {
                if closed.load(Ordering::SeqCst) {
                    return ExitCode::from(143);
                }
                match std::fs::File::open(&local) {
                    Ok(mut f) => {
                        let _ = f.seek(SeekFrom::End(0));
                        // Tells a test that lines appended from now on are followed.
                        if let Ok(log) = std::env::var("FAKE_SSH_LOG")
                            && let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(log)
                        {
                            let _ = writeln!(file, "opened");
                        }
                        break f;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            };
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                if closed.load(Ordering::SeqCst) {
                    return ExitCode::from(143);
                }
                let n = file.read(&mut buffer).unwrap_or(0);
                if n == 0 {
                    let position = file.stream_position().unwrap_or(0);
                    let open_len = file.metadata().map_or(0, |m| m.len());
                    if open_len < position {
                        let _ = writeln!(std::io::stderr(), "tail: {path}: file truncated");
                        let _ = file.seek(SeekFrom::Start(0));
                        continue;
                    }
                    if std::fs::metadata(&local).is_ok_and(|m| m.len() < open_len)
                        && let Ok(new) = std::fs::File::open(&local)
                    {
                        let _ = writeln!(
                            std::io::stderr(),
                            "tail: '{path}' has been replaced;  following new file"
                        );
                        file = new;
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                if out
                    .write_all(&buffer[..n])
                    .and_then(|()| out.flush())
                    .is_err()
                {
                    return ExitCode::from(141);
                }
                let newlines = buffer[..n].iter().filter(|&&b| b == b'\n').count() as u64;
                if let Some(code) = counted(newlines) {
                    return code;
                }
            }
        }
    }
    loop {
        if closed.load(Ordering::SeqCst) {
            return ExitCode::from(143);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
