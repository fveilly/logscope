# ADR-0039: Corpus incidents in syslog, journald, Docker and CRI formats (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 15.1, 16 (M10); ADR-0027, ADR-0029, ADR-0038

## Context

M10 asks for an incident per backend. The corpus tool (`tools/logscope-corpus`) rendered only logcat threadtime and the JSONL of one HTTP service, each with its own record type and noise generator. A record type and a generator per format would duplicate most of that code for every M10 backend.

## Decision

### Line records and noise for any format

- **`Body::Line { component, text }`:** a line written by the incident in its format, with time placeholders that the renderer fills from the incident clock:
  - `{syslog}` (`Nov 20 03:14:05`);
  - `{nginx}` (`2026/11/20 03:14:05`, also Go's standard logger);
  - `{iso}` (milliseconds, `Z`);
  - `{rfc3339_ns}` (nanoseconds, `Z`; Docker and CRI);
  - `{epoch_us}` (journald `__REALTIME_TIMESTAMP`).
  
  `component` is what the backend reads as the component (empty for Docker and CRI), so evidence and `relevant_components` match what LogScope extracts.
- **`LineNoise`:** a seeded generator that calls a closure returning the component and the line, at a random interval. Templates reuse the logcat noise placeholders (`#`, `%`, `@`).
- A test checks that every incident, the M0 ones included, is detected as its format from its first 64 KiB.

### Incidents

| Id | Format | Question | Cause |
| --- | --- | --- | --- |
| `i07-syslog-oom-kill` | `syslog` (RFC 3164, no PRI, so no severity) | 502s since 03:14 | A cron job rebuilds the search index; the OOM killer kills the php-fpm master; the unit fails with `oom-kill` and is not restarted; nginx gets `Connection refused` on the PHP socket |
| `i08-journald-restart-loop` | `journald` | Orders pending since 09:19 | A release renames `AMQP_URL`; the worker exits with `78/CONFIG`; systemd stops after 5 starts (`Start request repeated too quickly`) |
| `i09-docker-heap-crash` | `docker` (json-file, no severity or component) | Container restarted at 16:41 | An unbounded template cache grows the heap to the 2048 MB limit; Node.js aborts with `JavaScript heap out of memory` and Docker restarts the container |
| `i10-cri-staging-dns` | `cri` | Pod not ready since 11:05 | A configuration reload points `inventory_url` at a staging service name; lookups fail with `no such host`, checkouts answer 503, readiness fails |

- Each incident has distractors: SSH password guessing and a disk temperature change, a DNS feature downgrade and a slow query, a deprecation warning printed at every start and an SMTP timeout, payment latency and TLS handshake errors present all along.
- The messages follow the real wording of systemd, the Linux kernel, nginx, Node.js/V8 and Go. Hosts and addresses come from the documentation ranges.
- **Format traits exercised:**
  - RFC 3164 without severity: the cause is found by content, not level.
  - journald priorities, including `crit`, read as fatal.
  - Docker entries with neither severity nor component.
  - A CRI configuration dump longer than the 16 KiB runtime limit, split into a `P` and an `F` line and joined into one event. The essential evidence is annotated on the first line, where the event starts.
- The noise adapts to the story: the worker logs nothing once stopped, nothing is written between the Node.js crash and the restart, and the unready pod receives no more requests.
- The reference set grows from 13 to 21 files; `corpus/checksums.sha256` is regenerated. Earlier benchmark reports cover the first six incidents and are not rerun.

## Consequences

- An incident in a new line format needs only its lines and a noise closure, with no new renderer.
- Docker and CRI incidents have no component to recall (`relevant_components` is empty), because the backends extract none.
- **Not done:** incidents for `chromium`, `ffmpeg` and `ffmpeg-progress` (added in [ADR-0040](0040-m10-media-incidents.md)), `winevt`, `winevt-json`, `otlp`, `diagnostics`, `libtest`, `ctest`, `junit` and `cargo-json`.

## Rejected alternatives

- **A record type per format:** the same render, evidence and noise code repeated for each backend.
- **Applying the noise placeholders at render time:** random fills would then depend on the order of rendering, not on the seed alone.
- **Annotating the CRI evidence on the `F` line that holds `inventory_url`:** benchmarks match evidence on the first line of an event, so the line would never be counted as exposed.
