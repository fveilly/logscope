//! M13 holdout incidents (spec section 15.1, ADR-0060): written after the profiles, ranking
//! weights, budgets and benchmark strategies were frozen, and never used to tune them. A
//! result on these incidents may not motivate a change of ranking, profiles or budgets; an
//! incident used that way moves to the development set and a new one replaces it.
//!
//! Message texts follow the programs' real wording where one exists (Android runtime, package
//! and activity managers, audio policy, logrotate, PostgreSQL, systemd, mount.nfs, Gunicorn,
//! the JVM's unified logging, Spring Boot, libtest); hosts, addresses and names are invented
//! or from the documentation ranges.

use serde_json::json;

use super::builds::Out;
use super::servers::{SYSLOG_NOISE, cri, docker, journal};
use super::{Incident, Script, clock, logcat_records};
use crate::model::Role;
use crate::noise::{JsonNoise, LineNoise, fill};
use crate::rng::Rng;

const SYSTEM: u32 = 1021;
const AM_TID: u32 = 1050;
const PM_TID: u32 = 1187;

pub(super) fn logcat_native_lib_crash() -> Incident {
    let mut s = Script::default();
    s.lc(
        120_000,
        3307,
        3329,
        'W',
        "System.err",
        "java.net.UnknownHostException: Unable to resolve host \"tiles.maps.example\": No address associated with hostname",
        Some((
            Role::Distractor,
            "A map widget fails one DNS lookup, three minutes before the update",
        )),
    );
    s.lc(
        300_000,
        SYSTEM,
        PM_TID,
        'I',
        "PackageManager",
        "Update package com.example.weather code path from /data/app/~~Qe3xV1/com.example.weather-1 to /data/app/~~Lk8wP2/com.example.weather-2; Retain data and using new",
        Some((Role::Essential, "The weather app is updated at 08:05")),
    );
    s.lc(
        300_900,
        SYSTEM,
        AM_TID,
        'I',
        "ActivityManager",
        "Force stopping com.example.weather appid=10187 user=0: installPackageLI",
        None,
    );
    s.lc(
        360_000,
        SYSTEM,
        AM_TID,
        'W',
        "ActivityManager",
        "Slow operation: 64ms so far, now at startProcess: done updating pids map",
        Some((
            Role::Distractor,
            "A slow-operation warning of the system server, before any launch",
        )),
    );
    for (k, (t, pid)) in [(420_000u64, 4412u32), (455_000, 4530), (498_000, 4618)]
        .into_iter()
        .enumerate()
    {
        s.lc(
            t,
            SYSTEM,
            AM_TID,
            'I',
            "ActivityManager",
            format!(
                "Start proc {pid}:com.example.weather/u0a187 for top-activity {{com.example.weather/com.example.weather.MainActivity}}"
            ),
            None,
        );
        s.lc(
            t + 380,
            pid,
            pid,
            'E',
            "AndroidRuntime",
            "FATAL EXCEPTION: main",
            (k == 0).then_some((
                Role::Consequence,
                "The app crashes on its first launch after the update",
            )),
        );
        s.lc(
            t + 380,
            pid,
            pid,
            'E',
            "AndroidRuntime",
            format!("Process: com.example.weather, PID: {pid}"),
            None,
        );
        s.lc(
            t + 380,
            pid,
            pid,
            'E',
            "AndroidRuntime",
            "java.lang.UnsatisfiedLinkError: dlopen failed: library \"libwxcrypto.so\" not found",
            (k == 0).then_some((
                Role::Essential,
                "The new version cannot load its native library libwxcrypto.so",
            )),
        );
        for frame in [
            "\tat java.lang.Runtime.loadLibrary0(Runtime.java:1082)",
            "\tat java.lang.Runtime.loadLibrary0(Runtime.java:1003)",
            "\tat java.lang.System.loadLibrary(System.java:1661)",
            "\tat com.example.weather.crypto.Keystore.<clinit>(Keystore.java:18)",
            "\tat com.example.weather.MainActivity.onCreate(MainActivity.java:52)",
        ] {
            s.lc(t + 380, pid, pid, 'E', "AndroidRuntime", frame, None);
        }
        s.lc(
            t + 420,
            SYSTEM,
            AM_TID,
            'W',
            "ActivityTaskManager",
            "  Force finishing activity com.example.weather/.MainActivity",
            None,
        );
        s.lc(
            t + 450,
            pid,
            pid,
            'I',
            "Process",
            format!("Sending signal. PID: {pid} SIG: 9"),
            None,
        );
        s.lc(
            t + 610,
            SYSTEM,
            AM_TID,
            'I',
            "ActivityManager",
            format!("Process com.example.weather (pid {pid}) has died: fg  TOP"),
            None,
        );
    }
    Incident {
        id: "h01-logcat-native-lib-crash",
        title: "Android: an app crashes at launch after its update",
        format: "logcat-threadtime",
        question: "Since this morning the weather app closes as soon as it is opened. Why?",
        conclusive: true,
        expected_cause: "The weather app is updated at 08:05; the new version cannot load its native library (UnsatisfiedLinkError: dlopen failed, libwxcrypto.so not found) when MainActivity starts, so every launch crashes on the main thread and the process is killed.",
        alternatives: &[
            "Network: contradicted, the DNS failure is another app's widget, before the update, and the crash is a missing library.",
            "System slowness: contradicted, one slow-operation warning before any launch.",
        ],
        relevant_components: &["AndroidRuntime", "PackageManager"],
        distractor_components: &["System.err"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["close|crash", "error|exception", "weather"],
        clock: clock(8, 0, 0),
        records: logcat_records(9_101, s),
    }
}

pub(super) fn logcat_hdmi_no_audio() -> Incident {
    const AUDIO: u32 = 612;
    const HAL: u32 = 498;
    const PLAYER: u32 = 2104;
    let mut s = Script::default();
    s.lc(
        150_000,
        AUDIO,
        701,
        'W',
        "AudioFlinger",
        "write blocked for 143 msecs, 1 delayed writes, thread 701",
        Some((
            Role::Distractor,
            "One blocked audio write, before the standby; sound plays afterwards",
        )),
    );
    s.lc(
        300_000,
        SYSTEM,
        1302,
        'I',
        "HdmiControlService",
        "Received <Standby> from TV (logical address 0)",
        Some((Role::Supporting, "The TV goes to standby at 21:25")),
    );
    s.lc(
        300_200,
        HAL,
        HAL,
        'I',
        "hdmi_hal",
        "hotplug event: disconnected",
        None,
    );
    s.lc(
        300_400,
        AUDIO,
        AUDIO,
        'I',
        "AudioPolicyManager",
        "setDeviceConnectionStateInt() device: 0x400, state 0, address card=0;device=0 name HDMI format 0x0",
        None,
    );
    s.lc(
        420_000,
        SYSTEM,
        1240,
        'W',
        "Settings",
        "Setting hdmi_control_auto_wakeup_enabled has moved from android.provider.Settings.System to android.provider.Settings.Global.",
        Some((
            Role::Distractor,
            "A warning about an HDMI setting moved between tables, read while the TV sleeps",
        )),
    );
    s.lc(
        600_000,
        SYSTEM,
        1302,
        'I',
        "HdmiControlService",
        "Received <Active Source> from TV (logical address 0), physical address 0x1000",
        None,
    );
    s.lc(
        600_150,
        HAL,
        HAL,
        'I',
        "hdmi_hal",
        "hotplug event: connected",
        None,
    );
    for retry in 1..=3 {
        s.lc(
            600_200 + retry * 40,
            HAL,
            HAL,
            'E',
            "hdmi_hal",
            format!("EDID read failed: i2c NACK at 0x50, retry {retry}/3"),
            (retry == 3).then_some((
                Role::Essential,
                "The box cannot read the TV's EDID after the TV wakes up",
            )),
        );
    }
    s.lc(
        600_340,
        HAL,
        HAL,
        'W',
        "hdmi_hal",
        "using fallback EDID: 1280x720@60, no audio data block",
        Some((
            Role::Essential,
            "The fallback EDID declares no audio capability",
        )),
    );
    s.lc(
        600_500,
        AUDIO,
        AUDIO,
        'I',
        "AudioPolicyManager",
        "setDeviceConnectionStateInt() device: 0x400, state 1, address card=0;device=0 name HDMI format 0x0",
        None,
    );
    s.lc(
        600_520,
        AUDIO,
        AUDIO,
        'E',
        "AudioPolicyManager",
        "checkOutputsForDevice() could not open output for device 400",
        Some((
            Role::Essential,
            "The audio policy cannot open an HDMI output (device 0x400)",
        )),
    );
    s.lc(
        600_560,
        SYSTEM,
        1288,
        'I',
        "AudioService",
        "Audio routes changed: main output SPEAKER (0x2), HDMI not available",
        Some((
            Role::Consequence,
            "Audio is routed to the speaker output, which the box does not have",
        )),
    );
    s.lc(
        601_200,
        PLAYER,
        2131,
        'I',
        "ExoPlayerImplInternal",
        "Playback resumed uri=https://cdn.example.net/live/ch4/manifest.mpd",
        None,
    );
    Incident {
        id: "h02-logcat-hdmi-no-audio",
        title: "Android TV: no sound after the TV wakes from standby",
        format: "logcat-threadtime",
        question: "After the TV came back from standby around 21:30, the box shows the video but plays no sound. Why?",
        conclusive: true,
        expected_cause: "When the TV wakes up, the box cannot read its EDID (i2c NACK, three retries) and falls back to a default EDID without an audio data block; the audio policy cannot open the HDMI output (device 0x400) and routes audio to the speaker output, which a TV box does not have. Video plays, sound does not.",
        alternatives: &[
            "Audio underrun: contradicted, one blocked write before the standby, sound played afterwards.",
            "HDMI settings: contradicted, a setting moved between tables, a warning without effect on the output.",
        ],
        relevant_components: &["hdmi_hal", "AudioPolicyManager"],
        distractor_components: &["AudioFlinger", "Settings"],
        unknown_to_profiles: &["hdmi_hal"],
        media_position_ms: None,
        naive_queries: &["sound|audio|mute", "error|fail", "21:30"],
        clock: clock(21, 20, 0),
        records: logcat_records(9_202, s),
    }
}

pub(super) fn jsonl_retry_storm() -> Incident {
    let mut s = Script::default();
    for (k, t) in [400_000u64, 610_000, 850_000].into_iter().enumerate() {
        s.js(
            t,
            json!({"level": "info", "logger": "payment.client", "msg": "payment authorized",
                "provider": "psp-eu", "status": 200, "attempt": 1, "order_id": 77_100 + k}),
            None,
        );
    }
    s.js(
        1_000_000,
        json!({"level": "warn", "logger": "cache", "msg": "cache eviction rate high",
            "evictions_per_s": 420, "size_mb": 512}),
        Some((
            Role::Distractor,
            "Cache evictions are high, 3 minutes before the deployment",
        )),
    );
    s.js(
        1_080_000,
        json!({"level": "info", "logger": "config", "msg": "configuration loaded",
            "version": "2026.11.20-2", "payment.retry.max_attempts": 5,
            "payment.retry.backoff_ms": 0, "payment.timeout_ms": 2000}),
        Some((
            Role::Essential,
            "The 14:18 deployment retries payments 5 times without backoff",
        )),
    );
    let mut rng = Rng::new(9_303);
    let mut t = 1_200_000;
    let mut first = true;
    let mut order = 78_000;
    while t < 1_500_000 {
        order += 1;
        for attempt in 1..=5u64 {
            s.js(
                t + attempt * 15,
                json!({"level": "warn", "logger": "payment.client", "msg": "provider responded",
                    "provider": "psp-eu", "status": 429, "retry_after_s": 30,
                    "attempt": attempt, "retry_in_ms": 0, "order_id": order}),
                (first && attempt == 1).then_some((
                    Role::Essential,
                    "The provider rate-limits the service (429, Retry-After 30 s), which retries at once",
                )),
            );
        }
        let failed = if t < 1_260_000 {
            json!({"level": "error", "logger": "http", "msg": "request completed",
                "method": "POST", "path": "/api/checkout", "status": 502,
                "duration_ms": rng.range(80, 140), "order_id": order})
        } else {
            json!({"level": "error", "logger": "http", "msg": "request completed",
                "method": "POST", "path": "/api/checkout", "status": 503,
                "duration_ms": rng.range(1, 4), "order_id": order})
        };
        s.js(
            t + 100,
            failed,
            first.then_some((Role::Consequence, "The first checkout fails")),
        );
        first = false;
        t += rng.range(900, 2_600);
    }
    s.js(
        1_260_000,
        json!({"level": "error", "logger": "payment.client", "msg": "circuit breaker opened",
            "provider": "psp-eu", "failure_rate": 0.87, "window_s": 60, "open_for_s": 60}),
        Some((
            Role::Essential,
            "The circuit breaker opens: checkouts now fail at once with 503",
        )),
    );
    s.js(
        1_320_000,
        json!({"level": "info", "logger": "payment.client", "msg": "circuit breaker half-open",
            "provider": "psp-eu"}),
        None,
    );
    s.js(
        1_320_200,
        json!({"level": "error", "logger": "payment.client", "msg": "circuit breaker opened",
            "provider": "psp-eu", "failure_rate": 1.0, "window_s": 60, "open_for_s": 60}),
        None,
    );
    let end = s.end_ms() + 60_000;
    Incident {
        id: "h03-jsonl-retry-storm",
        title: "Web service: checkout fails after a retry policy change (JSON Lines)",
        format: "jsonl",
        question: "Checkout fails for many customers since about 14:20. Why?",
        conclusive: true,
        expected_cause: "The 14:18 deployment sets the payment retries to 5 attempts without backoff. From 14:20 the payment provider rate-limits the service (429, Retry-After 30 s); every checkout retries at once five times, which keeps the limit in force, and the circuit breaker opens at 14:21, after which checkouts fail at once with 503.",
        alternatives: &[
            "Cache: contradicted, high evictions 3 minutes earlier, and catalog requests keep succeeding.",
            "Provider outage: contradicted, the provider answers 429 (rate limit) with Retry-After, not errors or timeouts.",
        ],
        relevant_components: &["config", "payment.client"],
        distractor_components: &["cache"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["checkout", "error|fail", "14:2"],
        clock: clock(14, 0, 0),
        records: crate::render::merge(JsonNoise::new(9_303).until(end), s.0),
    }
}

pub(super) fn jsonl_empty_search_index() -> Incident {
    const QUERIES: &[&str] = &["lamp", "desk", "chair", "rug", "mirror", "shelf", "sofa"];
    let mut s = Script::default();
    s.js(
        150_000,
        json!({"level": "info", "logger": "indexer", "msg": "index created",
            "index": "products-v2-20261120", "mapping": "v2", "shards": 3}),
        Some((
            Role::Supporting,
            "The v2 index is created; no bulk load follows",
        )),
    );
    s.js(
        200_000,
        json!({"level": "warn", "logger": "search", "msg": "slow query", "engine": "v1",
            "q": "garden furniture", "took_ms": 1840}),
        Some((
            Role::Distractor,
            "One slow query on the old engine; it returns results",
        )),
    );
    s.js(
        280_000,
        json!({"level": "info", "logger": "flags", "msg": "flag updated", "flag": "search.v2",
            "rollout_percent": 20, "by": "deploy-bot"}),
        Some((
            Role::Essential,
            "The search.v2 flag is rolled out to 20 % of users at 16:04",
        )),
    );
    s.js(
        281_000,
        json!({"level": "info", "logger": "search", "msg": "index alias resolved",
            "alias": "products-v2", "index": "products-v2-20261120", "docs": 0}),
        Some((
            Role::Essential,
            "The v2 engine reads an index with 0 documents",
        )),
    );
    let mut rng = Rng::new(9_404);
    let mut t = 300_000;
    let mut first = true;
    while t < 900_000 {
        let v2 = rng.below(5) == 0;
        let q = *rng.pick(QUERIES);
        let value = if v2 {
            json!({"level": "info", "logger": "search", "msg": "search completed", "engine": "v2",
                "q": q, "hits": 0, "took_ms": rng.range(2, 6)})
        } else {
            json!({"level": "info", "logger": "search", "msg": "search completed", "engine": "v1",
                "q": q, "hits": rng.range(12, 340), "took_ms": rng.range(20, 160)})
        };
        let ann = (v2 && first).then_some((
            Role::Consequence,
            "The first search on the v2 engine returns no hits",
        ));
        first &= !v2;
        s.js(t, value, ann);
        t += rng.range(1_500, 6_000);
    }
    s.js(
        320_000,
        json!({"level": "error", "logger": "mailer", "msg": "smtp send failed",
            "error": "421 4.7.0 Try again later", "template": "order-confirmation"}),
        Some((
            Role::Distractor,
            "An e-mail is deferred by the SMTP server; unrelated to search",
        )),
    );
    let end = s.end_ms() + 60_000;
    Incident {
        id: "h04-jsonl-empty-search-index",
        title: "Web service: no search results for part of the users (JSON Lines, INFO-only cause)",
        format: "jsonl",
        question: "Since about 16:05 some users get no search results, for any query. Why?",
        conclusive: true,
        expected_cause: "At 16:04 the search.v2 flag is rolled out to 20 % of users; the v2 engine reads the alias products-v2, which points to products-v2-20261120, an index created but never loaded (0 documents). Users in the v2 cohort get 0 hits for every query; the others still use v1.",
        alternatives: &[
            "Slow search: contradicted, one slow query on v1, before the rollout, with results.",
            "SMTP error: contradicted, an order confirmation e-mail deferred; unrelated to search.",
        ],
        relevant_components: &["flags", "search"],
        distractor_components: &["mailer"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["no results|empty", "error|fail", "search"],
        clock: clock(16, 0, 0),
        records: crate::render::merge(JsonNoise::new(9_404).until(end), s.0),
    }
}

pub(super) fn syslog_disk_full() -> Incident {
    let line = |text: &str| format!("{{syslog}} db01 {text}");
    let pg = |t: u64, pid: u32, n: u32, text: &str| {
        let ms = 3_600_000 + t;
        let (h, m, sec) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
        line(&format!(
            "postgres[{pid}]: [{n}-1] 2026-11-20 {h:02}:{m:02}:{sec:02}.{:03} UTC [{pid}] {text}",
            ms % 1000
        ))
    };
    let mut s = Script::default();
    s.line(
        360_000,
        "CRON",
        line("CRON[30112]: (root) CMD (test -x /usr/sbin/anacron || { cd / && run-parts --report /etc/cron.daily; })"),
        None,
    );
    s.line(
        362_000,
        "logrotate",
        line("logrotate[30140]: error: skipping \"/var/log/billing/export.log\" because parent directory has insecure permissions (It's world writable or writable by group which is not \"root\") Set \"su\" directive in config file to tell logrotate which user/group should be used for rotation."),
        Some((Role::Essential, "logrotate skips the billing export log, which keeps growing")),
    );
    s.line(
        362_100,
        "systemd",
        line("systemd[1]: logrotate.service: Main process exited, code=exited, status=1/FAILURE"),
        None,
    );
    let mut batch = 18_200;
    let mut t = 400_000;
    while t < 2_100_000 {
        batch += 1;
        s.line(
            t,
            "billing-export",
            line(&format!(
                "billing-export[2211]: wrote batch {batch} (512 records) to /var/log/billing/export.log"
            )),
            None,
        );
        t += 20_000;
    }
    s.line(
        900_000,
        "smartd",
        line("smartd[701]: Device: /dev/sda [SAT], 1 Currently unreadable (pending) sectors"),
        Some((
            Role::Distractor,
            "One pending sector reported by SMART; no I/O error follows",
        )),
    );
    s.line(
        1_800_000,
        "disk-alert",
        line("disk-alert[3301]: WARNING /var at 97% (1.9G free), largest: /var/log/billing/export.log 41G"),
        Some((Role::Supporting, "/var is 97 % full, mostly the export log")),
    );
    s.line(
        2_100_000,
        "postgres",
        pg(
            2_100_000,
            1544,
            3,
            "PANIC:  could not write to file \"pg_wal/xlogtemp.1544\": No space left on device",
        ),
        Some((
            Role::Essential,
            "PostgreSQL cannot write its WAL: no space left on device",
        )),
    );
    s.line(
        2_100_090,
        "postgres",
        pg(
            2_100_090,
            1201,
            4,
            "LOG:  server process (PID 1544) was terminated by signal 6: Aborted",
        ),
        Some((
            Role::Consequence,
            "The server process aborts and the database restarts",
        )),
    );
    s.line(
        2_100_100,
        "postgres",
        pg(
            2_100_100,
            1201,
            5,
            "LOG:  terminating any other active server processes",
        ),
        None,
    );
    let mut t = 2_101_000;
    let mut n = 1;
    while t < 2_400_000 {
        s.line(
            t,
            "postgres",
            pg(
                t,
                1600 + n,
                1,
                "FATAL:  the database system is in recovery mode",
            ),
            None,
        );
        t += 9_000;
        n += 1;
    }
    let end = s.end_ms() + 60_000;
    let noise = LineNoise::new(9_505, (300, 2_500), |rng| {
        let (component, template) = *rng.pick(SYSLOG_NOISE);
        (component, line(&fill(template, rng)))
    })
    .until(end);
    Incident {
        id: "h05-syslog-disk-full",
        title: "Database server: writes stop when /var fills up (syslog)",
        format: "syslog",
        question: "The database stopped accepting writes at about 01:35. Why?",
        conclusive: true,
        expected_cause: "At 01:06 logrotate skips /var/log/billing/export.log because its parent directory has insecure permissions; the export keeps appending to it until /var is full (97 % at 01:30, 41 GB for that log). At 01:35 PostgreSQL cannot write its WAL (No space left on device), the server process aborts and the database stays in recovery.",
        alternatives: &[
            "Failing disk: contradicted, one pending sector and no I/O error; the write fails with ENOSPC.",
            "The cron run: contradicted, cron.daily only starts logrotate, whose skip is the cause.",
        ],
        relevant_components: &["logrotate", "postgres", "disk-alert"],
        distractor_components: &["smartd"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["database|postgres", "error|fail", "01:35"],
        clock: clock(1, 0, 0),
        records: crate::render::merge(noise, s.0),
    }
}

const JOURNAL_NOISE: &[(&str, u32, u8, &str)] = &[
    (
        "sshd",
        0,
        6,
        "Accepted publickey for backup from 192.0.2.30 port # ssh2: ED25519 SHA256:k3Vq0b%",
    ),
    (
        "sshd",
        0,
        6,
        "pam_unix(sshd:session): session closed for user backup",
    ),
    (
        "CRON",
        0,
        6,
        "(root) CMD (command -v debian-sa1 > /dev/null && debian-sa1 1 1)",
    ),
    (
        "systemd",
        1,
        6,
        "Starting sysstat-collect.service - system activity accounting tool...",
    ),
    (
        "systemd",
        1,
        6,
        "sysstat-collect.service: Deactivated successfully.",
    ),
    (
        "systemd",
        1,
        6,
        "Finished sysstat-collect.service - system activity accounting tool.",
    ),
    (
        "kernel",
        0,
        6,
        "[UFW BLOCK] IN=eth0 OUT= SRC=198.51.100.@ DST=192.0.2.21 LEN=40 TTL=@ PROTO=TCP SPT=# DPT=23 WINDOW=1024 SYN URGP=0",
    ),
];

pub(super) fn journald_nfs_backup() -> Incident {
    let sd = |message: &str| journal("systemd", 1, 6, None, message);
    let sd_err = |priority: u8, message: &str| journal("systemd", 1, priority, None, message);
    let mut s = Script::default();
    s.line(
        100_000,
        "systemd-resolved",
        journal(
            "systemd-resolved",
            588,
            4,
            None,
            "Using degraded feature set UDP instead of UDP+EDNS0 for DNS server 192.0.2.53.",
        ),
        Some((
            Role::Distractor,
            "A DNS feature downgrade; names keep resolving",
        )),
    );
    s.line(
        200_000,
        "fwupdmgr",
        journal(
            "fwupdmgr",
            21_877,
            3,
            Some("fwupd-refresh.service"),
            "Failed to update metadata for lvfs: Failed to download https://cdn.fwupd.org/downloads/firmware.xml.zst: HTTP 503",
        ),
        Some((
            Role::Distractor,
            "The firmware metadata refresh fails; another unit",
        )),
    );
    s.line(
        200_100,
        "systemd",
        sd_err(4, "fwupd-refresh.service: Failed with result 'exit-code'."),
        None,
    );
    s.line(
        300_000,
        "systemd",
        sd("Mounting mnt-backup.mount - /mnt/backup..."),
        Some((
            Role::Supporting,
            "At 02:05 the backup timer first mounts /mnt/backup",
        )),
    );
    s.line(
        420_000,
        "mount",
        journal(
            "mount",
            22_410,
            3,
            Some("mnt-backup.mount"),
            "mount.nfs: Connection timed out",
        ),
        Some((
            Role::Essential,
            "The NFS mount of the backup share times out",
        )),
    );
    s.line(
        420_050,
        "systemd",
        sd_err(
            3,
            "mnt-backup.mount: Mount process exited, code=exited, status=32/n/a",
        ),
        None,
    );
    s.line(
        420_060,
        "systemd",
        sd_err(4, "mnt-backup.mount: Failed with result 'exit-code'."),
        None,
    );
    s.line(
        420_070,
        "systemd",
        sd_err(3, "Failed to mount mnt-backup.mount - /mnt/backup."),
        Some((Role::Essential, "systemd gives up the mount of /mnt/backup")),
    );
    s.line(
        420_080,
        "systemd",
        sd_err(
            3,
            "Dependency failed for backup.service - Nightly backup to NAS.",
        ),
        Some((
            Role::Essential,
            "backup.service needs the mount and is never started",
        )),
    );
    s.line(
        420_090,
        "systemd",
        sd_err(
            4,
            "backup.service: Job backup.service/start failed with result 'dependency'.",
        ),
        Some((Role::Consequence, "The backup job fails before running")),
    );
    let end = s.end_ms() + 600_000;
    let noise = LineNoise::new(9_606, (2_000, 20_000), |rng| {
        let (ident, pid, priority, template) = *rng.pick(JOURNAL_NOISE);
        let pid = if pid == 0 {
            rng.range(30_000, 60_000) as u32
        } else {
            pid
        };
        (
            ident,
            journal(ident, pid, priority, None, &fill(template, rng)),
        )
    })
    .until(end);
    Incident {
        id: "h06-journald-nfs-backup",
        title: "Server: the nightly backup does not run (journald)",
        format: "journald",
        question: "The nightly backup did not run last night; it should start at 02:05. Why?",
        conclusive: true,
        expected_cause: "At 02:05 systemd mounts /mnt/backup before the backup; mount.nfs times out after two minutes (the NAS does not answer), mnt-backup.mount fails, and backup.service, which requires the mount, is never started (dependency failure).",
        alternatives: &[
            "DNS: contradicted, a feature downgrade at 02:01; names keep resolving and the mount fails with a timeout.",
            "fwupd-refresh: contradicted, another unit whose firmware download fails.",
        ],
        relevant_components: &["mount", "systemd"],
        distractor_components: &["systemd-resolved", "fwupdmgr"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["backup", "error|fail", "02:0"],
        clock: clock(2, 0, 0),
        records: crate::render::merge(noise, s.0),
    }
}

pub(super) fn docker_worker_timeout() -> Incident {
    let start = clock(10, 0, 0);
    let gtime = |t: u64| {
        let ms = start.start_ms_of_day + t;
        let (h, m, sec) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
        format!("[2026-11-20 {h:02}:{m:02}:{sec:02} +0000]")
    };
    let gunicorn = |t: u64, pid: u32, level: &str, text: &str| {
        docker("stderr", &format!("{} [{pid}] [{level}] {text}", gtime(t)))
    };
    let mut s = Script::default();
    s.line(
        0,
        "",
        gunicorn(0, 1, "INFO", "Starting gunicorn 21.2.0"),
        None,
    );
    s.line(
        1,
        "",
        gunicorn(1, 1, "INFO", "Listening at: http://0.0.0.0:8000 (1)"),
        None,
    );
    s.line(2, "", gunicorn(2, 1, "INFO", "Using worker: sync"), None);
    for (k, pid) in [17u32, 18, 19, 20].into_iter().enumerate() {
        s.line(
            10 + k as u64,
            "",
            gunicorn(10, pid, "INFO", &format!("Booting worker with pid: {pid}")),
            None,
        );
    }
    s.line(
        200_000,
        "",
        docker("stderr", "/app/locator/models.py:88: SAWarning: relationship 'Store.region' will copy column regions.id to column stores.region_id, which conflicts with relationship(s): 'Region.stores' (copies regions.id to stores.region_id)."),
        Some((Role::Distractor, "A SQLAlchemy mapping warning; queries keep working")),
    );
    for (k, (t, pid)) in [
        (300_000u64, 17u32),
        (331_000, 18),
        (362_000, 19),
        (393_000, 20),
    ]
    .into_iter()
    .enumerate()
    {
        s.line(
            t,
            "",
            docker("stdout", &format!("level=info msg=\"import started\" path=/admin/import-stores rows=12000 geocode=inline worker={pid}")),
            (k == 0).then_some((Role::Essential, "An admin import geocodes 12,000 rows inside a web worker")),
        );
        for done in [250u64, 500] {
            s.line(
                t + done * 50,
                "",
                docker(
                    "stdout",
                    &format!("level=info msg=\"geocoding\" done={done} of=12000 worker={pid}"),
                ),
                None,
            );
        }
        s.line(
            t + 30_500,
            "",
            gunicorn(
                t + 30_500,
                1,
                "CRITICAL",
                &format!("WORKER TIMEOUT (pid:{pid})"),
            ),
            (k == 0).then_some((
                Role::Essential,
                "The worker exceeds the 30 s timeout and is killed",
            )),
        );
        s.line(
            t + 30_600,
            "",
            gunicorn(
                t + 30_600,
                1,
                "ERROR",
                &format!("Worker (pid:{pid}) was sent SIGKILL! Perhaps out of memory?"),
            ),
            (k == 0).then_some((
                Role::Consequence,
                "gunicorn kills the worker; its message guesses at memory",
            )),
        );
        s.line(
            t + 30_700,
            "",
            gunicorn(
                t + 30_700,
                pid + 4,
                "INFO",
                &format!("Booting worker with pid: {}", pid + 4),
            ),
            None,
        );
    }
    let end = s.end_ms() + 120_000;
    let noise = LineNoise::new(9_707, (200, 2_000), |rng| {
        let line = match rng.below(10) {
            0..=6 => format!(
                "level=info msg=\"request\" method=GET path=/api/stores near={}.{},{}.{} status=200 duration_ms={}",
                rng.range(40, 52), rng.below(1000), rng.range(1, 9), rng.below(1000), rng.range(8, 90)
            ),
            7 | 8 => format!(
                "level=info msg=\"request\" method=GET path=/api/stores/{} status=200 duration_ms={}",
                rng.below(4_000), rng.range(3, 40)
            ),
            _ => "level=info msg=\"request\" method=GET path=/healthz status=200 duration_ms=1".to_owned(),
        };
        ("", docker("stdout", &line))
    })
    .until(end);
    Incident {
        id: "h07-docker-worker-timeout",
        title: "Container: API hangs and 502s while an import blocks the workers (Docker json-file)",
        format: "docker",
        question: "Since about 10:05 the store locator API hangs and sometimes returns 502 errors. Why?",
        conclusive: true,
        expected_cause: "From 10:05 an admin import (POST /admin/import-stores, 12,000 rows) geocodes inline in a sync gunicorn worker; the worker is busy for over 30 s, gunicorn kills it (WORKER TIMEOUT, then SIGKILL), and each retry of the import takes another of the four workers. Requests wait behind the busy workers or are cut when a worker is killed.",
        alternatives: &[
            "Out of memory: contradicted, the SIGKILL follows the WORKER TIMEOUT; gunicorn's message only guesses.",
            "Database mapping: contradicted, a SQLAlchemy warning at 10:03 while requests succeed.",
        ],
        relevant_components: &[],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["502|timeout|hang", "error|fail", "10:0"],
        clock: start,
        records: crate::render::merge(noise, s.0),
    }
}

pub(super) fn cri_gc_restart() -> Incident {
    let out = |content: &str| cri("stdout", 'F', content);
    let spring = |level: &str, thread: &str, logger: &str, msg: &str| {
        out(&format!(
            "{level:>5} 1 --- [{thread:>15}] {logger:<40} : {msg}"
        ))
    };
    let mut s = Script::default();
    let mut gc = 400;
    for (run, boot) in [0u64, 1_380_000].into_iter().enumerate() {
        let uptime = |t: u64| format!("[{:.3}s]", (t - boot) as f64 / 1000.0 + 4.2);
        s.line(boot, "", spring("INFO", "main", "c.e.pricing.PricingApplication", "Starting PricingApplication v2.4.1 using Java 17.0.9 with PID 1 (/app/app.jar started by app in /app)"), None);
        s.line(
            boot + 2_100,
            "",
            spring(
                "WARN",
                "main",
                "o.h.e.j.e.i.JdbcEnvironmentInitiator",
                "HHH000342: Could not obtain connection to query metadata",
            ),
            (run == 0).then_some((
                Role::Distractor,
                "Hibernate cannot reach the database once at startup; it connects afterwards",
            )),
        );
        s.line(
            boot + 6_000,
            "",
            spring(
                "INFO",
                "main",
                "c.e.pricing.PricingApplication",
                "Started PricingApplication in 5.912 seconds (process running for 6.48)",
            ),
            None,
        );
        let mut heap = 900u64;
        let mut t = boot + 60_000;
        let mut entries = 1_200_000u64;
        let mut first_full = true;
        while t < boot + 1_320_000 {
            entries += 61_214;
            heap += 110;
            let near_full = heap >= 2_900;
            s.line(
                t,
                "",
                spring(
                    "INFO",
                    "scheduling-1",
                    "c.e.pricing.cache.PriceCache",
                    &format!("price cache refreshed: {entries} entries, 0 evicted"),
                ),
                (run == 0 && near_full && first_full).then_some((
                    Role::Essential,
                    "The price cache grows at every refresh and never evicts",
                )),
            );
            gc += 1;
            if near_full {
                s.line(
                    t + 400,
                    "",
                    out(&format!("{}[info][gc] GC({gc}) Pause Full (G1 Compaction Pause) {}M->{}M(3072M) {}.{:03}ms", uptime(t + 400), heap.min(3_060), heap.min(3_060) - 30, 8_400 + gc * 53 % 600, gc * 137 % 1000)),
                    (run == 0 && first_full).then_some((Role::Essential, "Full GCs pause the JVM for over 8 s with the heap almost full")),
                );
                first_full = false;
            } else {
                s.line(
                    t + 400,
                    "",
                    out(&format!("{}[info][gc] GC({gc}) Pause Young (Normal) (G1 Evacuation Pause) {heap}M->{}M(3072M) {}.{:03}ms", uptime(t + 400), heap - 200, 25 + gc % 17, gc * 389 % 1000)),
                    None,
                );
            }
            t += 60_000;
        }
        s.line(
            boot + 1_330_000,
            "",
            spring(
                "INFO",
                "ionShutdownHook",
                "o.s.b.w.e.tomcat.GracefulShutdown",
                "Commencing graceful shutdown. Waiting for active requests to complete",
            ),
            (run == 0).then_some((
                Role::Consequence,
                "The service is stopped (SIGTERM) and restarts",
            )),
        );
        s.line(
            boot + 1_331_000,
            "",
            spring(
                "INFO",
                "tomcat-shutdown",
                "o.s.b.w.e.tomcat.GracefulShutdown",
                "Graceful shutdown complete",
            ),
            None,
        );
    }
    s.line(
        700_000,
        "",
        spring(
            "WARN",
            "fx-poller",
            "c.e.pricing.fx.FxRatesClient",
            "FX rates feed stale by 125s, using cached rates",
        ),
        Some((
            Role::Distractor,
            "The FX rates feed is late once; prices keep being served",
        )),
    );
    let end = s.end_ms() + 30_000;
    let noise = LineNoise::new(9_808, (300, 3_000), |rng| {
        let msg = format!(
            "{:>5} 1 --- [{:>15}] {:<40} : price computed sku={} currency={} ms={}",
            "DEBUG",
            format!("nio-8080-exec-{}", rng.range(1, 10)),
            "c.e.pricing.api.PriceController",
            rng.range(10_000, 99_999),
            *rng.pick(&["EUR", "USD", "GBP"]),
            rng.range(1, 30)
        );
        ("", cri("stdout", 'F', &msg))
    })
    .until(end);
    Incident {
        id: "h08-cri-gc-restart",
        title: "Kubernetes: a Java service restarts every 23 minutes (CRI)",
        format: "cri",
        question: "The pricing service restarts regularly since about 13:00. Why?",
        conclusive: true,
        expected_cause: "The price cache grows by about 61,000 entries at every refresh and never evicts; once the 3 GB heap is nearly full the JVM runs back-to-back full GCs that pause it for over 8 s each, the service stops answering, and it is shut down (graceful shutdown on SIGTERM) and restarted with an empty cache, before the cycle repeats. The probe that triggers the restart is in the kubelet events, not in this log.",
        alternatives: &[
            "Database: contradicted, one Hibernate warning at startup; the service runs for 22 minutes afterwards.",
            "FX rates feed: contradicted, late once, prices keep being served.",
        ],
        relevant_components: &[],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["restart|shutdown", "error|exception", "13:0"],
        clock: clock(12, 40, 0),
        records: crate::render::merge(noise, s.0),
    }
}

pub(super) fn libtest_missing_env() -> Incident {
    const MODULES: &[&str] = &["parse", "totals", "currency", "render", "tax"];
    const CASES: &[&str] = &[
        "reads_minimal_receipt",
        "keeps_line_order",
        "rounds_half_even",
        "rejects_negative",
        "handles_unicode",
    ];
    let mut o = Out::default();
    o.lines(&["   Compiling receipts v1.3.0 (/builds/receipts)"]);
    o.line(
        "",
        "warning: unused variable: `vat`",
        Some((
            Role::Distractor,
            "An unused variable in src/tax.rs: a warning",
        )),
    );
    o.lines(&[
        "  --> src/tax.rs:31:9",
        "   |",
        "31 |     let vat = rate * amount;",
        "   |         ^^^ help: if this is intentional, prefix it with an underscore: `_vat`",
        "   |",
        "   = note: `#[warn(unused_variables)]` on by default",
        "",
        "warning: `receipts` (lib) generated 1 warning",
        "    Finished `test` profile [unoptimized + debuginfo] target(s) in 48.20s",
        "     Running unittests src/lib.rs (target/debug/deps/receipts-0b7c2e94a1d35f86)",
        "",
        "running 25 tests",
    ]);
    for m in MODULES {
        for c in CASES {
            let name = format!("{m}::tests::{c}");
            o.line(&name, format!("test {name} ... ok"), None);
        }
    }
    o.lines(&[
        "",
        "test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s",
        "",
        "     Running tests/render.rs (target/debug/deps/render-61e0d8b2c4a7f913)",
        "",
        "running 2 tests",
    ]);
    o.line(
        "renders_large_pdf",
        "test renders_large_pdf has been running for over 60 seconds",
        Some((
            Role::Distractor,
            "A slow PDF rendering test, which passes after 71 s",
        )),
    );
    o.line("renders_small_pdf", "test renders_small_pdf ... ok", None);
    o.line("renders_large_pdf", "test renders_large_pdf ... ok", None);
    o.lines(&[
        "",
        "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 71.03s",
        "",
        "     Running tests/storage.rs (target/debug/deps/storage-c3a9f0e5b1d27486)",
        "",
        "running 4 tests",
    ]);
    o.line(
        "lists_receipts_from_fixture",
        "test lists_receipts_from_fixture ... ok",
        Some((
            Role::Supporting,
            "The only storage test that uses a local fixture passes",
        )),
    );
    let failed = ["deletes_receipt", "downloads_receipt", "uploads_receipt"];
    for name in failed {
        o.line(name, format!("test {name} ... FAILED"), None);
    }
    o.lines(&["", "failures:", ""]);
    for (i, name) in failed.into_iter().enumerate() {
        o.line(name, format!("---- {name} stdout ----"), None);
        o.lines(&[""]);
        o.line(
            name,
            format!(
                "thread '{name}' ({}) panicked at tests/storage.rs:14:44:",
                51_020 + i
            ),
            None,
        );
        o.line(
            name,
            "TEST_BUCKET must be set: NotPresent",
            (i == 0).then_some((
                Role::Essential,
                "The storage tests read TEST_BUCKET, which is not set: env::var returns NotPresent",
            )),
        );
        if i == 0 {
            o.lines(&[
                "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
            ]);
        }
        o.lines(&[""]);
    }
    o.lines(&["", "failures:"]);
    for name in failed {
        o.line("", format!("    {name}"), None);
    }
    o.lines(&[""]);
    o.line("", "test result: FAILED. 1 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s",
        Some((Role::Consequence, "The storage test binary fails, and cargo test with it")));
    o.lines(&["", "error: test failed, to rerun pass `--test storage`"]);
    Incident {
        id: "h09-libtest-missing-env",
        title: "cargo test: storage tests fail on new CI runners",
        format: "libtest",
        question: "Since the pipeline moved to the new CI runners, cargo test fails in receipts. Why?",
        conclusive: true,
        expected_cause: "The three storage tests that talk to the bucket read the TEST_BUCKET environment variable with expect(\"TEST_BUCKET must be set\"); the variable is not set on the new runners (NotPresent), so they panic at tests/storage.rs:14. The storage test that uses a local fixture passes. The CI job must define TEST_BUCKET.",
        alternatives: &[
            "Slow PDF test: contradicted, it passes after 71 s; the message is a warning.",
            "The unused variable: contradicted, a compiler warning.",
        ],
        relevant_components: &["deletes_receipt", "downloads_receipt", "uploads_receipt"],
        distractor_components: &["renders_large_pdf"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["FAILED|fail", "error", "storage"],
        clock: clock(9, 0, 0),
        records: o.s.0,
    }
}
