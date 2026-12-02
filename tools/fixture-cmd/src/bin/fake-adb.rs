//! `fake-adb`: a deterministic stand-in for `adb` in the M12 tests. It answers only the
//! commands LogScope may run, and refuses the others with exit code 2, so that a test can
//! prove nothing else was attempted.
//!
//! - `FAKE_ADB_DEVICES`: `serial=state[=model]` items separated by `,` (default
//!   `emulator-5554=device=sdk_gphone64`); `none` for no device.
//! - `FAKE_ADB_NO_ALL=1`: `logcat -b all` is refused, as by a device without that buffer.
//! - `FAKE_ADB_LINES`: number of log lines of a dump (default 40).
//! - `FAKE_ADB_LOG`: a file every invocation's arguments are appended to.
//!
//! Following (`logcat -v threadtime` without `-d`):
//! - `FAKE_ADB_FOLLOW_LINES` lines (default 30), one every `FAKE_ADB_FOLLOW_MS` ms (default
//!   5), then it waits until it is killed, as logcat does.
//! - `FAKE_ADB_DISCONNECT_AT=N` with `FAKE_ADB_STATE=<file>`: the first follow exits with
//!   code 1 after N lines, and the device is gone for `FAKE_ADB_GONE_MS` (default 1500). The
//!   next follow replays the whole buffer (the N lines again) before going on.

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn env_number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// The state file: `gone_until=<ms>` after the disconnection.
fn gone_until() -> Option<u128> {
    let path = std::env::var_os("FAKE_ADB_STATE")?;
    let text = std::fs::read_to_string(path).ok()?;
    text.trim().strip_prefix("gone_until=")?.parse().ok()
}

/// One followed line; its time is 10 ms after the previous one.
fn follow_line(i: u64) -> String {
    let ms = i * 10;
    format!(
        "11-20 10:{:02}:{:02}.{:03}  2000  2001 I Live    : tick {i}",
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn follow() -> ExitCode {
    let lines = env_number("FAKE_ADB_FOLLOW_LINES", 30);
    let pause = Duration::from_millis(env_number("FAKE_ADB_FOLLOW_MS", 5));
    let disconnect_at = std::env::var_os("FAKE_ADB_STATE")
        .filter(|_| gone_until().is_none())
        .and(std::env::var("FAKE_ADB_DISCONNECT_AT").ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut out = std::io::stdout().lock();
    if writeln!(out, "--------- beginning of main").is_err() {
        return ExitCode::SUCCESS;
    }
    for i in 0..lines {
        if Some(i) == disconnect_at {
            let _ = out.flush();
            if let Some(path) = std::env::var_os("FAKE_ADB_STATE") {
                let until = now_ms() + u128::from(env_number("FAKE_ADB_GONE_MS", 1500));
                let _ = std::fs::write(path, format!("gone_until={until}"));
            }
            let _ = writeln!(std::io::stderr(), "error: device offline");
            return ExitCode::from(1);
        }
        if writeln!(out, "{}", follow_line(i))
            .and_then(|()| out.flush())
            .is_err()
        {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(pause);
    }
    drop(out);
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

struct Device {
    serial: String,
    state: String,
    model: String,
}

fn devices() -> Vec<Device> {
    let spec = std::env::var("FAKE_ADB_DEVICES")
        .unwrap_or_else(|_| "emulator-5554=device=sdk_gphone64".into());
    if spec == "none" || gone_until().is_some_and(|until| now_ms() < until) {
        return Vec::new();
    }
    spec.split(',')
        .map(|item| {
            let mut parts = item.split('=');
            Device {
                serial: parts.next().unwrap_or_default().to_owned(),
                state: parts.next().unwrap_or("device").to_owned(),
                model: parts.next().unwrap_or("phone").to_owned(),
            }
        })
        .collect()
}

fn refuse(args: &[String]) -> ExitCode {
    let _ = writeln!(std::io::stderr(), "fake-adb: refused: {}", args.join(" "));
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("FAKE_ADB_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
    {
        let _ = writeln!(file, "{}", args.join(" "));
    }
    let devices = devices();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["devices", "-l"] => {
            let _ = writeln!(std::io::stdout(), "List of devices attached");
            for (i, d) in devices.iter().enumerate() {
                if d.state == "device" {
                    let _ = writeln!(
                        std::io::stdout(),
                        "{:<22} device product:{m} model:{m} device:{m} transport_id:{}",
                        d.serial,
                        i + 1,
                        m = d.model
                    );
                } else {
                    let _ = writeln!(
                        std::io::stdout(),
                        "{:<22} {} transport_id:{}",
                        d.serial,
                        d.state,
                        i + 1
                    );
                }
            }
            let _ = writeln!(std::io::stdout());
            ExitCode::SUCCESS
        }
        ["-s", serial, rest @ ..] => {
            let Some(device) = devices
                .iter()
                .find(|d| d.serial == *serial && d.state == "device")
            else {
                let _ = writeln!(std::io::stderr(), "adb: device '{serial}' not found");
                return ExitCode::from(1);
            };
            match rest {
                ["shell", "getprop", key] => {
                    let value = match *key {
                        "ro.product.manufacturer" => "Google",
                        "ro.product.model" => device.model.as_str(),
                        "ro.build.version.release" => "15",
                        "ro.build.version.sdk" => "35",
                        "ro.build.type" => "user",
                        _ => "",
                    };
                    let _ = writeln!(std::io::stdout(), "{value}");
                    ExitCode::SUCCESS
                }
                ["logcat", "-v", "threadtime"] | ["logcat", "-v", "threadtime", "-b", "all"] => {
                    follow()
                }
                ["logcat", "-d", "-v", "threadtime", buffers @ ..] => {
                    let all = match buffers {
                        [] => false,
                        ["-b", "all"] => true,
                        _ => return refuse(&args),
                    };
                    if all && std::env::var_os("FAKE_ADB_NO_ALL").is_some() {
                        let _ = writeln!(std::io::stderr(), "unknown buffer all");
                        return ExitCode::from(1);
                    }
                    let lines: u32 = std::env::var("FAKE_ADB_LINES")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(40);
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "--------- beginning of main");
                    for i in 0..lines {
                        let (level, tag, message) = match i % 20 {
                            7 => (
                                "W",
                                "MediaCodec",
                                format!(
                                    "dequeueOutputBuffer timed out after 1000ms (no input queued) #{i}"
                                ),
                            ),
                            13 if all => {
                                ("E", "DrmPlugin", format!("no key for session 7f3a{i:02}"))
                            }
                            _ => ("I", "Player", format!("frame rendered pts={}", i * 33)),
                        };
                        if writeln!(
                            out,
                            "11-20 10:{:02}:{:02}.000  1000  1001 {level} {tag:<8}: {message}",
                            i / 60 % 60,
                            i % 60
                        )
                        .is_err()
                        {
                            // The reader stopped (a probe): like logcat, end quietly.
                            return ExitCode::SUCCESS;
                        }
                    }
                    ExitCode::SUCCESS
                }
                _ => refuse(&args),
            }
        }
        _ => refuse(&args),
    }
}
