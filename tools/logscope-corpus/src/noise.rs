//! Realistic background noise: Android TV box (logcat threadtime), HTTP service (JSONL) and
//! the line formats of the M10 incidents ([`LineNoise`]).
//!
//! The noise deliberately contains unrelated errors and warnings (Bluetooth, audio
//! underruns, SSL), harmless unknown vendor tags and repetitions, so that a naive ranking
//! by severity or rarity is not enough.

use serde_json::json;

use crate::model::{Body, Record};
use crate::rng::Rng;

/// Logcat noise source. In templates (see [`fill`]): `#` = integer < 10000, `%` = 8 hex digits,
/// `@` = integer < 100.
struct Source {
    pid: u32,
    tids: &'static [u32],
    tag: &'static str,
    weight: u64,
    /// Levels drawn uniformly.
    levels: &'static str,
    templates: &'static [&'static str],
}

const SOURCES: &[Source] = &[
    Source {
        pid: 612,
        tids: &[612, 640, 655, 701],
        tag: "ActivityManager",
        weight: 18,
        levels: "IIIIW",
        templates: &[
            "Start proc #:com.android.tv.settings/1000 for service {com.android.tv.settings/.TvSettingsService}",
            "Killing #:com.google.android.youtube.tv/u0a@ (adj 9@): empty #",
            "Background start not allowed: service Intent { act=com.example.SYNC } to com.example.sync/.SyncService",
            "Displayed com.example.tvlauncher/.MainActivity: +#ms",
        ],
    },
    Source {
        pid: 612,
        tids: &[612, 677],
        tag: "PackageManager",
        weight: 3,
        levels: "IID",
        templates: &[
            "Checking package com.example.app@ signature",
            "Package com.android.vending codePath changed, scanning",
        ],
    },
    Source {
        pid: 612,
        tids: &[688, 689],
        tag: "InputDispatcher",
        weight: 6,
        levels: "IIIW",
        templates: &[
            "Delivering key event KEYCODE_DPAD_DOWN to Window{% u0 com.example.tvlauncher}",
            "Window 'Window{% u0 NavigationBar}' spent #ms processing the last input event",
        ],
    },
    Source {
        pid: 301,
        tids: &[301, 333],
        tag: "SurfaceFlinger",
        weight: 9,
        levels: "DDI",
        templates: &[
            "Display 0 HWC layers: @ client composition: 0",
            "setPowerMode(display 0, mode ON) done",
        ],
    },
    Source {
        pid: 455,
        tids: &[455, 1201, 1202],
        tag: "CCodec",
        weight: 10,
        levels: "DDI",
        templates: &[
            "[c2.vendor.avc.decoder#@] buffers in flight=@",
            "[c2.vendor.avc.decoder#@] onWorkDone frameIndex=#",
        ],
    },
    Source {
        pid: 2104,
        tids: &[2104, 2140],
        tag: "Cronet",
        weight: 7,
        levels: "DDI",
        templates: &[
            "Request completed url=https://epg.example.net/v1/events?ch=@ status=200 bytes=#",
            "Connection reused to epg.example.net:443 pool=@",
        ],
    },
    Source {
        pid: 2104,
        tids: &[2155],
        tag: "AudioTrack",
        weight: 6,
        levels: "DDDDW",
        templates: &[
            "getTimestamp position=# time=#",
            "restartIfDisabled(#): releaseBuffer() track % disabled due to previous underrun, restarting",
        ],
    },
    Source {
        pid: 2104,
        tids: &[2104],
        tag: "chatty",
        weight: 4,
        levels: "I",
        templates: &["uid=10064(com.example.tvplayer) ExoPlayer:Playb identical @ lines"],
    },
    Source {
        pid: 900,
        tids: &[900, 915],
        tag: "WifiStateMachine",
        weight: 8,
        levels: "DDDI",
        templates: &[
            "L2ConnectedState !CMD_RSSI_POLL rssi=-@ linkspeed=# freq=5180",
            "fetchRssiLinkSpeedAndFrequencyNative rssi=-@ linkspeed=#",
        ],
    },
    Source {
        pid: 1010,
        tids: &[1010, 1033],
        tag: "bt_hci",
        weight: 4,
        levels: "EEW",
        templates: &[
            "command_timed_out: Waiting for HCI_LE_SET_SCAN_ENABLE response, opcode=0x200c",
            "hci_layer: retransmit count @",
        ],
    },
    Source {
        pid: 1010,
        tids: &[1010],
        tag: "BluetoothAdapter",
        weight: 3,
        levels: "WD",
        templates: &[
            "getBondedDevices() called with bluetooth disabled",
            "isLeEnabled(): ON",
        ],
    },
    Source {
        pid: 520,
        tids: &[520, 544],
        tag: "TvServer",
        weight: 7,
        levels: "DI",
        templates: &["AV status=@ source=DTV", "signal locked freq=# kHz snr=@"],
    },
    Source {
        pid: 530,
        tids: &[530],
        tag: "hdmi_cec",
        weight: 3,
        levels: "DDI",
        templates: &[
            "<Report Power Status> from 0x0 status=0x0@",
            "<Give Device Vendor ID> to 0x0",
        ],
    },
    Source {
        pid: 2390,
        tids: &[2390, 2412],
        tag: "ORB",
        weight: 3,
        levels: "DI",
        templates: &[
            "bridge request getCurrentChannel id=#",
            "application tree updated apps=@",
        ],
    },
    Source {
        pid: 2390,
        tids: &[2412, 2420],
        tag: "chromium",
        weight: 5,
        levels: "IIW",
        templates: &[
            "[INFO:CONSOLE(#)] \"keepalive ok\", source: https://hbbtv.example.net/app.js (#)",
            "[WARNING:render_frame_host_impl.cc(#)] Ignoring duplicate frame",
        ],
    },
    Source {
        pid: 610,
        tids: &[610],
        tag: "vndr_qmm",
        weight: 2,
        levels: "I",
        templates: &["thermal zone @ temp=@C governor=step_wise"],
    },
];

