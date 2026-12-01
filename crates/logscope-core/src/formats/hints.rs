//! Non-binding format hints derived from the command that produced an output (spec section
//! 11.4). A hint only breaks ties: the content must still score for the hinted format, and a
//! format that matches clearly better wins (see `FormatRegistry::select_with_hint`).

use super::ffmpeg::FFMPEG_FORMAT_ID;
use super::journald::JOURNALD_FORMAT_ID;
use super::logcat::LOGCAT_FORMAT_ID;

/// Suggests a format for a command line given as an argv, or `None` if nothing is known.
/// Only the program's file name is used, so `/usr/bin/adb` and `adb.exe` match `adb`.
pub fn format_hint(argv: &[&str]) -> Option<&'static str> {
    let program = argv.first()?;
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .trim_end_matches(".exe");
    let args = &argv[1..];
    let has = |flag: &str| args.contains(&flag);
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
    fn unknown_commands_have_no_hint() {
        assert_eq!(format_hint(&["adb", "devices"]), None);
        assert_eq!(format_hint(&["journalctl", "-b"]), None);
        assert_eq!(format_hint(&["cargo", "test"]), None);
        assert_eq!(format_hint(&[]), None);
    }
}
