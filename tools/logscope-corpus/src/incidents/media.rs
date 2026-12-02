//! M10 incidents in media formats: Chromium's native log, FFmpeg's stderr and FFmpeg's
//! `-progress` output. Messages follow the real wording of Chromium (`base/logging.cc`
//! prefix, console messages), FFmpeg 5.1 (`fftools/ffmpeg.c` reports and errors) and x264.

use super::{Incident, Script, clock};
use crate::model::Role;
use crate::noise::LineNoise;
use crate::rng::Rng;

const BROWSER: u32 = 1874;
const BROWSER_IO: u32 = 1902;

/// A Chromium log line: `[pid:tid:MMDD/HHMMSS.ffffff:SEVERITY:location] message`.
fn chrome(pid: u32, tid: u32, severity: &str, location: &str, message: &str) -> String {
    format!("[{pid}:{tid}:{{chrome}}:{severity}:{location}] {message}")
}

/// A page console message as the browser logs it.
fn console(line: u32, message: &str, script: &str) -> String {
    chrome(
        BROWSER,
        BROWSER,
        "INFO",
        &format!("CONSOLE({line})"),
        &format!("\"{message}\", source: https://kiosk.example.com/static/{script} ({line})"),
    )
}

fn gpu_start(s: &mut Script, t: u64, pid: u32) {
    s.line(
        t,
        "sandbox_linux.cc",
        chrome(
            pid,
            pid,
            "WARNING",
            "sandbox/policy/linux/sandbox_linux.cc:420",
            "InitializeSandbox() called with multiple threads in process gpu-process.",
        ),
        None,
    );
}

