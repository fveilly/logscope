# ADR-0020: Broken sequences, richer metrics and critical transitions (M7)

- Status: Accepted
- Date: 2026-12-01
- Spec: sections 8.3, 8.4, 16 (M7); ADR-0012, ADR-0018

## Context

The last M7 item asks for sequences, richer metric extraction and critical transitions. Section 8.3: sampling must not hide a zero, a spike, a sign change or a critical threshold; the unit and monotonicity of an unknown metric are never assumed. Section 8.4: transitions come from profiles or structured fields; two different messages are never treated as states automatically.

## Decision

### Broken sequences (`inspect view=anomalies`, `logscope anomalies`)

- Per examined component, each event's message template (the masking of ADR-0012, with the severity) is kept in file order during the anomalies pass.
- For each template A, the span after each occurrence runs up to the next occurrence of A, at most 5 events. An occurrence is judged only when its span is complete; near the end of the capture it is not, so a truncated capture is not a broken sequence.
- A rule A -> B holds when B appears in the span of at least 95 % of at least 20 judged occurrences of A. Occurrences of A without B are reported as one `broken_sequence` anomaly per rule: count of breaks, judged occurrences, evidence = the first broken occurrence and the event that followed it instead, strength = share x min(1, occurrences / 50). At most 30 rules, strongest first.
- No timing is assumed: spans are counted in events of the same component, so the rule holds whatever the rate.

### Metrics (timeline summary)

Each profile metric series also reports:

- `first_sign_change`: the first point whose sign differs from the first non-zero value (zeros are neutral);
- `breaks`: up to 3 steps of at least half the series' range, the largest kept, listed in file order, each with the event and the values before and after (a spike, a drop to zero, a reset);
- `first_critical` and `critical_points` when the profile declares `critical_below` and/or `critical_above` for the metric. Built-in profiles declare no threshold: none was measured, and a value is not critical by default.

### Critical transitions

Profiles' `[[transitions]]` gain an optional `critical` list of states. The summary reports the entries into those states (event and state, the first 20, and the total) besides every change. The built-in `android.playback` profile marks `BUFFERING` and `IDLE`. States still come only from profile patterns.

## Consequences

- On the six annotated incidents, the anomalies still point at 9 of 19 essential lines; one broken sequence is found (a repeated `AudioTrack` restart message in the truncated incident). Over the 16 loghub samples, 8 broken sequences in total (0 to 3 per sample). A first version (10 occurrences, 90 %) gave 18 over the same 22 logs, some learned from 9 of 10 cases; the stricter rule keeps only stable sequences.
- In the timeline tests, the summary of a playback log names entering `BUFFERING` as a critical transition and the buffer's peak after its zero as a break; a user profile's threshold gives the first critical point and the sign change.
- M7 is complete except for the live recall measurements with Claude Code, which belong to the agentic benchmark.

## Rejected alternatives

- Fixed windows of the next N events without the repetition bound: in request/response logs, the next request's response satisfies the rule and hides the broken one.
- Time windows for sequences: they need a rate assumption per component; event counts do not.
- Inferring states from any categorical-looking field: section 8.4 forbids treating different messages as states without a declared rule.
- Default thresholds for built-in metrics: a buffer level or a frame drop count that is critical depends on the player and the content; a wrong default would raise false alarms.
