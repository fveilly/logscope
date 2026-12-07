//! M10 incidents in build and test formats: GCC 12 behind CMake's Makefiles, `cargo test`,
//! `ctest --output-on-failure`, a Maven Surefire report and `cargo build
//! --message-format=json`. Messages follow GCC (`known-headers.cc` hints), GNU make, CMake's
//! progress lines, libtest, CTest (`cmCTestRunTest.cxx`), JUnit 5 and rustc.
//!
//! These outputs have no timestamps: records are one millisecond apart, in output order.

use super::{Incident, Script, clock};
use crate::model::Role;
use crate::rng::Rng;

/// Output without timestamps, record after record.
#[derive(Default)]
pub(super) struct Out {
    pub(super) s: Script,
    t: u64,
}

impl Out {
    pub(super) fn line(
        &mut self,
        component: &str,
        text: impl Into<String>,
        ann: Option<(Role, &str)>,
    ) {
        self.t += 1;
        self.s.line(self.t, component, text, ann);
    }

    pub(super) fn lines(&mut self, lines: &[&str]) {
        for line in lines {
            self.line("", *line, None);
        }
    }

    fn inline(&mut self, component: &str, text: impl Into<String>, ann: Option<(Role, &str)>) {
        self.t += 1;
        self.s.inline(self.t, component, text, ann);
    }
}

fn shuffle<T>(rng: &mut Rng, items: &mut [T]) {
    for i in (1..items.len()).rev() {
        items.swap(i, rng.below(i as u64 + 1) as usize);
    }
}

const GATEWAY: &str = "/builds/gatewayd";

pub(super) fn gcc_missing_include() -> Incident {
    const UTIL: &[&str] = &[
        "buf.c", "strbuf.c", "log.c", "clock.c", "url.c", "base64.c", "hash.c", "list.c", "pool.c",
        "ini.c",
    ];
    const TLS: &[&str] = &["tls.c", "cert.c", "session_cache.c", "alpn.c"];
    // Steps of the whole build: 32 objects and 4 links, of which make reaches 17.
    let pct = |step: u64| format!("[{:3}%]", step * 100 / 36);
    let header = |path: &str| format!("{GATEWAY}/{path}");
    let mut o = Out::default();
    o.lines(&[
        "-- The C compiler identification is GNU 12.2.0",
        "-- Detecting C compiler ABI info",
        "-- Detecting C compiler ABI info - done",
        "-- Check for working C compiler: /usr/bin/cc - skipped",
        "-- Detecting C compile features",
        "-- Detecting C compile features - done",
        "-- Found OpenSSL: /usr/lib/x86_64-linux-gnu/libcrypto.so (found version \"3.0.15\")",
        "-- Found Threads: TRUE",
        "-- Configuring done",
        "-- Generating done",
        "-- Build files have been written to: /builds/gatewayd/build",
    ]);
    let mut step = 0;
    for file in UTIL {
        step += 1;
        o.line(
            "",
            format!(
                "{} Building C object src/util/CMakeFiles/netutil.dir/{file}.o",
                pct(step)
            ),
            None,
        );
        if *file == "buf.c" {
            let path = header("src/util/buf.c");
            o.line(
                &path,
                format!("{path}: In function 'buf_reserve':"),
                Some((
                    Role::Distractor,
                    "A -Wsign-compare warning in buf.c; libnetutil still builds",
                )),
            );
            o.line(&path, format!("{path}:41:23: warning: comparison of integer expressions of different signedness: 'int' and 'size_t' {{aka 'long unsigned int'}} [-Wsign-compare]"), None);
            o.lines(&[
                "   41 |     for (int i = 0; i < len; i++) {",
                "      |                       ^",
            ]);
        }
    }
    step += 1;
    o.line(
        "",
        format!("{} Linking C static library libnetutil.a", pct(step)),
        None,
    );
    o.line("", format!("{} Built target netutil", pct(step)), None);
    for file in TLS {
        step += 1;
        o.line(
            "",
            format!(
                "{} Building C object src/tls/CMakeFiles/nettls.dir/{file}.o",
                pct(step)
            ),
            None,
        );
        if *file == "tls.c" {
            let path = header("src/tls/tls.c");
            o.line(
                &path,
                format!("{path}: In function 'tls_fingerprint':"),
                Some((
                    Role::Distractor,
                    "OpenSSL 3 deprecates SHA256_Init: a warning only",
                )),
            );
            o.line(&path, format!("{path}:88:5: warning: 'SHA256_Init' is deprecated: Since OpenSSL 3.0 [-Wdeprecated-declarations]"), None);
            o.lines(&["   88 |     SHA256_Init(&ctx);", "      |     ^~~~~~~~~~~"]);
            o.line(&path, format!("In file included from {path}:9:"), None);
            o.lines(&[
                "/usr/include/openssl/sha.h:73:27: note: declared here",
                "   73 | OSSL_DEPRECATEDIN_3_0 int SHA256_Init(SHA256_CTX *c);",
                "      |                           ^~~~~~~~~~~",
            ]);
        }
    }
    step += 1;
    o.line(
        "",
        format!("{} Linking C static library libnettls.a", pct(step)),
        None,
    );
    o.line(
        "",
        format!("{} Built target nettls", pct(step)),
        Some((
            Role::Supporting,
            "libnettls links despite the deprecation warning",
        )),
    );
    for file in ["addr.c", "conn.c"] {
        step += 1;
        o.line(
            "",
            format!(
                "{} Building C object src/core/CMakeFiles/netcore.dir/{file}.o",
                pct(step)
            ),
            None,
        );
    }
    let conn_h = header("include/net/conn.h");
    o.line(&conn_h, format!("In file included from {GATEWAY}/src/core/conn.c:4:"),
        Some((Role::Essential, "include/net/conn.h uses uint32_t without including <stdint.h>: conn.c, which includes it first, does not compile")));
    o.line(
        &conn_h,
        format!("{conn_h}:14:5: error: unknown type name 'uint32_t'"),
        None,
    );
    o.lines(&["   14 |     uint32_t peer_addr;", "      |     ^~~~~~~~"]);
    o.line(&conn_h, format!("{conn_h}:6:1: note: 'uint32_t' is defined in header '<stdint.h>'; did you forget to '#include <stdint.h>'?"), None);
    o.lines(&[
        "    5 | #include \"net/buf.h\"",
        "  +++ |+#include <stdint.h>",
        "    6 | ",
    ]);
    o.line("", "make[2]: *** [src/core/CMakeFiles/netcore.dir/build.make:90: src/core/CMakeFiles/netcore.dir/conn.c.o] Error 1",
        Some((Role::Consequence, "make stops on conn.c.o")));
    o.lines(&[
        "make[1]: *** [CMakeFiles/Makefile2:210: src/core/CMakeFiles/netcore.dir/all] Error 2",
        "make: *** [Makefile:146: all] Error 2",
    ]);
    Incident {
        id: "i17-gcc-missing-include",
        title: "C build: a header uses uint32_t without <stdint.h> (GCC 12, CMake Makefiles)",
        format: "diagnostics",
        question: "The gatewayd build fails since this morning's merge. Why?",
        conclusive: true,
        expected_cause: "include/net/conn.h declares a uint32_t field without including <stdint.h>; src/core/conn.c includes it before any header that defines the type, so GCC stops on 'unknown type name uint32_t' (its note suggests the include) and make fails on conn.c.o.",
        alternatives: &[
            "OpenSSL 3 deprecation of SHA256_Init: contradicted, a warning, and libnettls links.",
            "Sign comparison in buf.c: contradicted, a warning, and libnetutil links.",
        ],
        relevant_components: &["/builds/gatewayd/include/net/conn.h"],
        distractor_components: &[
            "/builds/gatewayd/src/util/buf.c",
            "/builds/gatewayd/src/tls/tls.c",
        ],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["error", "fail", "merge"],
        clock: clock(7, 12, 0),
        records: o.s.0,
    }
}