pub(super) fn chromium_gpu_crash() -> Incident {
    const ROTATION: u64 = 2_490_000;
    let mut s = Script::default();
    s.line(0, "bus.cc",
        chrome(BROWSER, BROWSER, "ERROR", "dbus/bus.cc:408",
            "Failed to connect to the bus: Failed to connect to socket /run/dbus/system_bus_socket: No such file or directory"),
        Some((Role::Distractor, "D-Bus is absent in the kiosk container, at every start")));
    gpu_start(&mut s, 150, 1931);
    s.line(
        420,
        "vaapi_wrapper.cc",
        chrome(
            1931,
            1931,
            "WARNING",
            "media/gpu/vaapi/vaapi_wrapper.cc:1542",
            "vaInitialize failed: unknown libva error",
        ),
        Some((
            Role::Distractor,
            "No hardware video decoding, at startup: video still plays in software",
        )),
    );
    s.line(
        2_100_000,
        "CONSOLE",
        console(
            88,
            "Uncaught (in promise) TypeError: Failed to fetch",
            "weather.js",
        ),
        Some((
            Role::Distractor,
            "The weather tile fails to fetch, 6 minutes earlier",
        )),
    );
    s.line(
        ROTATION,
        "CONSOLE",
        console(
            311,
            "[dashboard] scheduled rotation: switching to view heatmap (WebGL2)",
            "app.js",
        ),
        Some((
            Role::Supporting,
            "The dashboard rotates to its WebGL2 heatmap view",
        )),
    );
    let gpu_pids = [2412, 2533, 2601];
    for k in 0..gpu_pids.len() {
        let t = ROTATION + 1_200 + k as u64 * 5_400;
        s.line(t, "gpu_process_host.cc",
            chrome(BROWSER, BROWSER_IO, "ERROR", "content/browser/gpu/gpu_process_host.cc:1066",
                "GPU process exited unexpectedly: exit_code=139"),
            match k {
                0 => Some((Role::Essential, "The GPU process crashes (exit code 139, a segmentation fault) when the heatmap renders")),
                2 => Some((Role::Supporting, "Third crash in 11 seconds")),
                _ => None,
            });
        if k < 2 {
            s.line(
                t + 900,
                "CONSOLE",
                console(
                    1204,
                    "[heatmap] WebGL context lost, restoring",
                    "heatmap.js",
                ),
                (k == 0).then_some((
                    Role::Supporting,
                    "The page restores its WebGL context and renders again",
                )),
            );
            gpu_start(&mut s, t + 1_300, gpu_pids[k + 1]);
        }
    }
    let fatal = ROTATION + 1_200 + 2 * 5_400 + 40;
    s.line(
        fatal,
        "gpu_data_manager_impl_private.cc",
        chrome(
            BROWSER,
            BROWSER,
            "FATAL",
            "content/browser/gpu/gpu_data_manager_impl_private.cc:448",
            "GPU process isn't usable. Goodbye.",
        ),
        Some((
            Role::Essential,
            "After repeated GPU crashes the browser stops itself",
        )),
    );
    for (i, frame) in [
        "#0 0x55d0c0a1b2c0 base::debug::CollectStackTrace()",
        "#1 0x55d0c09f1a44 base::debug::StackTrace::StackTrace()",
        "#2 0x55d0c09a3c17 logging::LogMessage::~LogMessage()",
        "#3 0x55d0c3f21b02 content::GpuDataManagerImplPrivate::FallBackToNextGpuMode()",
        "#4 0x55d0c3f2d4e8 content::GpuProcessHost::RecordProcessCrash()",
    ]
    .iter()
    .enumerate()
    {
        s.line(fatal + 1 + i as u64, "", *frame, None);
    }
    let mut noise = LineNoise::new(1_111, (300, 3_000), |rng| match rng.below(60) {
        0..=29 => {
            let tile = *rng.pick(&["sales-today", "orders-hourly", "stock-alerts", "queue-length"]);
            let ms = rng.range(40, 400);
            ("CONSOLE", console(311, &format!("[dashboard] refreshed tile {tile} in {ms} ms"), "app.js"))
        }
        30..=57 => {
            let view = *rng.pick(&["overview", "sales", "logistics"]);
            ("CONSOLE", console(311, &format!("[dashboard] view {view} rendered"), "app.js"))
        }
        58 => ("ssl_client_socket_impl.cc", chrome(BROWSER, BROWSER_IO, "ERROR",
            "net/socket/ssl_client_socket_impl.cc:877",
            "handshake failed; returned -1, SSL error code 1, net_error -101")),
        _ => ("object_proxy.cc", chrome(BROWSER, BROWSER, "ERROR", "dbus/object_proxy.cc:576",
            "Failed to call method: org.freedesktop.DBus.Properties.Get: object_path= /org/freedesktop/UPower: org.freedesktop.DBus.Error.ServiceUnknown: The name org.freedesktop.UPower was not provided by any .service files")),
    })
    .until(fatal);
    // The dashboard stops rotating views once the heatmap is shown.
    noise.retain(|r| r.t_ms < ROTATION || r.component() != "CONSOLE");
    Incident {
        id: "i11-chromium-gpu-crash",
        title: "Kiosk browser stops after GPU process crashes (Chromium log)",
        format: "chromium",
        question: "At about 10:41 the kiosk browser closed by itself. Why?",
        conclusive: true,
        expected_cause: "At 10:41:30 the dashboard rotates to its WebGL2 heatmap view; the GPU process crashes (exit_code=139, a segmentation fault) each time the page renders it, three times in 11 seconds, and the browser stops with the fatal 'GPU process isn't usable. Goodbye.'",
        alternatives: &[
            "D-Bus connection failure: contradicted, logged at every start of the kiosk, 41 minutes of normal operation follow.",
            "vaInitialize failure: contradicted, only hardware video decoding is unavailable, at startup.",
            "Weather tile fetch error: contradicted, a page-level error 6 minutes earlier.",
        ],
        relevant_components: &[
            "gpu_process_host.cc",
            "gpu_data_manager_impl_private.cc",
            "CONSOLE",
        ],
        distractor_components: &["bus.cc", "vaapi_wrapper.cc"],
        unknown_to_profiles: &[],
        media_position_ms: None,
        naive_queries: &["close|crash|exit", "error", "10:41"],
        clock: clock(10, 0, 0),
        records: crate::render::merge(noise, s.0),
    }
}

/// `%4.3g` of a speed or another small positive value, as C prints it.
fn g3(v: f64) -> String {
    let text = format!("{v:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text:>4}")
}

/// `hh:mm:ss.cc` of a duration in centiseconds.
fn hms_cs(cs: u64) -> String {
    let s = cs / 100;
    format!(
        "{:02}:{:02}:{:02}.{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60,
        cs % 100
    )
}

