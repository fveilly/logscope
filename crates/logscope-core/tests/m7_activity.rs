//! M7 acceptance for activity anomalies: each anomaly kind is found with its evidence on a
//! log whose behaviour is known, and the false-positive cases of section 8.4 stay quiet
//! (chatty tag, normally inactive component, global verbosity change, capture gap).

use std::io::Write;

use logscope_core::engine::activity::{AnomalyKind, activity, anomalies};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_model::CancelToken;

/// A logcat line at `s` seconds (+ `ms`) after 10:00:00.
fn line(s: u64, ms: u64, level: char, tag: &str, message: &str) -> String {
    format!(
        "11-20 {:02}:{:02}:{:02}.{ms:03}  100  200 {level} {tag}: {message}\n",
        10 + s / 3600,
        (s / 60) % 60,
        s % 60
    )
}

fn open(lines: &[(u64, u64, String)]) -> (tempfile::NamedTempFile, OpenedIndex) {
    let mut sorted = lines.to_vec();
    sorted.sort_by_key(|(s, ms, _)| (*s, *ms));
    let mut f = tempfile::NamedTempFile::new().unwrap();
    for (_, _, l) in &sorted {
        f.write_all(l.as_bytes()).unwrap();
    }
    f.flush().unwrap();
    let opened = open_index(
        f.path(),
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    (f, opened)
}

/// 20 minutes: `Chatty` 20/s throughout (with two new errors at 15:00), `Heartbeat` 1/s
/// until 13:20 then silent, `Sporadic` 5 events every 150 s, `Burster` 1 every 5 s plus 300
/// events at 10:00, `Shifter` 1 every 10 s then 2/s from 10:00.
fn scenario() -> Vec<(u64, u64, String)> {
    let mut v = Vec::new();
    let mut push = |s: u64, ms: u64, level: char, tag: &str, msg: String| {
        v.push((s, ms, line(s, ms, level, tag, &msg)));
    };
    for s in 0..1200u64 {
        for k in 0..20 {
            push(
                s,
                k * 50,
                'I',
                "Chatty",
                format!("poll queue depth={}", (s + k) % 7),
            );
        }
        if s < 800 {
            push(s, 1, 'I', "Heartbeat", format!("alive seq={s}"));
        }
        if s % 150 < 5 {
            push(s, 2, 'I', "Sporadic", format!("sync batch {}", s / 150));
        }
        if s % 5 == 0 {
            push(s, 3, 'I', "Burster", format!("tick {s}"));
        }
        if s < 600 && s % 10 == 0 || s >= 600 {
            push(s, 4, 'I', "Shifter", format!("frame {s}"));
            if s >= 600 {
                push(s, 504, 'I', "Shifter", format!("frame {s}b"));
            }
        }
        if s == 600 || s == 601 {
            for k in 0..150 {
                push(s, 5 + k, 'I', "Burster", format!("flush item {k}"));
            }
        }
        if s == 900 || s == 901 {
            push(s, 7, 'E', "Chatty", "connection reset code=7".into());
        }
    }
    v
}

fn find<'a>(
    list: &'a [logscope_core::engine::activity::Anomaly],
    kind: AnomalyKind,
    component: &str,
) -> Vec<&'a logscope_core::engine::activity::Anomaly> {
    list.iter()
        .filter(|a| a.kind == kind && a.component.as_deref() == Some(component))
        .collect()
}

