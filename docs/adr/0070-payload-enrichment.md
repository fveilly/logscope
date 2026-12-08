# ADR-0070: Payload enrichment of container and Chromium-in-logcat messages (M13.1)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 5.1, 5.5, 16 (M13.1); ADR-0028, ADR-0029, ADR-0060, ADR-0063

## Context

Docker json-file and CRI carry another program's log line as their message, and add no component or severity (ADR-0029). The miss classification (ADR-0063) found every event of i10, h07 and h08 in one `(none)` group: ranking, anomalies and the severity filter could not tell the application's loggers apart. Logcat's `chromium` tag hides Chromium's own severity and source file the same way. Section 5.5 proposes a bounded enricher run on the decoded payload, the outer parser keeping framing, offsets, transport clock and metadata.

## Decision

- **A wrapping parser.** `formats::payload::EnrichedParser` runs a backend's parser and passes each event's decoded message to fixed recognisers before the sink. Docker and CRI run the container recognisers; logcat runs the Chromium one on events whose component is `chromium`. Nothing switches the source to another format.
- **Recognisers, all or nothing.** A message is examined only up to 16 KiB, and on its first line except for JSON:
  - JSON logger objects with a message (`msg` or `message`) and a level (`level`, `lvl`, `severity`, `log.level`) or a logger (`logger`, `logger_name`, `name`, `component`, `module`), as zap, pino, bunyan and logrus write them; numeric levels follow pino and bunyan;
  - JVM unified logging lines (`-Xlog`): bracketed decorations with a level (`trace` to `error`) followed by the tag set, which is the logger (`gc`, `gc,heap`);
  - Spring Boot's default Logback line: `[time] LEVEL PID --- [app] [thread] logger : message`;
  - Chromium's prefix `[...:SEVERITY:file(line)]`, parsed by the Chromium backend's own code; the file's base name is the logger.
- **Fields.** Every recognised payload adds `payload.format` (`json`, `jvm`, `spring`, `chromium`). The logger and level fill the event's component and severity only where the transport has none (Docker, CRI). Where the transport has its own (logcat), these are kept and the payload's are the `payload.logger` and `payload.level` attributes: `I chromium: [WARNING:...]` stays an info event with `payload.level` `WARNING`.
- **Unchanged:** raw bytes, message, event identity, transport time and attributes (`stream`, `cri.tags`). A payload timestamp is never the event's clock.
- **Cache:** the Docker, CRI and logcat backends move to version 2, so indexes built before are rebuilt.
- **h08 moves to development** (ADR-0060's rule, announced in ADR-0063): its Java and GC lines shaped the container fixture. Its annotation's split changes; its digest is updated in `corpus/checksums.sha256`.

## Consequences

- Rank, search filters, anomalies and comparison see the application's loggers and levels in containers, without new parameters. A component is per source, so the same logger name in two containers stays two groups.
- Frozen benchmark (h08 counted in development: 22 incidents, 48 essential lines; holdout 8 incidents, 18 lines). i10 gains 4 lines. `rank-evidence` and `symptom-rank` find its configuration (line 463): the loggers form their own groups, and the configuration, the one event without a logger, is a one-off of `(none)`. `symptom-window` and `same-queries-warn` find the failing inventory request (line 470), now a warning. h08 gains none: its essential lines are an INFO cache refresh and an `[info][gc]` pause, which neither severity nor terms single out.
- **Accepted regressions (ADR-0063):**
  - i10 `anomalies` loses line 470: the inventory pattern is still reported, but as the 11th anomaly, off the first page, now that i10 has several components;
  - bytes rise on h08 and i10 in most strategies (+10 to +75 %): rows carry the logger as component, and the ranking strategies read more groups' events.
- Embedded JSON that is not a logger record (i10's configuration), logfmt (`level=info msg=...`, h07) and plain `info:` prefixes (i09) are not recognised; they stay searchable as before.
- Golden fixtures: `containers/cri-payloads.log`, `containers/docker-payloads.log` and `logcat/chromium-payload.log` (Java, GC, nested and partial JSON, malformed JSON, conflicting severity, an unknown vendor line, another tag).

## Rejected alternatives

- **Attributes for the logger, level and payload time on every event:** they repeat the message and the component on every row; on h08 they cost up to 1,150 more bytes per strategy for no gain. The payload time stays readable in the message.
- **Replacing the message with the payload's message (`msg`, the text after ` : `):** the message would lose the payload's other fields and stop matching the raw line.
- **Taking the Chromium severity over logcat's:** the transport's level is what Android recorded; the payload's is kept beside it.
- **Detecting the payload format once per source:** a container often mixes a JVM's GC lines with its application logger, and a program's startup lines with its JSON logs.
