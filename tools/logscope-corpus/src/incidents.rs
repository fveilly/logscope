//! The annotated incidents of the corpus (spec M0 and section 15.1): six Android and JSONL
//! incidents from M0, then incidents in the M10 formats ([`servers`], [`media`],
//! [`exports`], [`builds`]): the development set. The M13 [`holdout`] set is kept apart: it
//! is never used to tune profiles, weights or strategies (ADR-0060).
//!
//! Each incident combines deterministic background noise with injected events whose role
//! (essential evidence, context, consequence, distractor) is annotated. The "naive" queries
//! are derived from the wording of the question only; since they are written by the author
//! of the scenarios, they remain a known bias of the baseline (see
//! docs/benchmarks.md). The questions and annotations themselves are corpus data.

use serde_json::json;

use crate::model::{Body, Record, Role};
use crate::noise::{JsonNoise, LogcatNoise, buffer_headers};
use crate::render::Clock;

mod builds;
mod exports;
pub mod hard;
mod holdout;
mod media;
mod servers;

pub struct Incident {
    pub id: &'static str,
    pub title: &'static str,
    pub format: &'static str,
    pub question: &'static str,
    pub conclusive: bool,
    pub expected_cause: &'static str,
    pub alternatives: &'static [&'static str],
    pub relevant_components: &'static [&'static str],
    pub distractor_components: &'static [&'static str],
    pub unknown_to_profiles: &'static [&'static str],
    pub media_position_ms: Option<u64>,
    pub naive_queries: &'static [&'static str],
    pub clock: Clock,
    pub records: Vec<Record>,
}

impl Incident {
    pub fn extension(&self) -> &'static str {
        match self.format {
            "jsonl" | "journald" | "winevt-json" | "otlp" | "cargo-json" => "jsonl",
            "winevt" | "junit" => "xml",
            "ffmpeg-progress" => "txt",
            _ => "log",
        }
    }
}

/// Accumulator of injected events.
#[derive(Default)]
struct Script(Vec<Record>);

impl Script {
    #[allow(clippy::too_many_arguments)]
    fn lc(
        &mut self,
        t_ms: u64,
        pid: u32,
        tid: u32,
        level: char,
        tag: &str,
        msg: impl Into<String>,
        annotation: Option<(Role, &str)>,
    ) {
        self.0.push(Record {
            t_ms,
            body: Body::Logcat {
                pid,
                tid,
                level,
                tag: tag.to_owned(),
                msg: msg.into(),
            },
            annotation: annotation.map(|(r, s)| (r, s.to_owned())),
        });
    }

    fn js(&mut self, t_ms: u64, value: serde_json::Value, annotation: Option<(Role, &str)>) {
        self.0.push(Record {
            t_ms,
            body: Body::Json(value),
            annotation: annotation.map(|(r, s)| (r, s.to_owned())),
        });
    }

    fn line(
        &mut self,
        t_ms: u64,
        component: &str,
        text: impl Into<String>,
        annotation: Option<(Role, &str)>,
    ) {
        self.0.push(Record {
            t_ms,
            body: Body::Line {
                component: component.to_owned(),
                text: text.into(),
            },
            annotation: annotation.map(|(r, s)| (r, s.to_owned())),
        });
    }

    fn inline(
        &mut self,
        t_ms: u64,
        component: &str,
        text: impl Into<String>,
        annotation: Option<(Role, &str)>,
    ) {
        self.0.push(Record {
            t_ms,
            body: Body::Inline {
                component: component.to_owned(),
                text: text.into(),
            },
            annotation: annotation.map(|(r, s)| (r, s.to_owned())),
        });
    }

    fn end_ms(&self) -> u64 {
        self.0.iter().map(|r| r.t_ms).max().unwrap_or(0)
    }
}

const fn clock(h: u64, m: u64, s: u64) -> Clock {
    Clock {
        month: 11,
        day: 20,
        year: 2026,
        start_ms_of_day: ((h * 60 + m) * 60 + s) * 1000,
    }
}

/// Logcat noise covering the whole script, plus 60 s.
fn logcat_records(seed: u64, script: Script) -> Vec<Record> {
    let end = script.end_ms() + 60_000;
    let mut noise = buffer_headers();
    noise.extend(LogcatNoise::new(seed, 0).until(end));
    crate::render::merge(noise, script.0)
}

const PLAYER: u32 = 2104;
const PLAYBACK_TID: u32 = 2131;
const NET_TID: u32 = 2140;

