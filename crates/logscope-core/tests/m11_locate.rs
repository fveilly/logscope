//! M11: from a log message to its logging statement, in Kotlin, Java, C, C++ and Rust.

use std::path::{Path, PathBuf};

use logscope_core::code::CodeQuery;
use logscope_core::code::locate::{CandidateKind, Confidence, LogLine, Resolution, locate};
use logscope_core::code::statement::TemplateMatch;
use logscope_model::{CancelToken, Severity};

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn project() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    write(
        &root,
        "app/src/main/kotlin/PlayerNet.kt",
        r#"package com.example.player

import android.util.Log

class PlayerNet {
    companion object {
        private const val TAG = "Cronet"
    }

    // Request failed url= is logged once per attempt.
    fun onFailure(url: String, error: String, ms: Long, attempt: Int) {
        Log.w(TAG, "Request failed url=$url $error after ${ms}ms retry=$attempt/3")
    }
}
"#,
    );
    write(
        &root,
        "app/src/test/kotlin/PlayerNetTest.kt",
        r#"class PlayerNetTest {
    fun failure() {
        assertEquals("Request failed url=x", last())
    }
}
"#,
    );
    write(
        &root,
        "app/src/main/java/com/example/Logs.java",
        r#"package com.example;

final class Logs {
    static void warn(String tag, String msg) {
        android.util.Log.w(tag, msg);
    }
}
"#,
    );
    write(
        &root,
        "app/src/main/java/com/example/PoolManager.java",
        r#"package com.example;

class PoolManager {
    private static final String TAG = "db.pool";

    void exhausted(String name, int active) {
        Logs.warn(TAG, "pool " + name + " exhausted (" + active
                + "/20 in use)");
    }
}
"#,
    );
    write(
        &root,
        "native/codec.cpp",
        r#"#define LOG_TAG "MediaCodec"
#include <log/log.h>

void Codec::dequeue(int64_t ms) {
    ALOGW("dequeueOutputBuffer timed out after %" PRId64 "ms (no input queued)", ms);
}
"#,
    );
    write(
        &root,
        "native/drm.c",
        r#"#include <android/log.h>
#define DRM_LOGE(...) __android_log_print(ANDROID_LOG_ERROR, "DrmPlugin", __VA_ARGS__)

int open_session(const char *id) {
    DRM_LOGE("no key for session %s", id);
    return -1;
}
"#,
    );
    write(
        &root,
        "native/gpu.cc",
        r#"void OnExit(int code) {
  LOG(ERROR) << "GPU process exited unexpectedly: exit_code=" << code;
}
"#,
    );
    (dir, root)
}

