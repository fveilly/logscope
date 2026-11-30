# ADR-0012: Conservative compression, timelines, configuration and redaction (M5)

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 8, 9, 10.1, 10.2, 14, 15.3, 16 (M5); extends ADR-0004, ADR-0005, ADR-0011

## Context

M5 turns indexed events into compact, traceable data: grouped repetitions, timelines with metrics and transitions, budgets that the local configuration can harden, broader redaction, and a way to calibrate the token estimator. The constraint throughout: compression may never hide an occurrence, a value that matters (zero, peak, new error code) or the way back to the original line.

## Decision

### Timelines (`timeline` MCP tool, `logscope timeline`)

- A window around 1 to 10 anchor events of one clock domain, from the earliest anchor minus `before_ms` to the latest plus `after_ms`, filtered by the usual query fields. Anchors are always included and always stand alone. A window holding more than 1,000,000 events is a `RESOURCE_LIMIT` error asking to narrow it, never a silent cut (measured on 1 GiB: 0.6 s to refuse).
- Events are read once in file order, then ordered by time (ties by position).
- Modes: `raw` (every event), `compact` (default) and `summary`. Pagination by position, cursors bound to the timeline (`t1.<hash>.<position>`).

### Grouping (compact mode)

- Key: component, process, severity and message template. A template masks digit runs (with the hexadecimal characters glued to them, and a leading minus sign) in the first 256 bytes. Multi-line records (stack traces) group only when identical.
- An occurrence joins the open group of its key when its gap since the group's last occurrence is at most `max_gap_ms` (10 s by default); otherwise a new group starts, so a silence or a regime change stays visible.
- A group shows its first occurrence as a compact row plus `n` (the real number of occurrences), the last occurrence, `every_ms` (min, median, max interval; median over the first 4,096 intervals) and `similar` when messages differ. For each varying number: first, last, min and max with their events, and the first zero. Error groups also list every distinct value of their numbers (up to 8 per field, with the event where each first appears, then a count): a new error code stays visible, `0x1f` included.
- Invariant, tested: the counts of all entries add up to the events of the window; every entry keeps the ids of its first and last events.

### Summary mode

- Items, most important first, so that a tight budget cuts the least useful: severity counts; profile metrics (points, first, last, min and max with events, first zero, trend with its declared method); profile state transitions (first value and each change with its event, up to 20); the first occurrence of each error template (up to 10); the three largest gaps of at least 2 s; the 10 most frequent templates; the 15 busiest components. Cut items are reported in `omitted_for_budget`.
- Profiles gain `[[transitions]]` (name, pattern with a `value` group); metrics, already in the schema, are now extracted. Built-in additions: playback position, dropped frames and player state; DRM key status; HDCP state.

### Omission policy (all envelopes)

Every response says what it does not show: `returned` and `omitted_for_budget` (byte cap), `next_cursor`/`complete` (pagination), `stats.already_seen` (short `[offset, "=qN"]` rows), `matched`/`candidates` (search), `entries_total` and `window.events` (timelines), group counts `n`, `redactions`. Single timeline events already sent become short rows; groups and anchors are always shown in full (they carry new information). Lists without cursor keys (summary sections) are cut, never paged, and the cut is counted.

### Configuration (`config.toml`)

- `LOGSCOPE_CONFIG`, otherwise `$XDG_CONFIG_HOME/logscope/config.toml` or `%APPDATA%\LogScope\config.toml`. A missing file means the defaults; an invalid one is an error (exit code 1, server refuses to start): a hard cap or a redaction rule that silently does not apply would be worse.
- `[budget]`: `investigation_soft_tokens` (default 40,000), `investigation_hard_tokens` (none by default; `BUDGET_EXHAUSTED` beyond, a client cannot set or raise it), `call_target_tokens` (default 2,000, 500 to 4,000).
- `[redaction]`: `stable_substitutions` (default true) and extra `[[redaction.rules]]` (name, bounded pattern, kept group).

### Redaction

- New built-in rules: DRM key ids and PSSH boxes, device identifiers (IMEI/MEID, serial numbers, Android id), e-mail addresses, MAC addresses.
- Stable markers: `[REDACTED:kind#tag]`, the tag being the first 3 bytes of a BLAKE3 keyed hash of the rule and the value, with a 32-byte salt created once in the private state directory (`redaction.salt`, mode 0600 on Unix). The same value gives the same marker within an installation, so evidence can be correlated without disclosing it; markers cannot be compared across installations or reversed without the salt.
- Project rules: `.logscope/redaction.toml` at the project root (the server's project, the CLI's working directory) adds rules. They can only add masking, so they are loaded without further authorisation, unlike project profiles.

### Token estimator

`conservative-v1` (bytes / 3, rounded up) stays. `logscope-corpus token-samples` renders 34 representative outputs (JSON and text search pages, rankings, compact and summary timelines, raw log excerpts) with `tokens` left empty; the operator counts them with a real tokenizer, and `calibrate-tokens` reports underestimates, estimate/real ratios per output kind and the largest safe bytes-per-token. No network call is made by LogScope. The estimator changes (with a new name) only on calibrated data.

## Consequences

- M5 benchmark ([report](../benchmarks/2026-11-30-m5-windows-timeline.md)): ranking, then compact and summary timelines around the top component's first reference, finds 18/19 essential lines at about 5,700 estimated tokens per incident; compact pages represent 41 to 218 events per KB against about 10 raw logcat lines per KB.
- The MCP tool list grows to 10.2 KB per session (5 tools).
- Estimator calibration is pending real token counts.

## Rejected alternatives

- Drain-like learned templates: deterministic masking is enough for these logs and never merges two different words; revisit with a larger corpus.
- Grouping errors only when identical (first M5 draft): noisy errors whose counters change (`retransmit count 78`, `0`, `49`...) filled every page; template groups listing the distinct values keep each code visible at a fraction of the size.
- Silently truncating large windows: hides events; an explicit limit error is cheaper for the client.
- Unsalted hashes for stable markers: low-entropy secrets (PINs, short passwords) could be recovered by brute force.
- Loading project profiles like project redaction rules: profiles change scores and patterns (untrusted influence), redaction rules can only remove information from outputs.
