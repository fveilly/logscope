# Real logs: loghub 2k samples (Windows, non-reference)

- Date: 2026-11-30
- Data: loghub 2k samples of 16 systems (https://github.com/logpai/loghub; Zhu et al., "Loghub: A Large Collection of System Log Datasets for AI-driven Log Analytics", ISSRE 2023), fetched by `corpus/fetch-loghub.{sh,ps1}`, digests in `corpus/loghub.sha256`, not committed (license notice in the fetched `LICENSE`).
- Command: `logscope-corpus loghub-eval`. Raw results: [before](data/2026-11-30-loghub-eval-before.json), [after](data/2026-11-30-loghub-eval-after.json). Decision: [ADR-0013](../adr/0013-real-log-evaluation.md).
- Platform: Windows, non-reference; all figures are counts and do not depend on it.

## Measures

Per dataset, with the ground truth of the structured CSV:

- **time, sev, comp**: share of events with a time, a severity, a component;
- **sevOK, compOK**: agreement with the ground-truth level and component, where the CSV gives them;
- **pred/true**: LogScope template groups against ground-truth templates;
- **GA**: grouping accuracy, share of lines whose predicted group is exactly their true group (the log-parsing measure of Zhu et al.);
- **pure**: share of lines whose predicted group holds a single true template; below 1, some count hides a different message;
- **alerts**: labelled alert lines among the first 30 events, file order and relevance order (BGL; the Thunderbird sample has none).

## Before the fixes (M5 as built)

| Dataset | Format | Events | time | sev | comp | pred/true | GA | pure |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Android | logcat | 1,581 | 1.00 | 1.00 | 1.00 | 234/166 | 0.34 | **0.63** |
| Apache | text | 2,000 | 0 | 0 | 0 | 12/6 | 0.00 | 1.00 |
| BGL | text | 2,000 | 0 | 0 | 0 | 320/120 | 0.09 | 1.00 |
| Hadoop | text | 2,000 | 0 | 0 | 0 | 145/114 | 0.69 | 1.00 |
| HDFS | text | 2,000 | 0 | 0 | 0 | 22/14 | 0.81 | 1.00 |
| HealthApp | text | 2,000 | 0 | 0 | 0 | 75/75 | 1.00 | 1.00 |
| HPC | text | 2,000 | 0 | 0 | 0 | 71/46 | 0.61 | 1.00 |
| Linux | text | 2,000 | 0 | 0 | 0 | 199/118 | 0.10 | 1.00 |
| Mac | text | 2,000 | 0 | 0 | 0 | 564/341 | 0.23 | 1.00 |
| OpenSSH | text | 2,000 | 0 | 0 | 0 | 197/27 | 0.34 | 1.00 |
| OpenStack | text | 2,000 | 0 | 0 | 0 | 938/43 | 0.11 | **0.76** |
| Proxifier | text | 2,000 | 0 | 0 | 0 | 544/8 | 0.00 | 1.00 |
| Spark | text | 2,000 | 0 | 0 | 0 | 39/36 | 0.93 | 1.00 |
| Thunderbird | text | 2,000 | 0 | 0 | 0 | 263/149 | 0.20 | 1.00 |
| Windows | text | 2,000 | 0 | 0 | 0 | 70/50 | 0.71 | 1.00 |
| Zookeeper | text | 2,000 | 0 | 0 | 0 | 59/50 | 0.93 | 1.00 |

Findings: 15 formats without any field (no timeline, severity filter or component ranking possible); logcat merging distinct messages that share a header (Android purity 0.63); templates split by header words and letter-led ids (OpenStack). BGL alerts: 2 in the first 30 in file order, 1 in relevance order.

## After the fixes (ADR-0013)

| Dataset | time | sev | comp | sevOK | compOK | pred/true | GA | pure |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Android | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 201/166 | 0.83 | 1.00 |
| Apache | 1.00 | 1.00 | 0 | 1.00 | - | 6/6 | 1.00 | 1.00 |
| BGL | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 181/120 | 0.94 | 1.00 |
| Hadoop | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 133/114 | 0.94 | 1.00 |
| HDFS | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 20/14 | 0.81 | 1.00 |
| HealthApp | 1.00 | 0 | 1.00 | - | 1.00 | 75/75 | 1.00 | 1.00 |
| HPC | 0 | 0 | 0 | - | 0 | 65/46 | 0.79 | 0.95 |
| Linux | 1.00 | 0 | 1.00 | - | 1.00 | 170/118 | 0.13 | 1.00 |
| Mac | 1.00 | 0 | 0.98 | - | 0.93 | 399/341 | 0.78 | 0.99 |
| OpenSSH | 1.00 | 0 | 1.00 | - | 0.00 | 188/27 | 0.34 | 1.00 |
| OpenStack | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 176/43 | 0.21 | 1.00 |
| Proxifier | 1.00 | 0.03 | 0 | - | - | 496/8 | 0.00 | 1.00 |
| Spark | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 39/36 | 0.93 | 1.00 |
| Thunderbird | 1.00 | 0 | 1.00 | - | 1.00 | 213/149 | 0.66 | 1.00 |
| Windows | 1.00 | 1.00 | 1.00 | 1.00 | 1.00 | 70/50 | 0.71 | 1.00 |
| Zookeeper | 1.00 | 1.00 | 0.01 | 1.00 | 0.00 | 57/50 | 0.99 | 1.00 |

Mean grouping accuracy 0.44 before, 0.69 after. Lines in impure groups: at most 5 % (HPC, from masking tokens like `node-246`), against 37 % (Android) and 24 % (OpenStack) before.

Notes on the remaining gaps:

- **HPC**: no timestamp opens its lines (the Unix time is the fifth field); left as unrecognised rather than guessed.
- **compOK 0.00 on OpenSSH and Zookeeper**: loghub calls the host (`LabSZ`) the OpenSSH component, and the Zookeeper component is inside a bracketed thread name; LogScope's `sshd` and empty component are defensible, the agreement is a labelling difference.
- **Proxifier severity 0.03**: lines like `chrome.exe - error : Could not connect...` really carry an error marker.
- **Low GA on Linux, OpenSSH, Proxifier**: variables are words (user names, host names, program names). Merging them would raise GA but could hide a different user or program inside a count.
- **BGL alerts**: still 1 in the first 30 by relevance. Relevance puts FATAL first, but 204 of the 347 FATAL lines are labelled normal and alert templates repeat; this needs content knowledge (profiles, M7 anomalies).

## Synthetic corpus re-run

The [synthetic benchmark](2026-11-30-m5-windows-timeline.md) after these changes ([data](data/2026-11-30-loghub-synthetic-rerun.json)):

| Strategy | Bytes (M5) | Bytes (now) | Essential (M5) | Essential (now) |
|---|---:|---:|---:|---:|
| `same-queries` | 55,083 | 48,040 | 14/19 | 14/19 |
| `rank-evidence` | 66,356 | 66,103 | 17/19 | 17/19 |
| `symptom-timeline` | 72,773 | 72,557 | 8/19 | 9/19 |
| `rank-timeline` | 96,872 | 96,354 | 18/19 | 18/19 |

## Limits

- 2,000 lines per system: parsing and grouping are measured, not scale or diagnosis. The full loghub datasets (Android 183 MiB, BGL 709 MiB, HDFS 1.5 GiB with anomaly labels) are the next step for scale and labelled anomalies.
- Loghub has no incident causes: the investigation benchmark still rests on the synthetic incidents and the pending live runs.
