# M7 benchmark: activity anomalies (Windows, non-reference)

- Date: 2026-12-01
- Milestone: M7 (spec section 16); design: [ADR-0018](../adr/0018-activity-anomalies.md)
- Status: **non-reference** platform (ADR-0007). Counts do not depend on the platform; durations are orders of magnitude.
- Machine: AMD Ryzen 7 7800X3D, Windows 11, release build of `logscope` 0.0.1.
- Data: the six generated incidents (`corpus/checksums.sha256` of 2026-11-30, unchanged) with their annotations; the 16 loghub 2k samples (`corpus/fetch-loghub.ps1`, not committed); a 100 MiB logcat flood from `fixture-cmd flood --bytes 104857600`.
- Command: `logscope anomalies <file> --json --no-cache --max-tokens 4000`, default 60 buckets. Anomalies alone: no query, no profile, no anchor.

## Recall on the annotated incidents

An essential line counts when it is one of the evidence events of a returned anomaly.

| Incident | Essential lines as evidence | Distractors flagged | Anomalies returned |
|---|---:|---:|---:|
| i01-playback-freeze | 3 / 5 | 0 / 1 | 9 |
| i02-drm-renewal | 2 / 3 | 1 / 1 | 5 |
| i03-vendor-hdcp | 2 / 4 | 1 / 1 | 4 |
| i04-hbbtv-info-only | 1 / 3 | 2 / 2 | 6 |
| i05-inconclusive-truncated | 0 / 2 | 0 / 0 | 0 |
| i06-jsonl-pool-exhaustion | 1 / 2 | 2 / 2 | 4 |
| **Total** | **9 / 19** | **6 / 7** | 28 |

Before M7 no tool pointed at incident lines without a query: these anomalies are a query-free entry point, complementary to `search_events` (14/19 for 55 KB, M4) and `rank_components`. They flag distractors as readily as causes (an isolated audio underrun is a genuine anomaly): they are observations to check with `timeline` and `read_evidence`, which the output says. The truncated incident yields none: a capture that stops for every component is not a silence.

## Noise on real logs (loghub 2k samples)

| Sample | Bucket width | Anomalies (page) | Kinds |
|---|---:|---:|---|
| Android | 5 s | 41 | burst 14, silence 1, rate change 1, new pattern 25 |
| Apache | 1 h | 3 | burst 1, new pattern 2 |
| BGL | 7 d | 40 | burst 6, rate change 4, new pattern 30 |
| Hadoop | 10 s | 34 | burst 1, rate change 4, silence 1, new pattern 28 |
| HDFS | 1 h | 14 | burst 6, rate change 1, new pattern 7 |
| HealthApp | 5 min | 20 | burst 6, rate change 3, silence 2, new pattern 9 |
| HPC | - | 0 | no timed events on one clock |
| Linux | 1 d | 32 | burst 1, rate change 1, new pattern 30 |
| Mac | 3 h | 40 | burst 10, new pattern 30 |
| OpenSSH | 5 min | 34 | burst 3, rate change 1, new pattern 30 |
| OpenStack | 15 s | 39 | burst 9, new pattern 30 |
| Proxifier | 7 d | 31 | rate change 1, new pattern 30 |
| Spark | 1 s | 19 | burst 11, rate change 4, new pattern 4 |
| Thunderbird | 15 s | 33 | burst 1, rate change 2, new pattern 30 |
| Windows | 30 min | 22 | new pattern 22 |
| Zookeeper | 12 h | 17 | rate change 1, new pattern 16 |

These samples are 2,000 lines picked over hours to weeks, so new patterns are common (capped at 30, strongest first, with a warning). Requiring a component to be active in at least 30 % of its span before calling a burst cut bursts from 98 to 75 over the 16 samples without changing the incident recall. Results are ordered by score and paginated; the first page is the part meant to be read.

## Cost

| File | Events | `activity` | `anomalies` |
|---|---:|---:|---:|
| Incidents (2 to 3 MB) | 3k to 18k | - | 15 to 60 ms (270 ms with the index build) |
| 100 MiB logcat flood, cached index | 1,315,476 | 115 ms | 240 ms |

`anomalies` reads every timed message once (templates for new patterns); memory is one bucket row per examined component (at most 2,000 components times the bucket count).
