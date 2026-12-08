//! M13.1 profiling (spec section 6.4): repeated global ranking and snapshot verification,
//! with 1 to N independent investigations at once.
//!
//! Two parts per file:
//!
//! - in-process phases: opening (fingerprint, index load and verification), one pass over
//!   the index columns, one pass reading every event's raw bytes, and each ranking query,
//!   so the cost of a ranking call can be split between scanning the source and the rest;
//! - end to end through `logscope mcp`: N servers started together, one investigation each
//!   on the same file (shared index cache, as for several sessions of one user), each
//!   running the same ranking queries several times. Latency per call (p50, p95), the
//!   opening time, and each server's peak private memory and CPU time.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use logscope_core::engine::query::{ComponentFilter, QuerySpec};
use logscope_core::engine::rank::{RankSpec, rank};
use logscope_core::engine::raw::RawReader;
use logscope_core::engine::{OpenOptions, open_index, search};
use logscope_core::formats::FormatRegistry;
use logscope_core::profiles::ProfileSet;
use logscope_core::store::persist::IndexCache;
use logscope_model::{CancelToken, Severity};
use serde::Serialize;
use serde_json::{Value, json};

use crate::baseline::{Environment, environment, tool_version};
use crate::bench_mcp::Client;

/// The ranking queries: terms, a phrase, a profile, the phrase with an anchor (its first match).
fn queries(anchor: Option<&str>) -> Vec<(&'static str, Value)> {
    let mut out = vec![
        ("terms", json!({"terms": ["timeout"]})),
        ("phrase", json!({"terms": ["Request completed"]})),
        ("profile", json!({"profiles": ["android.playback"]})),
    ];
    if let Some(a) = anchor {
        out.push((
            "anchor",
            json!({"terms": ["Request completed"], "anchors": [a]}),
        ));
    }
    out
}

