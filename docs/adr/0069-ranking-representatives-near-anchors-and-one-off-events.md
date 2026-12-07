# ADR-0069: Ranked components show events near the anchors and their one-off events (M13.1)

- Status: Accepted
- Date: 2026-12-07
- Spec: v0.4 sections 7.3, 16 (M13.1); ADR-0011, ADR-0060, ADR-0063

## Context

`rank` and MCP `rank_components` return up to three representative events per group (`refs`), which `rank-evidence` and `symptom-rank` read and `rank-timeline` uses as anchor. A representative had to match a term or be at least a warning. It was scored by term weight and severity, one per template, keeping the template's best-scored event. A group with no such event showed its first event. The miss classification (ADR-0063) counted the ranking misses on development incidents:

- **i03:15458** (`symptom-rank`): `video mute=1 reason=HDCP_FAIL` is an INFO event 50 ms after the anchor, in the right component. It matches no term (`fail` has no word boundary in `HDCP_FAIL`), so it was never a candidate. Earlier warnings filled the slots.
- **i07:999 and i07:1000** (`rank-evidence`, `symptom-rank`): the OOM killer's two kernel lines have no severity and match no term. The kernel group had no candidate and showed its first line, a firewall entry from 03:00.
- **i16:3** (`rank-evidence`, `symptom-rank`): the fraud model is loaded once, at 15:08. fraud.Scorer had one candidate (the decision events), and two slots stayed empty.

## Decision

- **Events near an anchor are candidates.** With anchors, an event within an anchor's window (`window_ms`) is a candidate whatever its severity or terms. Its score is half the previous score (terms and severity) and half its proximity to the nearest anchor (1 at the anchor, 0 at the window's edge). Without anchors the score is unchanged.
- **A template shows its first event.** When several events of one template are candidates, the slot keeps the first one, with the best score of them all. The start of a repeated pattern (the first authentication failure) is what explains it. Before, the best-scored event won, and with proximity that would be the repetition nearest to the anchor.
- **Free slots take one-off events.** When fewer than three templates are candidates, the free slots take the group's events whose template occurs once in the group, in file order: a model load, a configuration line, the OOM kill. The group's first event remains the reference only when there is neither.

## Consequences

- Frozen benchmark, no line lost:
  - development: `rank-evidence` 37 to 40 of 46, `symptom-rank` 38 to 42, `rank-timeline` 39 to 40;
  - holdout: `rank-evidence` 15 to 16 of 20, the others unchanged;
  - found now: i03:15458, i07:999 and i07:1000, i16:3, i12:18 (the x264 profile line, in `rank-timeline`'s ranking response) and h05:1607 (PostgreSQL cannot write its WAL, holdout).
- h05 stays in the holdout. The change was designed on i03, i07 and i16; h05's own cause, the missing PostgreSQL severity, is untouched.
- **Accepted regression (ADR-0063):** h07, h08 and i09 have one group, `(none)`, because their container payloads are not parsed (payload enrichment, section 5.5). Its one-off events fill the free slots, so `rank-evidence` and `symptom-rank` read one or two more events: 15 to 58 % more bytes (i09 `rank-evidence`: 3,168 to 5,017), for the same recall. The maintainer accepted it, and the baseline records it.
- On the other incidents, the three ranking strategies return 6 % fewer to 4 % more bytes. The template counts per group are bounded like the existing ones (4,096 templates per group).

## Rejected alternatives

- **Filling free slots with the rarest templates:** templates seen a few times also qualify. On i13 (FFmpeg) this added 1,070 bytes per strategy for no line found.
- **A fourth reference for the event nearest to an anchor:** more bytes in every ranked group. `rank-evidence` also reads at most 15 references, so later groups would lose theirs.
- **Keeping the best-scored event of a template:** with proximity, i03's representative warning moved from the first authentication failure (line 15256, essential) to a later retry.