/// Fills a template: `#` = integer < 10000, `%` = 8 hex digits, `@` = integer < 100.
pub fn fill(template: &str, rng: &mut Rng) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    for c in template.chars() {
        match c {
            '#' => out.push_str(&rng.below(10_000).to_string()),
            '%' => out.push_str(&format!("{:08x}", rng.next_u64() as u32)),
            '@' => out.push_str(&rng.below(100).to_string()),
            _ => out.push(c),
        }
    }
    out
}

/// Logcat noise generator with an irregular pace (1 to 40 ms between two lines).
pub struct LogcatNoise {
    rng: Rng,
    t_ms: u64,
    total_weight: u64,
}

impl LogcatNoise {
    pub fn new(seed: u64, start_ms: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            t_ms: start_ms,
            total_weight: SOURCES.iter().map(|s| s.weight).sum(),
        }
    }

    pub fn next_record(&mut self) -> Record {
        self.t_ms += self.rng.range(1, 40);
        let mut pick = self.rng.below(self.total_weight);
        let source = SOURCES
            .iter()
            .find(|s| {
                if pick < s.weight {
                    true
                } else {
                    pick -= s.weight;
                    false
                }
            })
            .unwrap_or(&SOURCES[0]);
        let levels: Vec<char> = source.levels.chars().collect();
        let level = *self.rng.pick(&levels);
        let tid = *self.rng.pick(source.tids);
        let template = *self.rng.pick(source.templates);
        Record::noise(
            self.t_ms,
            Body::Logcat {
                pid: source.pid,
                tid,
                level,
                tag: source.tag.to_owned(),
                msg: fill(template, &mut self.rng),
            },
        )
    }

    /// Noise up to `end_ms` (excluded).
    pub fn until(mut self, end_ms: u64) -> Vec<Record> {
        let mut out = Vec::new();
        loop {
            let record = self.next_record();
            if record.t_ms >= end_ms {
                return out;
            }
            out.push(record);
        }
    }
}

