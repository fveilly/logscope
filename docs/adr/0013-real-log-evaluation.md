# ADR-0013: Evaluation on real logs (loghub) and the fixes it led to

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 2.1, 5.2, 5.3, 8.3, 15.1, 15.2

## Context

Every measurement so far used a synthetic corpus written by the author of the engine. Real logs were needed. Loghub (https://github.com/logpai/loghub) publishes 2,000-line samples of 16 real systems, each with a structured CSV giving per line the fields a parser should find and the ground-truth message template; BGL and Thunderbird also label alert lines. Its license allows research use with attribution and requires the notice to travel with every copy, and is unclear about mirroring.

The first evaluation ([report](../benchmarks/2026-11-30-loghub-real-logs.md)) showed:

- 15 of 16 formats fell back to plain text with no time, severity or component: no timeline, no severity filter, no ranking by component.
- Logcat grouped every line under an identical header into one event; real Android logs have many distinct messages in the same millisecond, thread and tag (1,581 events for 2,000 lines, 37 % of lines in groups mixing two true templates).
- Templates kept headers (weekday and month names) and ids starting with a letter (`a692162415ae`), splitting repeats (OpenStack: 938 groups for 43 templates).

## Decision

1. **Data stays outside the repository.** `corpus/fetch-loghub.{sh,ps1}` downloads the 2k samples, the READMEs and the license notice into `corpus/external/loghub` (ignored by git) and checks them against `corpus/loghub.sha256`. `logscope-corpus loghub-eval` measures parsing, grouping and alert ranking; its results (metrics only) are versioned under `docs/benchmarks/data/`.
2. **Generic headers in the text backend** (`formats/header.rs`, option `header=auto`, default; `header=none` disables). A line opening with a known timestamp layout (ISO 8601 with or without zone, syslog, HDFS `yyMMdd HHmmss`, Spark `yy/MM/dd`, Apache, HealthApp, Proxifier, BGL/Thunderbird label plus Unix seconds), possibly after one leading token, gets its time, then the level, process id and component that follow (`sshd[24200]:`, `org.apache.Foo:`, `CBS`, the upper-case word before a BGL level). The message is the rest of the line; the quality is `partial`. A year or a zone is never invented: local dates without a year are partial times with rollover detection, a year when present goes to the `time.year` attribute. An unrecognised line keeps no field (`fallback`). Text backend version 2.
3. **Logcat grouping requires a continuation.** With `group=stack` (default), a line joins the previous event only when its header is identical and it is indented, a stack frame, or a Java exception headline. `group=header` keeps the former behaviour.
4. **Template masking by token.** Every alphanumeric token holding a digit becomes `#` (numbers, hexadecimal and alphanumeric ids); tokens without digits are kept, so different words never share a template.

## Consequences

- Loghub after the fixes: time on 15 of 16 formats (HPC has no recognised layout), severity and component in agreement with the ground truth wherever it gives them (except where loghub calls the host the component); mean grouping accuracy 0.44 to 0.69; lines in groups mixing true templates: 37 % on Android and 24 % on OpenStack before, at most 5 % (HPC) after.
- The synthetic benchmark is unchanged or better (same evidence counts, fewer bytes).
- Grouping accuracy stays low where variables are words (user and host names, program names: Linux 0.13, OpenSSH 0.34, Proxifier 0.00). Merging such words would raise the score but could hide a different user or program in a count; the conservative choice stays.
- Severity-led relevance does not find BGL alerts: 204 of the 347 FATAL lines are labelled normal, and alert templates repeat. Alert detection needs content knowledge (profiles, M7 anomalies), not more weight on severity.
- Loghub samples are not incidents: they measure parsing and grouping, not diagnosis. The annotated corpus still needs real incidents (section 15.1).

## Rejected alternatives

- Committing the loghub samples: the license notice must travel with every copy and mirroring is not clearly allowed; a pinned fetch is enough.
- Per-format backends for each loghub system: the header layouts share one structure; a generic reader covers 15 of 16 with one module. Dedicated backends stay possible (M10) where fields are richer.
- A learned parser (Drain and similar): higher grouping accuracy on these samples by merging tokens without digits, at the cost of the "different words never merge" guarantee.
