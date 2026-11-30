# M4 benchmark — relevance ordering, component ranking, compact rows (Windows, non-reference)

- Date: 2026-11-30
- Milestone: M4 (spec section 16); decision context: [ADR-0010](../adr/0010-m35-decision.md), design: [ADR-0011](../adr/0011-relevance-ranking-profiles.md)
- Status: **non-reference** platform (ADR-0007). Byte and token counts do not depend on the platform.
- Machine and toolchain: as in the [M3.5 report](2026-11-30-m35-windows-mcp.md); `logscope mcp` 0.0.1 with envelope `schema_version` 2.
- Corpus: digests `corpus/checksums.sha256` of 2026-11-30 (unchanged).
- Raw data: [m4-mcp](data/2026-11-30-m4-windows-ranking.json). Command: `logscope-corpus bench-mcp --logscope target/release/logscope --machine "<description>"`.

## Strategies

Scripted, as in M3.5 (same scoring: an essential line counts when a response shows it in a row, an evidence excerpt or context line, or as a ranking reference). New or changed:

| Strategy | Calls per incident |
|---|---|
| `same-queries-file` | naive queries, first page, **file order** (the M3.5 behaviour, now with compact rows and component matching) |
| `same-queries` | the same in **relevance order** (the server's default) |
| `rank-evidence` | `rank_components` (`top_k` 10) with the words of the naive queries (3 characters or more) and the profiles `open_investigation` suggests, then `read_evidence` (2 context lines) on the representative events of the top 5 components (at most 15) |

The suggested profiles are mechanical: every profile with a pattern matching a component of the source (6 or 7 of the 8 for the Android incidents, `android.network` for the JSONL one). An assistant would choose fewer.

## Results

Totals over the six incidents (19 essential evidence lines):

| Strategy | Calls | Bytes returned | Estimated tokens | Essential found |
|---|---:|---:|---:|---:|
| `same-queries-file` | 22 | 54,592 | 19,951 | 11 / 19 |
| **`same-queries`** (relevance) | 22 | **55,070** | 20,112 | **14 / 19** |
| `same-queries-warn` | 22 | 40,178 | 15,147 | 8 / 19 |
| `same-queries-exhaustive` | 143 | 670,391 | 234,622 | 15 / 19 |
| `symptom-window` | 33 | 110,036 | 39,309 | 7 / 19 |
| **`rank-evidence`** | 18 | **66,356** | 23,555 | **17 / 19** |
| M3.5, same queries, file order, keyed items | 22 | 50,468 | 18,579 | 10 / 19 |
| grep, outputs cut at 30,000 characters | 16 | 187,998 | ≈ 47,000 (bytes / 4) | 12 / 19 |
| grep, full outputs | 16 | 1,356,140 | ≈ 339,000 (bytes / 4) | 15 / 19 |

Component ranking (`rank-evidence`), relevant components of the annotations within the top 10, and their rank:

| Incident | Recall@10 | Ranked list (`*` exploratory) |
|---|---:|---|
| i01 playback freeze | 2/2 | **Cronet**, **ExoPlayerImplInternal**, MediaCodec, AudioTrack, CCodec, chromium, ORB, ActivityManager, TvServer\*, BluetoothAdapter\* |
| i02 DRM renewal | 3/3 | **WVCdm**, ExoPlayerImplInternal, **MediaDrmBridge**, **MediaCodec**, AudioTrack, CCodec, chromium, ORB, bt_hci\*, BluetoothAdapter\* |
| i03 vendor HDCP | 2/2 | **HWComposer**, AudioTrack, SurfaceFlinger, ActivityManager, **vhal_dpx**, CCodec, chromium, ExoPlayerImplInternal, WifiStateMachine\*, BluetoothAdapter\* |
| i04 HbbTV, INFO-only cause | 3/3 | **ChannelScanService**, chromium, **ORB**, **TvInputChannelSync**, AudioTrack, CCodec, InputDispatcher, ActivityManager, WifiStateMachine\*, BluetoothAdapter\* |
| i05 inconclusive | 1/1 | AudioTrack, **CCodec**, ExoPlayerImplInternal, ORB, chromium, InputDispatcher, hdmi_cec, ActivityManager, bt_hci\*, BluetoothAdapter\* |
| i06 JSONL pool | 2/2 | http, payment-client, scheduler, **db.pool**, cache, **config** (6 components in total) |

Compact rows, measured over every event of each log (pages of 30, shared attributes hoisted): 1.17 times the raw bytes of the same events on the five logcat logs, 1.05 times on the JSONL log (`cargo test -p logscope-core --test m4_rank -- --ignored --nocapture`).

## Against the targets

| Target | Result |
|---|---|
| ADR-0010: first pages of the naive queries ≥ 14/19 for ≤ 60 KB | **Met**: 14/19 for 55 KB |
| ADR-0010: compact rows ≤ 1.3 × the raw line | **Met**: 1.17 (logcat), 1.05 (JSONL) |
| 15.3 Ranking: recall@10 ≥ 90 % | 100 % (13/13), indicative: six incidents |
| 15.3 Unknown tags: recall@10 ≥ 80 % | 1/1 (`vhal_dpx`, 5th, found by its messages alone); no dedicated sub-corpus yet |
| 15.3 Essential evidence ≥ 90 % under 12,000 estimated tokens | 17/19 = 89 % with at most 4,200 estimated tokens per incident: just under, at a third of the budget |
| 15.3 Output cap | No response beyond its cap |
| M4 acceptance: vendor tag absent from the profiles | Found (i03) |
| M4 acceptance: INFO-only cause | Found by `rank-evidence` (i04, line 4980), missed by every query-only strategy |

## Reading

1. Relevance order is the main gain for the same calls and bytes: +3 essential lines over file order (i01 switch to BUFFERING, i03 secure layers blanked, i06 first pool acquire timeout), all far down long match lists. Component matching alone already brought i02 to 3/3 in file order (10/19 in M3.5, 11/19 now).
2. Ranking reaches what no query names: the INFO-level channel-list skip (i04) and the configuration reload (i06) are reached through their components' representative events. Two lines stay out: the "video muted HDCP_FAIL" line of i03 (a third representative of a component whose top 3 are other templates) and the first dated line of i05 (a property of the capture, not an event to rank; it calls for a capture-coverage view).
3. Exploratory slots are filled with loud components with warnings (`BluetoothAdapter`, `bt_hci`) when no unknown component has matching terms: correct by the rule, of little value; their reasons say so.
4. Severity filters still hurt (`same-queries-warn` 8/19): the Skill now asks to search without a severity filter first.

## Limits

- Six synthetic incidents, written by the author of the profiles, weights and naive queries; weights calibrated on the same incidents (no separate validation set, section 15.1).
- Mechanical strategies; profile choice is mechanical. The live Claude Code runs ([protocol](agentic-protocol.md)) remain to be done.
- Ranking time was not measured separately; it is one read of every event (the M3 search scan).