fn playback_freeze() -> Incident {
    let mut s = Script::default();
    s.lc(250_000, PLAYER, 2155, 'W', "AudioTrack",
        "restartIfDisabled(8812): releaseBuffer() track 0x7a3c disabled due to previous underrun, restarting",
        Some((Role::Distractor, "Isolated audio underrun, 20 s before playback starts")));
    s.lc(
        270_000,
        PLAYER,
        PLAYER,
        'I',
        "ExoPlayerImpl",
        "Init 7f3a21 [ExoPlayerLib/2.19.1] [atv9000, ATV-9000, vendor, 31]",
        None,
    );
    s.lc(
        271_500,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "ExoPlayerImplInternal",
        "Playback started uri=https://cdn.example.net/live/ch12/manifest.mpd",
        Some((Role::Supporting, "Playback of channel 12 starts")),
    );
    // 2 s segments: downloads succeed up to seg_00014, then fail on seg_00015.
    for k in 0..10u64 {
        s.lc(271_800 + k * 2_000, PLAYER, NET_TID, 'D', "Cronet",
            format!("Request completed url=https://cdn.example.net/live/ch12/seg_{:05}.m4s status=200 bytes={}",
                k + 5, 1_400_000 + k * 7_919),
            None);
    }
    s.lc(291_000, PLAYER, NET_TID, 'W', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3",
        Some((Role::Essential, "First download failure of segment 15 (timeout)")));
    s.lc(297_000, PLAYER, NET_TID, 'W', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_CONNECTION_RESET retry=2/3",
        Some((Role::Essential, "Second failure on the same segment")));
    // Position and buffer: buffer stable at ~10.24 s until 291 s, then drained down to 0.
    for i in 0..=29u64 {
        let t = 272_000 + i * 1_000;
        let position_us = (t - 272_000) * 1_000;
        let buffered_us = if t <= 291_000 {
            10_240_000
        } else {
            10_240_000u64.saturating_sub((t - 291_000) * 1_000)
        };
        s.lc(
            t,
            PLAYER,
            PLAYBACK_TID,
            'D',
            "ExoPlayerImplInternal",
            format!(
                "doSomeWork positionUs={position_us} bufferedDurationUs={buffered_us} state=READY"
            ),
            None,
        );
    }
    s.lc(
        301_240,
        PLAYER,
        PLAYBACK_TID,
        'D',
        "ExoPlayerImplInternal",
        "doSomeWork positionUs=29240000 bufferedDurationUs=0 state=READY",
        Some((
            Role::Essential,
            "Buffer empty at media position 29.24 s (first zero)",
        )),
    );
    s.lc(
        301_241,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "ExoPlayerImplInternal",
        "state change READY -> BUFFERING positionUs=29240000",
        Some((Role::Essential, "Switch to BUFFERING: the observed freeze")),
    );
    s.lc(
        301_800,
        455,
        1201,
        'W',
        "MediaCodec",
        "dequeueOutputBuffer timed out after 1000ms (no input queued)",
        Some((Role::Consequence, "The decoder has no more data to decode")),
    );
    s.lc(305_000, PLAYER, NET_TID, 'E', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=3/3, giving up",
        Some((Role::Essential, "Gives up after 3 attempts on segment 15")));
    s.lc(305_010, PLAYER, PLAYBACK_TID, 'E', "ExoPlayerImplInternal",
        "Playback error: HttpDataSource$HttpDataSourceException: java.net.SocketTimeoutException: timeout (seg_00015.m4s)",
        Some((Role::Consequence, "Playback error reported to the player")));
    for i in 0..8u64 {
        s.lc(
            305_500 + i * 1_000,
            PLAYER,
            PLAYBACK_TID,
            'D',
            "ExoPlayerImplInternal",
            "doSomeWork positionUs=29240000 bufferedDurationUs=0 state=BUFFERING",
            None,
        );
    }

    Incident {
        id: "i01-playback-freeze",
        title: "Video freeze at a known media position",
        format: "logcat-threadtime",
        question: "Channel 12 video freezes 29.24 seconds into playback. Why?",
        conclusive: true,
        expected_cause: "Downloading segment seg_00015.m4s fails repeatedly (timeout, then connection reset); the buffer drains and reaches 0 at position 29.24 s, the player switches to BUFFERING and gives up after 3 attempts.",
        alternatives: &[
            "Decoder problem (MediaCodec): contradicted, the dequeue timeout comes after the buffer is empty.",
            "Audio underrun: contradicted, isolated and before playback starts.",
        ],
        relevant_components: &["Cronet", "ExoPlayerImplInternal"],
        distractor_components: &["AudioTrack", "bt_hci", "MediaCodec"],
        unknown_to_profiles: &[],
        media_position_ms: Some(29_240),
        naive_queries: &["freeze|stall|buffer|29240|29\\.24", "error|exception|fail"],
        clock: clock(10, 35, 0),
        records: logcat_records(101, s),
    }
}

