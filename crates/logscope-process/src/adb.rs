//! Read-only ADB source (M12, spec section 13.4): devices, explicit selection, device and
//! capability detection, and the fixed argument lists LogScope runs. Nothing here runs an
//! arbitrary shell command or clears a buffer: the only device commands are
//! `logcat -d -v threadtime` (with `-b all` when the device accepts it) and
//! `shell getprop <key>` for the keys of [`PROPERTIES`].
//!
//! Every command names its device with `-s <serial>`, which overrides `ANDROID_SERIAL`.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use logscope_model::{Error, Result};

/// Device properties read for the capture's conditions, as `(key, condition name)`.
pub const PROPERTIES: [(&str, &str); 5] = [
    ("ro.product.manufacturer", "manufacturer"),
    ("ro.product.model", "model"),
    ("ro.build.version.release", "android"),
    ("ro.build.version.sdk", "sdk"),
    ("ro.build.type", "build_type"),
];
/// Bounds of the small commands (device list, properties, probe).
const SMALL_TIMEOUT: Duration = Duration::from_secs(10);
const SMALL_MAX_BYTES: usize = 64 * 1024;
/// Bytes of the `-b all` probe read before it is stopped: one line is enough.
const PROBE_BYTES: usize = 4 * 1024;

/// A device listed by `adb devices -l`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    /// `device` (usable), `offline`, `unauthorized`, `recovery`, `sideload`...
    pub state: String,
    pub product: Option<String>,
    pub model: Option<String>,
    pub device: Option<String>,
    pub transport_id: Option<String>,
}

/// Parses `adb devices -l`: after the `List of devices attached` header, one device per line,
/// its serial, its state (possibly several words), then `key:value` fields. Unknown fields
/// are ignored.
pub fn parse_devices(text: &str) -> Vec<Device> {
    let mut out = Vec::new();
    let mut listed = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("List of devices attached") {
            listed = true;
            continue;
        }
        if !listed || line.is_empty() || line.starts_with('*') {
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(serial) = words.next() else {
            continue;
        };
        let mut device = Device {
            serial: serial.to_owned(),
            state: String::new(),
            product: None,
            model: None,
            device: None,
            transport_id: None,
        };
        let mut state = Vec::new();
        for word in words {
            match word.split_once(':') {
                Some(("product", v)) => device.product = Some(v.to_owned()),
                Some(("model", v)) => device.model = Some(v.to_owned()),
                Some(("device", v)) => device.device = Some(v.to_owned()),
                Some(("transport_id", v)) => device.transport_id = Some(v.to_owned()),
                // `usb:1-1` and other fields, or a link in a state's explanation.
                Some(_) if !state.is_empty() => {}
                _ => state.push(word),
            }
        }
        device.state = state.join(" ");
        out.push(device);
    }
    out
}

/// The device to read: the one named by `serial`, or the only attached device. It must be in
/// the `device` state.
pub fn select<'a>(devices: &'a [Device], serial: Option<&str>) -> Result<&'a Device> {
    let names = || {
        devices
            .iter()
            .map(|d| format!("{} ({})", d.serial, d.state))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let found = match serial {
        Some(s) => devices.iter().find(|d| d.serial == s).ok_or_else(|| {
            Error::NotFound(if devices.is_empty() {
                format!("device `{s}` is not attached (no device attached)")
            } else {
                format!("device `{s}` is not attached (attached: {})", names())
            })
        })?,
        None => match devices {
            [] => return Err(Error::NotFound("no device attached".into())),
            [only] => only,
            _ => {
                return Err(Error::InvalidQuery(format!(
                    "several devices are attached: choose one with --serial ({})",
                    names()
                )));
            }
        },
    };
    if found.state != "device" {
        return Err(Error::InvalidQuery(format!(
            "device `{}` is {}: it cannot be read until it is in the `device` state",
            found.serial, found.state
        )));
    }
    Ok(found)
}

