//! M10 incidents in server and container formats: syslog (RFC 3164), journald JSON, Docker
//! json-file and Kubernetes CRI. The message texts of systemd, the kernel, nginx, Node.js and
//! Go follow the programs' real wording; hosts, addresses and names are from the
//! documentation ranges or invented.

use serde_json::json;

use super::{Incident, Script, clock};
use crate::model::{Body, Role};
use crate::noise::{LineNoise, fill};
use crate::rng::Rng;

pub(super) const SYSLOG_NOISE: &[(&str, &str)] = &[
    (
        "CRON",
        "CRON[#]: (www-data) CMD (php /var/www/shop/bin/console messenger:consume async --time-limit=55)",
    ),
    (
        "CRON",
        "CRON[#]: (www-data) CMD (php /var/www/shop/bin/console messenger:consume async --time-limit=55)",
    ),
    (
        "CRON",
        "CRON[#]: pam_unix(cron:session): session opened for user www-data(uid=33) by (uid=0)",
    ),
    (
        "CRON",
        "CRON[#]: pam_unix(cron:session): session closed for user www-data",
    ),
    (
        "sshd",
        "sshd[#]: Accepted publickey for deploy from 192.0.2.10 port # ssh2",
    ),
    (
        "sshd",
        "sshd[#]: pam_unix(sshd:session): session closed for user deploy",
    ),
    (
        "kernel",
        "kernel: [UFW BLOCK] IN=eth0 OUT= MAC=52:54:00:12:34:56:52:54:00:65:43:21:08:00 SRC=203.0.113.@ DST=192.0.2.20 LEN=44 TOS=0x00 PREC=0x00 TTL=@ ID=# PROTO=TCP SPT=# DPT=# WINDOW=1024 RES=0x00 SYN URGP=0",
    ),
    (
        "kernel",
        "kernel: [UFW BLOCK] IN=eth0 OUT= MAC=52:54:00:12:34:56:52:54:00:65:43:21:08:00 SRC=198.51.100.@ DST=192.0.2.20 LEN=40 TOS=0x00 PREC=0x00 TTL=@ ID=# PROTO=TCP SPT=# DPT=# WINDOW=65535 RES=0x00 SYN URGP=0",
    ),
    (
        "systemd",
        "systemd[1]: Starting phpsessionclean.service - Clean php session files...",
    ),
    (
        "systemd",
        "systemd[1]: phpsessionclean.service: Deactivated successfully.",
    ),
    (
        "systemd",
        "systemd[1]: Finished phpsessionclean.service - Clean php session files.",
    ),
    (
        "systemd-timesyncd",
        "systemd-timesyncd[612]: Network configuration changed, trying to establish connection.",
    ),
];