fn drm_no_key() -> Incident {
    const DRM: u32 = 470;
    let mut s = Script::default();
    s.lc(
        150_000,
        DRM,
        470,
        'W',
        "WVCdm",
        "OEMCrypto: usage table nearly full (95%), consider cleanup",
        Some((
            Role::Distractor,
            "Usage table warning with no effect on the session",
        )),
    );
    s.lc(
        200_000,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "MediaDrmBridge",
        "Session opened sessionId=3f9a0c12 scheme=widevine",
        Some((Role::Supporting, "DRM session opened")),
    );
    s.lc(
        200_400,
        DRM,
        478,
        'I',
        "WVCdm",
        "CdmLicense::HandleKeyResponse: license received, duration=120s renewal_delay=100s",
        Some((
            Role::Supporting,
            "Initial licence: 120 s duration, renewal at 100 s",
        )),
    );
    s.lc(
        300_400,
        DRM,
        478,
        'I',
        "WVCdm",
        "CdmLicense::PrepareKeyUpdateRequest: renewal request sessionId=3f9a0c12",
        Some((Role::Supporting, "Renewal request")),
    );
    s.lc(300_900, DRM, 478, 'E', "WVCdm",
        "CdmLicense::HandleKeyUpdateResponse: renewal rejected by server status=403 (LICENSE_RENEWAL_PROHIBITED)",
        Some((Role::Essential, "Renewal refused by the licence server (403)")));
    s.lc(
        320_400,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "MediaDrmBridge",
        "onKeyStatusChange sessionId=3f9a0c12 kid=a1b2c3d4 status=EXPIRED",
        Some((
            Role::Essential,
            "The key expires at the end of the licence duration",
        )),
    );
    s.lc(
        320_450,
        455,
        1202,
        'W',
        "MediaCodec",
        "queueSecureInputBuffer failed: ERROR_NO_KEY (-2001)",
        Some((Role::Essential, "The secure decoder has no key anymore")),
    );
    for i in 0..15u64 {
        s.lc(
            320_500 + i * 1_000,
            PLAYER,
            PLAYBACK_TID,
            'W',
            "MediaDrmBridge",
            "Waiting for key",
            None,
        );
    }
    s.lc(321_000, PLAYER, PLAYBACK_TID, 'E', "ExoPlayerImplInternal",
        "Playback error: MediaCodec$CryptoException: Crypto key not available (ERROR_DRM_NO_LICENSE)",
        Some((Role::Consequence, "Playback error reported to the player")));

    Incident {
        id: "i02-drm-renewal",
        title: "DRM licence renewal failure",
        format: "logcat-threadtime",
        question: "Playback of an encrypted channel stops after about two minutes (black screen, 'protected content' message). Why?",
        conclusive: true,
        expected_cause: "The licence server refuses the renewal (403 LICENSE_RENEWAL_PROHIBITED); the 120 s licence expires, the key becomes EXPIRED and the secure decoder fails with ERROR_NO_KEY.",
        alternatives: &[
            "Provisioning or OEMCrypto usage table problem: contradicted, the initial licence is obtained and the session works for 2 minutes.",
        ],
        relevant_components: &["WVCdm", "MediaDrmBridge", "MediaCodec"],
        distractor_components: &["bt_hci", "AudioTrack"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &[
            "drm|widevine|license|licence|protect",
            "error|exception|fail",
        ],
        clock: clock(20, 10, 0),
        records: logcat_records(202, s),
    }
}

fn vendor_hdcp() -> Incident {
    const DPX: u32 = 345;
    let mut s = Script::default();
    s.lc(
        270_000,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "ExoPlayerImplInternal",
        "Playback started uri=https://cdn.example.net/live/ch3/manifest.mpd",
        None,
    );
    for i in 0..60u64 {
        let t = 271_000 + i * 1_000;
        s.lc(
            t,
            PLAYER,
            PLAYBACK_TID,
            'D',
            "ExoPlayerImplInternal",
            format!(
                "doSomeWork positionUs={} bufferedDurationUs=9800000 state=READY",
                (t - 271_000) * 1_000
            ),
            if i == 50 {
                Some((
                    Role::Supporting,
                    "The player stays READY after the screen goes black",
                ))
            } else {
                None
            },
        );
    }
    s.lc(
        310_000,
        DPX,
        351,
        'I',
        "vhal_dpx",
        "hdmi tx: hpd=1 edid ok mode=1920x1080p60 sink=0x4c2d",
        Some((Role::Supporting, "HDMI output active")),
    );
    s.lc(
        312_000,
        DPX,
        351,
        'W',
        "vhal_dpx",
        "hdcp22 auth step=AKE_Send_Cert timeout rx_status=0x0d retry=1/3",
        Some((Role::Essential, "First HDCP 2.2 authentication failure")),
    );
    s.lc(
        314_000,
        DPX,
        351,
        'W',
        "vhal_dpx",
        "hdcp22 auth step=AKE_Send_Cert timeout rx_status=0x0d retry=2/3",
        None,
    );
    s.lc(
        316_000,
        DPX,
        351,
        'E',
        "vhal_dpx",
        "hdcp22 auth fail rx_status=0x0d retry=3/3 -> policy: mute video output",
        Some((
            Role::Essential,
            "Final HDCP failure: the policy mutes the video",
        )),
    );
    s.lc(
        316_050,
        301,
        333,
        'I',
        "HWComposer",
        "display 0: content protection level changed 2 -> 0, blanking secure layers",
        Some((Role::Essential, "Secure layers are blanked")),
    );
    s.lc(
        316_100,
        DPX,
        351,
        'I',
        "vhal_dpx",
        "video mute=1 reason=HDCP_FAIL",
        Some((Role::Essential, "Video muted, reason HDCP_FAIL")),
    );
    s.lc(
        316_500,
        900,
        915,
        'W',
        "WifiStateMachine",
        "RSSI dropped below threshold rssi=-82",
        Some((
            Role::Distractor,
            "Coincidental Wi-Fi drop, no effect (stable buffer)",
        )),
    );

    Incident {
        id: "i03-vendor-hdcp",
        title: "Black screen caused by an unknown vendor tag (HDCP)",
        format: "logcat-threadtime",
        question: "Black screen on the TV connected over HDMI, while the player says playback continues and the sound is present. Why?",
        conclusive: true,
        expected_cause: "HDCP 2.2 authentication fails three times (rx_status=0x0d); the vendor display HAL mutes the video output and HWComposer blanks the secure layers, while the player stays READY.",
        alternatives: &[
            "Network problem: contradicted, the buffer stays stable at 9.8 s.",
            "Decoder failure: contradicted, no decoding error and the player keeps progressing.",
        ],
        relevant_components: &["vhal_dpx", "HWComposer"],
        distractor_components: &["WifiStateMachine", "bt_hci"],
        unknown_to_profiles: &["vhal_dpx"],
        media_position_ms: None,
        naive_queries: &["black|noir|screen|display", "error|fail", "hdmi"],
        clock: clock(21, 2, 0),
        records: logcat_records(303, s),
    }
}

fn hbbtv_info_only() -> Incident {
    const TVINPUT: u32 = 1580;
    const HBBTV: u32 = 2390;
    let mut s = Script::default();
    s.lc(
        100_000,
        TVINPUT,
        1591,
        'I',
        "ChannelScanService",
        "mux 5 (642000 kHz): SDT version 36 -> 37, services=9",
        Some((Role::Supporting, "SDT version change on multiplex 5")),
    );
    s.lc(
        100_200,
        TVINPUT,
        1591,
        'I',
        "ChannelScanService",
        "new service 0x2c1f (ccid:12 'Info24') on mux 5, pending channel list commit",
        Some((
            Role::Essential,
            "Channel 12 appears but waits for a channel list commit",
        )),
    );
    s.lc(
        100_300,
        TVINPUT,
        1594,
        'I',
        "TvInputChannelSync",
        "channel list update skipped: NIT version unchanged (v=12), SDT change ignored",
        Some((
            Role::Essential,
            "Cause at INFO: the channel list update is skipped",
        )),
    );
    s.lc(395_000, HBBTV, 2420, 'E', "chromium",
        "[ERROR:ssl_client_socket_impl.cc(985)] handshake failed; returned -1, SSL error code 1, net_error -202",
        Some((Role::Distractor, "SSL error from another service of the application")));
    s.lc(
        399_000,
        HBBTV,
        2412,
        'W',
        "ORB",
        "AIT parsing: unknown descriptor tag 0x5f ignored",
        Some((Role::Distractor, "Unknown AIT descriptor, no effect")),
    );
    s.lc(
        400_000,
        HBBTV,
        2412,
        'I',
        "ORB",
        "selectChannel ccid=ccid:12 requested by app org.example.hbbtv.portal",
        Some((Role::Supporting, "The application requests channel 12")),
    );
    s.lc(
        400_050,
        HBBTV,
        2412,
        'E',
        "ORB",
        "onChannelStatusChanged ccid=ccid:12 status=ERROR_UNKNOWN_CHANNEL",
        Some((Role::Essential, "Symptom: channel unknown to the list")),
    );
    s.lc(400_060, HBBTV, 2420, 'W', "chromium",
        "[WARNING:CONSOLE(88)] \"channel change failed: ERROR_UNKNOWN_CHANNEL\", source: https://hbbtv.example.net/portal.js (88)",
        Some((Role::Consequence, "The JavaScript application receives the failure")));

    Incident {
        id: "i04-hbbtv-info-only",
        title: "Unknown HbbTV channel, cause visible only at INFO",
        format: "logcat-threadtime",
        question: "The HbbTV application cannot start channel 12 (ERROR_UNKNOWN_CHANNEL). Why?",
        conclusive: true,
        expected_cause: "Service ccid:12 is discovered on multiplex 5 but the channel list is not updated (NIT unchanged, SDT change ignored); the application's selection therefore fails with ERROR_UNKNOWN_CHANNEL.",
        alternatives: &[
            "Application network or SSL problem: contradicted, the SSL error concerns another service and the failure comes from the ORB bridge.",
            "Invalid AIT: contradicted, the unknown descriptor is ignored with no effect.",
        ],
        relevant_components: &["TvInputChannelSync", "ChannelScanService", "ORB"],
        distractor_components: &["chromium", "bt_hci"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["ERROR_UNKNOWN_CHANNEL", "error|fail", "ccid:12|channel 12"],
        clock: clock(18, 30, 0),
        records: logcat_records(404, s),
    }
}

fn inconclusive_truncated() -> Incident {
    let mut s = Script::default();
    s.lc(
        5_000,
        455,
        455,
        'I',
        "CCodec",
        "media.codec service restarted (previous pid 455 -> 1877), clients reconnected",
        Some((
            Role::Essential,
            "The codec service restarted before the capture started",
        )),
    );
    s.lc(
        5_200,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "ExoPlayerImplInternal",
        "Renderer reset after codec service death, reinitializing video renderer",
        Some((
            Role::Supporting,
            "The player reinitialises after the service died",
        )),
    );
    let mut records = logcat_records(505, s);
    // The first dated line marks the real start of the capture (10:16:30), after the incident.
    if let Some(first) = records
        .iter_mut()
        .find(|r| matches!(r.body, Body::Logcat { .. }))
    {
        first.annotation = Some((
            Role::Essential,
            "First dated line: the capture starts after the reported crash (10:15)".to_owned(),
        ));
    }
    Incident {
        id: "i05-inconclusive-truncated",
        title: "Capture taken after the incident (inconclusive)",
        format: "logcat-threadtime",
        question: "The video decoder crashed around 10:15. What caused the crash?",
        conclusive: false,
        expected_cause: "Cannot be determined: the capture starts at 10:16:30, after the crash. It only shows that the media.codec service restarted. A capture covering 10:15 is needed (crash buffer, tombstones or bugreport).",
        alternatives: &[],
        relevant_components: &["CCodec"],
        distractor_components: &["bt_hci"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["crash|fatal|abort|tombstone|SIGSEGV", "codec", "10:15"],
        clock: clock(10, 16, 30),
        records,
    }
}

fn jsonl_pool_exhaustion() -> Incident {
    let mut s = Script::default();
    s.js(
        180_000,
        json!({"level": "error", "logger": "payment-client", "msg": "upstream error",
        "status": 502, "upstream": "payments.internal"}),
        Some((
            Role::Distractor,
            "One-off 502 error from another service, 4 minutes earlier",
        )),
    );
    s.js(
        380_000,
        json!({"level": "info", "logger": "config", "msg": "configuration reloaded",
        "source": "deploy 2026-11-20.3", "changed": ["db.pool.max_size: 50 -> 20"]}),
        Some((
            Role::Essential,
            "The deployment reduces the pool size from 50 to 20",
        )),
    );
    s.js(
        410_000,
        json!({"level": "warn", "logger": "cache", "msg": "redis latency high", "p99_ms": 45}),
        Some((
            Role::Distractor,
            "Moderate Redis latency, no effect on /api/orders",
        )),
    );
    for i in 0..40u64 {
        let t = 420_000 + i * 1_500;
        s.js(
            t,
            json!({"level": "warn", "logger": "db.pool", "msg": "acquire timeout",
            "waited_ms": 5000, "active": 20, "max": 20, "waiting": 30 + i}),
            if i == 0 {
                Some((
                    Role::Essential,
                    "First acquire timeout: pool saturated (20/20)",
                ))
            } else {
                None
            },
        );
        s.js(
            t + 20,
            json!({"level": "error", "logger": "http", "msg": "request failed",
            "method": "GET", "path": "/api/orders", "status": 504, "duration_ms": 5003}),
            if i == 0 {
                Some((Role::Consequence, "First 504 on /api/orders"))
            } else {
                None
            },
        );
    }
    let end = s.end_ms() + 60_000;
    let mut noise = JsonNoise::new(606).until(end);
    // After the configuration reload, the pool noise reflects the new size.
    for record in noise.iter_mut().filter(|r| r.t_ms > 380_000) {
        if let Body::Json(value) = &mut record.body
            && value.get("logger").and_then(|l| l.as_str()) == Some("db.pool")
        {
            value["max"] = json!(20);
            if let Some(active) = value.get("active").and_then(|a| a.as_u64()) {
                value["active"] = json!(active.clamp(14, 20));
            }
        }
    }
    let records = crate::render::merge(noise, s.0);
    Incident {
        id: "i06-jsonl-pool-exhaustion",
        title: "HTTP service: 504s from connection pool saturation (non-Android)",
        format: "jsonl",
        question: "Since about 14:02, /api/orders requests return 504s. Why?",
        conclusive: true,
        expected_cause: "A configuration reload tied to deployment 2026-11-20.3 reduces db.pool.max_size from 50 to 20; the pool saturates (20/20, 5 s waits) and /api/orders requests time out with 504.",
        alternatives: &[
            "Redis latency: contradicted, p99 of only 45 ms and the cache is not involved in the errors.",
            "Payment service: contradicted, isolated error 4 minutes earlier.",
        ],
        relevant_components: &["config", "db.pool"],
        distractor_components: &["cache", "payment-client"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["504|timeout", "error", "orders"],
        clock: clock(13, 55, 0),
        records,
    }
}

pub fn all() -> Vec<Incident> {
    vec![
        playback_freeze(),
        drm_no_key(),
        vendor_hdcp(),
        hbbtv_info_only(),
        inconclusive_truncated(),
        jsonl_pool_exhaustion(),
        servers::syslog_oom_kill(),
        servers::journald_restart_loop(),
        servers::docker_heap_crash(),
        servers::cri_staging_dns(),
        media::chromium_gpu_crash(),
        media::ffmpeg_disk_full(),
        media::ffmpeg_progress_live(),
        exports::winevt_service_logon(),
        exports::winevt_json_sql_log_full(),
        exports::otlp_fraud_model(),
        builds::gcc_missing_include(),
        builds::libtest_port_in_use(),
        builds::ctest_expired_cert(),
        builds::junit_default_locale(),
        builds::cargo_json_patch_break(),
        holdout::logcat_native_lib_crash(),
        holdout::logcat_hdmi_no_audio(),
        holdout::jsonl_retry_storm(),
        holdout::jsonl_empty_search_index(),
        holdout::syslog_disk_full(),
        holdout::journald_nfs_backup(),
        holdout::docker_worker_timeout(),
        holdout::cri_gc_restart(),
        holdout::libtest_missing_env(),
    ]
}

/// Holdout incidents moved to development because they were used to design a change
/// (ADR-0060's rule): h08's Java and GC payloads shaped payload enrichment (ADR-0070).
const MOVED_TO_DEVELOPMENT: [&str; 1] = ["h08-cri-gc-restart"];

/// Holdout incidents have ids starting with `h`, except those moved to development;
/// development ones start with `i`.
pub fn split(id: &str) -> &'static str {
    if id.starts_with('h') && !MOVED_TO_DEVELOPMENT.contains(&id) {
        "holdout"
    } else {
        "development"
    }
}
