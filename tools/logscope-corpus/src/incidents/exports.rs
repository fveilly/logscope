//! M10 incidents in event exports: a Windows System log exported by `wevtutil qe System
//! /f:RenderedXml` (every event on one line), an Application log exported by PowerShell as JSON
//! lines, and OpenTelemetry logs written by the Collector's file exporter. Messages follow the
//! real wording of the Service Control Manager, SQL Server and Windows components. GUIDs are
//! kept only for the providers whose GUID the fixtures already carry; hosts, accounts and
//! services are invented.

use serde_json::json;

use super::{Incident, Script, clock};
use crate::model::{Body, Record, Role};
use crate::noise::LineNoise;
use crate::rng::Rng;

/// Numbers the `{record}` placeholders in file order (`EventRecordID`, `RecordId`).
fn number_records(records: &mut [Record], first: u64) {
    let mut n = first;
    for record in records {
        if let Body::Line { text, .. } | Body::Inline { text, .. } = &mut record.body
            && text.contains("{record}")
        {
            *text = text
                .replace("\"{record}\"", &n.to_string())
                .replace("{record}", &n.to_string());
            n += 1;
        }
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A System event as `wevtutil qe /f:RenderedXml` writes it.
struct Ev<'a> {
    provider: &'a str,
    /// `Guid` and `EventSourceName` attributes, when known.
    guid: Option<(&'a str, Option<&'a str>)>,
    display: &'a str,
    id: u32,
    qualifiers: Option<u32>,
    level: u8,
    keywords: &'a str,
    pid: u32,
    tid: u32,
    data: &'a [(&'a str, &'a str)],
    message: &'a str,
}

const SCM: (&str, Option<&str>) = (
    "{555908d1-a6d7-4695-8e1e-26931d2012f4}",
    Some("Service Control Manager"),
);

fn event(e: &Ev<'_>) -> String {
    let level_name = match e.level {
        1 => "Critical",
        2 => "Error",
        3 => "Warning",
        _ => "Information",
    };
    let guid = match e.guid {
        Some((g, Some(source))) => format!(" Guid='{g}' EventSourceName='{source}'"),
        Some((g, None)) => format!(" Guid='{g}'"),
        None => String::new(),
    };
    let qualifiers = e
        .qualifiers
        .map_or(String::new(), |q| format!(" Qualifiers='{q}'"));
    let data: String = e
        .data
        .iter()
        .map(|(name, value)| format!("<Data Name='{name}'>{}</Data>", xml_escape(value)))
        .collect();
    let data = if data.is_empty() {
        String::new()
    } else {
        format!("<EventData>{data}</EventData>")
    };
    format!(
        "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='{}'{guid}/><EventID{qualifiers}>{}</EventID><Version>0</Version><Level>{}</Level><Task>0</Task><Opcode>0</Opcode><Keywords>{}</Keywords><TimeCreated SystemTime='{{winevt}}'/><EventRecordID>{{record}}</EventRecordID><Correlation/><Execution ProcessID='{}' ThreadID='{}'/><Channel>System</Channel><Computer>WS-01.contoso.com</Computer><Security/></System>{data}<RenderingInfo Culture='en-US'><Message>{}</Message><Level>{level_name}</Level><Opcode>Info</Opcode><Channel>System</Channel><Provider>{}</Provider></RenderingInfo></Event>",
        e.provider,
        e.id,
        e.level,
        e.keywords,
        e.pid,
        e.tid,
        xml_escape(e.message),
        e.display,
    )
}

/// Service Control Manager event `7036` (state change) of a service.
fn scm_state(service: &str, state: &str) -> String {
    event(&Ev {
        provider: "Service Control Manager",
        guid: Some(SCM),
        display: "Microsoft-Windows-Service Control Manager",
        id: 7036,
        qualifiers: Some(16384),
        level: 4,
        keywords: "0x8080000000000000",
        pid: 736,
        tid: 5120,
        data: &[("param1", service), ("param2", state)],
        message: &format!("The {service} service entered the {state} state."),
    })
}

const SERVICES: &[&str] = &[
    "Windows Update",
    "Background Intelligent Transfer Service",
    "Windows Modules Installer",
    "WinHTTP Web Proxy Auto-Discovery Service",
    "Software Protection",
    "Microsoft Defender Antivirus Network Inspection Service",
];

pub(super) fn winevt_service_logon() -> Incident {
    const STOP: u64 = 905_000;
    const BOOT: u64 = 968_000;
    let mut s = Script::default();
    let ev = |s: &mut Script, t: u64, e: &Ev<'_>, annotation: Option<(Role, &str)>| {
        s.inline(t, e.provider, event(e), annotation);
    };
    let base = Ev {
        provider: "Service Control Manager",
        guid: Some(SCM),
        display: "Microsoft-Windows-Service Control Manager",
        id: 7036,
        qualifiers: Some(16384),
        level: 4,
        keywords: "0x8080000000000000",
        pid: 736,
        tid: 5120,
        data: &[],
        message: "",
    };
    ev(
        &mut s,
        120_000,
        &Ev {
            provider: "disk",
            guid: None,
            display: "disk",
            id: 153,
            qualifiers: Some(32772),
            level: 3,
            keywords: "0x80000000000000",
            pid: 4,
            tid: 412,
            message: r"The IO operation at logical block address 0x2f6a8c0 for Disk 0 (PDO name: \Device\00000033) was retried.",
            ..base
        },
        Some((
            Role::Distractor,
            "One retried disk I/O, 13 minutes before the reboot",
        )),
    );
    ev(
        &mut s,
        890_000,
        &Ev {
            provider: "User32",
            guid: None,
            display: "User32",
            id: 1074,
            qualifiers: Some(32768),
            keywords: "0x8080000000000000",
            pid: 4180,
            tid: 4204,
            message: r"The process C:\Windows\system32\shutdown.exe (WS-01) has initiated the restart of computer WS-01 on behalf of user CONTOSO\admin for the following reason: Operating System: Upgrade (Planned) Reason Code: 0x80020003 Shutdown Type: restart Comment: monthly patching",
            ..base
        },
        Some((Role::Supporting, "Planned restart for the monthly patching")),
    );
    ev(
        &mut s,
        897_000,
        &Ev {
            data: &[("param1", "Orders Sync"), ("param2", "stopped")],
            message: "The Orders Sync service entered the stopped state.",
            ..base
        },
        Some((
            Role::Supporting,
            "Orders Sync was running until the restart",
        )),
    );
    let eventlog = Ev {
        provider: "EventLog",
        guid: None,
        display: "EventLog",
        id: 6006,
        qualifiers: Some(32768),
        keywords: "0x80000000000000",
        pid: 0,
        tid: 0,
        message: "The Event log service was stopped.",
        ..base
    };
    ev(&mut s, STOP, &eventlog, None);
    ev(
        &mut s,
        BOOT,
        &Ev {
            provider: "Microsoft-Windows-Kernel-General",
            guid: Some(("{a68ca8b7-004f-d7b6-a698-07e2de0f1f5d}", None)),
            display: "Microsoft-Windows-Kernel-General",
            id: 12,
            qualifiers: None,
            keywords: "0x8000000000000080",
            pid: 4,
            tid: 8,
            message: "The operating system started at system time 2026-11-20T10:16:06.500000000Z.",
            ..base
        },
        None,
    );
    ev(
        &mut s,
        BOOT + 15_000,
        &Ev {
            id: 6005,
            message: "The Event log service was started.",
            ..eventlog
        },
        None,
    );
    ev(
        &mut s,
        BOOT + 31_000,
        &Ev {
            provider: "Microsoft-Windows-Time-Service",
            guid: Some(("{06edcfeb-0fd0-4e53-acca-a6f8bbf81bcb}", None)),
            display: "Microsoft-Windows-Time-Service",
            id: 129,
            qualifiers: None,
            level: 3,
            keywords: "0x8000000000000000",
            pid: 1576,
            tid: 2210,
            message: "NtpClient was unable to set a domain peer to use as a time source because of discovery error. NtpClient will try again in 15 minutes and double the reattempt interval thereafter. The error was: The entry is not found. (0x800706E1)",
            ..base
        },
        Some((
            Role::Distractor,
            "Time source not found while the network starts; retried later",
        )),
    );
    ev(
        &mut s,
        BOOT + 36_000,
        &Ev {
            id: 7038,
            qualifiers: Some(49152),
            level: 2,
            data: &[
                ("param1", "OrdersSync"),
                ("param2", r"CONTOSO\svc-orders"),
                ("param3", "%%1326"),
            ],
            message: r"The OrdersSync service was unable to log on as CONTOSO\svc-orders with the currently configured password due to the following error: The user name or password is incorrect. To ensure that the service is configured properly, use the Services snap-in in Microsoft Management Console (MMC).",
            ..base
        },
        Some((
            Role::Essential,
            "The service account's logon is refused with the configured password",
        )),
    );
    ev(
        &mut s,
        BOOT + 36_010,
        &Ev {
            id: 7000,
            qualifiers: Some(49152),
            level: 2,
            data: &[("param1", "Orders Sync"), ("param2", "%%1069")],
            message: "The Orders Sync service failed to start due to the following error: The service did not start due to a logon failure.",
            ..base
        },
        Some((Role::Essential, "Orders Sync fails to start: logon failure")),
    );
    ev(
        &mut s,
        BOOT + 600_000,
        &Ev {
            provider: "Microsoft-Windows-DistributedCOM",
            guid: None,
            display: "Microsoft-Windows-DistributedCOM",
            id: 10016,
            qualifiers: Some(0),
            level: 3,
            keywords: "0x8080000000000000",
            pid: 1120,
            tid: 3388,
            message: r"The application-specific permission settings do not grant Local Activation permission for the COM Server application with CLSID {2593F8B9-4EAF-457C-B68A-50F6B8EA6B54} and APPID {15C20B67-12E7-4BB6-92BB-7AFF07997402} to the user CONTOSO\svc-backup SID (S-1-5-21-1004336348-1177238915-682003330-1712) from address LocalHost (Using LRPC) running in the application container Unavailable SID (Unavailable). This security permission can be modified using the Component Services administrative tool.",
            ..base
        },
        Some((
            Role::Distractor,
            "A DCOM permission warning, frequent and harmless",
        )),
    );
    let end = s.end_ms() + 600_000;
    let mut noise = LineNoise::new(1_414, (2_000, 15_000), |rng| match rng.below(10) {
        0..=6 => {
            let service = *rng.pick(SERVICES);
            let state = *rng.pick(&["running", "stopped"]);
            ("Service Control Manager", scm_state(service, state))
        }
        7 => ("Service Control Manager", event(&Ev {
            provider: "Service Control Manager",
            guid: Some(SCM),
            display: "Microsoft-Windows-Service Control Manager",
            id: 7040,
            qualifiers: Some(16384),
            level: 4,
            keywords: "0x8080000000000000",
            pid: 736,
            tid: 5120,
            data: &[("param1", "Background Intelligent Transfer Service"), ("param2", "demand start"), ("param3", "auto start"), ("param4", "BITS")],
            message: "The start type of the Background Intelligent Transfer Service service was changed from demand start to auto start.",
        })),
        8 => ("Microsoft-Windows-Kernel-General", event(&Ev {
            provider: "Microsoft-Windows-Kernel-General",
            guid: Some(("{a68ca8b7-004f-d7b6-a698-07e2de0f1f5d}", None)),
            display: "Microsoft-Windows-Kernel-General",
            id: 16,
            qualifiers: None,
            level: 4,
            keywords: "0x8000000000000000",
            pid: 4,
            tid: 96,
            data: &[],
            message: r"The access history in hive \??\C:\Windows\ServiceProfiles\NetworkService\NTUSER.DAT was cleared updating 0 keys and creating 0 modified pages.",
        })),
        _ => ("Microsoft-Windows-WindowsUpdateClient", event(&Ev {
            provider: "Microsoft-Windows-WindowsUpdateClient",
            guid: None,
            display: "Microsoft-Windows-WindowsUpdateClient",
            id: 19,
            qualifiers: None,
            level: 4,
            keywords: "0x8000000000000018",
            pid: 2960,
            tid: 3044,
            data: &[],
            message: "Installation Successful: Windows successfully installed the following update: Security Intelligence Update for Microsoft Defender Antivirus - KB2267602 (Version 1.421.1234.0) - Current Channel (Broad)",
        })),
    })
    .until(end);
    // Nothing is logged while the machine restarts; the export is one line.
    noise.retain(|r| !(STOP..BOOT).contains(&r.t_ms));
    for record in &mut noise {
        if let Body::Line { component, text } = &record.body {
            record.body = Body::Inline {
                component: component.clone(),
                text: text.clone(),
            };
        }
    }
    let mut records = crate::render::merge(noise, s.0);
    number_records(&mut records, 84_211);
    Incident {
        id: "i14-winevt-service-logon",
        title: "Service not started after a reboot: logon failure (Windows System log, XML)",
        format: "winevt",
        question: "After the 10:15 reboot, the Orders Sync service is not running. Why?",
        conclusive: true,
        expected_cause: r"Orders Sync runs as CONTOSO\svc-orders; at the first start after the 10:15 restart, the Service Control Manager cannot log the account on with the configured password (7038: the user name or password is incorrect), so the service fails to start (7000: logon failure). The account's password changed since the service last started, and the service still has the old one.",
        alternatives: &[
            "Time service (129): contradicted, a time source not found while the network starts, retried; unrelated to logon.",
            "DCOM 10016: contradicted, a frequent permission warning, 10 minutes after the failure.",
            "Disk retry (153): contradicted, one retried I/O before the restart.",
        ],
        relevant_components: &["Service Control Manager"],
        distractor_components: &[
            "Microsoft-Windows-DistributedCOM",
            "Microsoft-Windows-Time-Service",
            "disk",
        ],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["orders sync|orderssync", "error|fail", "10:15"],
        clock: clock(10, 0, 0),
        records,
    }
}