pub(super) fn syslog_oom_kill() -> Incident {
    let line = |text: &str| format!("{{syslog}} web01 {text}");
    let mut s = Script::default();
    s.line(200_000, "smartd",
        line("smartd[701]: Device: /dev/sda [SAT], SMART Usage Attribute: 194 Temperature_Celsius changed from 62 to 64"),
        Some((Role::Distractor, "Disk temperature up by 2 degrees, no I/O error")));
    for k in 0..12u64 {
        s.line(
            300_000 + k * 4_700,
            "sshd",
            line(&format!(
                "sshd[{}]: Failed password for invalid user admin from 203.0.113.77 port {} ssh2",
                21_400 + k * 3,
                40_112 + k * 517
            )),
            (k == 0).then_some((
                Role::Distractor,
                "SSH password guessing from one address, no login succeeds",
            )),
        );
    }
    s.line(
        600_000,
        "CRON",
        line("CRON[24410]: (root) CMD (/usr/local/bin/rebuild-search-index --full)"),
        Some((
            Role::Supporting,
            "The nightly full search index rebuild starts at 03:10",
        )),
    );
    s.line(
        604_000,
        "rebuild-search-index",
        line("rebuild-search-index[24412]: loading 1843211 products into memory"),
        Some((
            Role::Supporting,
            "The rebuild loads the whole catalogue in memory",
        )),
    );
    s.line(845_000, "kernel",
        line("kernel: rebuild-search-index invoked oom-killer: gfp_mask=0x140cca(GFP_HIGHUSER_MOVABLE|__GFP_COMP), order=0, oom_score_adj=0"),
        Some((Role::Essential, "The index rebuild exhausts memory and triggers the OOM killer")));
    s.line(845_010, "kernel",
        line("kernel: Out of memory: Killed process 1187 (php-fpm8.2) total-vm:2316544kB, anon-rss:1873412kB, file-rss:0kB, shmem-rss:18432kB, UID:0 pgtables:4096kB oom_score_adj:0"),
        Some((Role::Essential, "The OOM killer kills the php-fpm master process")));
    s.line(845_400, "systemd",
        line("systemd[1]: php8.2-fpm.service: A process of this unit has been killed by the OOM killer."),
        None);
    s.line(
        845_420,
        "systemd",
        line("systemd[1]: php8.2-fpm.service: Main process exited, code=killed, status=9/KILL"),
        Some((Role::Supporting, "php-fpm's main process is gone")),
    );
    s.line(
        845_430,
        "systemd",
        line("systemd[1]: php8.2-fpm.service: Failed with result 'oom-kill'."),
        Some((
            Role::Essential,
            "php8.2-fpm.service fails and is not restarted",
        )),
    );
    let requests = [
        "GET /cart",
        "GET /",
        "GET /product/48213",
        "POST /checkout",
        "GET /search?q=lamp",
    ];
    let mut rng = Rng::new(7_007);
    let mut t = 845_900;
    let mut first = true;
    while t < 1_180_000 {
        s.line(t, "nginx",
            line(&format!("nginx: {{nginx}} [error] 1032#1032: *{} connect() to unix:/run/php/php8.2-fpm.sock failed (111: Connection refused) while connecting to upstream, client: 198.51.100.{}, server: shop.example.com, request: \"{} HTTP/2.0\", upstream: \"fastcgi://unix:/run/php/php8.2-fpm.sock:\", host: \"shop.example.com\"",
                48_211 + t / 100, rng.range(2, 250), rng.pick(&requests))),
            first.then_some((Role::Consequence, "First 502: nginx cannot reach the php-fpm socket")));
        first = false;
        t += rng.range(700, 2_500);
    }
    s.line(
        1_102_000,
        "rebuild-search-index",
        line("rebuild-search-index[24412]: index rebuild finished in 498 s (1843211 products)"),
        None,
    );
    let end = s.end_ms() + 60_000;
    let noise = LineNoise::new(707, (200, 1_500), |rng| {
        let (component, template) = *rng.pick(SYSLOG_NOISE);
        (component, line(&fill(template, rng)))
    })
    .until(end);
    Incident {
        id: "i07-syslog-oom-kill",
        title: "Web server: 502s after the OOM killer stops php-fpm (syslog)",
        format: "syslog",
        question: "Since about 03:14 the shop answers 502 Bad Gateway. Why?",
        conclusive: true,
        expected_cause: "At 03:10 cron starts a full search index rebuild that loads the catalogue in memory; at 03:14 the kernel OOM killer kills the php-fpm master process, php8.2-fpm.service fails with result 'oom-kill' and is not restarted, so nginx cannot reach the PHP socket and answers 502.",
        alternatives: &[
            "SSH password guessing from 203.0.113.77: contradicted, failed logins only, 8 minutes earlier, none succeeds.",
            "Disk: contradicted, a 2-degree temperature change and no I/O error.",
        ],
        relevant_components: &["kernel", "systemd", "CRON"],
        distractor_components: &["sshd", "smartd"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["502|bad gateway", "error|fail", "03:14"],
        clock: clock(3, 0, 0),
        records: crate::render::merge(noise, s.0),
    }
}

/// One `journalctl -o json` entry, with the realtime placeholder.
pub(super) fn journal(
    ident: &str,
    pid: u32,
    priority: u8,
    unit: Option<&str>,
    message: &str,
) -> String {
    let mut entry = json!({
        "__REALTIME_TIMESTAMP": "{epoch_us}",
        "_HOSTNAME": "app02",
        "PRIORITY": priority.to_string(),
        "SYSLOG_IDENTIFIER": ident,
        "_PID": pid.to_string(),
        "MESSAGE": message,
        "_TRANSPORT": if ident == "systemd" { "journal" } else if unit.is_some() { "stdout" } else { "syslog" },
    });
    if let Some(unit) = unit {
        entry["_SYSTEMD_UNIT"] = json!(unit);
    }
    entry.to_string()
}

pub(super) fn journald_restart_loop() -> Incident {
    const WORKER: &str = "orders-worker.service";
    let systemd = |s: &mut Script, t: u64, priority: u8, message: &str, a: Option<(Role, &str)>| {
        s.line(
            t,
            "systemd",
            journal("systemd", 1, priority, None, message),
            a,
        );
    };
    let mut s = Script::default();
    s.line(
        120_000,
        "systemd-resolved",
        journal(
            "systemd-resolved",
            540,
            4,
            Some("systemd-resolved.service"),
            "Using degraded feature set UDP instead of UDP+EDNS0 for DNS server 192.0.2.53.",
        ),
        Some((
            Role::Distractor,
            "DNS feature downgrade 7 minutes earlier; names keep resolving",
        )),
    );
    s.line(300_000, "postgres",
        journal("postgres", 1290, 6, Some("postgresql@16-main.service"),
            "[1290] LOG:  duration: 1840.512 ms  statement: SELECT o.id, o.status FROM orders o JOIN order_items i ON i.order_id = o.id WHERE o.customer_id = $1"),
        Some((Role::Distractor, "One slow query, 4 minutes earlier")));
    s.line(540_000, "deploy",
        journal("deploy", 31877, 6, None,
            "release 2026.11.20-2: updated /etc/orders/worker.env (AMQP_URL removed, RABBITMQ_URL added)"),
        Some((Role::Essential, "Release 2026.11.20-2 renames AMQP_URL to RABBITMQ_URL in the worker's environment file")));
    systemd(
        &mut s,
        545_000,
        6,
        "Stopping orders-worker.service - Orders queue worker...",
        None,
    );
    systemd(
        &mut s,
        545_050,
        6,
        "orders-worker.service: Deactivated successfully.",
        None,
    );
    systemd(
        &mut s,
        545_060,
        6,
        "Stopped orders-worker.service - Orders queue worker.",
        None,
    );
    systemd(
        &mut s,
        545_070,
        6,
        "Started orders-worker.service - Orders queue worker.",
        Some((
            Role::Supporting,
            "The deployment restarts the worker with the new environment",
        )),
    );
    for k in 0..5u64 {
        let base = 545_070 + k * 400;
        s.line(
            base + 180,
            "orders-worker",
            journal(
                "orders-worker",
                31902 + k as u32 * 7,
                2,
                Some(WORKER),
                "fatal: required environment variable AMQP_URL is not set",
            ),
            (k == 0).then_some((
                Role::Essential,
                "The worker exits at startup: AMQP_URL is not set",
            )),
        );
        systemd(
            &mut s,
            base + 190,
            5,
            "orders-worker.service: Main process exited, code=exited, status=78/CONFIG",
            (k == 0).then_some((Role::Supporting, "Exit status 78 (configuration error)")),
        );
        systemd(
            &mut s,
            base + 191,
            4,
            "orders-worker.service: Failed with result 'exit-code'.",
            None,
        );
        systemd(
            &mut s,
            base + 300,
            6,
            &format!(
                "orders-worker.service: Scheduled restart job, restart counter is at {}.",
                k + 1
            ),
            None,
        );
        systemd(
            &mut s,
            base + 301,
            6,
            "Stopped orders-worker.service - Orders queue worker.",
            None,
        );
        if k < 4 {
            systemd(
                &mut s,
                base + 400,
                6,
                "Started orders-worker.service - Orders queue worker.",
                None,
            );
        }
    }
    let last = 545_070 + 4 * 400 + 302;
    systemd(
        &mut s,
        last,
        4,
        "orders-worker.service: Start request repeated too quickly.",
        Some((
            Role::Essential,
            "systemd gives up after 5 starts: the worker stays stopped",
        )),
    );
    systemd(
        &mut s,
        last + 1,
        4,
        "orders-worker.service: Failed with result 'exit-code'.",
        None,
    );
    systemd(
        &mut s,
        last + 2,
        3,
        "Failed to start orders-worker.service - Orders queue worker.",
        Some((Role::Consequence, "The worker unit is failed")),
    );
    for k in 0..6u64 {
        s.line(
            600_000 + k * 60_000,
            "orders-api",
            journal(
                "orders-api",
                2210,
                4,
                Some("orders-api.service"),
                &format!(
                    "{} orders pending for more than 60 s (oldest 18231)",
                    40 + k * 57
                ),
            ),
            (k == 0).then_some((Role::Consequence, "Orders pile up in pending")),
        );
    }
    let end = s.end_ms() + 60_000;
    let mut noise = LineNoise::new(808, (150, 900), |rng| match rng.below(20) {
        0..=9 => (
            "orders-api",
            journal(
                "orders-api",
                2210,
                6,
                Some("orders-api.service"),
                &format!(
                    "GET /api/orders/{} 200 {}ms",
                    rng.below(90_000),
                    rng.range(3, 120)
                ),
            ),
        ),
        10..=12 => (
            "orders-api",
            journal(
                "orders-api",
                2210,
                6,
                Some("orders-api.service"),
                &format!("POST /api/orders 201 {}ms", rng.range(20, 240)),
            ),
        ),
        13..=15 => (
            "orders-worker",
            journal(
                "orders-worker",
                2231,
                6,
                Some(WORKER),
                &format!(
                    "processed order.created id={} in {}ms",
                    17_000 + rng.below(1_200),
                    rng.range(8, 90)
                ),
            ),
        ),
        16 => (
            "CRON",
            journal(
                "CRON",
                30_000 + rng.below(1_000) as u32,
                6,
                None,
                "pam_unix(cron:session): session opened for user root(uid=0) by (uid=0)",
            ),
        ),
        17 => (
            "sshd",
            journal(
                "sshd",
                28_000 + rng.below(1_000) as u32,
                6,
                Some("ssh.service"),
                "Accepted publickey for deploy from 192.0.2.10 port 52114 ssh2",
            ),
        ),
        18 => {
            let message = *rng.pick(&[
                "Starting sysstat-collect.service - system activity accounting tool...",
                "sysstat-collect.service: Deactivated successfully.",
                "Finished sysstat-collect.service - system activity accounting tool.",
            ]);
            ("systemd", journal("systemd", 1, 6, None, message))
        }
        _ => (
            "postgres",
            journal(
                "postgres",
                1290,
                6,
                Some("postgresql@16-main.service"),
                "[1290] LOG:  checkpoint starting: time",
            ),
        ),
    })
    .until(end);
    // The worker processes nothing once the deployment stopped it.
    noise.retain(|r| r.t_ms < 545_000 || r.component() != "orders-worker");
    Incident {
        id: "i08-journald-restart-loop",
        title: "Queue worker stopped by a renamed environment variable (journald)",
        format: "journald",
        question: "Since about 09:19 new orders stay pending. Why?",
        conclusive: true,
        expected_cause: "Release 2026.11.20-2 rewrites /etc/orders/worker.env with RABBITMQ_URL instead of AMQP_URL; the restarted orders-worker exits at startup (AMQP_URL is not set, status 78/CONFIG), systemd stops restarting it after 5 starts (start request repeated too quickly), so nothing consumes order.created and orders stay pending.",
        alternatives: &[
            "DNS (systemd-resolved): contradicted, a feature-set downgrade 7 minutes earlier and requests keep succeeding.",
            "Database: contradicted, one slow query 4 minutes earlier, orders-api keeps answering.",
        ],
        relevant_components: &["deploy", "orders-worker", "systemd"],
        distractor_components: &["systemd-resolved", "postgres"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["pending|stuck", "error|fail", "09:19"],
        clock: clock(9, 10, 0),
        records: crate::render::merge(noise, s.0),
    }
}

/// One json-file entry of the Docker logging driver.
pub(super) fn docker(stream: &str, text: &str) -> String {
    json!({"log": format!("{text}\n"), "stream": stream, "time": "{rfc3339_ns}"}).to_string()
}

fn node_startup(s: &mut Script, t: u64, restarted: bool) {
    s.line(t, "", docker("stderr", "(node:1) [DEP0005] DeprecationWarning: Buffer() is deprecated due to security and usability issues. Please use the Buffer.alloc(), Buffer.allocUnsafe(), or Buffer.from() methods instead."),
        (!restarted).then_some((Role::Distractor, "Deprecation warning printed at every start")));
    s.line(
        t + 1,
        "",
        docker(
            "stderr",
            "(Use `node --trace-deprecation ...` to show where the warning was created)",
        ),
        None,
    );
    s.line(
        t + 40,
        "",
        docker(
            "stdout",
            "info: notifications v4.8.0 starting (node v20.11.1, heap limit 2048 MB)",
        ),
        restarted.then_some((Role::Consequence, "The container restarts (restart policy)")),
    );
    s.line(
        t + 55,
        "",
        docker(
            "stdout",
            "info: template cache enabled (max entries: unlimited, ttl: none)",
        ),
        (!restarted).then_some((
            Role::Essential,
            "v4.8.0 runs with an unbounded template cache",
        )),
    );
    s.line(
        t + 300,
        "",
        docker(
            "stdout",
            "info: connected to amqp://rabbitmq:5672, consuming notifications.email",
        ),
        None,
    );
    s.line(
        t + 310,
        "",
        docker("stdout", "info: listening on :3000"),
        None,
    );
}

pub(super) fn docker_heap_crash() -> Incident {
    const CRASH: u64 = 1_268_000;
    const RESTART: u64 = 1_275_000;
    let mut s = Script::default();
    node_startup(&mut s, 0, false);
    for k in 0..43u64 {
        let heap = 180 + k * 43;
        s.line(20_000 + k * 29_500, "",
            docker("stdout", &format!("info: stats heap_used_mb={heap} heap_limit_mb=2048 rss_mb={} template_cache_entries={}",
                heap + 140, k * 1_131)),
            match k {
                0 => Some((Role::Supporting, "Heap at 180 MB after startup")),
                30 => Some((Role::Supporting, "Heap at 1470 MB: it grows with the template cache")),
                _ => None,
            });
    }
    s.line(600_000, "", docker("stdout", "warn: smtp: connection to smtp.example.net:587 timed out after 10000ms, retrying (1/3)"),
        Some((Role::Distractor, "One SMTP timeout, recovered at the first retry")));
    s.line(
        605_200,
        "",
        docker("stdout", "info: smtp: connected to smtp.example.net:587"),
        None,
    );
    let fatal = [
        "",
        "<--- Last few GCs --->",
        "",
        "[1:0x6a4bd40]  1250312 ms: Mark-Compact 2011.6 (2083.4) -> 2009.8 (2084.1) MB, 1612.33 / 0.00 ms  (average mu = 0.104, current mu = 0.019) allocation failure; scavenge might not succeed",
        "[1:0x6a4bd40]  1252104 ms: Mark-Compact 2025.1 (2086.6) -> 2023.7 (2087.4) MB, 1721.80 / 0.00 ms  (average mu = 0.061, current mu = 0.012) allocation failure; scavenge might not succeed",
        "",
        "",
        "<--- JS stacktrace --->",
        "",
        "FATAL ERROR: Reached heap limit Allocation failed - JavaScript heap out of memory",
        " 1: 0xb8a5a0 node::Abort() [node]",
        " 2: 0xa9b6f8  [node]",
        " 3: 0xd6d4a0 v8::Utils::ReportOOMFailure(v8::internal::Isolate*, char const*, v8::OOMDetails const&) [node]",
        " 4: 0xd6d847 v8::internal::V8::FatalProcessOutOfMemory(v8::internal::Isolate*, char const*, v8::OOMDetails const&) [node]",
        " 5: 0xf4ae25  [node]",
    ];
    for (i, text) in fatal.iter().enumerate() {
        let annotation = match i {
            3 => Some((
                Role::Supporting,
                "Garbage collection no longer frees memory near the 2048 MB limit",
            )),
            9 => Some((
                Role::Essential,
                "The process dies: JavaScript heap out of memory",
            )),
            _ => None,
        };
        s.line(CRASH + i as u64, "", docker("stderr", text), annotation);
    }
    node_startup(&mut s, RESTART, true);
    for k in 0..8u64 {
        s.line(RESTART + 20_000 + k * 29_500, "",
            docker("stdout", &format!("info: stats heap_used_mb={} heap_limit_mb=2048 rss_mb={} template_cache_entries={}",
                175 + k * 43, 315 + k * 43, k * 1_131)),
            None);
    }
    let end = s.end_ms() + 30_000;
    let mut noise = LineNoise::new(909, (200, 2_000), |rng| {
        let template = *rng.pick(&[
            "info: GET /healthz 200 @ms",
            "info: GET /healthz 200 @ms",
            "info: email sent template=order-confirmation order=# in @ms",
            "info: email sent template=shipping-update order=# in @ms",
            "info: consumed notifications.email id=%",
            "info: GET /metrics 200 @ms",
        ]);
        ("", docker("stdout", &fill(template, rng)))
    })
    .until(end);
    // Nothing is written between the crash and the restart, nor before the server listens.
    noise.retain(|r| !(CRASH..RESTART + 400).contains(&r.t_ms) && r.t_ms > 400);
    Incident {
        id: "i09-docker-heap-crash",
        title: "Container restarted after a JavaScript heap exhaustion (Docker json-file)",
        format: "docker",
        question: "The notifications container restarted at about 16:41. Why?",
        conclusive: true,
        expected_cause: "notifications v4.8.0 starts with an unbounded template cache (max entries: unlimited, ttl: none); the heap grows with the cache from 180 MB to the 2048 MB limit in 21 minutes, garbage collection no longer frees memory, Node.js aborts with 'JavaScript heap out of memory' and Docker restarts the container.",
        alternatives: &[
            "SMTP: contradicted, one timeout at 16:30 recovered at the first retry.",
            "Buffer() deprecation warning: contradicted, printed at every start, including the healthy run.",
        ],
        relevant_components: &[],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["restart|crash|killed", "error", "16:41"],
        clock: clock(16, 20, 0),
        records: crate::render::merge(noise, s.0),
    }
}

/// One CRI log line (containerd, CRI-O).
pub(super) fn cri(stream: &str, tag: char, content: &str) -> String {
    format!("{{rfc3339_ns}} {stream} {tag} {content}")
}

const STAGING: &str = "inventory.shop-staging.svc.cluster.local";

pub(super) fn cri_staging_dns() -> Incident {
    const RELOAD: u64 = 300_000;
    const UNREADY: u64 = 360_000;
    let start = clock(11, 0, 0);
    let mut s = Script::default();
    s.line(200_000, "",
        cri("stdout", 'F', r#"{"level":"warn","ts":"{iso}","logger":"payment","msg":"provider latency high","provider":"psp-eu","p99_ms":850}"#),
        Some((Role::Distractor, "Payment provider latency, 2 minutes earlier; requests keep succeeding")));
    s.line(
        250_000,
        "",
        cri(
            "stderr",
            'F',
            "{nginx} http: TLS handshake error from 10.244.1.17:52344: EOF",
        ),
        Some((
            Role::Distractor,
            "TLS handshake errors from load balancer probes, present all along",
        )),
    );
    s.line(RELOAD, "",
        cri("stdout", 'F', r#"{"level":"info","ts":"{iso}","logger":"config","msg":"configuration reloaded","source":"/etc/checkout/config.yaml","trigger":"fsnotify"}"#),
        Some((Role::Supporting, "The configuration is reloaded at 11:05")));
    // The effective configuration, longer than the runtime's 16 KiB line limit: the runtime
    // splits it into partial lines.
    let flags: serde_json::Map<String, serde_json::Value> = (0..900)
        .map(|i| (format!("checkout.exp_{i:04}"), json!(i % 3 == 0)))
        .collect();
    let dump = json!({
        "level": "info", "ts": start.iso_time(RELOAD + 5), "logger": "config",
        "msg": "effective configuration",
        "config": {
            "feature_flags": flags,
            "inventory_url": format!("http://{STAGING}:8080"),
            "payment_url": "http://payment.shop.svc.cluster.local:8080",
            "timeout_ms": 2000,
        },
    })
    .to_string();
    let chunks: Vec<&str> = dump
        .as_bytes()
        .chunks(16_384)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let tag = if i + 1 == chunks.len() { 'F' } else { 'P' };
        s.line(RELOAD + 5, "", cri("stdout", tag, chunk),
            (i == 0).then_some((Role::Essential,
                "The effective configuration (split over partial lines) sets inventory_url to the staging namespace")));
    }
    let mut rng = Rng::new(10_010);
    let mut t = RELOAD + 2_000;
    let mut first = true;
    while t < UNREADY {
        let sku = 40_000 + rng.below(9_000);
        let error = json!({
            "level": "warn", "ts": "{iso}", "logger": "inventory", "msg": "request failed",
            "url": format!("http://{STAGING}:8080/v1/stock?sku=SKU-{sku}"),
            "error": format!("Get \"http://{STAGING}:8080/v1/stock?sku=SKU-{sku}\": dial tcp: lookup {STAGING} on 10.96.0.10:53: no such host"),
        });
        s.line(
            t,
            "",
            cri("stdout", 'F', &error.to_string()),
            first.then_some((
                Role::Essential,
                "Inventory calls fail: the staging service name does not resolve",
            )),
        );
        let request = json!({
            "level": "error", "ts": "{iso}", "logger": "http", "msg": "request",
            "method": "POST", "path": "/api/checkout/submit", "status": 503, "duration_ms": rng.range(2, 9),
        });
        s.line(
            t + 3,
            "",
            cri("stdout", 'F', &request.to_string()),
            first.then_some((Role::Consequence, "Checkout requests answer 503")),
        );
        first = false;
        t += rng.range(800, 3_000);
    }
    for k in 0..30u64 {
        let check = json!({
            "level": "error", "ts": "{iso}", "logger": "health", "msg": "readiness check failed",
            "dependency": "inventory",
            "error": format!("lookup {STAGING} on 10.96.0.10:53: no such host"),
        });
        s.line(
            RELOAD + 7_000 + k * 10_000,
            "",
            cri("stdout", 'F', &check.to_string()),
            (k == 0).then_some((
                Role::Consequence,
                "The readiness check fails on the inventory dependency",
            )),
        );
    }
    let end = s.end_ms() + 60_000;
    let mut noise = LineNoise::new(1_010, (100, 1_200), |rng| {
        let line = match rng.below(12) {
            0..=7 => cri("stdout", 'F', &fill(r#"{"level":"info","ts":"{iso}","logger":"http","msg":"request","method":"GET","path":"/api/checkout/cart/#","status":200,"duration_ms":@}"#, rng)),
            8..=10 => cri("stdout", 'F', &fill(r#"{"level":"info","ts":"{iso}","logger":"http","msg":"request","method":"POST","path":"/api/checkout/submit","status":201,"duration_ms":@}"#, rng)),
            _ => cri("stderr", 'F', &fill("{nginx} http: TLS handshake error from 10.244.1.@:#: EOF", rng)),
        };
        ("", line)
    })
    .until(end);
    // Once the pod is not ready, the service sends it no more requests.
    noise.retain(|r| {
        r.t_ms < UNREADY
            || !matches!(&r.body, Body::Line { text, .. } if text.contains(r#""msg":"request""#))
    });
    Incident {
        id: "i10-cri-staging-dns",
        title: "Pod not ready after a configuration reload points to staging (Kubernetes CRI)",
        format: "cri",
        question: "Since about 11:05 the checkout pod is not ready and checkouts fail. Why?",
        conclusive: true,
        expected_cause: "At 11:05 a configuration reload sets inventory_url to inventory.shop-staging.svc.cluster.local, a staging service name that does not resolve in the production cluster; every inventory call fails with 'no such host', checkouts answer 503 and the readiness check fails on the inventory dependency.",
        alternatives: &[
            "Payment provider latency: contradicted, 2 minutes earlier and checkouts kept succeeding.",
            "TLS handshake errors: contradicted, present all along (load balancer probes).",
        ],
        relevant_components: &[],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["ready|readiness", "error", "11:05"],
        clock: start,
        records: crate::render::merge(noise, s.0),
    }
}

#[cfg(test)]
mod tests {
    use logscope_core::formats::{FormatRegistry, SelectionMode};

    use crate::render::render;

    /// Every incident is detected as its format from the first 64 KiB.
    #[test]
    fn incidents_are_detected_as_their_format() {
        let registry = FormatRegistry::with_builtin();
        for incident in super::super::all() {
            let (bytes, _) = render(&incident.clock, &incident.records);
            let head = &bytes[..bytes.len().min(64 * 1024)];
            let cut = head
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(head.len(), |p| p + 1);
            let selection = registry.select(&head[..cut], None).unwrap();
            let expected = if incident.format.starts_with("logcat-") {
                "logcat"
            } else {
                incident.format
            };
            assert_eq!(selection.backend.id(), expected, "{}", incident.id);
            assert_eq!(selection.mode, SelectionMode::Detected, "{}", incident.id);
        }
    }
}