const PANIC: &str = "called `Result::unwrap()` on an `Err` value: Os { code: 98, kind: AddrInUse, message: \"Address already in use\" }";

pub(super) fn libtest_port_in_use() -> Incident {
    const MODULES: &[&str] = &["ledger", "accounts", "money", "transfer", "audit", "config"];
    const CASES: &[&str] = &[
        "parses_valid_input",
        "rejects_empty",
        "round_trips",
        "keeps_order",
        "handles_unicode",
        "rejects_overflow",
        "defaults_are_stable",
    ];
    let mut rng = Rng::new(1_818);
    let mut o = Out::default();
    o.lines(&["   Compiling ledger-api v0.4.2 (/builds/ledger-api)"]);
    o.line(
        "",
        "warning: unused import: `std::time::Instant`",
        Some((
            Role::Distractor,
            "An unused import in tests/server.rs: a warning",
        )),
    );
    o.lines(&[
        " --> tests/server.rs:5:5",
        "  |",
        "5 | use std::time::Instant;",
        "  |     ^^^^^^^^^^^^^^^^^^",
        "  |",
        "  = note: `#[warn(unused_imports)]` on by default",
        "",
        "warning: `ledger-api` (test \"server\") generated 1 warning (run `cargo fix --test \"server\"` to apply 1 suggestion)",
        "    Finished `test` profile [unoptimized + debuginfo] target(s) in 1m 12s",
        "     Running unittests src/lib.rs (target/debug/deps/ledger_api-1f0c3a9d2b7e4c18)",
        "",
        "running 38 tests",
    ]);
    let mut names: Vec<String> = MODULES
        .iter()
        .flat_map(|m| CASES.iter().map(move |c| format!("{m}::tests::{c}")))
        .collect();
    shuffle(&mut rng, &mut names);
    names.truncate(37);
    names.insert(
        rng.below(37) as usize,
        "money::tests::fuzz_rounding".to_owned(),
    );
    for name in &names {
        if name == "money::tests::fuzz_rounding" {
            o.line(
                name,
                format!("test {name} ... ignored, slow; run with --ignored"),
                None,
            );
        } else {
            o.line(name, format!("test {name} ... ok"), None);
        }
    }
    o.lines(&[
        "",
        "test result: ok. 37 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.21s",
        "",
        "     Running tests/migrations.rs (target/debug/deps/migrations-5c2e9a7f1d3b8e60)",
        "",
        "running 3 tests",
    ]);
    o.line("creates_schema", "test creates_schema ... ok", None);
    o.line(
        "rolls_back_failed_migration",
        "test rolls_back_failed_migration ... ok",
        None,
    );
    o.line(
        "applies_all_migrations",
        "test applies_all_migrations has been running for over 60 seconds",
        Some((
            Role::Distractor,
            "A slow migrations test, which passes after 74 s",
        )),
    );
    o.line(
        "applies_all_migrations",
        "test applies_all_migrations ... ok",
        None,
    );
    o.lines(&[
        "",
        "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 74.18s",
        "",
        "     Running tests/server.rs (target/debug/deps/server-8a3e5d1c0b9f2a47)",
        "",
        "running 6 tests",
    ]);
    o.line(
        "config_rejects_unknown_keys",
        "test config_rejects_unknown_keys ... ok",
        Some((
            Role::Supporting,
            "The only server test that starts no server passes",
        )),
    );
    let failed = [
        "serves_metrics",
        "health_reports_version",
        "posts_transfer",
        "lists_accounts",
        "rejects_oversized_body",
    ];
    for name in failed {
        o.line(name, format!("test {name} ... FAILED"), None);
    }
    o.lines(&["", "failures:", ""]);
    let mut sorted = failed;
    sorted.sort_unstable();
    for (i, name) in sorted.into_iter().enumerate() {
        o.line(name, format!("---- {name} stdout ----"),
            (i == 0).then_some((Role::Essential, "The shared test server binds the fixed port 127.0.0.1:8080, already in use on the runner: AddrInUse (os error 98)")));
        o.lines(&["starting test server on 127.0.0.1:8080", ""]);
        o.line(
            name,
            format!(
                "thread '{name}' ({}) panicked at tests/server.rs:41:58:",
                48_213 + [1, 0, 3, 2, 4][i]
            ),
            None,
        );
        o.lines(&[PANIC]);
        // The default hook prints the hint once per process, at the first panic.
        if name == "serves_metrics" {
            o.lines(&[
                "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
            ]);
        }
        o.lines(&[""]);
    }
    o.lines(&["", "failures:"]);
    for name in sorted {
        o.line("", format!("    {name}"), None);
    }
    o.lines(&[""]);
    o.line("", "test result: FAILED. 1 passed; 5 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s",
        Some((Role::Consequence, "The server test binary fails, and cargo test with it")));
    o.lines(&["", "error: test failed, to rerun pass `--test server`"]);
    Incident {
        id: "i18-libtest-port-in-use",
        title: "cargo test: server tests bind a fixed port taken on shared runners",
        format: "libtest",
        question: "Since the CI jobs moved to shared runners, cargo test fails in ledger-api: five server tests fail. Why?",
        conclusive: true,
        expected_cause: "The server tests start a shared test server on the fixed address 127.0.0.1:8080; on the shared runner the port is already in use, so the bind fails (AddrInUse, os error 98) and every test that needs the server panics before sending a request. The test server should bind port 0.",
        alternatives: &[
            "Slow migrations test: contradicted, it passes after 74 s; the message is a warning.",
            "A regression in the handlers: contradicted, the tests panic when the server binds, before any request; the test that starts no server passes.",
            "The unused import: contradicted, a compiler warning.",
        ],
        relevant_components: &[
            "health_reports_version",
            "lists_accounts",
            "posts_transfer",
            "rejects_oversized_body",
            "serves_metrics",
        ],
        distractor_components: &["applies_all_migrations"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["FAILED|fail", "error", "server"],
        clock: clock(9, 30, 0),
        records: o.s.0,
    }
}

/// A CTest result line with 24 tests: counts and number padded to two digits.
fn ctest_result(n: u64, name: &str, status: &str, seconds: f64) -> String {
    let mut dotted = format!("{name} ");
    while dotted.len() < 34 {
        dotted.push('.');
    }
    let stars = if status == "Passed" { "   " } else { "***" };
    format!(
        "{n:2}/24 Test{:>5} {dotted}{stars}{status:<7} {seconds:6.2} sec",
        format!(" #{n}:")
    )
}

pub(super) fn ctest_expired_cert() -> Incident {
    const TESTS: &[(&str, f64)] = &[
        ("unit_buffer", 0.01),
        ("unit_url_parse", 0.01),
        ("unit_headers", 0.02),
        ("unit_chunked", 0.01),
        ("unit_gzip", 0.04),
        ("unit_base64", 0.01),
        ("unit_json_manifest", 0.03),
        ("unit_retry_policy", 0.35),
        ("unit_cache_ttl", 1.02),
        ("http_client_plain", 0.06),
        ("http_client_redirects", 0.09),
        ("http_client_tls", 0.08),
        ("http_client_mtls", 0.07),
        ("http_client_proxy", 0.11),
        ("http_client_timeout", 2.01),
        ("download_resume", 0.42),
        ("ipv6_loopback", 0.0),
        ("download_checksum", 0.21),
        ("manifest_signature", 0.05),
        ("cache_eviction", 0.13),
        ("perf_parse_large_manifest", 48.71),
        ("fuzz_url_corpus", 3.38),
        ("cli_smoke", 0.12),
        ("cli_help", 0.02),
    ];
    let mut o = Out::default();
    o.lines(&["Test project /builds/libfetch/build"]);
    let mut port = 41_873;
    for (i, (name, seconds)) in TESTS.iter().enumerate() {
        let n = i as u64 + 1;
        o.line(name, format!("      Start {n:2}: {name}"), None);
        let status = match *name {
            "http_client_tls" | "http_client_mtls" => "Failed",
            "ipv6_loopback" => "Not Run (Disabled)",
            _ => "Passed",
        };
        let ann = match *name {
            "http_client_plain" => Some((
                Role::Supporting,
                "The same client over plain HTTP passes: the network and the local test server work",
            )),
            "http_client_tls" => Some((Role::Consequence, "The TLS client test fails")),
            "ipv6_loopback" => Some((Role::Distractor, "A disabled test, not run")),
            "perf_parse_large_manifest" => Some((
                Role::Distractor,
                "A slow performance test (48.71 s), which passes",
            )),
            _ => None,
        };
        o.line(name, ctest_result(n, name, status, *seconds), ann);
        if status == "Failed" {
            o.line(
                name,
                format!(
                    "test server: listening on 127.0.0.1:{port} (cert tests/data/server-cert.pem)"
                ),
                None,
            );
            o.line(
                name,
                format!("fetch https://localhost:{port}/manifest.json"),
                None,
            );
            o.line(
                name,
                "error:0A000086:SSL routines::certificate verify failed",
                None,
            );
            o.line(name, "verify error 10: certificate has expired (notAfter=Nov 19 23:59:59 2026 GMT)",
                (*name == "http_client_tls").then_some((Role::Essential, "The test server's certificate expired at Nov 19 23:59:59 2026 GMT: the handshake fails")));
            let (file, line) = if *name == "http_client_tls" {
                ("tests/http_client_tls.c", 57)
            } else {
                ("tests/http_client_mtls.c", 64)
            };
            o.line(
                name,
                format!(
                    "FAIL {file}:{line}: fetch_manifest returned -5 (FETCH_ERR_TLS), expected 0"
                ),
                None,
            );
            port += 112;
        }
    }
    o.lines(&[""]);
    o.line(
        "",
        "91% tests passed, 2 tests failed out of 23",
        Some((Role::Consequence, "Two failed tests out of 23")),
    );
    o.lines(&[
        "",
        "Total Test time (real) =  57.14 sec",
        "",
        "The following tests did not run:",
        "\t 17 - ipv6_loopback (Disabled)",
        "",
        "The following tests FAILED:",
        "\t 12 - http_client_tls (Failed)",
        "\t 13 - http_client_mtls (Failed)",
        "Errors while running CTest",
    ]);
    Incident {
        id: "i19-ctest-expired-cert",
        title: "CTest: the test server's certificate expired overnight",
        format: "ctest",
        question: "The nightly libfetch test run fails since last night, with no code change since the previous green run. Why?",
        conclusive: true,
        expected_cause: "The certificate of the local test server (tests/data/server-cert.pem) expired at Nov 19 23:59:59 2026 GMT; both TLS client tests fail at the handshake ('certificate has expired', verify error 10) while the plain HTTP test passes. The fixture certificate must be renewed.",
        alternatives: &[
            "A network problem on the CI host: contradicted, the test server is local and the plain HTTP test passes.",
            "The slow performance test: contradicted, it passes.",
            "The disabled IPv6 test: contradicted, it is not run and not counted.",
        ],
        relevant_components: &["http_client_tls", "http_client_mtls"],
        distractor_components: &["perf_parse_large_manifest", "ipv6_loopback"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["Failed|fail", "error", "nightly"],
        clock: clock(6, 0, 0),
        records: o.s.0,
    }
}

const FORMATTER: &str = "com.example.billing.InvoiceFormatterTest";

/// A failed test case of a Surefire report, with the trimmed stack trace.
fn failed_case(name: &str, time: &str, line: u32, expected: &str, actual: &str) -> String {
    let message = format!("expected: <{expected}> but was: <{actual}>");
    format!(
        "\n  <testcase name=\"{name}\" classname=\"{FORMATTER}\" time=\"{time}\">\n    <failure message=\"{}\" type=\"org.opentest4j.AssertionFailedError\"><![CDATA[org.opentest4j.AssertionFailedError: {message}\n\tat {FORMATTER}.{name}(InvoiceFormatterTest.java:{line})\n]]></failure>\n  </testcase>",
        message.replace('<', "&lt;").replace('>', "&gt;")
    )
}

pub(super) fn junit_default_locale() -> Incident {
    const PROPERTIES: &[(&str, &str)] = &[
        ("java.specification.version", "21"),
        ("java.vendor", "Eclipse Adoptium"),
        ("java.version", "21.0.5"),
        ("java.home", "/opt/java/openjdk"),
        ("os.name", "Linux"),
        ("os.arch", "amd64"),
        ("file.encoding", "UTF-8"),
        ("sun.jnu.encoding", "UTF-8"),
        ("user.dir", "/builds/billing"),
        ("user.language", "fr"),
        ("user.country", "FR"),
        ("user.timezone", "Europe/Paris"),
        ("basedir", "/builds/billing"),
        (
            "surefire.test.class.path",
            "/builds/billing/target/test-classes:/builds/billing/target/classes",
        ),
    ];
    let mut o = Out::default();
    let mut header = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"com.example.billing.InvoiceFormatterTest\" time=\"2.611\" tests=\"15\" errors=\"0\" skipped=\"1\" failures=\"3\">\n  <properties>",
    );
    for (name, value) in PROPERTIES {
        header.push_str(&format!(
            "\n    <property name=\"{name}\" value=\"{value}\"/>"
        ));
    }
    header.push_str("\n  </properties>");
    o.inline(
        FORMATTER,
        header,
        Some((
            Role::Essential,
            "The JVM runs with user.language=fr and user.country=FR: the default locale is fr_FR",
        )),
    );
    let passed = |o: &mut Out, name: &str, time: &str, ann: Option<(Role, &str)>| {
        o.inline(
            FORMATTER,
            format!("\n  <testcase name=\"{name}\" classname=\"{FORMATTER}\" time=\"{time}\"/>"),
            ann,
        );
    };
    passed(&mut o, "formatsInvoiceNumber", "0.004", None);
    passed(&mut o, "roundsHalfEven", "0.002", None);
    passed(
        &mut o,
        "appliesVatRate",
        "0.003",
        Some((
            Role::Supporting,
            "Amounts computed as BigDecimal are right: only their text differs",
        )),
    );
    o.inline(
        FORMATTER,
        failed_case("formatsTotal", "0.011", 38, "12.50 EUR", "12,50 EUR"),
        Some((
            Role::Essential,
            "The total is formatted with a decimal comma",
        )),
    );
    passed(&mut o, "rejectsNegativeQuantity", "0.003", None);
    o.inline(
        FORMATTER,
        failed_case(
            "formatsIssueDate",
            "0.006",
            52,
            "20 Nov 2026",
            "20 nov. 2026",
        ),
        Some((
            Role::Supporting,
            "The issue date uses French month abbreviations",
        )),
    );
    passed(&mut o, "sortsLinesByPosition", "0.002", None);
    passed(&mut o, "mergesDuplicateLines", "0.003", None);
    o.inline(
        FORMATTER,
        failed_case(
            "formatsLargeAmount",
            "0.004",
            67,
            "1,234,567.00 EUR",
            "1\u{202f}234\u{202f}567,00 EUR",
        ),
        Some((
            Role::Supporting,
            "French grouping (narrow no-break spaces) and decimal comma",
        )),
    );
    passed(
        &mut o,
        "rendersPdfPreview",
        "2.315",
        Some((Role::Distractor, "A slow test (2.3 s), which passes")),
    );
    passed(&mut o, "computesDueDate", "0.002", None);
    passed(&mut o, "skipsEmptyNotes", "0.001", None);
    passed(&mut o, "appliesDiscount", "0.002", None);
    o.inline(
        FORMATTER,
        format!("\n  <testcase name=\"appliesTaxRules2027\" classname=\"{FORMATTER}\" time=\"0\">\n    <skipped message=\"pending tax rules for 2027\"/>\n  </testcase>"),
        Some((Role::Distractor, "A disabled test")),
    );
    passed(&mut o, "exportsCsvHeader", "0.250", None);
    o.inline("", "\n</testsuite>\n", None);
    Incident {
        id: "i20-junit-default-locale",
        title: "Surefire report: formatting tests fail under a French default locale",
        format: "junit",
        question: "Since the CI image was updated, three InvoiceFormatterTest tests fail. Why?",
        conclusive: true,
        expected_cause: "The new image runs the JVM with the fr_FR default locale (user.language=fr, user.country=FR); the invoice formatter uses the default locale, so totals get a decimal comma, dates French month abbreviations and large amounts French grouping. The formatter should use an explicit locale (or the tests pin one).",
        alternatives: &[
            "A rounding change: contradicted, the computed values are the same (12.50, 1234567.00) and the BigDecimal tests pass.",
            "A time zone change: contradicted, the date has the same day; only the month's text differs.",
            "The slow PDF preview test: contradicted, it passes.",
        ],
        relevant_components: &[FORMATTER],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["InvoiceFormatterTest", "failure", "image"],
        clock: clock(8, 12, 0),
        records: o.s.0,
    }
}

/// JSON string literal.
fn js(s: &str) -> String {
    serde_json::Value::from(s).to_string()
}

/// JSON object with the keys in the given order (Cargo's order), values already encoded.
fn obj(fields: &[(&str, String)]) -> String {
    let body: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("{}:{v}", js(k)))
        .collect();
    format!("{{{}}}", body.join(","))
}

