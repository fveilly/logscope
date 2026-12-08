# Security and privacy

**Local processing. No telemetry. Only bounded, redacted evidence is returned to the AI agent.**

This page states what that claim covers, where it stops, and what the `v0.1.0` alpha has and has not been checked for. Decision records: [ADR-0075](docs/adr/0075-redaction-coverage-and-alpha-privacy-scope.md) for the alpha checks, [ADR-0005](docs/adr/0005-privacy-and-redaction.md) and [ADR-0054](docs/adr/0054-privacy-audit.md) for the redaction design and the earlier audit.

## Reporting a vulnerability

Do not open a public issue for a vulnerability. Report it privately through the repository's Security tab ("Report a vulnerability"). Include the version (`logscope --version`), the platform and, if possible, a log or command that reproduces it, with any real secret replaced.

## What stays on the machine

- LogScope indexes and searches logs locally. It opens no network connection of its own and sends no telemetry.
- Remote sources (`live ssh`, MCP `source_live`) go through the system `ssh`, only to the hosts and paths declared in the user configuration. They are off by default.
- The state directory (`LOGSCOPE_HOME`, otherwise `~/.local/state/logscope` or `%LOCALAPPDATA%\LogScope`) holds the registry, captures, live spools and the index cache. These hold **raw, unredacted** text, so the directory is private to the user. Redaction applies to what leaves LogScope, not to what it stores.

## What leaves the machine, and through whom

- Every output meant for the model is redacted and bounded: MCP responses, the CLI `text` and `json` outputs, the `logscope run` preview and hook outputs. This cannot be turned off from the command line.
- The AI client sends what LogScope returns to its model provider. LogScope has no control over that step.
- With hooks, the client may log a command or its native output before a hook sees it (transcripts, the client's own logs). Hooks are not a privacy boundary; the explicit `logscope run` path and the MCP tools are ([plugin/README.md](plugin/README.md#transparent-capture-opt-in-validated-live-on-windows-only)).

## Redaction

Pattern-based rules replace a value with a marker such as `[REDACTED:token]`. Within a session the marker can carry a short salted hash, so the same value can be correlated without being shown.

**Covered:**

- `Authorization` headers, cookies and `Set-Cookie`, JSON Web Tokens, secrets in query strings;
- `key=value` and `"key": "value"` secrets: password, passwd, secret, client secret, API key, access and auth tokens;
- command-line options followed by their value: `--password x`, `--token x`, `-api-key x`;
- PEM private keys whose body is in the same event as their `BEGIN` line;
- tokens recognised by their prefix: AWS access key ids, GitHub, Slack, Google API and Stripe live keys;
- DRM key ids and PSSH boxes, device identifiers (IMEI, serial numbers, Android id), e-mail addresses, MAC addresses;
- your own rules (`[[redaction.rules]]` in `config.toml`, or `.logscope/redaction.toml` in a project; [extending.md](docs/extending.md#redaction-rules)).

These apply to messages, decoded attributes and payload fields of every supported format, to evidence pages, errors and capture metadata, and to captured command lines, where a secret that spans two arguments (`--token X`, `Authorization: Bearer X`) is recognised. The `privacy_audit.rs` tests check this for each format through the CLI and the MCP server.

**Not covered (known limits):**

- **Split values:** rules work within one event. A secret whose name and value are in different events, such as a header value on the next line, is not recognised. A PEM key logged one line per event is redacted only from its `BEGIN` line onwards in that event; its other lines are not.
- **Unnamed secrets:** a random string with no recognisable name or prefix, such as an AWS secret access key printed on its own, a password in free text or a base64 blob, is not recognised.
- **Unknown formats:** a token whose prefix or key name is not in the list above.
- Detection is pattern-based and cannot guarantee that every secret is found. Add project rules for secrets you know of, and do not point LogScope at logs you would not share with the model provider.

## Retention and removal

- Captures and ended live sessions: `[capture] retention_days`, 14 days by default.
- Index files: `[index] retention_days`, 30 days by default, plus a size quota.
- `logscope captures purge`, `logscope cache purge` and `logscope live purge ID` remove parts; `logscope purge` removes everything LogScope stored.
- Deletion removes files. It cannot promise physical erasure on SSDs, in file system snapshots or in backups.

## Alpha scope

| Mode | Status in the alpha |
|---|---|
| MCP server and Skill on files and captures | tested in CI on Linux and Windows x86_64; validated live with Claude Code on Windows and on Linux (WSL 2) |
| `logscope run` and the CLI | tested in CI on Linux and Windows x86_64 |
| Hooks, `observe` and `wrap` (opt-in) | validated live on Windows (Claude Code 2.1.335) and on Linux under WSL 2 (2.1.339); not under managed settings, which `wrap` cannot read |
| Live Android sessions (opt-in) | tested against a simulated `adb`; no run on a real device is recorded |
| Live SSH sources (opt-in) | **not validated**: tested against a simulated `ssh` only, never against a real host |
| Claude Code on Linux | validated live under WSL 2 (x86_64) only, one run per step |
| Linux aarch64 | **not validated**: the release archive passes its smoke test on an Arm runner; the test suite does not run on aarch64 |
| macOS | **not supported**: not built or tested |

See [docs/compatibility.md](docs/compatibility.md) for the full matrix.

## Open before 1.0

The alpha does not claim these. They stay mandatory for a stable release (spec section 14.2):

- an automated dependency vulnerability check;
- a decision on release signing and build provenance;
- coverage-guided fuzzing (property tests exist, fuzzing does not);
- full-disk and crash fault injection;
- live SSH validation against an authorised host: allowlists, escaping, host identity, termination;
- `wrap` against real client permissions, external hooks and managed policies;
- a full resource check with hostile logs: nested and oversized events, archives, concurrent investigations, rotating live sources;
- live validation on a Linux host outside WSL, and the test suite on Linux aarch64;
- redaction of secrets split across events.