fn rank_spec(args: &Value) -> RankSpec {
    let strings = |key: &str| -> Vec<String> {
        args[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    RankSpec {
        terms: strings("terms"),
        profiles: strings("profiles"),
        anchors: strings("anchors"),
        top_k: 10,
        ..RankSpec::default()
    }
}

#[derive(Debug, Serialize)]
pub struct Phases {
    pub events: usize,
    pub source_bytes: u64,
    pub index_cold: bool,
    /// Index build of the first open, when no cached index existed.
    pub cold_build_ms: Option<u64>,
    pub fingerprint_ms: u64,
    pub load_ms: Option<u64>,
    pub build_ms: Option<u64>,
    pub open_ms: u64,
    /// One pass over the component, severity and time columns of every event.
    pub columns_pass_ms: u64,
    /// One pass reading every event's raw bytes from the source.
    pub raw_pass_ms: u64,
    /// Median of the runs, per ranking query.
    pub rank_ms: Vec<(String, u64)>,
    /// Median of the runs, per search of `docs/benchmarks/scripts/tool-compare.ps1` (a page of
    /// 30 events, with the total count): the query time of a session whose source is open.
    pub search_ms: Vec<(String, u64)>,
}

#[derive(Debug, Serialize)]
pub struct Latency {
    pub query: String,
    pub calls: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct ServerUsage {
    pub open_ms: u64,
    pub peak_private_mib: Option<f64>,
    pub peak_working_set_mib: Option<f64>,
    pub cpu_s: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Concurrent {
    pub servers: usize,
    pub latency: Vec<Latency>,
    pub servers_usage: Vec<ServerUsage>,
}

#[derive(Debug, Serialize)]
pub struct FileResult {
    pub file: String,
    pub index_bytes: Option<u64>,
    pub phases: Phases,
    pub concurrent: Vec<Concurrent>,
}

#[derive(Debug, Serialize)]
pub struct ScaleReport {
    pub schema_version: u32,
    pub environment: Environment,
    pub repeats: usize,
    pub method: &'static str,
    pub files: Vec<FileResult>,
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// Nearest-rank percentile.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn phases(file: &Path, cache: &Path, repeats: usize) -> Result<(Phases, Option<String>)> {
    let registry = FormatRegistry::with_builtin();
    let cancel = CancelToken::new();
    let options = OpenOptions {
        cache: Some(IndexCache::new(cache)),
        ..OpenOptions::default()
    };
    let first = open_index(file, &registry, &options, &cancel)?;
    let index_cold = first.build_ms.is_some();
    let cold_build_ms = first.build_ms;
    drop(first);
    let started = Instant::now();
    let opened = open_index(file, &registry, &options, &cancel)?;
    let open_ms = ms(started);
    let index = &opened.index;

    let started = Instant::now();
    let mut checksum = 0u64;
    for row in 0..index.len() {
        checksum = checksum
            .wrapping_add(u64::from(index.columns.component[row]))
            .wrapping_add(u64::from(index.columns.severity[row]))
            .wrapping_add(u64::from(index.columns.time_domain[row]));
    }
    let columns_pass_ms = ms(started);

    let started = Instant::now();
    let mut reader = RawReader::new(&opened.snapshot)?;
    for row in 0..index.len() {
        let view = index.event(row);
        checksum =
            checksum.wrapping_add(reader.read(view.byte_start(), view.byte_len())?.len() as u64);
    }
    reader.finish()?;
    let raw_pass_ms = ms(started);
    std::hint::black_box(checksum);

    let anchor = search(
        &opened.snapshot,
        index,
        &QuerySpec {
            terms: vec!["Request completed".into()],
            limit: 1,
            ..QuerySpec::default()
        },
        &cancel,
    )?
    .rows
    .first()
    .map(|&row| index.event(row).id().to_string());
    let profiles = ProfileSet::builtin();
    let mut rank_ms = Vec::new();
    for (name, args) in queries(anchor.as_deref()) {
        let spec = rank_spec(&args);
        let runs = (0..repeats)
            .map(|_| {
                let started = Instant::now();
                rank(&opened.snapshot, index, &profiles, &spec, &cancel).map(|_| ms(started))
            })
            .collect::<logscope_model::Result<Vec<u64>>>()?;
        rank_ms.push((name.to_owned(), median(runs)));
    }
    let searches = [
        (
            "literal",
            QuerySpec {
                terms: vec!["Request completed".into()],
                ..QuerySpec::default()
            },
        ),
        (
            "component",
            QuerySpec {
                components: ComponentFilter {
                    include: vec!["bt_hci".into()],
                    exclude: Vec::new(),
                },
                severity_min: Some(Severity::Error),
                ..QuerySpec::default()
            },
        ),
        (
            "nomatch",
            QuerySpec {
                terms: vec!["freeze".into(), "stall".into(), "buffering".into()],
                ..QuerySpec::default()
            },
        ),
    ];
    let mut search_ms = Vec::new();
    for (name, spec) in searches {
        let spec = QuerySpec { limit: 30, ..spec };
        let runs = (0..repeats)
            .map(|_| {
                let started = Instant::now();
                search(&opened.snapshot, index, &spec, &cancel).map(|_| ms(started))
            })
            .collect::<logscope_model::Result<Vec<u64>>>()?;
        search_ms.push((name.to_owned(), median(runs)));
    }
    Ok((
        Phases {
            events: index.len(),
            source_bytes: opened.snapshot.len,
            index_cold,
            cold_build_ms,
            fingerprint_ms: opened.fingerprint_ms,
            load_ms: opened.load_ms,
            build_ms: opened.build_ms,
            open_ms,
            columns_pass_ms,
            raw_pass_ms,
            rank_ms,
            search_ms,
        },
        anchor,
    ))
}

/// Peak private bytes, peak working set and CPU time of a running process, from the OS.
fn usage(pid: u32) -> (Option<f64>, Option<f64>, Option<f64>) {
    if cfg!(windows) {
        let script = format!(
            "$p = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; \"$($p.PeakPageFileUsage) $($p.PeakWorkingSetSize) $($p.UserModeTime) $($p.KernelModeTime)\""
        );
        let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
        else {
            return (None, None, None);
        };
        let v: Vec<f64> = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .filter_map(|t| t.parse().ok())
            .collect();
        if v.len() < 4 {
            return (None, None, None);
        }
        // KiB, KiB, then 100 ns units.
        (
            Some(v[0] / 1024.0),
            Some(v[1] / 1024.0),
            Some((v[2] + v[3]) / 1e7),
        )
    } else {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let kib = |key: &str| {
            status
                .lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
                .map(|k| k / 1024.0)
        };
        (None, kib("VmHWM:"), None)
    }
}

fn concurrent(
    logscope: &str,
    project: &Path,
    home: &Path,
    file: &str,
    servers: usize,
    repeats: usize,
    anchor: Option<String>,
) -> Result<Concurrent> {
    let barrier = Arc::new(Barrier::new(servers));
    let handles: Vec<_> = (0..servers)
        .map(|_| {
            let (logscope, project, home, file) = (
                logscope.to_owned(),
                project.to_owned(),
                home.to_owned(),
                file.to_owned(),
            );
            let (barrier, anchor) = (Arc::clone(&barrier), anchor.clone());
            std::thread::spawn(move || -> Result<(Vec<(String, u64)>, ServerUsage)> {
                let mut client = Client::start(&logscope, &project, &home)?;
                barrier.wait();
                let started = Instant::now();
                let (failed, text) =
                    client.call("open_investigation", json!({"sources": [{"path": file}]}))?;
                let open_ms = ms(started);
                if failed {
                    bail!("open_investigation failed: {text}");
                }
                let inv: Value = serde_json::from_str(&text)?;
                let inv = inv["investigation_id"]
                    .as_str()
                    .context("investigation id")?
                    .to_owned();
                barrier.wait();
                let mut calls = Vec::new();
                for _ in 0..repeats {
                    for (name, mut args) in queries(anchor.as_deref()) {
                        args["investigation_id"] = json!(inv);
                        args["top_k"] = json!(10);
                        let started = Instant::now();
                        let (failed, text) = client.call("rank_components", args)?;
                        if failed {
                            bail!("rank_components failed: {text}");
                        }
                        calls.push((name.to_owned(), ms(started)));
                    }
                }
                let (peak_private_mib, peak_working_set_mib, cpu_s) = usage(client.pid());
                client.close();
                Ok((
                    calls,
                    ServerUsage {
                        open_ms,
                        peak_private_mib,
                        peak_working_set_mib,
                        cpu_s,
                    },
                ))
            })
        })
        .collect();
    let mut all_calls = Vec::new();
    let mut servers_usage = Vec::new();
    for h in handles {
        let (calls, usage) = h
            .join()
            .map_err(|_| anyhow::anyhow!("server thread panicked"))??;
        all_calls.extend(calls);
        servers_usage.push(usage);
    }
    let latency = queries(anchor.as_deref())
        .into_iter()
        .map(|(name, _)| {
            let mut v: Vec<u64> = all_calls
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, ms)| *ms)
                .collect();
            v.sort_unstable();
            Latency {
                query: name.to_owned(),
                calls: v.len(),
                p50_ms: percentile(&v, 50.0),
                p95_ms: percentile(&v, 95.0),
                max_ms: v[v.len() - 1],
            }
        })
        .collect();
    Ok(Concurrent {
        servers,
        latency,
        servers_usage,
    })
}

fn index_bytes(home: &Path) -> Option<u64> {
    let dir = home.join("index");
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .max()
}

pub fn scale_benchmark(
    logscope: &str,
    files: &[PathBuf],
    concurrency: &[usize],
    repeats: usize,
    machine: &str,
    home: &Path,
) -> Result<ScaleReport> {
    std::fs::create_dir_all(home)?;
    let mut results = Vec::new();
    for file in files {
        let file = std::fs::canonicalize(file).with_context(|| file.display().to_string())?;
        let project = file
            .parent()
            .context("file without a directory")?
            .to_owned();
        let name = file
            .file_name()
            .context("file name")?
            .to_string_lossy()
            .into_owned();
        // Separate homes, so the in-process cache and each file's MCP cache start alike.
        let file_home = home.join(&name);
        std::fs::create_dir_all(&file_home)?;
        let (phases, anchor) = phases(&file, &file_home.join("inprocess-index"), repeats)?;
        println!(
            "{name}: {} events, open {} ms (fingerprint {} ms), columns {} ms, raw read {} ms, rank {:?}",
            phases.events,
            phases.open_ms,
            phases.fingerprint_ms,
            phases.columns_pass_ms,
            phases.raw_pass_ms,
            phases.rank_ms
        );
        // One server first builds the MCP index cache; its time is not counted.
        concurrent(logscope, &project, &file_home, &name, 1, 1, anchor.clone())?;
        let mut runs = Vec::new();
        for &n in concurrency {
            let c = concurrent(
                logscope,
                &project,
                &file_home,
                &name,
                n,
                repeats,
                anchor.clone(),
            )?;
            for l in &c.latency {
                println!(
                    "{name}: {n} server(s), {:<8} p50 {:>6} ms  p95 {:>6} ms  ({} calls)",
                    l.query, l.p50_ms, l.p95_ms, l.calls
                );
            }
            runs.push(c);
        }
        results.push(FileResult {
            file: name,
            index_bytes: index_bytes(&file_home),
            phases,
            concurrent: runs,
        });
    }
    Ok(ScaleReport {
        schema_version: 1,
        environment: environment(machine, vec![tool_version("logscope", logscope)]),
        repeats,
        method: "in-process phases: second open of a cached index, median of `repeats` runs per ranking query; MCP: N `logscope mcp` servers started together on one file (shared index cache), each opening one investigation then running every query `repeats` times, latency per tools/call round trip; memory and CPU from the OS before each server exits",
        files: results,
    })
}
