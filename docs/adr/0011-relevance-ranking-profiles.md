# ADR-0011 — Relevance ordering, component ranking, compact rows and profiles (M4)

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 7, 8.1, 10.2, 12, 15.3, 16 (M4); follows ADR-0010

## Context

ADR-0010 put three changes at the start of M4: compact search rows, terms matched on component names, and relevance ordering, with a measurable target (first pages of the naive queries: at least 14 of the 19 essential lines for at most 60 KB). The rest of M4 adds component ranking (section 7.3), TOML profiles (section 12) and the exploratory reserve.

## Decision

### Search

- `QuerySpec.target` gains `component` and `message_or_component`, the new default (`hdmi` finds the `hdmi_cec` tag). The haystack is `component \n message`, so an anchored regex still targets the message start only if written for it.
- `QuerySpec.sort`: `file` (default for the CLI and stored queries) or `relevance` (default of `search_events`). Every match is examined (exact counts); up to 2,000,000 matches are kept with their features, any beyond follow in file order with a warning.
- Relevance score, deterministic, ties in file order: severity 0.30, rarity of the message template among the matches 0.25, first occurrence of the template 0.15, term coverage (distinct matched texts, up to 3) 0.15, rarity of the component in the whole source 0.05, proximity to the `around` anchor 0.10. Missing features are left out of the weighted mean, not counted as zero. A template is the component plus the first 256 message bytes with digit runs (and the hex characters glued to them) replaced by `#`.
- Cursor keys are positions in the relevance order; the query hash covers the order, so a cursor cannot cross orders.

### Compact rows (MCP envelope `schema_version` 2)

- `search_events` returns `columns` once and positional rows `[offset, line, time, sev, component, pid, tid, message, extra?]`; the event id is `<snapshot>:<offset>` (`"<offset>.<segment>"` for a segment). `extra` holds attributes, a parse quality below `full`, and the truncation flag. Attributes shared with the same value by every row of a page are written once in `common`. An event already sent is `[offset, "=qN"]`.
- Measured on the corpus (every event, pages of 30): rows cost 1.17 times the raw bytes of the same events on logcat and 1.05 times on JSON Lines, against about 2.4 times for the M3.5 keyed items. `read_evidence` and the CLI JSON keep keyed items.

### Component ranking (`rank_components`, `logscope rank`)

- One pass over every event; groups are components (or processes). Features in [0, 1]: content 0.30 (weighted terms from the client, weight 1.5, and the profiles; coverage of distinct terms and volume capped at 3 occurrences per template, against the chatty-tag bias), component 0.15 (profile pattern 1.0, client term in the name 0.8), temporal 0.25 (lift of the group's events within the anchor windows over the base rate, only with anchors), activity anomaly 0.15 (burst: busiest 10-second bucket over the group's mean, only with 5 timed events or more), severity 0.05 (presence of errors and warnings, not their volume). Correlation (0.10) is absent until M7.
- Rank terms match from a word start and, when they end with a digit, as whole numbers (`AIT` does not match "wait", `502` not "5023").
- 20 % of the top-k (rounded, at least one) is reserved for exploratory candidates unknown to the selected profiles (to every profile when none is selected) with a clue: matching events, errors or warnings. Each states why it is there. Missing candidates are replaced by the next best groups. Profiles never exclude a component.
- Output: key, score, features, matched and total events, warnings/errors/fatal, matching profiles, up to 3 representative event ids of distinct templates, reasons.

### Profiles

- Strict TOML schema version 1 (`deny_unknown_fields`): id, name, description, component patterns (bounded regexes), related profiles (one level, at most 8), protected fields, weighted terms (weight in (0, 3]), metrics (pattern with a `value` group; extraction in M5).
- Eight built-in Android profiles compiled in: playback, DRM, Chromium/WebView, HbbTV, network, crash, system, HDMI/HDCP. Written from platform knowledge; a test checks that no profile names the corpus vendor tag of incident i03.
- User profiles from `LOGSCOPE_PROFILES_DIR`, otherwise `$XDG_CONFIG_HOME/logscope/profiles` (Unix) or `%APPDATA%\LogScope\profiles` (Windows), replace a built-in profile with the same id (flagged `overrides_builtin`); invalid files are skipped with a warning. Project profiles are not loaded: they need an explicit authorisation not designed yet.
- `open_investigation` lists, per source, the profiles whose patterns match some of its components.

## Consequences

- M4 benchmark (same corpus, scripted, [report](../benchmarks/2026-11-30-m4-windows-ranking.md)): relevance order finds 14/19 essential lines on the first pages of the naive queries for 55 KB (target met; 11/19 in file order, 10/19 in M3.5); ranking then reading the representative events finds 17/19 for 66 KB; component recall@10 is 13/13, including the vendor tag unknown to every profile.
- The MCP tool list grows from 5.5 KB to 7.6 KB per session.
- Weights are initial hypotheses calibrated on nothing but these six incidents; they must be re-assessed on a larger corpus with a separate validation set (section 15.1).

## Rejected alternatives

- Postings or a text index for ranking: a column scan plus one read of the messages is within the M3 performance envelope; M8 decides on a text index.
- Ranking without reading messages (severity and counts only): it promotes loud components (`bt_hci`, 500 errors unrelated to any incident).
- Rows as text lines: smaller still, but ambiguous to parse for messages containing separators; positional JSON keeps the envelope valid JSON.
- Loading profiles from the project directory automatically: untrusted configuration (spec section 12).