fn first(root: &Path, line: LogLine<'_>) -> logscope_core::code::locate::Candidate {
    let found = locate(
        &[root.to_path_buf()],
        &line,
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(!found.candidates.is_empty(), "{:?}", found.fragments);
    found.candidates[0].clone()
}

#[test]
fn kotlin_android_log_with_tag_constant() {
    let (_dir, root) = project();
    let line = LogLine {
        message: "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3",
        tag: Some("Cronet"),
        severity: Some(Severity::Warn),
    };
    let found = locate(
        std::slice::from_ref(&root),
        &line,
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    let c = &found.candidates[0];
    assert_eq!(c.path, "app/src/main/kotlin/PlayerNet.kt");
    assert_eq!((c.line, c.kind), (12, CandidateKind::LogCall));
    assert_eq!(
        (c.api, c.level, c.tag.as_deref()),
        (
            Some("android.util.Log"),
            Some(Severity::Warn),
            Some("Cronet")
        )
    );
    assert_eq!(c.template_match, Some(TemplateMatch::Full));
    assert_eq!((c.tag_match, c.level_match), (Some(true), Some(true)));
    // The test assertion comes second; the comment is not a statement.
    assert_eq!(found.candidates.len(), 2);
    assert_eq!(found.candidates[1].kind, CandidateKind::Other);
    assert!(matches!(
        found.candidates[1].template_match,
        Some(TemplateMatch::Partial { .. })
    ));
    assert_eq!(c.confidence, Confidence::High);
    assert_eq!(found.candidates[1].confidence, Confidence::Low);
    assert_eq!(found.resolution, Resolution::Unique);
}

const CRONET: &str = "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3";

#[test]
fn duplicated_statements_are_ambiguous() {
    let (_dir, root) = project();
    let source = std::fs::read_to_string(root.join("app/src/main/kotlin/PlayerNet.kt")).unwrap();
    write(&root, "tv/src/main/kotlin/PlayerNet.kt", &source);
    let line = LogLine {
        message: CRONET,
        tag: Some("Cronet"),
        severity: Some(Severity::Warn),
    };
    let found = locate(
        std::slice::from_ref(&root),
        &line,
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(found.resolution, Resolution::Ambiguous);
    let high: Vec<&str> = found
        .candidates
        .iter()
        .filter(|c| c.confidence == Confidence::High)
        .map(|c| c.path.as_str())
        .collect();
    assert_eq!(
        high,
        [
            "app/src/main/kotlin/PlayerNet.kt",
            "tv/src/main/kotlin/PlayerNet.kt"
        ]
    );
}

#[test]
fn contradictions_lower_the_confidence() {
    let (_dir, root) = project();
    for (tag, severity, reason) in [
        (Some("ExoPlayer"), Some(Severity::Warn), "tag_differs"),
        (Some("Cronet"), Some(Severity::Error), "level_differs"),
    ] {
        let line = LogLine {
            message: CRONET,
            tag,
            severity,
        };
        let found = locate(
            std::slice::from_ref(&root),
            &line,
            &CodeQuery::new(""),
            &CancelToken::new(),
        )
        .unwrap();
        let c = &found.candidates[0];
        assert_eq!(c.path, "app/src/main/kotlin/PlayerNet.kt");
        assert_eq!(c.confidence, Confidence::Medium);
        assert!(c.reasons.contains(&reason), "{:?}", c.reasons);
        assert_eq!(found.resolution, Resolution::Weak);
    }
    // Without a tag in the line, the tag is not required.
    let found = locate(
        std::slice::from_ref(&root),
        &LogLine {
            message: CRONET,
            tag: None,
            severity: None,
        },
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(found.resolution, Resolution::Unique);
    let found = locate(
        std::slice::from_ref(&root),
        &LogLine {
            message: "nothing like this anywhere in the sources",
            tag: None,
            severity: None,
        },
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(found.resolution, Resolution::NotFound);
}

#[test]
fn java_wrapper_forwards_the_call_site_tag() {
    let (_dir, root) = project();
    let c = first(
        &root,
        LogLine {
            message: "pool orders exhausted (20/20 in use)",
            tag: Some("db.pool"),
            severity: Some(Severity::Warn),
        },
    );
    assert_eq!(c.path, "app/src/main/java/com/example/PoolManager.java");
    assert_eq!(c.kind, CandidateKind::Wrapper);
    assert_eq!(c.call.as_deref(), Some("Logs.warn"));
    let wrapper = c.wrapper.unwrap();
    assert_eq!(
        (wrapper.path.as_str(), wrapper.line, wrapper.call.as_str()),
        (
            "app/src/main/java/com/example/Logs.java",
            4,
            "android.util.Log.w"
        )
    );
    assert_eq!(
        (c.level, c.tag.as_deref()),
        (Some(Severity::Warn), Some("db.pool"))
    );
    assert_eq!(c.template_match, Some(TemplateMatch::Full));
}

#[test]
fn rust_log_and_tracing_macros() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    write(
        &root,
        "crates/net-core/Cargo.toml",
        "[package]\nname = \"net-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(
        &root,
        "crates/net-core/src/tls/handshake.rs",
        r##"use std::fmt;

pub struct Peer<'a> {
    name: &'a str,
}

impl<'a> Peer<'a> {
    pub fn fail(&self, code: u16, retry: bool) {
        let quote = '"';
        tracing::warn!(
            peer = %self.name,
            retry,
            "handshake with {} failed: alert {code:#06x}", self.name
        );
        let _ = quote;
    }

    pub fn resumed(&self) {
        log::info!(target: "tls", r#"session "{}" resumed from cache"#, self.name);
    }
}

impl fmt::Display for Peer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "handshake with {} failed", self.name)
    }
}
"##,
    );
    let lookup = |message: &str, tag: Option<&str>, severity: Option<Severity>| {
        locate(
            std::slice::from_ref(&root),
            &LogLine {
                message,
                tag,
                severity,
            },
            &CodeQuery::new(""),
            &CancelToken::new(),
        )
        .unwrap()
    };
    // As `tracing` prints it: the module path as target, the fields after the message.
    let found = lookup(
        "handshake with edge-3 failed: alert 0x0028 peer=edge-3 retry=true",
        Some("net_core::tls::handshake"),
        Some(Severity::Warn),
    );
    assert_eq!(
        found.resolution,
        Resolution::Unique,
        "{:?}",
        found.candidates
    );
    let c = &found.candidates[0];
    assert_eq!(
        (c.path.as_str(), c.line, c.call.as_deref(), c.api),
        (
            "crates/net-core/src/tls/handshake.rs",
            13,
            Some("tracing::warn!"),
            Some("tracing")
        )
    );
    assert_eq!(c.tag.as_deref(), Some("net_core::tls::handshake"));
    assert_eq!(c.template_match, Some(TemplateMatch::Full));
    assert_eq!(c.confidence, Confidence::High);
    // The `Display` implementation holds the same words but does not log.
    assert!(
        found.candidates[1..]
            .iter()
            .all(|c| c.kind == CandidateKind::Other)
    );

    // An explicit target and a raw string.
    let found = lookup(
        "session \"edge-3\" resumed from cache",
        Some("tls"),
        Some(Severity::Info),
    );
    let c = &found.candidates[0];
    assert_eq!((c.line, c.tag.as_deref()), (19, Some("tls")));
    assert_eq!(c.confidence, Confidence::High);
}

/// M11 acceptance on an authorised repository: LogScope's own sources, with the line its MCP
/// server writes on start (`tracing` fields after the message).
#[test]
fn locates_a_statement_of_this_repository() {
    let root = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    let found = locate(
        &[root],
        &LogLine {
            message: "logscope MCP server starting on stdio claude_project_dir_set=true roots=2",
            tag: Some("logscope_mcp"),
            severity: Some(Severity::Info),
        },
        &CodeQuery::new(""),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        found.resolution,
        Resolution::Unique,
        "{:?}",
        found.candidates
    );
    let c = &found.candidates[0];
    assert_eq!(
        (c.path.as_str(), c.api, c.tag.as_deref()),
        (
            "crates/logscope-mcp/src/lib.rs",
            Some("tracing"),
            Some("logscope_mcp")
        )
    );
    assert_eq!(c.confidence, Confidence::High);
}

#[test]
fn native_macros_streams_and_macro_wrappers() {
    let (_dir, root) = project();
    let c = first(
        &root,
        LogLine {
            message: "dequeueOutputBuffer timed out after 1000ms (no input queued)",
            tag: Some("MediaCodec"),
            severity: Some(Severity::Warn),
        },
    );
    assert_eq!((c.path.as_str(), c.api), ("native/codec.cpp", Some("ALOG")));
    assert_eq!(c.tag.as_deref(), Some("MediaCodec"));
    assert_eq!(c.template_match, Some(TemplateMatch::Full));

    let c = first(
        &root,
        LogLine {
            message: "no key for session 7f3a21",
            tag: Some("DrmPlugin"),
            severity: Some(Severity::Error),
        },
    );
    assert_eq!(
        (c.kind, c.api),
        (CandidateKind::Wrapper, Some("__android_log_print"))
    );
    assert_eq!(
        (c.level, c.tag.as_deref()),
        (Some(Severity::Error), Some("DrmPlugin"))
    );
    assert_eq!(c.wrapper.unwrap().line, 2);

    let c = first(
        &root,
        LogLine {
            message: "GPU process exited unexpectedly: exit_code=139",
            tag: None,
            severity: Some(Severity::Error),
        },
    );
    assert_eq!((c.api, c.level), (Some("LOG"), Some(Severity::Error)));
    assert_eq!(c.template_match, Some(TemplateMatch::Full));
    assert_eq!(c.tag_match, None);
}
