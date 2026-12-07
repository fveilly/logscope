//! M7 correlation: identifiers shared with anchor events, base-rate correction, bounded
//! expansion in two hops, and the ranking's correlation feature.

use std::io::Write;

use logscope_core::engine::correlate::related;
use logscope_core::engine::rank::{RankSpec, rank};
use logscope_core::engine::{OpenOptions, OpenedIndex, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_core::profiles::ProfileSet;
use logscope_model::{CancelToken, Error};

/// 3,000 noise lines carrying a build tag present everywhere (too common), and one request
/// chain: `Api` receives req=r7f3a91 on conn=c55e02b; `Pool` fails on conn=c55e02b only;
/// `Api` reports the failure of req=r7f3a91 at the end.
fn open() -> (tempfile::NamedTempFile, OpenedIndex) {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    let mut push = |i: u32, level: char, tag: &str, msg: &str| {
        writeln!(
            f,
            "11-20 10:{:02}:{:02}.{:03}  100  200 {level} {tag}: {msg}",
            i / 60_000,
            (i / 1000) % 60,
            i % 1000
        )
        .unwrap();
    };
    for i in 0..3_000u32 {
        let ms = i * 10;
        match i {
            1_000 => push(
                ms,
                'I',
                "Api",
                "request req=r7f3a91 accepted on conn=c55e02b",
            ),
            1_500 => push(ms, 'E', "Pool", "connection conn=c55e02b reset by peer"),
            2_900 => push(
                ms,
                'E',
                "Api",
                "request req=r7f3a91 failed: upstream closed",
            ),
            _ => push(
                ms,
                'I',
                ["Noise", "Ticker", "Pool", "Api"][i as usize % 4],
                &format!("tick build=b2026x{} n={}", 1, i % 9),
            ),
        }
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

#[test]
fn expansion_follows_identifiers_in_two_hops() {
    let (_f, opened) = open();
    let cancel = CancelToken::new();
    // Anchor: the final failure (row 2900).
    let one = related(&opened.snapshot, &opened.index, &[2_900], 1, &cancel).unwrap();
    let tokens: Vec<&str> = one.identifiers.iter().map(|i| i.token.as_str()).collect();
    assert_eq!(tokens, ["r7f3a91"]);
    assert_eq!(one.rows, [(1_000, 1)]);

    let two = related(&opened.snapshot, &opened.index, &[2_900], 2, &cancel).unwrap();
    let tokens: Vec<(&str, u8)> = two
        .identifiers
        .iter()
        .map(|i| (i.token.as_str(), i.hop))
        .collect();
    assert_eq!(tokens, [("r7f3a91", 1), ("c55e02b", 2)]);
    assert_eq!(two.rows, [(1_000, 1), (1_500, 2)]);
    let pool = two
        .components
        .iter()
        .find(|c| c.component.as_deref() == Some("Pool"))
        .unwrap();
    assert_eq!(pool.shared, 1);
    assert!(pool.lift > 1.0);
}

#[test]
fn tokens_everywhere_are_set_aside() {
    let (_f, opened) = open();
    // A noise line: its only identifier is the build tag present in every noise line.
    let r = related(
        &opened.snapshot,
        &opened.index,
        &[3],
        1,
        &CancelToken::new(),
    )
    .unwrap();
    assert!(r.rows.is_empty());
    assert_eq!(r.too_common[0].0, "b2026x1");
    assert!(r.warnings.iter().any(|w| w.contains("too common")));
    assert!(matches!(
        related(
            &opened.snapshot,
            &opened.index,
            &[3],
            3,
            &CancelToken::new()
        ),
        Err(Error::InvalidQuery(_))
    ));
}

#[test]
fn ranking_uses_shared_identifiers_with_the_anchors() {
    let (_f, opened) = open();
    let anchor = opened.index.event(2_900).id().to_string();
    let spec = RankSpec {
        anchors: vec![anchor],
        window_ms: 1_000,
        ..RankSpec::default()
    };
    let out = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    let api = out.groups.iter().find(|g| g.key == "Api").unwrap();
    // One of Api's 750 events against 1 of 3,000 in the source: lift 4, feature 0.6.
    assert!(
        (api.features["correlation"] - 0.6).abs() < 0.01,
        "{:?}",
        api.features
    );
    assert!(
        api.reasons.iter().any(|r| r.contains("r7f3a91")),
        "{:?}",
        api.reasons
    );
    let noise = out.groups.iter().find(|g| g.key == "Noise").unwrap();
    assert_eq!(noise.features["correlation"], 0.0);
    // Without anchors the feature is absent, not zero.
    let plain = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &RankSpec::default(),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(
        plain
            .groups
            .iter()
            .all(|g| !g.features.contains_key("correlation"))
    );
}

#[test]
fn an_anchor_without_timestamp_keeps_its_identifiers() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(
        b"running 3 tests\n\
          test api::tests::accepts ... ok\n\
          test pool::tests::resets ... FAILED\n\
          test cache::tests::evicts ... ok\n\
          \n\
          failures:\n\
          \n\
          ---- pool::tests::resets stdout ----\n\
          connection conn=c55e02b reset by peer\n\
          thread 'pool::tests::resets' (100) panicked at src/pool.rs:10:5:\n\
          request req=r7f3a91 failed on conn=c55e02b\n\
          \n\
          failures:\n\
          \x20   pool::tests::resets\n\
          \n\
          test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
    )
    .unwrap();
    f.flush().unwrap();
    let opened = open_index(
        f.path(),
        &FormatRegistry::with_builtin(),
        &OpenOptions::default(),
        &CancelToken::new(),
    )
    .unwrap();
    let bytes = std::fs::read(f.path()).unwrap();
    let row = (0..opened.index.len())
        .find(|&r| {
            let e = opened.index.event(r);
            bytes[e.byte_start() as usize..][..e.byte_len() as usize]
                .windows(7)
                .any(|w| w == b"r7f3a91")
        })
        .unwrap();
    let spec = RankSpec {
        anchors: vec![opened.index.event(row).id().to_string()],
        ..RankSpec::default()
    };
    let out = rank(
        &opened.snapshot,
        &opened.index,
        &ProfileSet::builtin(),
        &spec,
        &CancelToken::new(),
    )
    .unwrap();
    assert!(
        out.warnings
            .iter()
            .any(|w| w.contains("without a timestamp")),
        "{:?}",
        out.warnings
    );
    assert!(
        out.groups
            .iter()
            .all(|g| !g.features.contains_key("temporal"))
    );
}
