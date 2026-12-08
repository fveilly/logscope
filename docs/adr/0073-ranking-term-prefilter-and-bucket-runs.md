# ADR-0073: Term prefilter and bucket runs in global ranking (M13.1)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 6.4, 7.2, 7.3, 15.3, 16 (M13.1); ADR-0007, ADR-0063

## Context

Section 6.4 asks to profile repeated global ranking, snapshot checks and parallel investigations, and to optimise only confirmed bottlenecks. `rank_components` makes one pass over every event of the source. Before this change, it took 1.9 s for one term and 2.9 s for the playback profile on 1 GiB of generated logcat. With 2 to 8 concurrent servers, it took 2.9 s and 4.8 s.

Removing one per-event step at a time showed where the time went ([report](../benchmarks/2026-12-08-m13.1-ranking-scale.md)):

- term matching took 1.3 s of 2.0 s for one term, and 2.1 s of 2.9 s for the profile;
- the time-bucket counts took about 0.3 s;
- the per-template occurrence map and the raw reads took about 0.15 to 0.2 s each;
- snapshot checks are not a cost: a call checks only the quick key, and the full digest is computed when the investigation opens.

Every message went through the term `RegexSet`. A set reports every pattern that matches, so it scans the whole message and cannot skip ahead to a literal.

## Decision

- **Term prefilter.** Ranking builds one regex from the term patterns, `(?:p1)|(?:p2)|...`, with the same flags and size limits as the set. The set runs only on the messages this regex matches. The union matches exactly when at least one pattern of the set matches, so the matched terms and weights are unchanged. A single regex can stop at the first match and use literal search, which rejects most messages quickly.
- **Bucket runs.** A group counts consecutive events of the same 10-second bucket in a run. It adds the run to its bucket map when the bucket changes, and before scoring. The cap on buckets per group is checked once per run. No other bucket of the group is counted during a run, so the check gives the same answer as one check per event, and the counts are unchanged.
- **Nothing else changes.** The other per-event steps each cost less than a fifth of the pass. No cached component summaries, time-bucket aggregates, template statistics or postings are added: section 6.4 asks for them only if profiling justifies them, and a ranking pass meets the 1 GiB target without them.
- **Harness:** `logscope-corpus bench-scale` measures the in-process phases and N concurrent MCP servers per file, with p50/p95, peak private memory, peak working set, CPU time and index size.

## Consequences

- **Identical results:**
  - the frozen corpus scores are identical (330 scores);
  - LogChunks: all 7,172 incident and strategy runs are identical, every call and its bytes included;
  - unit tests check the bucket runs against one check per event at the cap, and the prefilter against the set.
- **1 GiB, one server** (MCP p50): one term 1.92 to 0.94 s, profile 2.88 to 1.87 s.
- **1 GiB, 8 servers:** one term 2.94 to 1.51 s, profile 4.85 to 2.71 s. The worst p95 is 2.8 s, within the section 15.3 target for a global pass over 1 GiB (p95 <= 10 s warm).
- **Larger files**, one server: about 5 s for one term and 9.6 s for the profile at 5 GiB, and 10 s and 19 s at 10 GiB.
- **Profile terms:** up to 35 case-insensitive terms leave no literal to skip to, so the profile query still scans every message: about 0.9 s per GiB more than one term.
- **Parallel investigations:** from 2 to 8 servers, each ranking call at 1 GiB and above takes 1.5 to 1.6x as long as alone, and the CPU time per call grows by the same factor. This is not a shared file or the MCP layer. The cause was not established, so nothing was changed for it.
- **Memory:** peak private memory per server stays at 23 MiB at 1 GiB and 32 MiB at 10 GiB.
- These are Windows measurements, not reference results (ADR-0007).

## Rejected alternatives

- **Scanning the source buffer once and mapping matches to events:** word boundaries at the start of a message depend on the byte before it, which is part of the header. Results could change.
- **ASCII-only or case-sensitive term matching:** faster, but it would change what a term matches (Unicode case folding, word boundaries).
- **A faster hasher for the group and template maps:** these maps cost less than a fifth of the pass, which does not justify a custom hasher.
- **Cached ranking aggregates:** they would need cache keys over snapshot, parser version, profiles and query semantics (section 6.4). The measured pass does not need them.
