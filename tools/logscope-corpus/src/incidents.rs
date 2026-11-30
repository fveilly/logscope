//! Les six incidents annotés du corpus initial (spec M0 et section 15.1).
//!
//! Chaque incident combine un bruit de fond déterministe et des événements injectés dont le
//! rôle (preuve essentielle, contexte, conséquence, leurre) est annoté. Les requêtes
//! « naïves » sont dérivées du seul libellé de la question ; comme elles sont écrites par
//! l'auteur des scénarios, elles restent un biais connu de la baseline (voir
//! docs/benchmarks.md).

use serde_json::json;

use crate::model::{Body, Record, Role};
use crate::noise::{JsonNoise, LogcatNoise, buffer_headers};
use crate::render::Clock;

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
        if self.format == "jsonl" {
            "jsonl"
        } else {
            "log"
        }
    }
}

/// Accumulateur d'événements injectés.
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

/// Bruit logcat couvrant toute la durée du script, plus 60 s.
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
        Some((Role::Distractor, "Underrun audio isolé, 20 s avant le début de la lecture")));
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
        Some((Role::Supporting, "Début de lecture de la chaîne 12")),
    );
    // Segments de 2 s : téléchargements réussis jusqu'à seg_00014, puis échecs sur seg_00015.
    for k in 0..10u64 {
        s.lc(271_800 + k * 2_000, PLAYER, NET_TID, 'D', "Cronet",
            format!("Request completed url=https://cdn.example.net/live/ch12/seg_{:05}.m4s status=200 bytes={}",
                k + 5, 1_400_000 + k * 7_919),
            None);
    }
    s.lc(291_000, PLAYER, NET_TID, 'W', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3",
        Some((Role::Essential, "Premier échec de téléchargement du segment 15 (timeout)")));
    s.lc(297_000, PLAYER, NET_TID, 'W', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_CONNECTION_RESET retry=2/3",
        Some((Role::Essential, "Deuxième échec sur le même segment")));
    // Position et buffer : buffer stable ~10,24 s jusqu'à 291 s, puis vidange jusqu'à 0.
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
            "Buffer vide à la position média 29,24 s (premier zéro)",
        )),
    );
    s.lc(
        301_241,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "ExoPlayerImplInternal",
        "state change READY -> BUFFERING positionUs=29240000",
        Some((Role::Essential, "Passage en BUFFERING : le gel observé")),
    );
    s.lc(
        301_800,
        455,
        1201,
        'W',
        "MediaCodec",
        "dequeueOutputBuffer timed out after 1000ms (no input queued)",
        Some((
            Role::Consequence,
            "Le décodeur n'a plus de données à décoder",
        )),
    );
    s.lc(305_000, PLAYER, NET_TID, 'E', "Cronet",
        "Request failed url=https://cdn.example.net/live/ch12/seg_00015.m4s net::ERR_TIMED_OUT after 8000ms retry=3/3, giving up",
        Some((Role::Essential, "Abandon après 3 tentatives sur le segment 15")));
    s.lc(305_010, PLAYER, PLAYBACK_TID, 'E', "ExoPlayerImplInternal",
        "Playback error: HttpDataSource$HttpDataSourceException: java.net.SocketTimeoutException: timeout (seg_00015.m4s)",
        Some((Role::Consequence, "Erreur de lecture remontée au player")));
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
        title: "Gel vidéo à une position média connue",
        format: "logcat-threadtime",
        question: "La vidéo de la chaîne 12 se fige à 29,24 secondes de lecture. Pourquoi ?",
        conclusive: true,
        expected_cause: "Le téléchargement du segment seg_00015.m4s échoue de façon répétée (timeout puis reset de connexion) ; le buffer se vide et atteint 0 à la position 29,24 s, le player passe en BUFFERING puis abandonne après 3 tentatives.",
        alternatives: &[
            "Problème de décodeur (MediaCodec) : contredit, le timeout de dequeue est postérieur au buffer vide.",
            "Underrun audio : contredit, isolé et antérieur au début de la lecture.",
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
            "Avertissement de table d'usage sans effet sur la session",
        )),
    );
    s.lc(
        200_000,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "MediaDrmBridge",
        "Session opened sessionId=3f9a0c12 scheme=widevine",
        Some((Role::Supporting, "Ouverture de la session DRM")),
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
            "Licence initiale : durée 120 s, renouvellement à 100 s",
        )),
    );
    s.lc(
        300_400,
        DRM,
        478,
        'I',
        "WVCdm",
        "CdmLicense::PrepareKeyUpdateRequest: renewal request sessionId=3f9a0c12",
        Some((Role::Supporting, "Demande de renouvellement")),
    );
    s.lc(300_900, DRM, 478, 'E', "WVCdm",
        "CdmLicense::HandleKeyUpdateResponse: renewal rejected by server status=403 (LICENSE_RENEWAL_PROHIBITED)",
        Some((Role::Essential, "Renouvellement refusé par le serveur de licences (403)")));
    s.lc(
        320_400,
        PLAYER,
        PLAYBACK_TID,
        'I',
        "MediaDrmBridge",
        "onKeyStatusChange sessionId=3f9a0c12 kid=a1b2c3d4 status=EXPIRED",
        Some((
            Role::Essential,
            "La clé expire à la fin de la durée de licence",
        )),
    );
    s.lc(
        320_450,
        455,
        1202,
        'W',
        "MediaCodec",
        "queueSecureInputBuffer failed: ERROR_NO_KEY (-2001)",
        Some((Role::Essential, "Le décodeur sécurisé n'a plus de clé")),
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
        Some((Role::Consequence, "Erreur de lecture remontée au player")));

    Incident {
        id: "i02-drm-renewal",
        title: "Échec de renouvellement de licence DRM",
        format: "logcat-threadtime",
        question: "La lecture d'une chaîne chiffrée s'arrête après environ deux minutes (écran noir, message « contenu protégé »). Pourquoi ?",
        conclusive: true,
        expected_cause: "Le serveur de licences refuse le renouvellement (403 LICENSE_RENEWAL_PROHIBITED) ; la licence de 120 s expire, la clé passe EXPIRED et le décodeur sécurisé échoue en ERROR_NO_KEY.",
        alternatives: &[
            "Problème de provisioning ou de table d'usage OEMCrypto : contredit, la licence initiale est obtenue et la session fonctionne 2 minutes.",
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
                    "Le player reste en READY après l'écran noir",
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
        Some((Role::Supporting, "Sortie HDMI active")),
    );
    s.lc(
        312_000,
        DPX,
        351,
        'W',
        "vhal_dpx",
        "hdcp22 auth step=AKE_Send_Cert timeout rx_status=0x0d retry=1/3",
        Some((Role::Essential, "Premier échec d'authentification HDCP 2.2")),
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
            "Échec définitif HDCP : la politique coupe la vidéo",
        )),
    );
    s.lc(
        316_050,
        301,
        333,
        'I',
        "HWComposer",
        "display 0: content protection level changed 2 -> 0, blanking secure layers",
        Some((Role::Essential, "Les couches sécurisées sont masquées")),
    );
    s.lc(
        316_100,
        DPX,
        351,
        'I',
        "vhal_dpx",
        "video mute=1 reason=HDCP_FAIL",
        Some((Role::Essential, "Vidéo coupée, motif HDCP_FAIL")),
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
            "Baisse Wi-Fi coïncidente, sans effet (buffer stable)",
        )),
    );

    Incident {
        id: "i03-vendor-hdcp",
        title: "Écran noir causé par un tag vendor inconnu (HDCP)",
        format: "logcat-threadtime",
        question: "Écran noir sur la TV branchée en HDMI alors que le lecteur indique que la lecture continue et que le son est présent. Pourquoi ?",
        conclusive: true,
        expected_cause: "L'authentification HDCP 2.2 échoue trois fois (rx_status=0x0d) ; la HAL d'affichage vendor coupe la sortie vidéo et HWComposer masque les couches sécurisées, alors que le player continue en READY.",
        alternatives: &[
            "Problème réseau : contredit, le buffer reste stable à 9,8 s.",
            "Panne du décodeur : contredit, aucune erreur de décodage et le player progresse.",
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
        Some((
            Role::Supporting,
            "Changement de version SDT sur le multiplex 5",
        )),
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
            "La chaîne 12 apparaît mais attend un commit de la liste",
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
            "Cause en INFO : la mise à jour de la liste est ignorée",
        )),
    );
    s.lc(395_000, HBBTV, 2420, 'E', "chromium",
        "[ERROR:ssl_client_socket_impl.cc(985)] handshake failed; returned -1, SSL error code 1, net_error -202",
        Some((Role::Distractor, "Erreur SSL d'un autre service de l'application")));
    s.lc(
        399_000,
        HBBTV,
        2412,
        'W',
        "ORB",
        "AIT parsing: unknown descriptor tag 0x5f ignored",
        Some((Role::Distractor, "Descripteur AIT inconnu, sans effet")),
    );
    s.lc(
        400_000,
        HBBTV,
        2412,
        'I',
        "ORB",
        "selectChannel ccid=ccid:12 requested by app org.example.hbbtv.portal",
        Some((Role::Supporting, "L'application demande la chaîne 12")),
    );
    s.lc(
        400_050,
        HBBTV,
        2412,
        'E',
        "ORB",
        "onChannelStatusChanged ccid=ccid:12 status=ERROR_UNKNOWN_CHANNEL",
        Some((Role::Essential, "Symptôme : chaîne inconnue de la liste")),
    );
    s.lc(400_060, HBBTV, 2420, 'W', "chromium",
        "[WARNING:CONSOLE(88)] \"channel change failed: ERROR_UNKNOWN_CHANNEL\", source: https://hbbtv.example.net/portal.js (88)",
        Some((Role::Consequence, "L'application JavaScript reçoit l'échec")));

    Incident {
        id: "i04-hbbtv-info-only",
        title: "Chaîne HbbTV inconnue, cause visible uniquement en INFO",
        format: "logcat-threadtime",
        question: "L'application HbbTV ne parvient pas à démarrer la chaîne 12 (ERROR_UNKNOWN_CHANNEL). Pourquoi ?",
        conclusive: true,
        expected_cause: "Le service ccid:12 est découvert sur le multiplex 5 mais la liste de chaînes n'est pas mise à jour (NIT inchangée, changement SDT ignoré) ; la sélection par l'application échoue donc en ERROR_UNKNOWN_CHANNEL.",
        alternatives: &[
            "Problème réseau ou SSL de l'application : contredit, l'erreur SSL concerne un autre service et l'échec vient du bridge ORB.",
            "AIT invalide : contredit, le descripteur inconnu est ignoré sans effet.",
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
            "Le service codec a redémarré avant le début de la capture",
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
            "Le player se réinitialise après la mort du service",
        )),
    );
    let mut records = logcat_records(505, s);
    // La première ligne datée marque le début réel de la capture (10:16:30), après l'incident.
    if let Some(first) = records
        .iter_mut()
        .find(|r| matches!(r.body, Body::Logcat { .. }))
    {
        first.annotation = Some((
            Role::Essential,
            "Première ligne datée : la capture commence après le crash supposé (10:15)".to_owned(),
        ));
    }
    Incident {
        id: "i05-inconclusive-truncated",
        title: "Capture postérieure à l'incident (inconclusif)",
        format: "logcat-threadtime",
        question: "Le décodeur vidéo a planté vers 10:15. Quelle est la cause du crash ?",
        conclusive: false,
        expected_cause: "Non déterminable : la capture commence à 10:16:30, après le crash. On voit seulement que le service media.codec a redémarré. Il faut une capture couvrant 10:15 (buffer crash, tombstones ou bugreport).",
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
            "Erreur 502 ponctuelle d'un autre service, 4 min avant",
        )),
    );
    s.js(
        380_000,
        json!({"level": "info", "logger": "config", "msg": "configuration reloaded",
        "source": "deploy 2026-11-20.3", "changed": ["db.pool.max_size: 50 -> 20"]}),
        Some((
            Role::Essential,
            "Le déploiement réduit la taille du pool de 50 à 20",
        )),
    );
    s.js(
        410_000,
        json!({"level": "warn", "logger": "cache", "msg": "redis latency high", "p99_ms": 45}),
        Some((
            Role::Distractor,
            "Latence Redis modérée, sans effet sur /api/orders",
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
                    "Premier timeout d'acquisition : pool saturé (20/20)",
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
                Some((Role::Consequence, "Premier 504 sur /api/orders"))
            } else {
                None
            },
        );
    }
    let end = s.end_ms() + 60_000;
    let mut noise = JsonNoise::new(606).until(end);
    // Après le rechargement de configuration, le bruit du pool reflète la nouvelle taille.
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
        title: "Service HTTP : 504 par saturation du pool de connexions (non Android)",
        format: "jsonl",
        question: "Depuis 14h02 environ, les requêtes /api/orders renvoient des 504. Pourquoi ?",
        conclusive: true,
        expected_cause: "Un rechargement de configuration lié au déploiement 2026-11-20.3 réduit db.pool.max_size de 50 à 20 ; le pool sature (20/20, attentes de 5 s) et les requêtes /api/orders expirent en 504.",
        alternatives: &[
            "Latence Redis : contredit, p99 de 45 ms seulement et cache non impliqué dans les erreurs.",
            "Service de paiement : contredit, erreur isolée 4 minutes avant.",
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
    ]
}
