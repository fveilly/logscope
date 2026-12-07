# Extending LogScope

LogScope runs no third-party code. It is extended with declarative files that it validates strictly. A file with an unknown key, an invalid pattern or a value out of bounds is an error, never ignored. Each kind of file has its own place and its own trust:

| Extension | File | User location | Project location |
|---|---|---|---|
| Format | mapping file (TOML) | `formats/` next to `config.toml`, or `LOGSCOPE_FORMATS_DIR` | `.logscope/formats/`, read once trusted |
| Domain knowledge | profile (TOML) | `profiles/` next to `config.toml`, or `LOGSCOPE_PROFILES_DIR` | none |
| Masking | redaction rules | `[[redaction.rules]]` in `config.toml` | `.logscope/redaction.toml`, can only add masking |
| Live source | named source | `[[live.sources]]` in `config.toml` | none (refused) |
| Transparent capture | wrap candidates | `[[capture.wrap_candidates]]` in `config.toml` | none |

`config.toml` is `LOGSCOPE_CONFIG`, otherwise `~/.config/logscope/config.toml` (or under `$XDG_CONFIG_HOME`) on Linux and `%APPDATA%\LogScope\config.toml` on Windows. Files in a project come from whoever wrote the project. That is why a project can add masking and trusted formats, but cannot start sources or rewrite commands.

Formats that a regular expression cannot read need a compiled backend: see [backend-authoring.md](backend-authoring.md#compiled-backends).

## Formats

A mapping file describes a line format with one regular expression and a severity table. [backend-authoring.md](backend-authoring.md) gives the full syntax, the detection rules and the trust of project files. Check a file with:

```bash
logscope formats                              # every format, with the status of each mapping file
logscope formats trust .logscope/formats/acme.toml
logscope overview service.log --format acme
```

## Profiles

A profile tells the ranking which components, terms and numbers matter in a domain. It also tells timeline summaries which metrics and state changes to report. The built-in profiles are in [crates/logscope-core/profiles/](../crates/logscope-core/profiles/), and `logscope profiles` lists those in use. A user profile with the id of a built-in one replaces it.

```toml
schema_version = 1
id = "payments.api"                  # 1 to 64 characters among a-z 0-9 . _ -
name = "Payments API"
description = "HTTP handlers, the database pool and the payment provider client."
component_patterns = ['^http$', '^db\.pool$', '^payment-client$']   # regexes on component names
related_profiles = ["android.network"]   # at most 8; ids of other profiles
protected_fields = ["status", "trace_id"]  # validated; reserved, not used by this version

[[terms]]                             # at most 200; matched in messages, case-insensitive
value = "acquire timeout"
weight = 1.2                          # default 1.0

[[terms]]
value = "upstream error"

[[metrics]]                           # numbers followed in timeline summaries
name = "pool_waiting"
pattern = '"waiting":(?P<value>[0-9]+)'   # the `value` group is the number
critical_above = 10.0                 # or critical_below; first critical point reported

[[transitions]]                       # states whose changes are reported
name = "circuit"
pattern = 'circuit (?P<value>OPEN|CLOSED|HALF_OPEN)'
critical = ["OPEN"]                   # entering these states is a critical transition
```

**Limits:**

- 64 component patterns per profile;
- 512 bytes per pattern, with a bounded compiled size;
- 128 bytes per term;
- 256 KiB per file.

**Use:** `logscope rank service.jsonl -p payments.api -t "timeout"`, and `logscope timeline ... --mode summary -p payments.api`. Over MCP, `rank_components` and `timeline` take the same profile ids.

## Redaction rules

Every output meant for the model is redacted. Redaction cannot be turned off. Rules add patterns to the built-in ones:

```toml
# config.toml
[[redaction.rules]]
name = "internal_host"
pattern = '\b[a-z0-9-]+\.corp\.example\b'
```

```toml
# .logscope/redaction.toml in a project
[[rules]]
name = "customer_id"
pattern = '\bcus_[A-Za-z0-9]{14}\b'
```

A match is replaced by `[REDACTED:<name>]`. With `[redaction] stable_substitutions = true` it becomes `[REDACTED:<name>#tag]`, where equal values get equal tags, salted per installation.

## Named live sources

A remote file or journal followed over SSH ([ADR-0055](adr/0055-ssh-live-source.md)) can be given a name in `config.toml`. It is then started with `logscope live source <name>`, or by the model through `source_live` when `[live] mcp_tool = true`. The model only names the source: it never supplies a host, a path or an `ssh` argument.

```toml
[[live.sources]]
name = "api"
ssh = "web-1"                         # an alias of ~/.ssh/config or [user@]host
file = "/var/log/api/api.log"         # or `journal = true`, with an optional `unit`
format = "syslog"                     # optional; detected otherwise
```

## Wrap candidates

In `wrap` mode, the opt-in Bash hook rewrites only the commands listed as candidates to `logscope run -- ...`. A candidate is not a permission: the permission rules of Claude Code still apply. The syntax and the checks are in [plugin/README.md](../plugin/README.md#transparent-capture-opt-in-not-validated-on-a-live-host-yet).

## Checking an extension

- `logscope formats` and `logscope profiles` load every file and report errors with the file name.
- Use `logscope overview`, `rank` and `timeline` on a sample of the logs.
- To contribute a format or a profile to LogScope itself, add a fixture under `tests/fixtures/` and its golden output, as described in [backend-authoring.md](backend-authoring.md#tests-to-add).