/// `-s <serial> logcat -d -v threadtime [-b all]`: dumps the device's buffers and exits.
pub fn logcat_dump_args(serial: &str, all_buffers: bool) -> Vec<OsString> {
    let mut args: Vec<&str> = vec!["-s", serial, "logcat", "-d", "-v", "threadtime"];
    if all_buffers {
        args.extend(["-b", "all"]);
    }
    args.into_iter().map(OsString::from).collect()
}

/// The output of a small command.
#[derive(Debug, Clone)]
pub struct Small {
    /// Exit code; `None` when it was stopped (timeout or enough output) or killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Stopped after `max_bytes` of stdout.
    pub stopped: bool,
    pub timed_out: bool,
}

/// Runs `program args` with a closed stdin, reading at most `max_bytes` of stdout (the
/// program is stopped beyond) for at most `timeout`. Readers left blocked by a descendant
/// holding a pipe (the ADB server it may start) are abandoned.
pub fn run_small(
    program: &OsStr,
    args: &[OsString],
    max_bytes: usize,
    timeout: Duration,
) -> Result<Small> {
    #[cfg(windows)]
    let program: OsString = match crate::resolve_windows(
        program,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    ) {
        crate::Resolved::Program(p) => p.into_os_string(),
        crate::Resolved::Refused(reason) => return Err(Error::InvalidQuery(reason)),
    };
    let shown = program.to_string_lossy().into_owned();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Error::NotFound(format!(
                "`{shown}` not found: install the Android platform tools or give the adb path"
            )),
            _ => Error::io(&shown, e),
        })?;
    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Error::Internal("child pipes missing".into()));
    };
    let out_tx = tx.clone();
    std::thread::spawn(move || {
        let mut buf = vec![0; 8 * 1024];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 || out_tx.send((true, buf[..n].to_vec())).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = (&mut err).take(8 * 1024).read_to_end(&mut text);
        let _ = tx.send((false, text));
    });
    let deadline = Instant::now() + timeout;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (mut stopped, mut timed_out) = (false, false);
    let mut status = None;
    loop {
        while let Ok((is_out, bytes)) = rx.try_recv() {
            if is_out {
                stdout.extend_from_slice(&bytes);
            } else {
                stderr = bytes;
            }
        }
        if stdout.len() >= max_bytes {
            stdout.truncate(max_bytes);
            stopped = true;
            break;
        }
        if let Some(s) = child.try_wait().map_err(|e| Error::io(&shown, e))? {
            status = Some(s);
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // What the readers still hold, without waiting for a descendant to close the pipes.
    let grace = Instant::now() + Duration::from_millis(300);
    while let Ok((is_out, bytes)) = rx.recv_timeout(grace.saturating_duration_since(Instant::now()))
    {
        if is_out {
            if !stopped {
                stdout.extend_from_slice(&bytes);
            }
        } else {
            stderr = bytes;
        }
    }
    stdout.truncate(max_bytes);
    Ok(Small {
        code: status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
        stopped,
        timed_out,
    })
}

fn failure(what: &str, s: &Small) -> Error {
    let detail = if s.timed_out {
        "timed out".to_owned()
    } else {
        match s.stderr.lines().next() {
            Some(line) if !line.is_empty() => line.to_owned(),
            _ => format!("exit code {:?}", s.code),
        }
    };
    Error::io(what, std::io::Error::other(detail))
}

/// The attached devices (`adb devices -l`).
pub fn devices(adb: &OsStr) -> Result<Vec<Device>> {
    let s = run_small(
        adb,
        &["devices".into(), "-l".into()],
        SMALL_MAX_BYTES,
        SMALL_TIMEOUT,
    )?;
    if s.code != Some(0) {
        return Err(failure("adb devices", &s));
    }
    Ok(parse_devices(&s.stdout))
}

/// What LogScope found out about a device before reading it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// Properties of [`PROPERTIES`] that have a value, as `(condition name, value)`.
    pub properties: Vec<(&'static str, String)>,
    /// The device accepts `logcat -b all`.
    pub all_buffers: bool,
}

/// Reads the properties of [`PROPERTIES`] and probes `logcat -b all` with a dump stopped
/// after its first bytes. A device that refuses `-b all` is read with its default buffers.
pub fn capabilities(adb: &OsStr, serial: &str) -> Result<Capabilities> {
    let mut caps = Capabilities::default();
    for (key, name) in PROPERTIES {
        let args: Vec<OsString> = ["-s", serial, "shell", "getprop", key]
            .into_iter()
            .map(OsString::from)
            .collect();
        let s = run_small(adb, &args, 1024, SMALL_TIMEOUT)?;
        if s.code != Some(0) {
            return Err(failure("adb shell getprop", &s));
        }
        let value = s.stdout.trim();
        if !value.is_empty() {
            caps.properties.push((name, value.to_owned()));
        }
    }
    let probe = run_small(
        adb,
        &logcat_dump_args(serial, true),
        PROBE_BYTES,
        SMALL_TIMEOUT,
    )?;
    caps.all_buffers = probe.code == Some(0) || (probe.stopped && !probe.stdout.is_empty());
    Ok(caps)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "* daemon not running; starting now at tcp:5037\n\
* daemon started successfully\n\
List of devices attached\n\
emulator-5556          device product:sdk_google_phone_x86_64 model:Android_SDK_built_for_x86_64 device:generic_x86_64 transport_id:1\n\
0a388e93               device usb:1-1 product:razor model:Nexus_7 device:flo transport_id:2\n\
R58M12ABCDE            unauthorized usb:1-2 transport_id:3\n\
192.168.1.20:5555      offline transport_id:4\n\
\n";

    #[test]
    fn devices_listing() {
        let d = parse_devices(LISTING);
        assert_eq!(d.len(), 4);
        assert_eq!(d[0].serial, "emulator-5556");
        assert_eq!(d[0].state, "device");
        assert_eq!(d[0].model.as_deref(), Some("Android_SDK_built_for_x86_64"));
        assert_eq!(d[1].device.as_deref(), Some("flo"));
        assert_eq!(d[2].state, "unauthorized");
        assert_eq!(d[3].serial, "192.168.1.20:5555");
        assert_eq!(d[3].transport_id.as_deref(), Some("4"));
        // The short form: serial, a tab, the state.
        let short = parse_devices("List of devices attached\nemulator-5554\tdevice\n");
        assert_eq!(
            (short[0].serial.as_str(), short[0].state.as_str()),
            ("emulator-5554", "device")
        );
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }

    #[test]
    fn explicit_selection() {
        let d = parse_devices(LISTING);
        assert_eq!(select(&d, Some("0a388e93")).unwrap().serial, "0a388e93");
        let several = select(&d, None).unwrap_err();
        assert_eq!(several.code(), "INVALID_QUERY");
        assert!(several.to_string().contains("emulator-5556 (device)"));
        assert_eq!(select(&d, Some("missing")).unwrap_err().code(), "NOT_FOUND");
        assert!(
            select(&d, Some("R58M12ABCDE"))
                .unwrap_err()
                .to_string()
                .contains("unauthorized")
        );
        assert_eq!(select(&d[..1], None).unwrap().serial, "emulator-5556");
        assert_eq!(select(&[], None).unwrap_err().code(), "NOT_FOUND");
    }

    #[test]
    fn dump_arguments_are_fixed() {
        let args = logcat_dump_args("emulator-5554", true);
        assert_eq!(
            args,
            [
                "-s",
                "emulator-5554",
                "logcat",
                "-d",
                "-v",
                "threadtime",
                "-b",
                "all"
            ]
        );
        assert!(!logcat_dump_args("x", false).iter().any(|a| a == "-b"));
        assert!(!args.iter().any(|a| a == "-c" || a == "--clear"));
    }
}