fn arr(items: &[String]) -> String {
    format!("[{}]", items.join(","))
}

/// A one-line span of a rustc diagnostic.
struct Span<'a> {
    file: &'a str,
    line: u64,
    col: u64,
    len: u64,
    byte: u64,
    text: &'a str,
    label: Option<&'a str>,
    primary: bool,
    replacement: Option<&'a str>,
}

impl Span<'_> {
    fn json(&self) -> String {
        let null = || "null".to_owned();
        obj(&[
            ("byte_end", (self.byte + self.len).to_string()),
            ("byte_start", self.byte.to_string()),
            ("column_end", (self.col + self.len).to_string()),
            ("column_start", self.col.to_string()),
            ("expansion", null()),
            ("file_name", js(self.file)),
            ("is_primary", self.primary.to_string()),
            ("label", self.label.map_or_else(null, js)),
            ("line_end", self.line.to_string()),
            ("line_start", self.line.to_string()),
            (
                "suggested_replacement",
                self.replacement.map_or_else(null, js),
            ),
            (
                "suggestion_applicability",
                self.replacement.map_or_else(null, |_| js("MaybeIncorrect")),
            ),
            (
                "text",
                arr(&[obj(&[
                    ("highlight_end", (self.col + self.len).to_string()),
                    ("highlight_start", self.col.to_string()),
                    ("text", js(self.text)),
                ])]),
            ),
        ])
    }
}