#[test]
fn each_kind_is_found_with_evidence() {
    let (_f, opened) = open(&scenario());
    let cancel = CancelToken::new();
    let a = anomalies(&opened.snapshot, &opened.index, 60, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(
        a.frame.width_ms, 30_000.0,
        "adaptive width: 20 min / 60 -> 30 s"
    );
    assert_eq!(a.frame.buckets, 40);
    let list = &a.anomalies;
    let view = |row: usize| opened.index.event(row);

    let silence = find(list, AnomalyKind::Silence, "Heartbeat");
    assert_eq!(silence.len(), 1, "{list:#?}");
    let s = silence[0];
    assert_eq!(s.to_bucket, 40, "until the end of the capture");
    assert!(
        s.reason.contains("until the end of the capture"),
        "{}",
        s.reason
    );
    assert_eq!(view(s.evidence[0]).component(), Some("Heartbeat"));
    // The last heartbeat (13:19) is the evidence.
    assert!(view(s.evidence[0]).time_key() > 0);

    let burst = find(list, AnomalyKind::Burst, "Burster");
    assert_eq!(burst.len(), 1, "{list:#?}");
    assert_eq!(burst[0].from_bucket, 20);
    assert!(burst[0].observed >= 300.0);

    let shift = find(list, AnomalyKind::RateChange, "Shifter");
    assert_eq!(shift.len(), 1, "{list:#?}");
    assert_eq!(shift[0].from_bucket, 20);
    assert!(shift[0].observed > 10.0 * shift[0].baseline);

    let new = find(list, AnomalyKind::NewPattern, "Chatty");
    assert_eq!(new.len(), 1, "{list:#?}");
    assert_eq!(new[0].observed, 2.0);
    assert_eq!(new[0].evidence.len(), 2);
    assert_eq!(
        view(new[0].evidence[0]).severity(),
        Some(logscope_model::Severity::Error)
    );

    // False positives: the chatty tag and the sparse component raise nothing.
    for quiet in ["Chatty", "Sporadic"] {
        assert!(
            list.iter().all(|x| x.component.as_deref() != Some(quiet)
                || x.kind == AnomalyKind::NewPattern),
            "{quiet}: {list:#?}"
        );
    }
    assert!(find(list, AnomalyKind::Silence, "Sporadic").is_empty());
    // Strongest first.
    assert!(list.windows(2).all(|w| w[0].score >= w[1].score));
}

#[test]
fn global_verbosity_change_and_capture_gap_are_not_anomalies() {
    let mut v = Vec::new();
    for s in 0..1200u64 {
        // Everybody goes silent between 06:40 and 10:00 (a capture gap), then everybody
        // logs ten times more (a log level change).
        if (400..600).contains(&s) {
            continue;
        }
        let per = if s < 600 { 1 } else { 10 };
        for k in 0..per {
            for tag in ["Alpha", "Beta", "Gamma"] {
                v.push((s, k * 10, line(s, k * 10, 'I', tag, &format!("step {s}"))));
            }
        }
    }
    let (_f, opened) = open(&v);
    let a = anomalies(&opened.snapshot, &opened.index, 60, &CancelToken::new())
        .unwrap()
        .unwrap();
    let relevant: Vec<_> = a
        .anomalies
        .iter()
        .filter(|x| x.kind != AnomalyKind::NewPattern)
        .collect();
    assert!(relevant.is_empty(), "{relevant:#?}");
}

#[test]
fn histogram_counts_everything_and_filters_components() {
    let (_f, opened) = open(&scenario());
    let cancel = CancelToken::new();
    let all = activity(&opened.index, &[], 60, &cancel).unwrap().unwrap();
    assert_eq!(all.events, opened.index.len() as u64);
    assert_eq!(
        all.buckets.iter().map(|b| b.events).sum::<u64>(),
        opened.index.len() as u64
    );
    assert_eq!(all.buckets.iter().map(|b| b.error).sum::<u64>(), 2);
    let hb = activity(
        &opened.index,
        &["Heartbeat".into(), "Nope".into()],
        60,
        &cancel,
    )
    .unwrap()
    .unwrap();
    assert_eq!(hb.events, 800);
    assert!(hb.buckets[27..].iter().all(|b| b.events == 0));
    assert!(hb.warnings.iter().any(|w| w.contains("Nope")));
    // Fewer buckets requested: a wider round width.
    let coarse = activity(&opened.index, &[], 10, &cancel).unwrap().unwrap();
    assert_eq!(coarse.frame.width_ms, 120_000.0);
    assert_eq!(coarse.buckets.len(), 10);
}

/// `Net` logs `request started` then `request completed` 40 times; the 41st start is
/// followed by a failure instead, and the component keeps logging afterwards. The last
/// start, too close to the end of the capture, is not judged.
#[test]
fn broken_sequences_are_found_with_evidence() {
    let mut v = Vec::new();
    for i in 0..60u64 {
        let s = i * 10;
        v.push((
            s,
            0,
            line(s, 0, 'I', "Net", &format!("request started id={i}")),
        ));
        let follow = if i == 40 {
            line(s, 500, 'E', "Net", &format!("request failed id={i} reset"))
        } else {
            line(s, 500, 'I', "Net", &format!("request completed id={i}"))
        };
        v.push((s, 500, follow));
        for k in 0..3 {
            v.push((
                s + k,
                900,
                line(s + k, 900, 'I', "Other", &format!("tick {k}")),
            ));
        }
    }
    v.push((600, 0, line(600, 0, 'I', "Net", "request started id=60")));
    let (_f, opened) = open(&v);
    let a = anomalies(&opened.snapshot, &opened.index, 60, &CancelToken::new())
        .unwrap()
        .unwrap();
    let broken = find(&a.anomalies, AnomalyKind::BrokenSequence, "Net");
    assert_eq!(broken.len(), 1, "{:#?}", a.anomalies);
    let b = broken[0];
    assert_eq!(b.observed, 1.0, "one broken occurrence");
    assert_eq!(b.baseline, 60.0, "61 starts, the last one not judged");
    let first = opened.index.event(b.evidence[0]);
    let raw = opened
        .snapshot
        .read_range(first.byte_start(), u64::from(first.byte_len()))
        .unwrap();
    assert!(String::from_utf8_lossy(&raw).contains("request started id=40"));
    assert!(b.reason.contains("59 of 60"), "{}", b.reason);
}

/// A user profile with a threshold: the first value below it and the sign change are
/// reported.
#[test]
fn profile_thresholds_and_sign_changes() {
    use logscope_core::engine::timeline::{TimelineMode, TimelineSpec, timeline};
    use logscope_core::profiles::ProfileSet;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("battery.toml"),
        "schema_version = 1\nid = \"test.battery\"\nname = \"Battery\"\ncomponent_patterns = ['^Battery$']\n\n[[metrics]]\nname = \"margin\"\npattern = 'margin=(?P<value>-?[0-9]+)'\ncritical_below = 10\n",
    )
    .unwrap();
    let profiles = ProfileSet::load(Some(dir.path()));
    assert!(profiles.warnings.is_empty(), "{:?}", profiles.warnings);
    let v: Vec<_> = (0..20u64)
        .map(|s| {
            let margin = 50 - 5 * s as i64;
            (
                s,
                0,
                line(s, 0, 'I', "Battery", &format!("margin={margin}")),
            )
        })
        .collect();
    let (_f, opened) = open(&v);
    let anchor = opened.index.event(0).id().to_string();
    let spec = TimelineSpec {
        anchors: vec![anchor],
        after_ms: 60_000,
        mode: TimelineMode::Summary,
        profiles: vec!["test.battery".into()],
        ..TimelineSpec::default()
    };
    let tl = timeline(
        &opened.snapshot,
        &opened.index,
        &profiles,
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    let m = &tl.summary.as_ref().unwrap().metrics[0];
    // 50, 45, ... 10, 5, 0, -5, ...: first below 10 at s = 9, first negative at s = 11.
    assert_eq!(m.first_critical, Some(9));
    assert_eq!(m.critical_points, 11);
    assert_eq!(m.first_sign_change, Some(11));
    assert!(m.breaks.is_empty(), "a steady slope has no break");
}
