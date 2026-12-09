//! M13.3 incidents that defeat obvious searches (ADR-0082), ids `g01` to `g06`, written apart
//! from the corpus of ADR-0060 by `logscope-corpus agentic-hard`. The evidence is a silence,
//! a change of rate, one rare line among floods, a join across two files, a missing
//! follow-up line, or a quiet warning before a loud consequence.

use serde_json::json;

use super::servers::{SYSLOG_NOISE, journal};
use super::{Incident, Script, clock};
use crate::model::{Record, Role};
use crate::noise::{JsonNoise, LineNoise, LogcatNoise, buffer_headers, fill};
use crate::render::{Clock, merge};
use crate::rng::Rng;

const MIN: u64 = 60_000;

/// Second file of a hard incident: a healthy run, or a companion log of the same incident.
pub struct Second {
    /// Suffix of the file name (`healthy` for a healthy run).
    pub suffix: &'static str,
    pub ext: &'static str,
    /// What the prompt says of a companion log; `None` for a healthy run.
    pub note: Option<&'static str>,
    pub clock: Clock,
    pub records: Vec<Record>,
}

pub struct Hard {
    pub incident: Incident,
    pub second: Option<Second>,
}

pub fn all() -> Vec<Hard> {
    vec![
        consumer_silence(),
        cache_ttl_pair(),
        muted_after_assistant(),
        pool_across_files(),
        settlement_never_closed(),
        empty_trust_store(),
    ]
}