/// Logcat buffer headers at the start of a `logcat -d` capture.
pub fn buffer_headers() -> Vec<Record> {
    vec![
        Record::noise(0, Body::Raw("--------- beginning of main".to_owned())),
        Record::noise(0, Body::Raw("--------- beginning of system".to_owned())),
    ]
}

/// JSONL noise generator for an HTTP service (`orders-api`).
pub struct JsonNoise {
    rng: Rng,
    t_ms: u64,
}

const PATHS: &[&str] = &[
    "/api/orders",
    "/api/orders/{id}",
    "/api/catalog",
    "/api/cart",
    "/healthz",
];

impl JsonNoise {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: Rng::new(seed),
            t_ms: 0,
        }
    }

    fn trace(&mut self) -> String {
        format!("{:016x}", self.rng.next_u64())
    }

    pub fn next_record(&mut self) -> Record {
        self.t_ms += self.rng.range(5, 60);
        let trace_id = self.trace();
        let value = match self.rng.below(20) {
            0..=11 => {
                let path = self
                    .rng
                    .pick(PATHS)
                    .replace("{id}", &self.rng.below(90_000).to_string());
                json!({
                    "level": "info", "logger": "http", "msg": "request completed",
                    "method": "GET", "path": path, "status": 200,
                    "duration_ms": self.rng.range(3, 180), "trace_id": trace_id,
                })
            }
            12..=15 => json!({
                "level": "debug", "logger": "db.pool", "msg": "connection acquired",
                "active": self.rng.range(2, 14), "max": 50, "waited_ms": self.rng.below(3),
                "trace_id": trace_id,
            }),
            16 | 17 => json!({
                "level": "debug", "logger": "cache", "msg": "cache hit",
                "key": format!("catalog:{}", self.rng.below(500)), "trace_id": trace_id,
            }),
            18 => json!({
                "level": "info", "logger": "scheduler", "msg": "job finished",
                "job": "refresh-catalog", "duration_ms": self.rng.range(100, 900),
            }),
            _ => json!({
                "level": "warn", "logger": "http", "msg": "slow request",
                "method": "POST", "path": "/api/cart", "status": 200,
                "duration_ms": self.rng.range(900, 1500), "trace_id": trace_id,
            }),
        };
        Record::noise(self.t_ms, Body::Json(value))
    }

    pub fn until(mut self, end_ms: u64) -> Vec<Record> {
        let mut out = Vec::new();
        loop {
            let record = self.next_record();
            if record.t_ms >= end_ms {
                return out;
            }
            out.push(record);
        }
    }
}

/// Noise of another line format: `make` returns the component and the line (with the time
/// placeholders of `render::Clock::fill`), at an interval drawn in `gap_ms`.
pub struct LineNoise<F> {
    rng: Rng,
    t_ms: u64,
    gap_ms: (u64, u64),
    make: F,
}

impl<F: FnMut(&mut Rng) -> (&'static str, String)> LineNoise<F> {
    pub fn new(seed: u64, gap_ms: (u64, u64), make: F) -> Self {
        Self {
            rng: Rng::new(seed),
            t_ms: 0,
            gap_ms,
            make,
        }
    }

    /// Noise up to `end_ms` (excluded).
    pub fn until(mut self, end_ms: u64) -> Vec<Record> {
        let mut out = Vec::new();
        loop {
            self.t_ms += self.rng.range(self.gap_ms.0, self.gap_ms.1);
            if self.t_ms >= end_ms {
                return out;
            }
            let (component, text) = (self.make)(&mut self.rng);
            out.push(Record::noise(
                self.t_ms,
                Body::Line {
                    component: component.to_owned(),
                    text,
                },
            ));
        }
    }
}