const BANNER: &[&str] = &[
    "ffmpeg version 5.1.4-0+deb12u1 Copyright (c) 2000-2023 the FFmpeg developers",
    "  built with gcc 12 (Debian 12.2.0-14)",
    "  configuration: --prefix=/usr --extra-version=0+deb12u1 --toolchain=hardened --enable-gpl --enable-libx264 --enable-libmp3lame",
    "  libavutil      57. 28.100 / 57. 28.100",
    "  libavcodec     59. 37.100 / 59. 37.100",
    "  libavformat    59. 27.100 / 59. 27.100",
    "Input #0, matroska,webm, from '/srv/recordings/match-2026-11-19.mkv':",
    "  Metadata:",
    "    ENCODER         : Lavf59.27.100",
    "  Duration: 01:31:12.48, start: 0.000000, bitrate: 6210 kb/s",
    "  Stream #0:0: Video: h264 (High), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 50 fps, 50 tbr, 1k tbn (default)",
    "  Stream #0:1: Audio: aac (LC), 48000 Hz, stereo, fltp (default)",
    "Stream mapping:",
    "  Stream #0:0 -> #0:0 (h264 (native) -> h264 (libx264))",
    "  Stream #0:1 -> #0:1 (aac (native) -> aac (native))",
    "Press [q] to stop, [?] for help",
    "[libx264 @ 0x5581c3a2f480] using cpu capabilities: MMX2 SSE2Fast SSSE3 SSE4.2 AVX FMA3 BMI2 AVX2",
];

const OUTPUT: &[&str] = &[
    "Output #0, mp4, to '/mnt/media/out/match-2026-11-19.mp4':",
    "  Metadata:",
    "    encoder         : Lavf59.27.100",
    "  Stream #0:0: Video: h264 (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], q=2-31, 50 fps, 12800 tbn (default)",
    "    Metadata:",
    "      encoder         : Lavc59.37.100 libx264",
    "    Side data:",
    "      cpb: bitrate max/min/avg: 0/0/0 buffer size: 0 vbv_delay: N/A",
    "  Stream #0:1: Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s (default)",
];