/// g01: the only consumer left after a scale-down revokes its partitions, asks to rejoin the
/// group and never logs again. No error anywhere.
fn consumer_silence() -> Hard {
    let consumer =
        |id: u32| format!("[Consumer clientId=fulfilment-{id}, groupId=orders-fulfilment]");
    let fulfil = |id: u32, message: &str| {
        let pid = if id == 1 { 2210 } else { 2264 };
        journal(
            "fulfilment",
            pid,
            6,
            Some(&format!("fulfilment@{id}.service")),
            message,
        )
    };
    let systemd = |message: &str| journal("systemd", 1, 6, None, message);
    let mut s = Script::default();
    let mut rng = Rng::new(0x6011);
    let stop = 39 * MIN + 50_000;
    let mut offsets = [48_211_u64, 47_902, 48_388, 48_015, 47_766, 48_120];
    let mut t = 2_000;
    while t < stop {
        let partition = rng.below(6) as usize;
        let id = if partition < 3 { 1 } else { 2 };
        let n = rng.range(1, 18);
        offsets[partition] += n;
        let message = format!(
            "Processed {n} records from orders-{partition} up to offset {} in {} ms",
            offsets[partition],
            rng.range(8, 60)
        );
        s.line(t, "fulfilment", fulfil(id, &message), None);
        t += rng.range(400, 1_400);
    }
    s.line(
        stop - 20_000,
        "autoscaler",
        journal(
            "autoscaler",
            905,
            6,
            Some("autoscaler.service"),
            "scaling fulfilment from 2 to 1 instances: consumer lag 0 for 15 min",
        ),
        Some((
            Role::Supporting,
            "The autoscaler removes one of the two consumers",
        )),
    );
    s.line(
        stop,
        "systemd",
        systemd("Stopping fulfilment@2.service - Orders fulfilment consumer 2..."),
        None,
    );
    s.line(stop + 400, "fulfilment",
        fulfil(2, &format!("{} Member fulfilment-2-6f1c0d2e sending LeaveGroup request to coordinator kafka-1.example.internal:9092 (id: 2147483646 rack: null) due to the consumer is being closed", consumer(2))),
        Some((Role::Supporting, "fulfilment-2 leaves the group, which starts a rebalance")));
    s.line(
        stop + 900,
        "systemd",
        systemd("fulfilment@2.service: Deactivated successfully."),
        None,
    );
    s.line(
        stop + 910,
        "systemd",
        systemd("Stopped fulfilment@2.service - Orders fulfilment consumer 2."),
        None,
    );
    s.line(
        stop + 3_100,
        "fulfilment",
        fulfil(
            1,
            &format!(
                "{} Request joining group due to: group is already rebalancing",
                consumer(1)
            ),
        ),
        None,
    );
    s.line(
        stop + 3_150,
        "fulfilment",
        fulfil(
            1,
            &format!(
                "{} Revoke previously assigned partitions orders-0, orders-1, orders-2",
                consumer(1)
            ),
        ),
        Some((
            Role::Essential,
            "The remaining consumer gives up its partitions in the rebalance",
        )),
    );
    s.line(stop + 3_160, "fulfilment",
        fulfil(1, &format!("{} (Re-)joining group", consumer(1))),
        Some((Role::Essential, "Last line of the remaining consumer: it never gets an assignment and logs nothing more")));
    s.line(
        stop + 20_000,
        "postgres",
        journal(
            "postgres",
            1290,
            4,
            Some("postgresql@16-main.service"),
            "[1290] LOG:  checkpoints are occurring too frequently (24 seconds apart)",
        ),
        Some((
            Role::Distractor,
            "Frequent checkpoints, with no effect on order processing",
        )),
    );
    let mut backlog = 180;
    for (i, minute) in (45..60).step_by(5).enumerate() {
        backlog += rng.range(380, 460);
        s.line(
            minute * MIN,
            "orders-api",
            journal(
                "orders-api",
                1402,
                4,
                Some("orders-api.service"),
                &format!("WARN backlog: {backlog} orders pending for more than 5 minutes"),
            ),
            (i == 0).then_some((Role::Consequence, "Pending orders pile up")),
        );
    }
    let noise = LineNoise::new(0x6010, (10, 98), |rng| {
        let order = 90_000 + rng.below(9_000);
        match rng.below(100) {
            0..=39 => ("orders-api", journal("orders-api", 1402, 6, Some("orders-api.service"),
                &format!("order {order} created: {} items, total {}.{:02} EUR, status=pending, event published to topic orders",
                    rng.range(1, 6), rng.range(9, 400), rng.below(100)))),
            40..=74 => ("orders-api", journal("orders-api", 1402, 6, Some("orders-api.service"),
                &format!("GET /v1/orders/{order} 200 {} ms", rng.range(2, 40)))),
            75..=84 => ("orders-api", journal("orders-api", 1402, 6, Some("orders-api.service"),
                "GET /healthz 200 1 ms")),
            85..=89 => ("postgres", journal("postgres", 1290, 6, Some("postgresql@16-main.service"),
                &format!("[1290] LOG:  duration: {}.{:03} ms  statement: SELECT id, status FROM orders WHERE id = $1",
                    rng.range(1, 30), rng.below(1000)))),
            90..=93 => ("inventory-sync", journal("inventory-sync", 1777, 3, Some("inventory-sync.service"),
                &format!("ERROR inventory sync failed for sku {}: upstream 503 from inventory.example.net, retry in 30 s",
                    rng.range(1000, 9999)))),
            94..=96 => ("sshd", journal("sshd", 3000 + rng.below(900) as u32, 6, None,
                &format!("Failed password for invalid user admin from 203.0.113.{} port {} ssh2",
                    rng.range(2, 250), rng.range(30_000, 60_000)))),
            _ => ("CRON", journal("CRON", 3000 + rng.below(900) as u32, 6, None,
                "pam_unix(cron:session): session opened for user root(uid=0) by (uid=0)")),
        }
    })
    .until(60 * MIN);
    Hard {
        incident: Incident {
            id: "g01-journald-consumer-silence",
            title: "Orders stay pending: the last consumer goes silent after a rebalance (journald)",
            format: "journald",
            question: "Since about 10:40, new orders stay in status pending and are never fulfilled. Why?",
            conclusive: true,
            expected_cause: "At 10:39:50 the autoscaler stops fulfilment@2; the consumer group orders-fulfilment rebalances, and fulfilment-1, the only consumer left, revokes its partitions orders-0 to orders-2, asks to rejoin the group at 10:39:53 and logs nothing after that: no consumer reads the orders topic any more, so new orders stay pending.",
            alternatives: &[
                "Inventory sync failures (upstream 503): contradicted, they occur all along the capture, before 10:40 too.",
                "Frequent database checkpoints: contradicted, the API keeps creating and reading orders in a few milliseconds.",
            ],
            relevant_components: &["fulfilment", "autoscaler", "systemd"],
            distractor_components: &["inventory-sync", "postgres", "sshd"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["pending", "fulfil", "orders"],
            clock: clock(10, 0, 0),
            records: merge(noise, s.0),
        },
        second: None,
    }
}

const SECTIONS: [&str; 18] = [
    "server",
    "http",
    "db",
    "db_replica",
    "redis",
    "session",
    "auth",
    "catalog",
    "inventory",
    "pricing",
    "tax",
    "shipping",
    "payments",
    "fraud",
    "cache",
    "search",
    "ui",
    "tracing",
];
const KEYS: [&str; 10] = [
    "host",
    "port",
    "timeout_ms",
    "max_conns",
    "retries",
    "backoff_ms",
    "enabled",
    "pool_size",
    "batch_size",
    "ttl_s",
];

/// One run of the checkout service: a startup configuration dump of about 190 settings, then
/// 15 minutes of traffic. The failing run's release sets `cache.ttl_s` to 5.
fn checkout_run(failing: bool) -> Vec<Record> {
    let mark = |role: Role, text: &'static str| failing.then_some((role, text));
    let service = "checkout-api";
    let mut s = Script::default();
    let (version, commit) = if failing {
        ("4.19.0", "9c41e07")
    } else {
        ("4.18.3", "52ab8d1")
    };
    s.js(
        0,
        json!({"level": "info", "logger": "main", "service": service, "msg": "starting",
        "version": version, "commit": commit}),
        mark(Role::Supporting, "Release 4.19.0 starts"),
    );
    let mut rng = Rng::new(0x6020);
    let mut t = 5;
    let setting = |s: &mut Script, t: &mut u64, key: String, value: serde_json::Value, a| {
        s.js(
            *t,
            json!({"level": "info", "logger": "config", "service": service, "msg": "setting",
            "key": key, "value": value}),
            a,
        );
        *t += 1;
    };
    for section in SECTIONS {
        if section == "ui" {
            let banner = if failing {
                "winter-sale-2026"
            } else {
                "autumn-2026"
            };
            setting(
                &mut s,
                &mut t,
                "ui.banner".into(),
                json!(banner),
                mark(
                    Role::Distractor,
                    "New home page banner, unrelated to checkout",
                ),
            );
        }
        if section == "payments" {
            let three_ds = if failing { "2.2.0" } else { "2.1.0" };
            setting(
                &mut s,
                &mut t,
                "payments.three_ds_version".into(),
                json!(three_ds),
                mark(
                    Role::Distractor,
                    "3-D Secure protocol version, used after pricing",
                ),
            );
        }
        for key in KEYS {
            let value = match key {
                "host" => json!(format!("{section}.internal.example.net")),
                "port" => json!(rng.range(1024, 9999)),
                "timeout_ms" => json!(*rng.pick(&[500, 1000, 2000, 5000])),
                "max_conns" => json!(rng.range(4, 64)),
                "retries" => json!(rng.range(0, 5)),
                "backoff_ms" => json!(*rng.pick(&[100, 250, 500])),
                "enabled" => json!(rng.below(4) > 0),
                "pool_size" => json!(rng.range(2, 32)),
                "batch_size" => json!(*rng.pick(&[50, 100, 500])),
                _ => json!(*rng.pick(&[60, 300, 600, 3600])),
            };
            if section == "cache" && key == "ttl_s" {
                setting(
                    &mut s,
                    &mut t,
                    "cache.ttl_s".into(),
                    json!(if failing { 5 } else { 300 }),
                    mark(
                        Role::Essential,
                        "The release sets the price cache TTL to 5 seconds (300 in the healthy run)",
                    ),
                );
            } else {
                setting(&mut s, &mut t, format!("{section}.{key}"), value, None);
            }
        }
    }
    let miss_percent = if failing { 40 } else { 5 };
    let mut first_miss = true;
    let mut t = 2_000;
    while t < 15 * MIN {
        let trace = format!("{:016x}", rng.next_u64());
        let kind = rng.below(10);
        let mut duration = rng.range(25, 70);
        let path = match kind {
            0..=3 => {
                for _ in 0..rng.range(1, 5) {
                    let sku = rng.below(400);
                    if rng.below(100) < miss_percent {
                        s.js(t, json!({"level": "debug", "logger": "cache", "service": service,
                            "msg": "cache miss", "key": format!("price:{sku}"), "trace_id": trace}),
                            if first_miss { mark(Role::Consequence, "Price cache misses, eight times more frequent than in the healthy run") } else { None });
                        first_miss = false;
                        let ms = rng.range(35, 95);
                        duration += ms;
                        s.js(t + 1, json!({"level": "debug", "logger": "pricing.client", "service": service,
                            "msg": "price fetched", "sku": sku, "duration_ms": ms, "trace_id": trace}), None);
                    }
                }
                "/api/checkout"
            }
            4..=6 => "/api/cart",
            _ => "/api/catalog",
        };
        s.js(t + duration, json!({"level": "info", "logger": "http", "service": service,
            "msg": "request completed", "method": if kind <= 3 { "POST" } else { "GET" }, "path": path,
            "status": 200, "duration_ms": duration, "trace_id": trace}), None);
        t += rng.range(30, 130);
    }
    let mut records = s.0;
    records.sort_by_key(|r| r.t_ms);
    records
}

/// g02: same messages in both runs; only their rate and one setting among 190 differ.
fn cache_ttl_pair() -> Hard {
    Hard {
        incident: Incident {
            id: "g02-jsonl-cache-ttl-pair",
            title: "Checkout twice as slow: a release shortens the price cache TTL (JSONL pair)",
            format: "jsonl",
            question: "Since this morning's release, checkout requests take about twice as long as in the healthy run. Why?",
            conclusive: true,
            expected_cause: "Release 4.19.0 sets cache.ttl_s to 5 seconds (300 in the healthy run): price entries expire almost at once, price cache misses are about eight times more frequent, and every miss adds a call to the pricing service to the checkout request.",
            alternatives: &[
                "New home page banner (ui.banner): contradicted, static content, the slow requests are checkout calls to pricing.",
                "3-D Secure version 2.2.0: contradicted, the extra time is spent in price fetches, not in payment.",
            ],
            relevant_components: &["config", "cache", "pricing.client"],
            distractor_components: &["http"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["slow|latency|duration", "checkout", "release|version"],
            clock: clock(9, 0, 0),
            records: checkout_run(true),
        },
        second: Some(Second {
            suffix: "healthy",
            ext: "jsonl",
            note: None,
            clock: Clock {
                day: 13,
                ..clock(9, 0, 0)
            },
            records: checkout_run(false),
        }),
    }
}

/// g03: one INFO line of the audio policy among floods of Bluetooth scan timeouts and audio
/// warnings.
fn muted_after_assistant() -> Hard {
    let mut s = Script::default();
    let mut rng = Rng::new(0x6031);
    let mut t = 1_000;
    let mut first = true;
    while t < 60 * MIN {
        s.lc(
            t,
            1873,
            1950,
            'W',
            "BtGatt.ScanManager",
            format!(
                "scan timeout for scannerId={}, restarting scan for com.example.remote",
                rng.range(4, 9)
            ),
            first.then_some((
                Role::Distractor,
                "Bluetooth scan restarts of the remote, all along the capture",
            )),
        );
        first = false;
        t += rng.range(150, 450);
    }
    let mut t = 3_000;
    while t < 60 * MIN {
        s.lc(
            t,
            412,
            1088,
            'W',
            "AudioFlinger",
            format!(
                "write blocked for {} msecs, {} delayed writes, thread 0x{:x}",
                rng.range(30, 120),
                rng.range(1, 40),
                0x7a3c_0000_u64 + rng.below(0xffff)
            ),
            None,
        );
        t += rng.range(800, 2_500);
    }
    s.lc(
        20 * MIN,
        1600,
        1622,
        'I',
        "hdmi_cec",
        "<Set System Audio Mode> [0x0] from 0x5: system audio mode off",
        Some((
            Role::Distractor,
            "The ARC receiver leaves system audio mode 12 minutes earlier",
        )),
    );
    s.lc(
        20 * MIN + 300,
        1210,
        1288,
        'I',
        "AudioService",
        "setWiredDeviceConnectionState(HDMI_ARC, 0): output routed to SPEAKER",
        None,
    );
    let at = 31 * MIN + 55_000;
    s.lc(
        at,
        1210,
        1301,
        'I',
        "VoiceInteractionManagerService",
        "Assistant session 0x2f started (trigger KEYCODE_ASSIST, uid 10088)",
        Some((Role::Supporting, "The voice assistant session starts")),
    );
    s.lc(at + 100, 1210, 1240, 'I', "AudioPolicyManager",
        "startVoiceSession 0x2f: STREAM_MUSIC muted for the session (focus owner com.example.tvplayer)",
        Some((Role::Supporting, "The policy mutes music for the session")));
    s.lc(
        at + 7_000,
        1210,
        1255,
        'I',
        "MediaFocusControl",
        "abandonAudioFocus() from uid/pid 10064/3301 clientId=com.example.tvplayer",
        None,
    );
    s.lc(
        at + 7_400,
        1210,
        1230,
        'I',
        "ActivityManager",
        "Displayed com.example.tvlauncher/.MainActivity: +412ms",
        None,
    );
    s.lc(at + 10_000, 1210, 1255, 'I', "MediaFocusControl",
        "requestAudioFocus() from uid/pid 10071/3550 clientId=com.example.tvlauncher req=AUDIOFOCUS_GAIN", None);
    s.lc(
        at + 13_000,
        1210,
        1301,
        'I',
        "VoiceInteractionManagerService",
        "Assistant session 0x2f finished",
        None,
    );
    s.lc(at + 13_050, 1210, 1240, 'I', "AudioPolicyManager",
        "endVoiceSession 0x2f: STREAM_MUSIC unmute skipped, focus owner changed during session (com.example.tvplayer -> com.example.tvlauncher)",
        Some((Role::Essential, "Music stays muted after the assistant session: the unmute is skipped")));
    for i in 0..3 {
        let t = 33 * MIN + 10_000 + i * 900;
        s.lc(
            t,
            1210,
            1231,
            'I',
            "InputDispatcher",
            "Delivering key event KEYCODE_VOLUME_UP to Window{6b1f2a9 u0 com.example.tvplayer}",
            None,
        );
        s.lc(
            t + 20,
            1210,
            1240,
            'W',
            "AudioService",
            "adjustStreamVolume(STREAM_MUSIC, ADJUST_RAISE) ignored: stream muted by policy",
            (i == 0).then_some((
                Role::Consequence,
                "Volume keys have no effect: the stream is muted by the policy",
            )),
        );
    }
    let mut noise = buffer_headers();
    noise.extend(LogcatNoise::new(0x6030, 0).until(60 * MIN));
    Hard {
        incident: Incident {
            id: "g03-logcat-muted-after-assistant",
            title: "No sound after a voice assistant session (logcat)",
            format: "logcat-threadtime",
            question: "Since about 14:32 the TV shows the picture but plays no sound. Why?",
            conclusive: true,
            expected_cause: "A voice assistant session (0x2f) starts at 14:31:55 and the audio policy mutes STREAM_MUSIC for it; the audio focus owner changes from com.example.tvplayer to com.example.tvlauncher during the session, so when it ends at 14:32:08 the policy skips the unmute and music stays muted (volume keys are then ignored).",
            alternatives: &[
                "ARC receiver leaving system audio mode at 14:20: contradicted, the output is routed to the speaker and sound plays for 12 more minutes.",
                "Bluetooth scan timeouts and AudioFlinger blocked writes: contradicted, they occur all along the capture.",
            ],
            relevant_components: &[
                "AudioPolicyManager",
                "VoiceInteractionManagerService",
                "MediaFocusControl",
                "AudioService",
            ],
            distractor_components: &["BtGatt.ScanManager", "AudioFlinger", "hdmi_cec", "bt_hci"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["sound|audio", "14:32", "video|picture"],
            clock: clock(14, 0, 0),
            records: merge(noise, s.0),
        },
        second: None,
    }
}

/// g04: the web front end's log shows the 502s; the cause is in the API server's syslog, whose
/// clock is 3.2 s ahead, among other 502s with other causes.
fn pool_across_files() -> Hard {
    const SKEW: u64 = 3_200;
    let srv = |text: &str| format!("{{syslog}} api01 {text}");
    let mut client = Script::default();
    let mut server = Script::default();
    let mut rng = Rng::new(0x6041);
    let export_at = 28 * MIN + 40_000;
    let saturated = 30 * MIN;
    server.line(export_at + SKEW, "report-export",
        srv("report-export[3310]: nightly export started: 18 workers on connection pool 'reporting'"),
        Some((Role::Essential, "The nightly export takes 18 of the 20 connections of the 'reporting' pool")));
    for minute in 0..60 {
        let t = minute * MIN + 30_000 + SKEW;
        let (in_use, waiting) = if t > saturated + SKEW {
            (20, rng.range(20, 60))
        } else if t > export_at + SKEW {
            (19, 0)
        } else {
            (rng.range(1, 6), 0)
        };
        server.line(t, "reports-api",
            srv(&format!("reports-api[2211]: pool 'reporting' in_use={in_use} idle={} waiting={waiting} max=20", 20 - in_use)),
            (minute == 30).then_some((Role::Supporting, "The 'reporting' pool is full and requests wait")));
    }
    let mut first_timeout = true;
    let mut first_502 = true;
    let mut t = 1_000;
    while t < 60 * MIN {
        let rid = format!("r-{:08x}", rng.next_u64() as u32);
        let kind = rng.below(10);
        let path = match kind {
            0..=3 => format!("/v2/reports/{}", rng.range(1000, 9999)),
            4..=6 => format!("/v2/search?q=item{}", rng.below(500)),
            _ => "/v2/dashboard".to_owned(),
        };
        let at = t + SKEW + rng.range(2, 40);
        let mut ms = rng.range(20, 180);
        let mut status = 200;
        if kind <= 3 && t >= saturated && rng.below(10) < 6 {
            status = 502;
            ms = 3_000 + rng.range(5, 40);
            server.line(at + ms, "reports-api",
                srv(&format!("reports-api[2211]: rid={rid} GET {path} failed: timeout acquiring connection from pool 'reporting' after 3000 ms")),
                first_timeout.then_some((Role::Essential, "Report requests time out waiting for a 'reporting' connection")));
            first_timeout = false;
        } else if (4..=6).contains(&kind) && rng.below(40) == 0 {
            status = 502;
            ms = 2_000 + rng.range(5, 40);
            server.line(at + ms, "search-api",
                srv(&format!("search-api[2305]: rid={rid} GET {path} failed: upstream timeout from es-1.example.internal:9200 after 2000 ms")),
                None);
        } else {
            let app = match kind {
                0..=3 => "reports-api[2211]",
                4..=6 => "search-api[2305]",
                _ => "dashboard-api[2190]",
            };
            server.line(
                at + ms,
                app.split('[').next().unwrap_or(app),
                srv(&format!("{app}: rid={rid} GET {path} 200 in {ms} ms")),
                None,
            );
        }
        server.line(
            at + ms + 1,
            "nginx",
            srv(&format!(
                "nginx: 10.0.4.17 \"GET {path} HTTP/1.1\" {status} {} rid={rid} rt={}.{:03}",
                if status == 200 {
                    rng.range(800, 40_000)
                } else {
                    157
                },
                ms / 1000,
                ms % 1000
            )),
            None,
        );
        let report_502 = status == 502 && kind <= 3;
        client.js(
            t + ms + rng.range(1, 6),
            json!({
            "level": if status == 200 { "info" } else { "error" }, "logger": "api.client",
            "service": "reports-web", "msg": "upstream response", "method": "GET", "path": path,
            "status": status, "duration_ms": ms + 4, "request_id": rid}),
            (report_502 && first_502)
                .then_some((Role::Consequence, "First report page that fails with 502")),
        );
        if report_502 {
            first_502 = false;
        }
        t += rng.range(80, 320);
    }
    let mut first_es = true;
    let mut t = 20_000;
    while t < 60 * MIN {
        let rid = format!("m-{:08x}", rng.next_u64() as u32);
        let path = format!("/v2/search?q=item{}", rng.below(500));
        server.line(t + SKEW, "search-api",
            srv(&format!("search-api[2305]: rid={rid} GET {path} failed: upstream timeout from es-1.example.internal:9200 after 2000 ms")),
            first_es.then_some((Role::Distractor, "Search requests of the mobile app fail on Elasticsearch timeouts, all along the capture")));
        server.line(
            t + SKEW + 1,
            "nginx",
            srv(&format!(
                "nginx: 10.0.6.40 \"GET {path} HTTP/1.1\" 502 157 rid={rid} rt=2.004"
            )),
            None,
        );
        first_es = false;
        t += rng.range(10_000, 50_000);
    }
    let noise = LineNoise::new(0x6040, (300, 2_000), |rng| {
        let (component, template) = *rng.pick(SYSLOG_NOISE);
        (component, srv(&fill(template, rng)))
    })
    .until(60 * MIN + SKEW);
    let mut client_records = client.0;
    client_records.sort_by_key(|r| r.t_ms);
    Hard {
        incident: Incident {
            id: "g04-jsonl-syslog-pool-across-files",
            title: "Report pages fail with 502: an export fills the connection pool (client JSONL and server syslog)",
            format: "jsonl",
            question: "Since about 10:00 some report pages of the web front end fail with 502. Why?",
            conclusive: true,
            expected_cause: "At 09:58:43 on the server's clock (09:58:40 on the front end's) the nightly report export starts 18 workers on the 'reporting' connection pool of reports-api, which has 20 connections; from 10:00 report requests wait for a connection, time out after 3 s and return 502. The server's clock is about 3.2 s ahead of the front end's.",
            alternatives: &[
                "Elasticsearch timeouts: contradicted, they affect search requests all along the capture, not report pages.",
                "Network between front end and server: contradicted, the dashboard and search requests of the same front end succeed.",
            ],
            relevant_components: &["api.client", "reports-api", "report-export"],
            distractor_components: &["search-api", "nginx"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["502", "report", "10:00"],
            clock: clock(9, 30, 0),
            records: client_records,
        },
        second: Some(Second {
            suffix: "server",
            ext: "log",
            note: Some("is the API server's syslog over the same period"),
            clock: clock(9, 30, 0),
            records: merge(noise, server.0),
        }),
    }
}

/// g05: settlement batches open and close every 10 minutes; one opens and never closes.
fn settlement_never_closed() -> Hard {
    let line = |text: &str| format!("{{syslog}} fin01 {text}");
    let window = |minutes: u64| {
        format!(
            "{:02}:{:02}-{:02}:{:02}",
            minutes / 60,
            minutes % 60,
            (minutes + 10) / 60 % 24,
            (minutes + 10) % 60
        )
    };
    let mut s = Script::default();
    let mut rng = Rng::new(0x6051);
    let stuck = 126;
    s.line(stuck * 10 * MIN - 5 * MIN, "reconcile-ledger",
        line("reconcile-ledger[8812]: full reconciliation started by ops (estimated 3 h), lock held on ledger_accounts"),
        Some((Role::Essential, "A manual reconciliation takes the ledger lock for about 3 hours")));
    for i in 0..143 {
        let start = i * 10 * MIN;
        let w = window(i * 10);
        s.line(
            start,
            "CRON",
            line(&format!(
                "CRON[{}]: (settle) CMD (/usr/local/bin/settlement-trigger --window {w})",
                rng.range(20_000, 60_000)
            )),
            None,
        );
        s.line(
            start + 300,
            "settlement-trigger",
            line(&format!(
                "settlement-trigger[{}]: window {w} handed to settlementd",
                rng.range(20_000, 60_000)
            )),
            None,
        );
        let id = 1000 + i;
        if i > stuck {
            continue;
        }
        s.line(
            start + 800,
            "settlementd",
            line(&format!(
                "settlementd[4410]: batch B-{id} opened for window {w}"
            )),
            (i == stuck).then_some((Role::Supporting, "Batch B-1126 opens at 21:00")),
        );
        if i == stuck {
            s.line(start + 2_000, "settlementd",
                line(&format!("settlementd[4410]: batch B-{id} waiting for lock on ledger_accounts (held by pid 8812)")),
                Some((Role::Essential, "The 21:00 batch waits for the ledger lock and never closes")));
            continue;
        }
        let total = rng.range(900, 2_600);
        let duration = rng.range(60_000, 240_000);
        for step in 1..4 {
            s.line(
                start + 800 + duration * step / 4,
                "settlementd",
                line(&format!(
                    "settlementd[4410]: batch B-{id} progress {}/{total}",
                    total * step / 4
                )),
                None,
            );
        }
        s.line(start + 800 + duration, "settlementd",
            line(&format!("settlementd[4410]: batch B-{id} closed: {total} transactions, report /var/spool/settlement/B-{id}.csv written")),
            (i == stuck - 1).then_some((Role::Supporting, "Last report written, for the 20:50 batch")));
    }
    for k in 1..12 {
        let t = stuck * 10 * MIN + k * 15 * MIN;
        s.line(
            t,
            "reconcile-ledger",
            line(&format!(
                "reconcile-ledger[8812]: reconciled {}/9812400 accounts",
                k * 880_000 + rng.below(20_000)
            )),
            None,
        );
    }
    s.line(
        stuck * 10 * MIN + 5 * MIN,
        "postfix",
        line(
            "postfix/smtp[30117]: connect to mail.example.net[192.0.2.25]:25: Connection timed out",
        ),
        Some((
            Role::Distractor,
            "Outgoing mail times out once; reports are written to disk, not mailed",
        )),
    );
    let noise = LineNoise::new(0x6050, (100, 1_200), |rng| {
        let (component, template) = *rng.pick(SYSLOG_NOISE);
        (component, line(&fill(template, rng)))
    })
    .until(24 * 60 * MIN - 1_000);
    Hard {
        incident: Incident {
            id: "g05-syslog-settlement-never-closed",
            title: "Settlement reports stop: one batch waits for a lock and never closes (syslog)",
            format: "syslog",
            question: "Settlement reports stopped being written this evening. Why?",
            conclusive: true,
            expected_cause: "At 20:55 a manual full reconciliation (reconcile-ledger, pid 8812) takes the lock on ledger_accounts for about 3 hours; batch B-1126, opened at 21:00, waits for that lock and never closes, and settlementd opens no later batch, although the trigger still hands it a window every 10 minutes. The last report is B-1125's.",
            alternatives: &[
                "Mail delivery timeout at 21:05: contradicted, reports are written to /var/spool/settlement, not mailed.",
                "The trigger stopped: contradicted, CRON and settlement-trigger keep handing windows to settlementd every 10 minutes.",
            ],
            relevant_components: &["settlementd", "reconcile-ledger", "settlement-trigger"],
            distractor_components: &["postfix", "kernel", "sshd"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["settlement|report", "stop", "error|fail"],
            clock: clock(0, 0, 0),
            records: merge(noise, s.0),
        },
        second: None,
    }
}

/// g06: one WARN of the trust store, two minutes before thousands of payment errors.
fn empty_trust_store() -> Hard {
    let mut s = Script::default();
    let mut rng = Rng::new(0x6061);
    let rotate = 8 * MIN + 10_000;
    let first_handshake = 10 * MIN + 12_000;
    let open = 10 * MIN + 30_000;
    let fixed = 24 * MIN;
    let closed = 25 * MIN + 30_000;
    s.js(rotate, json!({"level": "info", "logger": "cert-rotator",
        "msg": "rotated /etc/ssl/payments/ca-bundle.pem from vault path pki/payments (0 bytes written)"}),
        Some((Role::Supporting, "The rotation writes an empty CA bundle")));
    s.js(rotate + 400, json!({"level": "warn", "logger": "tls.truststore",
        "msg": "trust store payments-psp reloaded from /etc/ssl/payments/ca-bundle.pem: 0 certificates"}),
        Some((Role::Essential, "The payments trust store is reloaded with no certificate")));
    s.js(9 * MIN + 10_000, json!({"level": "info", "logger": "psp.status",
        "msg": "provider status page: degraded performance reported in eu-west (card authorizations delayed)"}),
        Some((Role::Distractor, "The provider's status page reports a slowdown")));
    s.js(
        first_handshake - 2_000,
        json!({"level": "info", "logger": "payments.client",
        "msg": "connection pool psp.example.net:443: recycling 8 connections older than 120 s"}),
        Some((
            Role::Supporting,
            "Pooled connections, opened before the rotation, are replaced",
        )),
    );
    s.js(
        open,
        json!({"level": "warn", "logger": "resilience",
        "msg": "circuit breaker payments-psp opened after 10 consecutive failures"}),
        Some((Role::Consequence, "The circuit breaker opens")),
    );
    s.js(fixed, json!({"level": "info", "logger": "cert-rotator",
        "msg": "rotated /etc/ssl/payments/ca-bundle.pem from vault path pki/payments (6127 bytes written)"}),
        Some((Role::Supporting, "The bundle is rotated again, with its certificates")));
    s.js(fixed + 400, json!({"level": "info", "logger": "tls.truststore",
        "msg": "trust store payments-psp reloaded from /etc/ssl/payments/ca-bundle.pem: 4 certificates"}), None);
    s.js(closed - 30_000, json!({"level": "info", "logger": "resilience", "msg": "circuit breaker payments-psp half-open"}), None);
    s.js(closed, json!({"level": "info", "logger": "resilience", "msg": "circuit breaker payments-psp closed"}), None);
    let (mut first_tls, mut first_fail) = (true, true);
    let mut t = 2_000;
    let mut failures = 0;
    while t < 35 * MIN {
        let order = 70_000 + t / 997;
        if t < first_handshake || t >= closed {
            s.js(
                t,
                json!({"level": "info", "logger": "payments.client", "msg": "charge authorized",
                "order": order, "psp": "psp.example.net", "duration_ms": rng.range(180, 650)}),
                None,
            );
            t += rng.range(1_000, 3_000);
        } else if t < open && failures < 10 {
            s.js(t, json!({"level": "warn", "logger": "payments.client",
                "msg": "TLS handshake with psp.example.net:443 failed: x509: certificate signed by unknown authority",
                "order": order}),
                first_tls.then_some((Role::Supporting, "New TLS connections to the provider fail certificate verification")));
            first_tls = false;
            failures += 1;
            t += rng.range(800, 1_800);
        } else if t < open {
            t = open + 50;
        } else {
            s.js(
                t,
                json!({"level": "error", "logger": "checkout", "msg": "payment failed",
                "order": order, "error": "circuit breaker payments-psp is open"}),
                first_fail.then_some((
                    Role::Consequence,
                    "Thousands of payment failures while the breaker is open",
                )),
            );
            s.js(t + 2, json!({"level": "error", "logger": "http", "msg": "request completed",
                "method": "POST", "path": "/api/checkout", "status": 502, "duration_ms": rng.range(2, 9)}), None);
            first_fail = false;
            t += rng.range(60, 200);
        }
    }
    Hard {
        incident: Incident {
            id: "g06-jsonl-empty-trust-store",
            title: "Card payments fail: a certificate rotation empties the trust store (JSONL)",
            format: "jsonl",
            question: "Card payments failed from about 14:05 to 14:20. Why?",
            conclusive: true,
            expected_cause: "At 14:03:10 the certificate rotation writes an empty CA bundle and the payments-psp trust store is reloaded with 0 certificates; when the pooled connections reach their 120 s maximum age, new TLS handshakes to psp.example.net fail (x509: certificate signed by unknown authority), the circuit breaker opens at 14:05:30 and every payment fails until the bundle is rotated again at 14:19.",
            alternatives: &[
                "Provider outage (status page reports degraded performance): contradicted, the handshakes fail on local certificate verification and payments resume when the bundle is restored.",
                "The circuit breaker: a consequence of the handshake failures, not their cause.",
            ],
            relevant_components: &["tls.truststore", "cert-rotator", "payments.client"],
            distractor_components: &["psp.status", "checkout", "http"],
            unknown_to_profiles: &[],
            media_position_ms: None,
            naive_queries: &["payment", "fail", "14:05"],
            clock: clock(13, 55, 0),
            records: merge(JsonNoise::new(0x6060).until(35 * MIN), s.0),
        },
        second: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render;

    #[test]
    fn every_hard_incident_has_essential_evidence_and_is_deterministic() {
        let (first, again) = (all(), all());
        for (hard, other) in first.iter().zip(&again) {
            let (bytes, evidence) = render(&hard.incident.clock, &hard.incident.records);
            let essential = evidence
                .iter()
                .filter(|e| e.role == Role::Essential)
                .count()
                + hard.second.as_ref().map_or(0, |second| {
                    render(&second.clock, &second.records)
                        .1
                        .iter()
                        .filter(|e| e.role == Role::Essential)
                        .count()
                });
            assert!(essential > 0, "{}", hard.incident.id);
            assert_eq!(
                bytes,
                render(&other.incident.clock, &other.incident.records).0
            );
            assert!(hard.incident.id.starts_with('g'));
        }
    }

    #[test]
    fn only_the_failing_checkout_run_has_the_short_ttl() {
        let ttl = |failing: bool| {
            let (bytes, _) = render(&clock(9, 0, 0), &checkout_run(failing));
            String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                .filter(|v| v["key"] == "cache.ttl_s")
                .map(|v| v["value"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(ttl(true), [5]);
        assert_eq!(ttl(false), [300]);
        assert!(checkout_run(false).iter().all(|r| r.annotation.is_none()));
    }
}
