//! Outcome line of recognised test and build commands (spec M8.1, ADR-0024): pass and fail
//! counts, the first failing tests and the files of located diagnostics, read from the
//! command's own summary lines. Only Cargo's human output is recognised; any other command
//! gets no outcome line. Full parsing of build and test outputs is M10e.

use std::io::{BufRead, BufReader};
use std::path::Path;

const CARGO_SUBCOMMANDS: [&str; 4] = ["test", "build", "check", "clippy"];
const MAX_NAMES: usize = 5;
const MAX_FILES: usize = 5;

/// Whether the command's output is summarised: `cargo test|build|check|clippy`, possibly
/// after a `+toolchain` or flags.
pub fn recognised(program: &str, args: &[String]) -> bool {
    let stem = Path::new(program)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase());
    stem.as_deref() == Some("cargo")
        && args
            .iter()
            .find(|a| !a.starts_with('+') && !a.starts_with('-'))
            .is_some_and(|s| CARGO_SUBCOMMANDS.contains(&s.as_str()))
}

#[derive(Debug, Default)]
struct Tally {
    test_runs: u64,
    passed: u64,
    failed: u64,
    ignored: u64,
    failing: Vec<String>,
    failing_total: u64,
    errors: u64,
    warnings: u64,
    /// Diagnostic count per file, in order of first appearance.
    files: Vec<(String, u64)>,
    /// Kind and text of the diagnostic whose location is expected next (`true` for an error).
    pending: Option<(bool, String)>,
    /// First located error (or warning when there is no error), with its location.
    first: Option<(bool, String)>,
}

impl Tally {
    fn line(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line.strip_prefix("test result: ") {
            // `test result: ok. 3 passed; 1 failed; 0 ignored; 0 measured; ...`
            self.test_runs += 1;
            for part in rest.split(';') {
                let words: Vec<&str> = part.split_whitespace().collect();
                if let [.., n, what] = words.as_slice()
                    && let Ok(n) = n.parse::<u64>()
                {
                    match *what {
                        "passed" => self.passed += n,
                        "failed" => self.failed += n,
                        "ignored" => self.ignored += n,
                        _ => {}
                    }
                }
            }
            return;
        }
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
        {
            self.failing_total += 1;
            if self.failing.len() < MAX_NAMES {
                self.failing.push(name.to_owned());
            }
            return;
        }
        for (prefix, is_error) in [("error", true), ("warning", false)] {
            if let Some(rest) = line.strip_prefix(prefix)
                && (rest.starts_with(':') || rest.starts_with('['))
            {
                self.pending = Some((is_error, line.to_owned()));
                return;
            }
        }
        let indented = line.starts_with([' ', '\t']);
        if indented
            && let Some(location) = line.trim_start().strip_prefix("--> ")
            && let Some((is_error, text)) = self.pending.take()
        {
            if self.first.as_ref().is_none_or(|(e, _)| is_error && !e) {
                self.first = Some((is_error, format!("{text} at {location}")));
            }
            // `src/lib.rs:3:5`: drop the line and column.
            let file = location.rsplitn(3, ':').last().unwrap_or(location);
            if is_error {
                self.errors += 1;
            } else {
                self.warnings += 1;
            }
            match self.files.iter_mut().find(|(f, _)| f == file) {
                Some((_, n)) => *n += 1,
                None => self.files.push((file.to_owned(), 1)),
            }
            return;
        }
        if !indented && !line.is_empty() {
            self.pending = None;
        }
    }

    fn render(mut self) -> Option<String> {
        let mut parts = Vec::new();
        if self.test_runs > 0 {
            let mut s = format!("tests {} passed, {} failed", self.passed, self.failed);
            if self.ignored > 0 {
                s.push_str(&format!(", {} ignored", self.ignored));
            }
            if !self.failing.is_empty() {
                s.push_str(&format!("; failing: {}", self.failing.join(", ")));
                let more = self.failing_total - self.failing.len() as u64;
                if more > 0 {
                    s.push_str(&format!(" (+{more} more)"));
                }
            }
            parts.push(s);
        }
        if self.errors + self.warnings > 0 {
            self.files.sort_by_key(|f| std::cmp::Reverse(f.1));
            let shown: Vec<String> = self
                .files
                .iter()
                .take(MAX_FILES)
                .map(|(f, n)| format!("{f} ({n})"))
                .collect();
            let counts: Vec<String> = [(self.errors, "error(s)"), (self.warnings, "warning(s)")]
                .into_iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, what)| format!("{n} {what}"))
                .collect();
            let mut s = format!("{} in {}", counts.join(", "), shown.join(", "));
            if self.files.len() > MAX_FILES {
                s.push_str(&format!(" (+{} more files)", self.files.len() - MAX_FILES));
            }
            if let Some((is_error, text)) = &self.first {
                let label = if *is_error {
                    "first error"
                } else {
                    "first warning"
                };
                s.push_str(&format!("; {label}: {text}"));
            }
            parts.push(s);
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// Outcome line of a recognised command, from its captured streams; `None` otherwise.
pub fn summarize(program: &str, args: &[String], streams: &[&Path]) -> Option<String> {
    if !recognised(program, args) {
        return None;
    }
    let mut tally = Tally::default();
    let mut buf = Vec::new();
    for path in streams {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        tally.pending = None;
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => tally.line(&String::from_utf8_lossy(&buf)),
            }
        }
    }
    tally.render()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(text: &str) -> Option<String> {
        let mut t = Tally::default();
        for line in text.lines() {
            t.line(line);
        }
        t.render()
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recognises_cargo_subcommands_only() {
        assert!(recognised("cargo", &words(&["test", "-p", "core"])));
        assert!(recognised("cargo.exe", &words(&["+stable", "clippy"])));
        assert!(recognised("/usr/bin/cargo", &words(&["-q", "build"])));
        assert!(!recognised("cargo", &words(&["run"])));
        assert!(!recognised("cargo", &words(&[])));
        assert!(!recognised("pytest", &words(&["test"])));
    }

    #[test]
    fn test_results_are_summed_with_failing_names() {
        let out = "running 3 tests\n\
            test a::ok ... ok\n\
            test a::broken ... FAILED\n\
            test a::slow ... ignored\n\
            \n\
            test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\
            \n\
            running 2 tests\n\
            test src/lib.rs - doc (line 3) ... FAILED\n\
            test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s\n";
        assert_eq!(
            tally(out).unwrap(),
            "tests 2 passed, 2 failed, 1 ignored; failing: a::broken, src/lib.rs - doc (line 3)"
        );
        assert_eq!(
            tally("test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s").unwrap(),
            "tests 12 passed, 0 failed"
        );
    }

    #[test]
    fn located_diagnostics_are_grouped_by_file() {
        let out = "   Compiling demo v0.1.0\n\
            warning: unused variable: `x`\n \
            --> src/lib.rs:2:9\n  \
            |\n\
            error[E0425]: cannot find value `y` in this scope\n \
            --> src/main.rs:4:5\n\
            error[E0308]: mismatched types\n  \
            --> src/lib.rs:7:1\n\
            warning: `demo` (lib) generated 1 warning\n\
            error: could not compile `demo` (bin \"demo\") due to 2 previous errors\n";
        assert_eq!(
            tally(out).unwrap(),
            "2 error(s), 1 warning(s) in src/lib.rs (2), src/main.rs (1); first error: error[E0425]: cannot find value `y` in this scope at src/main.rs:4:5"
        );
    }

    #[test]
    fn unrelated_output_gives_nothing() {
        assert!(
            tally("hello\nerror log line without location\n --> not after a diagnostic\n")
                .is_none()
        );
    }
}
