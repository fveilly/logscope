# ADR-0019: Correlation identifiers, bounded expansion and the correlation feature (M7)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 7.3 (correlation feature), 7.4 (investigation expansion), 14 (redaction), 16 (M7); ADR-0005, ADR-0011, ADR-0018

## Context

Section 7.4 asks to expand an investigation from a first selection through shared identifiers (session, request, trace, segment...), bounded in depth and candidates, without O(N^2) graphs. Section 7.3 gives the ranking a correlation feature (weight 0.10), corrected for base rate, absent until M7. Identifiers must never become a way around redaction.

## Decision

### Identifiers

- An identifier is a token of 6 to 128 characters among letters, digits, `_`, `-` and `.`, trimmed of leading and trailing punctuation, with at least one digit and either a letter or only digits. `seg_00015.m4s`, `3f9a0c12`, `r7f3a91`, `123456`, UUIDs qualify; decimals, versions and times (`1.2.3456`, `01.250`) and words without digits do not.
- Candidates are taken from the **redacted** text of the events they come from, with the redaction markers removed: a secret value (a password, a token, a DRM key id) is never an identifier, never listed and never searched for. Counting then matches these safe candidates in the raw messages.
- Base-rate correction: a candidate is used only if it appears in at least one event other than those it was taken from, and in at most `max(50, 1 %)` of the source's events; beyond, it identifies nothing and is reported as too common.

### Expansion (`inspect view=related`, `logscope related`)

- From 1 to 10 anchor events, at most 64 candidates per hop, the 10 rarest usable identifiers kept per hop; depth 1 (the anchors' identifiers) or 2 (also those of up to 500 hop-1 events). Each hop is one pass over the source.
- The result lists the identifiers (token, hop, events, main components), the related events in file order (anchors excluded, at most 2,000, compact rows over MCP, paginated), and per component the related events, its total and its lift (its share of related events over the source's share). It never changes the logs or a query.

### Ranking feature

`rank_components` with anchors takes the anchors' identifiers (redacted text, at most 64) and, during its single pass, records which identifiers each non-anchor event contains (a bit mask per event, counted per group). After the pass the base-rate rule keeps the usable identifiers; a group's feature is `(lift - 1) / (lift + 1)`, where lift is the share of its events carrying one over the share in the source, as for temporal proximity. The feature is absent without anchors or without a usable identifier, so rankings without anchors are unchanged. A reason names one shared identifier.

### Redaction fix

Bare `token=...` and `<word>_token: ...` pairs were not masked (only in query strings): the credential rule now covers them. Its value may not start with `[`, so that a marker of an earlier rule (`?token=[REDACTED:query]`) is not masked twice.

## Consequences

- On the corpus, correlation does not raise recall: `symptom-rank` finds the same 17 of 19 essential lines as `rank-evidence`, and `symptom-related` from a naive first hit finds 5 ([report](../benchmarks/2026-12-01-m7-windows-correlation.md)). From an event that names an identifier, expansion is precise (i01: the player's error leads to exactly the three failed downloads of its segment).
- Identifiers that the redaction rules mask (DRM key ids, for instance) are unavailable for correlation: privacy wins over recall.
- Remaining in M7: sequences, richer metric extraction and critical transitions.

## Rejected alternatives

- A persistent identifier index built at ingestion: every token of every event, for a feature used only with anchors; one bounded pass per hop is enough at the current sizes (M8 may revisit for large volumes).
- Identifiers only from known keys (`session_id=`, `request_id=`): segment names, URLs and free-text ids would be missed; the base-rate rule removes the noise of a broad token definition.
- Following every identifier transitively: unbounded growth through common tokens; two hops and ten identifiers per hop keep the cost and the output bounded.
