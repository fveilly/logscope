//! `fake-adb`: a deterministic stand-in for `adb` in the M12 tests. It answers only the
//! commands LogScope may run, and refuses the others with exit code 2, so that a test can
//! prove nothing else was attempted.
//!
//! - `FAKE_ADB_DEVICES`: `serial=state[=model]` items separated by `,` (default
//!   `emulator-5554=device=sdk_gphone64`); `none` for no device.
//! - `FAKE_ADB_NO_ALL=1`: `logcat -b all` is refused, as by a device without that buffer.
//! - `FAKE_ADB_LINES`: number of log lines of a dump (default 40).
//! - `FAKE_ADB_LOG`: a file every invocation's arguments are appended to.

use std::io::Write;
use std::process::ExitCode;

struct Device {
    serial: String,
    state: String,
    model: String,
}

fn devices() -> Vec<Device> {
    let spec = std::env::var("FAKE_ADB_DEVICES")
        .unwrap_or_else(|_| "emulator-5554=device=sdk_gphone64".into());
    if spec == "none" {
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