/// One event of `Get-WinEvent ... | ConvertTo-Json -Compress`, one per line.
fn ps_event(id: u32, level: u8, provider: &str, pid: u32, message: &str) -> String {
    let level_name = match level {
        1 => "Critical",
        2 => "Error",
        3 => "Warning",
        _ => "Information",
    };
    json!({
        "Id": id, "Level": level, "LevelDisplayName": level_name, "ProviderName": provider,
        "LogName": "Application", "TimeCreated": "/Date({epoch_ms})/",
        "MachineName": "SQL-01.contoso.com", "ProcessId": pid, "ThreadId": pid + 52,
        "RecordId": "{record}", "Message": message,
    })
    .to_string()
}

pub(super) fn winevt_json_sql_log_full() -> Incident {
    const FULL: u64 = 6_013_000;
    let mut s = Script::default();
    let sql = |id: u32, level: u8, message: &str| ps_event(id, level, "MSSQLSERVER", 3128, message);
    s.line(30_000, "Microsoft-Windows-Perflib",
        ps_event(1008, 2, "Microsoft-Windows-Perflib", 1904,
            r#"The Open Procedure for service "BITS" in DLL "C:\Windows\System32\bitsperf.dll" failed with error code The system cannot find the file specified.. Performance data for this service will not be available."#),
        Some((Role::Distractor, "A performance counter DLL missing, logged at every collection")));
    for (k, run) in [1_200_000u64, 3_000_000, 4_800_000, 6_600_000]
        .iter()
        .enumerate()
    {
        let stamp = [
            "202611201300",
            "202611201330",
            "202611201400",
            "202611201430",
        ][k];
        s.line(*run + 2_100, "MSSQLSERVER",
            sql(18210, 2, &format!(r"BackupIoRequest::ReportIoError: write failure on backup device '\\backup01\sql\Orders_log_{stamp}.trn'. Operating system error 53(The network path was not found.).")),
            (k == 0).then_some((Role::Essential, "The 13:00 log backup of Orders cannot reach the backup share (network path not found)")));
        s.line(*run + 2_150, "MSSQLSERVER",
            sql(3041, 2, "BACKUP failed to complete the command BACKUP LOG Orders. Check the backup application log for detailed messages."),
            None);
        let invoked = ["13:00:00", "13:30:00", "14:00:00", "14:30:00"][k];
        s.line(*run + 2_400, "SQLSERVERAGENT",
            ps_event(208, 3, "SQLSERVERAGENT", 4412, &format!(
                "SQL Server Scheduled Job 'Orders - Log backup' (0x5F3B2C1A8E7D4B6F9A0C1D2E3F405162) - Status: Failed - Invoked on: 2026-11-20 {invoked} - Message: The job failed.  The Job was invoked by Schedule 3 (Every 30 minutes).  The last step to run was step 1 (Backup log).")),
            (k == 2).then_some((Role::Supporting, "The log backup job keeps failing every 30 minutes")));
        s.line(*run + 3_000, "MSSQLSERVER",
            sql(18265, 4, &format!(r"Log was backed up. Database: Catalog, creation date(time): 2024/03/02(09:14:11), first LSN: 412:{}:1, last LSN: 412:{}:1, number of dump devices: 1, device information: (FILE=1, TYPE=DISK: {{'D:\Backup\Catalog_log_{stamp}.trn'}}). This is an informational message only. No user action is required.", 1200 + k * 96, 1296 + k * 96)),
            (k == 0).then_some((Role::Supporting, "The Catalog log backup to a local disk succeeds at the same time")));
    }
    s.line(
        5_100_000,
        "Orders.Web",
        ps_event(
            1002,
            3,
            "Orders.Web",
            6640,
            "Slow request GET /api/reports/monthly took 8123 ms",
        ),
        Some((Role::Distractor, "A slow report read at 14:05, completed")),
    );
    s.line(
        FULL,
        "MSSQLSERVER",
        sql(
            9002,
            2,
            "The transaction log for database 'Orders' is full due to 'LOG_BACKUP'.",
        ),
        Some((
            Role::Essential,
            "The Orders transaction log is full because no log backup truncates it",
        )),
    );
    let mut rng = Rng::new(1_515);
    let mut t = FULL + 900;
    let mut first = true;
    while t < 7_200_000 {
        let path = *rng.pick(&[
            "POST /api/orders",
            "PUT /api/orders/{id}/status",
            "POST /api/orders/{id}/items",
        ]);
        let path = path.replace("{id}", &(18_000 + rng.below(900)).to_string());
        s.line(t, "Orders.Web",
            ps_event(1001, 2, "Orders.Web", 6640, &format!(
                "Unhandled exception processing {path}: Microsoft.Data.SqlClient.SqlException (0x80131904): The transaction log for database 'Orders' is full due to 'LOG_BACKUP'.")),
            first.then_some((Role::Consequence, "Order writes fail with the full log")));
        first = false;
        t += rng.range(3_000, 25_000);
    }
    let end = 7_200_000;
    let mut noise = LineNoise::new(1_515, (8_000, 60_000), |rng| match rng.below(8) {
        0..=3 => ("Orders.Web", ps_event(1000, 4, "Orders.Web", 6640,
            &format!("Health check OK (database {} ms, cache {} ms)", rng.range(2, 30), rng.range(1, 6)))),
        4 => ("SecurityCenter", ps_event(15, 4, "SecurityCenter", 0,
            "Updated Windows Defender status successfully to SECURITY_PRODUCT_STATE_ON.")),
        5 => ("Microsoft-Windows-Security-SPP", ps_event(16384, 4, "Microsoft-Windows-Security-SPP", 0,
            "Successfully scheduled Software Protection service for re-start at 2026-11-21T09:12:44Z. Reason: RulesEngine.")),
        6 => ("Microsoft-Windows-Perflib", ps_event(1008, 2, "Microsoft-Windows-Perflib", 1904,
            r#"The Open Procedure for service "BITS" in DLL "C:\Windows\System32\bitsperf.dll" failed with error code The system cannot find the file specified.. Performance data for this service will not be available."#)),
        _ => ("MSSQLSERVER", ps_event(17137, 4, "MSSQLSERVER", 3128, "Starting up database 'ReportServerTempDB'.")),
    })
    .until(end);
    // The health check reads, so it keeps answering; it says nothing about the log.
    noise.retain(|r| r.t_ms > 31_000);
    let mut records = crate::render::merge(noise, s.0);
    number_records(&mut records, 512_004);
    Incident {
        id: "i15-winevt-json-sql-log-full",
        title: "Order writes fail on a full SQL Server transaction log (Windows Application log, JSON)",
        format: "winevt-json",
        question: "Since about 14:20 the Orders web application fails to save orders. Why?",
        conclusive: true,
        expected_cause: r"Since 13:00 the transaction log backups of Orders fail: the backup share \\backup01\sql is unreachable (operating system error 53, the network path was not found), the job fails every 30 minutes; without log backups the transaction log cannot be truncated and fills up at 14:20 (9002: log full due to LOG_BACKUP), so every write of the Orders web application fails.",
        alternatives: &[
            "Perflib 1008: contradicted, a missing performance counter DLL logged all along.",
            "Slow monthly report at 14:05: contradicted, a read that completed, 15 minutes before the failures.",
        ],
        relevant_components: &["MSSQLSERVER", "SQLSERVERAGENT", "Orders.Web"],
        distractor_components: &["Microsoft-Windows-Perflib"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["orders", "error|fail", "14:20"],
        clock: clock(12, 40, 0),
        records,
    }
}

fn hex(rng: &mut Rng, digits: usize) -> String {
    let mut out = String::new();
    while out.len() < digits {
        out.push_str(&format!("{:016x}", rng.next_u64()));
    }
    out.truncate(digits);
    out
}

/// One Collector file exporter line holding a single log record.
fn otlp(
    service: &str,
    scope: &str,
    severity: u8,
    body: &str,
    attributes: &[(&str, String)],
    trace: Option<(&str, &str)>,
) -> String {
    let text = match severity {
        17 => "ERROR",
        13 => "WARN",
        _ => "INFO",
    };
    let attributes: Vec<_> = attributes
        .iter()
        .map(|(k, v)| json!({"key": k, "value": {"stringValue": v}}))
        .collect();
    let mut record = json!({
        "timeUnixNano": "{epoch_ns}", "observedTimeUnixNano": "{epoch_ns}",
        "severityNumber": severity, "severityText": text,
        "body": {"stringValue": body}, "attributes": attributes,
    });
    if let Some((trace_id, span_id)) = trace {
        record["traceId"] = json!(trace_id);
        record["spanId"] = json!(span_id);
    }
    json!({"resourceLogs": [{
        "resource": {"attributes": [
            {"key": "service.name", "value": {"stringValue": service}},
            {"key": "deployment.environment", "value": {"stringValue": "production"}},
        ]},
        "scopeLogs": [{"scope": {"name": scope}, "logRecords": [record]}],
    }]})
    .to_string()
}

pub(super) fn otlp_fraud_model() -> Incident {
    const MODEL: u64 = 480_000;
    const END: u64 = 900_000;
    let mut s = Script::default();
    s.line(
        120_000,
        "payments.PspClient",
        otlp(
            "payments",
            "payments.PspClient",
            13,
            "PSP latency high: p99 920 ms over the last minute",
            &[("psp", "psp-eu".to_owned())],
            None,
        ),
        Some((
            Role::Distractor,
            "Payment provider latency, 6 minutes earlier; authorizations still approved",
        )),
    );
    s.line(
        300_000,
        "checkout.InventoryCache",
        otlp(
            "checkout",
            "checkout.InventoryCache",
            13,
            "inventory cache miss rate 12% over the last 5 minutes",
            &[],
            None,
        ),
        Some((Role::Distractor, "Cache misses, no failed request")),
    );
    s.line(
        MODEL,
        "fraud.Scorer",
        otlp(
            "fraud-scoring",
            "fraud.Scorer",
            9,
            "model loaded: fraud-model v2026.11.20-rc1 (threshold 0.95, previous v2026.11.02)",
            &[("model.version", "v2026.11.20-rc1".to_owned())],
            None,
        ),
        Some((
            Role::Essential,
            "A release-candidate fraud model is loaded at 15:08",
        )),
    );
    s.line(
        MODEL + 120_000,
        "fraud.Scorer",
        otlp(
            "fraud-scoring",
            "fraud.Scorer",
            13,
            "score distribution shift: p50 0.12 -> 0.91 over the last 5 minutes",
            &[],
            None,
        ),
        Some((Role::Supporting, "Scores jump with the new model")),
    );
    let mut rng = Rng::new(1_616);
    let mut t = 500;
    let mut first_deny = true;
    while t < END {
        let trace = hex(&mut rng, 32);
        let spans = [hex(&mut rng, 16), hex(&mut rng, 16), hex(&mut rng, 16)];
        let order = format!("o-{}", 52_000 + t / 700);
        let amount = format!("{}.{:02}", rng.range(12, 480), rng.below(100));
        let model = if t < MODEL {
            "v2026.11.02"
        } else {
            "v2026.11.20-rc1"
        };
        let deny = t >= MODEL && rng.below(10) < 8;
        let score = if deny {
            format!("0.{}", rng.range(95, 99))
        } else {
            format!("0.0{}", rng.range(1, 9))
        };
        let decision = if deny { "deny" } else { "allow" };
        let annotate = deny && first_deny;
        first_deny &= !annotate;
        s.line(
            t,
            "fraud.Scorer",
            otlp(
                "fraud-scoring",
                "fraud.Scorer",
                9,
                &format!("scored order {order}: score {score}, decision {decision}"),
                &[
                    ("order.id", order.clone()),
                    ("fraud.score", score.clone()),
                    ("fraud.decision", decision.to_owned()),
                    ("model.version", model.to_owned()),
                ],
                Some((&trace, &spans[0])),
            ),
            annotate.then_some((
                Role::Essential,
                "The new model denies an ordinary order (score above 0.95)",
            )),
        );
        let (severity, message) = if deny {
            (
                13,
                format!(
                    "authorization declined for order {order}: fraud check deny (score {score} >= 0.95)"
                ),
            )
        } else {
            (
                9,
                format!("authorization approved for order {order} ({amount} EUR)"),
            )
        };
        s.line(
            t + 40,
            "payments.Authorizer",
            otlp(
                "payments",
                "payments.Authorizer",
                severity,
                &message,
                &[("order.id", order.clone())],
                Some((&trace, &spans[1])),
            ),
            annotate.then_some((
                Role::Supporting,
                "Payments declines on the fraud decision, in the same trace",
            )),
        );
        let (severity, message) = if deny {
            (
                17,
                format!("checkout failed for order {order}: payment declined"),
            )
        } else {
            (9, format!("order {order} placed ({amount} EUR)"))
        };
        s.line(
            t + 80,
            "checkout.OrderFlow",
            otlp(
                "checkout",
                "checkout.OrderFlow",
                severity,
                &message,
                &[("order.id", order)],
                Some((&trace, &spans[2])),
            ),
            annotate.then_some((Role::Consequence, "Checkout reports payment declined")),
        );
        t += rng.range(400, 2_500);
    }
    Incident {
        id: "i16-otlp-fraud-model",
        title: "Checkouts declined after a fraud model release (OpenTelemetry logs)",
        format: "otlp",
        question: "Since about 15:08 many checkouts fail with 'payment declined'. Why?",
        conclusive: true,
        expected_cause: "At 15:08 the fraud-scoring service loads the release-candidate model v2026.11.20-rc1, which scores most ordinary orders above the 0.95 threshold; payments declines their authorization on the fraud decision and checkout reports 'payment declined'. The trace ids link each checkout failure to a fraud deny.",
        alternatives: &[
            "Payment provider latency: contradicted, 6 minutes earlier and authorizations kept being approved.",
            "Inventory cache misses: contradicted, no request fails on them.",
        ],
        relevant_components: &["fraud.Scorer", "payments.Authorizer"],
        distractor_components: &["payments.PspClient", "checkout.InventoryCache"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["payment declined|declined", "error|fail", "15:08"],
        clock: clock(15, 0, 0),
        records: s.0,
    }
}