fn child(level: &str, message: &str, spans: &[String]) -> String {
    obj(&[
        ("children", "[]".to_owned()),
        ("code", "null".to_owned()),
        ("level", js(level)),
        ("message", js(message)),
        ("rendered", "null".to_owned()),
        ("spans", arr(spans)),
    ])
}

/// `code`: the code and its explanation (`None` for a lint).
fn diagnostic(
    rendered: &str,
    children: &[String],
    level: &str,
    message: &str,
    spans: &[String],
    code: Option<(&str, Option<&str>)>,
) -> String {
    obj(&[
        ("rendered", js(rendered)),
        ("$message_type", js("diagnostic")),
        ("children", arr(children)),
        ("level", js(level)),
        ("message", js(message)),
        ("spans", arr(spans)),
        (
            "code",
            code.map_or("null".to_owned(), |(c, e)| {
                obj(&[
                    ("code", js(c)),
                    ("explanation", e.map_or("null".to_owned(), js)),
                ])
            }),
        ),
    ])
}

const SERVICE: &str = "/builds/order-service";

fn service_message(message: String) -> String {
    obj(&[
        ("reason", js("compiler-message")),
        ("package_id", js("path+file:///builds/order-service#0.3.1")),
        ("manifest_path", js(&format!("{SERVICE}/Cargo.toml"))),
        (
            "target",
            obj(&[
                ("kind", "[\"bin\"]".to_owned()),
                ("crate_types", "[\"bin\"]".to_owned()),
                ("name", js("order-service")),
                ("src_path", js(&format!("{SERVICE}/src/main.rs"))),
                ("edition", js("2021")),
                ("doc", "true".to_owned()),
                ("doctest", "false".to_owned()),
                ("test", "true".to_owned()),
            ]),
        ),
        ("message", message),
    ])
}