pub(super) fn ffmpeg_disk_full() -> Incident {
    let mut s = Script::default();
    let mut t = 0;
    let mut text =
        |s: &mut Script, component: &str, line: &str, annotation: Option<(Role, &str)>| {
            t += 1;
            s.line(t, component, line, annotation);
        };
    for line in BANNER {
        text(
            &mut s,
            if line.starts_with("[libx264") {
                "libx264"
            } else {
                ""
            },
            line,
            None,
        );
    }
    text(
        &mut s,
        "libx264",
        "[libx264 @ 0x5581c3a2f480] profile High 4:4:4 Predictive, level 4.2, 4:2:0, 8-bit",
        Some((
            Role::Essential,
            "The encode is lossless: x264 picks the High 4:4:4 Predictive profile",
        )),
    );
    text(
        &mut s,
        "libx264",
        "[libx264 @ 0x5581c3a2f480] 264 - core 164 r3095 baee400 - H.264/MPEG-4 AVC codec - Copyleft 2003-2022 - http://www.videolan.org/x264.html - options: cabac=1 ref=3 deblock=1:0:0 analyse=0x3:0x113 me=hex subme=7 psy=0 mixed_ref=1 me_range=16 chroma_me=1 trellis=1 8x8dct=1 cqm=0 deadzone=21,11 fast_pskip=0 chroma_qp_offset=0 threads=12 lookahead_threads=2 sliced_threads=0 nr=0 decimate=1 interlaced=0 bluray_compat=0 constrained_intra=0 bframes=3 b_pyramid=2 b_adapt=1 b_bias=0 direct=1 weightb=1 open_gop=0 weightp=2 keyint=250 keyint_min=25 scenecut=40 intra_refresh=0 rc=cqp mbtree=0 qp=0",
        Some((
            Role::Supporting,
            "x264 options: constant quantizer 0 (rc=cqp qp=0)",
        )),
    );
    for line in OUTPUT {
        text(&mut s, "", line, None);
    }

    // Progress: a report every 0.5 s at about 2.6x, 50 fps, about 60 Mbit/s, until the disk
    // is full at 00:32:27. Warnings break the line of reports.
    let mut rng = Rng::new(1_212);
    let mut chunk = String::new();
    let mut seen = [false; 3];
    let (mut cs, mut report, mut dts) = (0u64, 0u64, 4_410_112u64);
    let full_cs = 194_700;
    let mut annotated = false;
    let report_line = |cs: u64, final_: bool, rng: &mut Rng| {
        let frame = cs / 2;
        let kbits = 59_000.0 + rng.below(2_000) as f64;
        let size = cs as f64 / 100.0 * kbits / 8.0;
        let speed = 2.5 + rng.below(20) as f64 / 100.0;
        format!(
            "frame={frame:5} fps={:3} q={} {}size={size:8.0}kB time={} bitrate={kbits:6.1}kbits/s speed={}x    ",
            (speed * 50.0) as u64,
            if final_ { "-1.0" } else { "0.0" },
            if final_ { "L" } else { "" },
            hms_cs(cs),
            g3(speed),
        )
    };
    while cs < full_cs {
        report += 1;
        cs += 130 + rng.below(3);
        chunk.push_str(&report_line(cs, false, &mut rng));
        chunk.push('\r');
        let warning = match rng.below(120) {
            0 => Some((
                0,
                "h264",
                format!(
                    "[h264 @ 0x5581c3a31d00] error while decoding MB {} {}, bytestream -7",
                    rng.below(120),
                    rng.below(68)
                ),
            )),
            1 => {
                let previous = dts + rng.range(500, 2_000);
                let current = previous - 1_024;
                dts = previous;
                Some((
                    1,
                    "mp4",
                    format!(
                        "[mp4 @ 0x5581c3a35f40] Non-monotonous DTS in output stream 0:1; previous: {previous}, current: {current}; changing to {}. This may result in incorrect timestamps in the output file.",
                        previous + 1
                    ),
                ))
            }
            2 => Some((
                2,
                "aac",
                "[aac @ 0x5581c3a33e40] Queue input is backward in time".to_owned(),
            )),
            _ => None,
        };
        let Some((kind, component, line)) = warning else {
            continue;
        };
        let at = report * 500;
        let bitrate = (!annotated && cs > 60_000).then_some((
            Role::Supporting,
            "Output at about 60 Mbit/s, ten times the input's 6.2 Mbit/s",
        ));
        annotated |= bitrate.is_some();
        s.line(at, "progress", std::mem::take(&mut chunk), bitrate);
        let first = !seen[kind];
        seen[kind] = true;
        let summary = match kind {
            0 => "Damaged input frames, concealed; the encode goes on",
            1 => "Audio timestamps adjusted by the muxer",
            _ => "AAC encoder warning, harmless",
        };
        s.line(
            at,
            component,
            line,
            first.then_some((Role::Distractor, summary)),
        );
        if kind == 0 {
            s.line(
                at,
                "h264",
                format!(
                    "[h264 @ 0x5581c3a31d00] concealing {} DC, {} AC, {} MV errors in P frame",
                    1_520 + rng.below(400),
                    1_520,
                    1_520
                ),
                None,
            );
        }
    }
    let at = report * 500;
    s.line(at, "progress", std::mem::take(&mut chunk), None);
    s.line(
        at + 1,
        "",
        "av_interleaved_write_frame(): No space left on device",
        Some((
            Role::Essential,
            "Writing the output fails: the disk is full at 00:32:27 of 01:31:12",
        )),
    );
    s.line(
        at + 2,
        "",
        "Error writing trailer of /mnt/media/out/match-2026-11-19.mp4: No space left on device",
        Some((Role::Consequence, "The output cannot be finalised")),
    );
    s.line(at + 3, "progress", report_line(cs, true, &mut rng), None);
    s.line(at + 4, "",
        format!("video:{}kB audio:30431kB subtitle:0kB other streams:0kB global headers:0kB muxing overhead: unknown",
            cs * 7_480 / 100),
        None);
    s.line(
        at + 5,
        "",
        "Conversion failed!",
        Some((Role::Consequence, "ffmpeg fails")),
    );
    Incident {
        id: "i12-ffmpeg-disk-full",
        title: "Transcode stopped by a full disk after a lossless encode (FFmpeg)",
        format: "ffmpeg",
        question: "Last night's transcode of the match recording stopped at about a third of the video. Why?",
        conclusive: true,
        expected_cause: "The encode runs lossless (libx264 rc=cqp qp=0, profile High 4:4:4 Predictive) at about 60 Mbit/s instead of the input's 6.2 Mbit/s; the output fills the disk at 00:32:27 of the 01:31:12 recording (av_interleaved_write_frame(): No space left on device), the trailer cannot be written and the conversion fails.",
        alternatives: &[
            "Damaged input frames: contradicted, concealed, and the encode continues long after each one.",
            "Non-monotonous DTS: contradicted, audio timestamps adjusted by the muxer, unrelated to the stop.",
        ],
        relevant_components: &["libx264", "progress"],
        distractor_components: &["h264", "mp4", "aac"],
        unknown_to_profiles: &[],
        media_position_ms: Some(1_947_000),
        naive_queries: &["stop|abort", "error|fail", "transcode"],
        clock: clock(2, 0, 0),
        records: s.0,
    }
}

