//! Non-binding format hints derived from the command that produced an output (spec section
//! 11.4), the command profiles of M10f (ADR-0036). A hint only breaks ties: the content must
//! still score for the hinted format, and a format that matches clearly better wins (see
//! `FormatRegistry::select_with_hint`). Commands without a profile get no hint, and their
//! output is read by detection alone (generic text when nothing matches).

use super::cargo_json::CARGO_JSON_FORMAT_ID;
use super::ctest::CTEST_FORMAT_ID;
use super::diagnostics::DIAGNOSTICS_FORMAT_ID;
use super::ffmpeg::FFMPEG_FORMAT_ID;
use super::journald::JOURNALD_FORMAT_ID;
use super::libtest::LIBTEST_FORMAT_ID;
use super::logcat::LOGCAT_FORMAT_ID;
use super::winevt::WINEVT_FORMAT_ID;

/// Suggests a format for a command line given as an argv, or `None` if nothing is known.
/// Only the program's file name is used, so `/usr/bin/adb` and `adb.exe` match `adb`.
pub fn format_hint(argv: &[&str]) -> Option<&'static str> {
    let program = argv.first()?;
    let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let lower = file.to_ascii_lowercase();
    let name = [".exe", ".bat", ".cmd"]
        .iter()
        .find_map(|ext| lower.strip_suffix(ext))
        .unwrap_or(&lower);
    let args = &argv[1..];
    let has = |flag: &str| args.contains(&flag);
    // `--flag=value` or `--flag value`.
    let value_of = |flag: &str| {
        args.iter().enumerate().find_map(|(i, a)| {
            a.strip_prefix(flag)
                .and_then(|r| r.strip_prefix('='))
                .or_else(|| (*a == flag).then(|| args.get(i + 1).copied()).flatten())
        })
    };
    let json = |flag: &str| value_of(flag).is_some_and(|v| v.starts_with("json"));
    // The first argument that is neither an option nor a `+toolchain`: Cargo's subcommand.
    let subcommand = args
        .iter()
        .find(|a| !a.starts_with('-') && !a.starts_with('+'))
        .copied();
    match name {
        "adb" if args.contains(&"logcat") => Some(LOGCAT_FORMAT_ID),
        "logcat" => Some(LOGCAT_FORMAT_ID),
        "journalctl"
            if has("-o=json")
                || has("--output=json")
                || args
                    .windows(2)
                    .any(|w| matches!(w, ["-o" | "--output", "json"])) =>
        {
            Some(JOURNALD_FORMAT_ID)
        }
        "ffmpeg" | "ffprobe" => Some(FFMPEG_FORMAT_ID),
        "cargo" if json("--message-format") => Some(CARGO_JSON_FORMAT_ID),
        "cargo" => match subcommand? {
            "test" | "t" => Some(LIBTEST_FORMAT_ID),
            "build" | "b" | "check" | "c" | "clippy" | "rustc" | "doc" | "d" => {
                Some(DIAGNOSTICS_FORMAT_ID)
            }
            _ => None,
        },
        "rustc" if json("--error-format") => Some(CARGO_JSON_FORMAT_ID),
        "rustc" | "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++" | "cl" | "javac" | "cmake"
        | "ninja" | "gradle" | "gradlew" => Some(DIAGNOSTICS_FORMAT_ID),
        "ctest" => Some(CTEST_FORMAT_ID),
        "wevtutil"
            if args.iter().any(|a| {
                let a = a.to_ascii_lowercase();
                a == "/f:xml" || a == "/format:xml"
            }) =>
        {
            Some(WINEVT_FORMAT_ID)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::format_hint;

    #[test]
    fn recognises_known_commands() {
        assert_eq!(format_hint(&["adb", "logcat", "-d"]), Some("logcat"));
        assert_eq!(
            format_hint(&["/usr/bin/adb", "-s", "X", "logcat"]),
            Some("logcat")
        );
        assert_eq!(
            format_hint(&["C:\\tools\\adb.exe", "logcat"]),
            Some("logcat")
        );
        assert_eq!(format_hint(&["journalctl", "-o", "json"]), Some("journald"));
        assert_eq!(
            format_hint(&["ffmpeg", "-i", "in.mp4", "out.mkv"]),
            Some("ffmpeg")
        );
        assert_eq!(
            format_hint(&["journalctl", "--output=json"]),
            Some("journald")
        );
    }

    #[test]
    fn command_profiles() {
        for (argv, id) in [
            (&["cargo", "test", "--workspace"][..], "libtest"),
            (&["cargo", "+nightly", "build"], "diagnostics"),
            (&["cargo", "clippy", "--", "-D", "warnings"], "diagnostics"),
            (
                &["cargo", "build", "--message-format=json-render-diagnostics"],
                "cargo-json",
            ),
            (
                &["cargo", "check", "--message-format", "json"],
                "cargo-json",
            ),
            (&["rustc", "--error-format=json", "main.rs"], "cargo-json"),
            (&["rustc", "main.rs"], "diagnostics"),
            (&["/usr/bin/g++", "-c", "a.cpp"], "diagnostics"),
            (&["CL.EXE", "/c", "a.cpp"], "diagnostics"),
            (&[".\\gradlew.bat", "build"], "diagnostics"),
            (&["ninja", "-C", "build"], "diagnostics"),
            (&["ctest", "--output-on-failure"], "ctest"),
            (&["wevtutil", "qe", "System", "/c:10", "/f:xml"], "winevt"),
        ] {
            assert_eq!(format_hint(argv), Some(id), "{argv:?}");
        }
    }

    #[test]
    fn unknown_commands_have_no_hint() {
        assert_eq!(format_hint(&["adb", "devices"]), None);
        assert_eq!(format_hint(&["adb", "shell", "dumpsys", "battery"]), None);
        assert_eq!(format_hint(&["journalctl", "-b"]), None);
        assert_eq!(format_hint(&["cargo", "run"]), None);
        assert_eq!(format_hint(&["cargo"]), None);
        assert_eq!(format_hint(&["git", "diff"]), None);
        assert_eq!(format_hint(&["wevtutil", "qe", "System"]), None);
        assert_eq!(format_hint(&[]), None);
    }
}