fn dep_artifact(rng: &mut Rng, name: &str, version: &str, proc_macro: bool) -> String {
    let source =
        format!("/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/{name}-{version}");
    let crate_name = name.replace('-', "_");
    let hash = format!("{:016x}", rng.next_u64());
    let deps = format!("{SERVICE}/target/debug/deps");
    let (kind, filenames, debuginfo) = if proc_macro {
        (
            "proc-macro",
            vec![js(&format!("{deps}/lib{crate_name}-{hash}.so"))],
            0,
        )
    } else {
        (
            "lib",
            vec![
                js(&format!("{deps}/lib{crate_name}-{hash}.rlib")),
                js(&format!("{deps}/lib{crate_name}-{hash}.rmeta")),
            ],
            2,
        )
    };
    obj(&[
        ("reason", js("compiler-artifact")),
        (
            "package_id",
            js(&format!(
                "registry+https://github.com/rust-lang/crates.io-index#{name}@{version}"
            )),
        ),
        ("manifest_path", js(&format!("{source}/Cargo.toml"))),
        (
            "target",
            obj(&[
                ("kind", arr(&[js(kind)])),
                ("crate_types", arr(&[js(kind)])),
                ("name", js(&crate_name)),
                ("src_path", js(&format!("{source}/src/lib.rs"))),
                ("edition", js("2021")),
                ("doc", "true".to_owned()),
                ("doctest", (!proc_macro).to_string()),
                ("test", "true".to_owned()),
            ]),
        ),
        (
            "profile",
            obj(&[
                ("opt_level", js("0")),
                ("debuginfo", debuginfo.to_string()),
                ("debug_assertions", "true".to_owned()),
                ("overflow_checks", "true".to_owned()),
                ("test", "false".to_owned()),
            ]),
        ),
        ("features", "[\"default\"]".to_owned()),
        ("filenames", arr(&filenames)),
        ("executable", "null".to_owned()),
        ("fresh", "false".to_owned()),
    ])
}