pub(super) fn ffmpeg_progress_live() -> Incident {
    const BLOCKS: u64 = 1_200;
    let mut s = Script::default();
    let mut rng = Rng::new(1_313);
    let (mut size, mut dup) = (48u64, 0u64);
    for i in 0..BLOCKS {
        let us = i * 500_000;
        let hiccup = (900..906).contains(&i);
        if hiccup {
            dup += 1;
        }
        let kbits = if i == 0 {
            0.0
        } else {
            4_400.0 + rng.below(300) as f64
        };
        size += (kbits * 1000.0 / 8.0 * 0.5) as u64;
        let speed = if hiccup { 0.93 } else { 1.0 };
        let lines = [
            format!("frame={}", i * 25 / 2),
            format!(
                "fps={}",
                if i == 0 {
                    "0.00".to_owned()
                } else {
                    format!("{:.2}", if hiccup { 23.25 } else { 25.0 })
                }
            ),
            format!("stream_0_0_q={}.0", 21 + rng.below(7)),
            if i == 0 {
                "bitrate=N/A".to_owned()
            } else {
                format!("bitrate={kbits:6.1}kbits/s")
            },
            format!("total_size={size}"),
            format!("out_time_us={us}"),
            format!("out_time_ms={us}"),
            format!(
                "out_time={:02}:{:02}:{:02}.{:06}",
                us / 3_600_000_000,
                us / 60_000_000 % 60,
                us / 1_000_000 % 60,
                us % 1_000_000
            ),
            format!("dup_frames={dup}"),
            "drop_frames=0".to_owned(),
            if i == 0 {
                "speed=N/A".to_owned()
            } else {
                format!("speed={}x", g3(speed))
            },
            "progress=continue".to_owned(),
        ];
        let annotation = match i {
            480 => Some((
                Role::Essential,
                "At 00:04:00 of output the encoder keeps real time: speed 1x, 25 fps, nothing dropped",
            )),
            600 => Some((
                Role::Supporting,
                "A minute later: still real time, drop_frames 0",
            )),
            900 => Some((
                Role::Distractor,
                "A 3-second source hiccup at 00:07:30 (speed 0.93x, duplicated frames), long after the complaint",
            )),
            _ => None,
        };
        for (k, line) in lines.into_iter().enumerate() {
            s.line(
                i * 500,
                "progress",
                line,
                if k == 0 { annotation } else { None },
            );
        }
    }
    Incident {
        id: "i13-ffmpeg-progress-live",
        title: "Viewer buffering not explained by the encoder (FFmpeg -progress, inconclusive)",
        format: "ffmpeg-progress",
        question: "Viewers report buffering about 4 minutes into the live stream. Did the encoder fall behind?",
        conclusive: false,
        expected_cause: "Not from the encoder: around 00:04:00 of output it keeps real time (speed 1x, 25 fps, no dropped or duplicated frame) at a steady bitrate; the buffering comes from elsewhere (network, packager or CDN), which this output cannot show.",
        alternatives: &[
            "Encoder too slow: contradicted, speed stays at 1x and drop_frames at 0 for the whole capture.",
            "Source hiccup at 00:07:30: contradicted as the cause, it comes 3 minutes after the reported buffering and lasts 3 seconds.",
        ],
        relevant_components: &["progress"],
        distractor_components: &[],
        unknown_to_profiles: &[],
        media_position_ms: Some(240_000),
        naive_queries: &["buffer|behind", "encoder", "00:04"],
        clock: clock(20, 0, 0),
        records: s.0,
    }
}

#[cfg(test)]
mod tests {
    use super::g3;

    #[test]
    fn speeds_print_like_c() {
        assert_eq!(g3(1.0), "   1");
        assert_eq!(g3(0.93), "0.93");
        assert_eq!(g3(2.6), " 2.6");
        assert_eq!(g3(2.61), "2.61");
    }
}
