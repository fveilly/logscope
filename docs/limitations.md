# Known limitations

LogScope 0.1.0 is an alpha. It is not production-ready, it does not meet its own 1.0 quality gates (spec section 15.3), and it does not save tokens in every case. This page gathers what is known not to work well, what has not been checked, and how far the published figures go. Each point links to the report or decision record that measured it. Security and privacy limits are in [SECURITY.md](../SECURITY.md).

## Quality

- **The evaluation corpus is synthetic.** Its 30 incidents were written by the author of the profiles, weights and naive queries. None comes from a real capture, so the condition of spec section 15.1 (at least 30 % real captures) is not met and every quality figure on it is indicative ([benchmarks.md](benchmarks.md#known-limits-of-the-corpus)).
- **On that corpus,** the best scripted strategies (`rank-timeline`, `symptom-rank`) find 43 of 48 essential lines on the 22 development incidents and 17 of 18 on the 8 holdout incidents. Other strategies find from 29 % to 89 %. The holdout was not used for tuning, but it was written by the same author.
- **On real build logs the results are much lower.** On 652 failed CI builds from LogChunks, labelled by other people, the strategies reach at least one line of the labelled cause in up to 393 of 468 development incidents, and find at most 18 % of the labelled lines within their budget ([report](benchmarks/2026-12-07-m13.1-logchunks.md)).
- **Logs without timestamps** get no time window, no activity anomaly and no time proximity in ranking. Timelines on them follow record order only ([ADR-0071](adr/0071-record-order-timelines.md)).
- **Logs in an unknown format** are read as generic text. A line gets a severity only when it opens with a level word such as `ERROR:` or `[WARNING]` ([ADR-0072](adr/0072-leading-level-words-in-generic-text.md)). Without timestamps or severities, component ranking rarely brings a single failing line to the top.
- **Comparison** of a good and a failing run is tested on synthetic pairs only: healthy runs built from each incident, with the same noise or another run's. No real healthy/failing pair has been evaluated. Even with synthetic noise, counters that reach zero and messages that only one run produced remain false differences ([report](benchmarks/2026-12-08-m13.1-divergence.md)).
- **Redaction** is pattern-based and works within one event ([SECURITY.md](../SECURITY.md#redaction)).

## Platforms and clients

- **Linux x86_64 and Windows x86_64** are built and tested in CI. Linux aarch64 is built and its release archive passes a smoke test, but the test suite does not run on it. macOS is not supported ([compatibility.md](compatibility.md)).
- **Claude Code:** two versions have been validated, one run per step: 2.1.335 on Windows and 2.1.339 on Linux, the latter under WSL 2 only. No bare-metal Linux host and no Linux aarch64 session have been run.
- **Hooks** (`observe`, `wrap`) are opt-in and validated live on Windows and on Linux under WSL 2. `wrap` cannot read managed settings: do not enable it under them.
- **Live sources:** SSH has been tested against a simulated `ssh` only, and Android against a simulated `adb`.
- **Release:** the release workflow has built the three archives on `main`, and no version is tagged yet. The workflow smoke-tests every archive on a fresh runner of its architecture, and all three pass. The Windows archive also passes in an isolated environment on one machine. No archive has been tested on a Windows machine without the Visual C++ runtime, since fresh runners have developer tools installed ([ADR-0074](adr/0074-static-c-runtime-and-release-smoke-test.md)).

## Benchmarks

- **One machine:** every figure comes from one Windows desktop (Ryzen 7 7800X3D). The Linux reference machine is not designated yet, so no figure validates a performance target ([benchmarks.md](benchmarks.md#reference-machine)).
- **Scripted, not agentic:** recall figures come from fixed query strategies through the MCP server, not from an assistant choosing its calls.
- **Live runs are few:** two incidents with Claude Code, one run each, and no `grep` condition. Both were diagnosed correctly with and without LogScope; without it the cost was similar or lower ([live report](benchmarks/2026-12-07-m13-windows-live.md)). The protocol asks for three runs per incident and condition.
- **No universal token saving:** LogScope returns less than a raw log or a broad `grep` would. An assistant that writes narrow filters of its own can do as well on small or simple logs.
- **Estimated tokens:** budgets and most reports count estimated tokens from bytes. The estimator is not calibrated against a real tokenizer; only the live runs report the client's own token counts.
- **The grep baseline** runs naive queries derived from the question's wording. Its 30,000-character window approximates Claude Code's Bash output limit; it is not a measurement of the client.
- **LogChunks keywords** are the labeller's own search terms, which favour the search-first strategies over an agent's usual first query.
- **Text search speed:** ripgrep searches text faster than LogScope, even with LogScope's index built and the source open: 3.7 s against 6.8 s for a literal on 10 GiB. LogScope's index speeds up component, severity and time filters, not text terms ([report](benchmarks/2026-12-08-m13.3-tools.md)).
- **Concurrent investigations:** with 2 to 8 MCP servers ranking at once, each call at 1 GiB takes 1.5 to 1.6 times as long as alone. The cause has not been established ([report](benchmarks/2026-12-08-m13.1-ranking-scale.md)).