const E0599: &str = "This error occurs when a method is used on a type which doesn't implement it:\n\nErroneous code example:\n\n```compile_fail,E0599\nstruct Mouth;\n\nlet x = Mouth;\nx.chocolate(); // error: no method named `chocolate` found for type `Mouth`\n               //        in the current scope\n```\n\nIn this case, you need to implement the `chocolate` method to fix the error:\n\n```\nstruct Mouth;\n\nimpl Mouth {\n    fn chocolate(&self) { // We implement the `chocolate` method here.\n        println!(\"Hmmm! I love chocolate!\");\n    }\n}\n\nlet x = Mouth;\nx.chocolate(); // ok!\n```\n";

pub(super) fn cargo_json_patch_break() -> Incident {
    const DEPS: &[(&str, &str, bool)] = &[
        ("unicode-ident", "1.0.14", false),
        ("proc-macro2", "1.0.92", false),
        ("cfg-if", "1.0.0", false),
        ("libc", "0.2.167", false),
        ("quote", "1.0.37", false),
        ("itoa", "1.0.14", false),
        ("memchr", "2.7.4", false),
        ("ryu", "1.0.18", false),
        ("pin-project-lite", "0.2.15", false),
        ("bytes", "1.9.0", false),
        ("once_cell", "1.20.2", false),
        ("syn", "2.0.90", false),
        ("scopeguard", "1.2.0", false),
        ("smallvec", "1.13.2", false),
        ("equivalent", "1.0.1", false),
        ("hashbrown", "0.15.2", false),
        ("log", "0.4.22", false),
        ("futures-core", "0.3.31", false),
        ("lock_api", "0.4.12", false),
        ("parking_lot_core", "0.9.10", false),
        ("socket2", "0.5.8", false),
        ("mio", "1.0.3", false),
        ("serde_derive", "1.0.215", true),
        ("tokio-macros", "2.4.0", true),
        ("tracing-attributes", "0.1.28", true),
        ("thiserror-impl", "2.0.4", true),
        ("indexmap", "2.7.0", false),
        ("parking_lot", "0.12.3", false),
        ("tracing-core", "0.1.33", false),
        ("percent-encoding", "2.3.1", false),
        ("num-traits", "0.2.19", false),
        ("httparse", "1.9.5", false),
        ("serde", "1.0.215", false),
        ("thiserror", "2.0.4", false),
        ("tokio", "1.42.0", false),
        ("tracing", "0.1.41", false),
        ("form_urlencoded", "1.2.1", false),
        ("http", "1.2.0", false),
        ("serde_json", "1.0.133", false),
        ("uuid", "1.11.0", false),
        ("chrono", "0.4.38", false),
        ("http-body", "1.0.1", false),
        ("kvshelf", "0.8.4", false),
    ];
    let mut rng = Rng::new(2_121);
    let mut o = Out::default();
    for (name, version, proc_macro) in DEPS {
        let ann = (*name == "kvshelf").then_some((
            Role::Essential,
            "Without a lock file, the build resolves kvshelf 0.8.4, a patch release",
        ));
        o.line("", dep_artifact(&mut rng, name, version, *proc_macro), ann);
    }

    let client = "src/client.rs";
    let unused = Span {
        file: client,
        line: 57,
        col: 13,
        len: 7,
        byte: 1_884,
        text: "        let retries = self.config.max_retries;",
        label: None,
        primary: true,
        replacement: None,
    };
    let help = Span {
        replacement: Some("_retries"),
        ..unused
    };
    o.line(client, service_message(diagnostic(
        "warning: unused variable: `retries`\n  --> src/client.rs:57:13\n   |\n57 |         let retries = self.config.max_retries;\n   |             ^^^^^^^ help: if this is intentional, prefix it with an underscore: `_retries`\n   |\n   = note: `#[warn(unused_variables)]` on by default\n\n",
        &[
            child("note", "`#[warn(unused_variables)]` on by default", &[]),
            child("help", "if this is intentional, prefix it with an underscore", &[help.json()]),
        ],
        "warning",
        "unused variable: `retries`",
        &[unused.json()],
        Some(("unused_variables", None)),
    )), Some((Role::Distractor, "An unused variable: a warning")));

    let model = "src/model.rs";
    let field = Span {
        file: model,
        line: 18,
        col: 9,
        len: 10,
        byte: 512,
        text: "    pub created_at: DateTime<Utc>,",
        label: None,
        primary: true,
        replacement: None,
    };
    let strukt = Span {
        file: model,
        line: 12,
        col: 12,
        len: 5,
        byte: 341,
        text: "pub struct Order {",
        label: Some("field in this struct"),
        primary: false,
        replacement: None,
    };
    o.line(model, service_message(diagnostic(
        "warning: field `created_at` is never read\n  --> src/model.rs:18:9\n   |\n12 | pub struct Order {\n   |            ----- field in this struct\n...\n18 |     pub created_at: DateTime<Utc>,\n   |         ^^^^^^^^^^\n   |\n   = note: `Order` has a derived impl for the trait `Debug`, but this is intentionally ignored during dead code analysis\n   = note: `#[warn(dead_code)]` on by default\n\n",
        &[
            child("note", "`Order` has a derived impl for the trait `Debug`, but this is intentionally ignored during dead code analysis", &[]),
            child("note", "`#[warn(dead_code)]` on by default", &[]),
        ],
        "warning",
        "field `created_at` is never read",
        &[strukt.json(), field.json()],
        Some(("dead_code", None)),
    )), Some((Role::Distractor, "A field never read: a warning")));

    let cache = "src/cache.rs";
    let call = Span {
        file: cache,
        line: 42,
        col: 20,
        len: 18,
        byte: 1_207,
        text: "        self.inner.get_or_insert_with(key, || load(key))",
        label: Some("method not found in `Shelf<String, Order>`"),
        primary: true,
        replacement: None,
    };
    let rename = Span {
        label: None,
        replacement: Some("get_or_insert"),
        ..call
    };
    o.line(cache, service_message(diagnostic(
        "error[E0599]: no method named `get_or_insert_with` found for struct `Shelf` in the current scope\n  --> src/cache.rs:42:20\n   |\n42 |         self.inner.get_or_insert_with(key, || load(key))\n   |                    ^^^^^^^^^^^^^^^^^^ method not found in `Shelf<String, Order>`\n   |\nhelp: there is a method `get_or_insert` with a similar name\n   |\n42 -         self.inner.get_or_insert_with(key, || load(key))\n42 +         self.inner.get_or_insert(key, || load(key))\n   |\n\n",
        &[child("help", "there is a method `get_or_insert` with a similar name", &[rename.json()])],
        "error",
        "no method named `get_or_insert_with` found for struct `Shelf` in the current scope",
        &[call.json()],
        Some(("E0599", Some(E0599))),
    )), Some((Role::Essential, "kvshelf's Shelf no longer has get_or_insert_with (renamed get_or_insert): E0599 in src/cache.rs")));
    o.line(
        "",
        service_message(diagnostic(
            "error: aborting due to 1 previous error; 2 warnings emitted\n\n",
            &[],
            "error",
            "aborting due to 1 previous error; 2 warnings emitted",
            &[],
            None,
        )),
        Some((Role::Consequence, "rustc stops on the error")),
    );
    o.line(
        "",
        service_message(diagnostic(
            "For more information about this error, try `rustc --explain E0599`.\n",
            &[],
            "failure-note",
            "For more information about this error, try `rustc --explain E0599`.",
            &[],
            None,
        )),
        None,
    );
    o.line(
        "",
        obj(&[
            ("reason", js("build-finished")),
            ("success", "false".to_owned()),
        ]),
        Some((Role::Consequence, "The build fails")),
    );
    Incident {
        id: "i21-cargo-json-patch-break",
        title: "Cargo JSON: a dependency's patch release removes a method",
        format: "cargo-json",
        question: "The order-service CI build fails since this morning, and nobody pushed since the last green build yesterday evening. Why?",
        conclusive: true,
        expected_cause: "The build resolves kvshelf 0.8.4, a patch release in which Shelf::get_or_insert_with is renamed get_or_insert; the call in src/cache.rs:42 no longer compiles (E0599). Without a committed Cargo.lock, the CI picked up the new release; pinning kvshelf or committing the lock file fixes the build.",
        alternatives: &[
            "The unused variable and the field never read: contradicted, warnings.",
            "A change in order-service: contradicted, nothing was pushed, and the missing method belongs to a dependency.",
        ],
        relevant_components: &["src/cache.rs"],
        distractor_components: &["src/client.rs", "src/model.rs"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["error", "fail", "build"],
        clock: clock(7, 40, 0),
        records: o.s.0,
    }
}
