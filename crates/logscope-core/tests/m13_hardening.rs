//! M13 hardening: an index build cancelled at any moment leaves no partial file and no wrong
//! index behind; builds of the same source racing on one cache all succeed with the same
//! events and leave one usable index; an unwritable cache falls back to memory.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use logscope_core::engine::{OpenOptions, open_index};
use logscope_core::formats::FormatRegistry;
use logscope_core::store::persist::{CacheLookup, IndexCache};
use logscope_model::{CancelToken, Error};

/// A logcat file of `lines` lines.
fn write_log(dir: &Path, lines: usize) -> PathBuf {
    let path = dir.join("big.log");
    let text: String = (0..lines)
        .map(|i| {
            format!(
                "11-20 10:{:02}:{:02}.{:03}  1000  {} {} Comp{}: event {i} value={}\n",
                i / 60_000 % 60,
                i / 1000 % 60,
                i % 1000,
                1000 + i % 7,
                ["I", "W", "E", "D"][i % 4],
                i % 13,
                i * 7
            )
        })
        .collect();
    std::fs::write(&path, text).unwrap();
    path
}

fn options(cache: &Path) -> OpenOptions {
    OpenOptions {
        format: Some("logcat".into()),
        cache: Some(IndexCache::new(cache)),
        ..OpenOptions::default()
    }
}

/// Names in the cache directory, sorted.
fn cache_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_cancelled_build_leaves_nothing_partial() {
    let root = tempfile::tempdir().unwrap();
    let log = write_log(root.path(), 100_000);
    let registry = FormatRegistry::with_builtin();
    let reference = open_index(
        &log,
        &registry,
        &OpenOptions {
            format: Some("logcat".into()),
            ..OpenOptions::default()
        },
        &CancelToken::new(),
    )
    .unwrap();
    let mut cancelled = 0;
    for delay_ms in [0u64, 1, 2, 5, 10, 20, 40, 80, 160] {
        let cache = root.path().join(format!("cache-{delay_ms}"));
        let cancel = CancelToken::new();
        let trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            trigger.cancel();
        });
        let result = open_index(&log, &registry, &options(&cache), &cancel);
        canceller.join().unwrap();
        let files = cache_files(&cache);
        match result {
            Err(Error::Cancelled) => {
                cancelled += 1;
                assert!(
                    files.iter().all(|f| !f.ends_with(".tmp")),
                    "{delay_ms} ms: {files:?}"
                );
            }
            Err(e) => panic!("{delay_ms} ms: {e}"),
            Ok(opened) => assert_eq!(opened.index, reference.index, "{delay_ms} ms"),
        }
        // Whatever is left is a whole index of this source.
        let again = open_index(&log, &registry, &options(&cache), &CancelToken::new()).unwrap();
        assert_eq!(again.index, reference.index, "{delay_ms} ms");
        assert_eq!(
            cache_files(&cache)
                .iter()
                .filter(|f| f.ends_with(".lsi"))
                .count(),
            1,
            "{delay_ms} ms"
        );
    }
    assert!(cancelled > 0, "no build was cancelled: use a larger file");
}

#[test]
fn concurrent_builds_of_one_source_agree() {
    let root = tempfile::tempdir().unwrap();
    let log = write_log(root.path(), 50_000);
    let cache = root.path().join("cache");
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let (log, cache, barrier) = (log.clone(), cache.clone(), barrier.clone());
            std::thread::spawn(move || {
                let registry = FormatRegistry::with_builtin();
                barrier.wait();
                let opened =
                    open_index(&log, &registry, &options(&cache), &CancelToken::new()).unwrap();
                let ids: Vec<_> = opened.index.events().map(|e| e.id()).collect();
                (ids, opened.cache.store_error.is_some())
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results[0].0.len(), 50_000);
    for (ids, _) in &results {
        assert_eq!(ids, &results[0].0);
    }
    let files = cache_files(&cache);
    assert_eq!(
        files.iter().filter(|f| f.ends_with(".lsi")).count(),
        1,
        "{files:?}"
    );
    // A build whose file could not replace a mapped one (Windows) keeps it under its
    // temporary name, to be swept later; spill files never stay.
    let kept_tmp = results.iter().filter(|(_, error)| *error).count();
    assert!(
        files.iter().filter(|f| f.ends_with(".tmp")).count() <= kept_tmp,
        "{files:?}"
    );
    assert!(files.iter().all(|f| !f.starts_with("spill.")), "{files:?}");
    let registry = FormatRegistry::with_builtin();
    let last = open_index(&log, &registry, &options(&cache), &CancelToken::new()).unwrap();
    assert_eq!(last.cache.lookup, Some(CacheLookup::Hit));
}

#[test]
fn an_unwritable_cache_falls_back_to_memory() {
    let root = tempfile::tempdir().unwrap();
    let log = write_log(root.path(), 1_000);
    // A file where the cache directory should be.
    let cache = root.path().join("cache");
    std::fs::write(&cache, b"not a directory").unwrap();
    let registry = FormatRegistry::with_builtin();
    let opened = open_index(&log, &registry, &options(&cache), &CancelToken::new()).unwrap();
    assert_eq!(opened.index.len(), 1_000);
    assert!(!opened.cache.stored);
    assert!(
        opened
            .cache
            .store_error
            .as_deref()
            .is_some_and(|e| e.contains("in memory")),
        "{:?}",
        opened.cache.store_error
    );
}
