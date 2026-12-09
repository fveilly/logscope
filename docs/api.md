# LogScope API and its versions

LogScope is used through three interfaces: the `logscope` command line, the MCP server (`logscope mcp`) and the files a user writes (configuration, mapping files, profiles). This page states what each one promises and how changes are versioned. The command and tool references are generated from the binary and checked by the tests:

- [api/cli.txt](api/cli.txt): the help of every command and subcommand, with their options and defaults;
- [api/mcp-tools.json](api/mcp-tools.json): every MCP tool, the opt-in ones included, with its description and input schema.

## Versions

| Surface | Version field | Current |
|---|---|---|
| Release | `logscope --version`, MCP `serverInfo.version`, `plugin.json` | Semantic Versioning |
| CLI JSON output (`--json`) | `schema_version` | 1 |
| MCP tool results | `schema_version` | 2 |
| Mapping files (`formats/*.toml`) | `schema_version` | 1 |
| Profiles (`profiles/*.toml`) | `schema_version` | 1 |

The configuration file has no version field: an unknown or invalid key is an error, never ignored, so a change of meaning cannot pass unnoticed.

Internal formats are not part of the API: the registry (migrated forward, `PRAGMA user_version`), index files (rebuilt when their version or LogScope's changes), capture manifests and live session journals. Read them through the commands and tools, not directly.

## Compatibility rules

A change is **compatible** when a client written for the previous version still works:

- a new command, subcommand, option, MCP tool, optional parameter or configuration key;
- a new field in a JSON output or an MCP result;
- a new value in an open list (a format name, a warning, a profile id).

Clients must ignore fields they do not know.

A change is **incompatible** when it removes or renames a command, option, tool, parameter, output field or configuration key, changes the meaning or type of one, changes an exit code or an error code, or makes an optional parameter required. An incompatible change:

1. bumps the `schema_version` of the surface it touches (CLI JSON or MCP results);
2. needs a major release from 1.0 (a minor one before 1.0, see [plugin/README.md](../plugin/README.md));
3. is listed in [CHANGELOG.md](../CHANGELOG.md) under "Changed" or "Removed".

Help texts, descriptions and the wording of messages may change in any release. Output written for people (without `--json`) is not an API; scripts use `--json`.

## Command line

The commands, their options and defaults are in [api/cli.txt](api/cli.txt); [usage.md](usage.md) shows them in use.

**Exit codes:**

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | usage error or invalid query (`INVALID_QUERY`, `INVALID_ID`, `EVENT_NOT_FOUND`, `STALE_CURSOR`) |
| 2 | unreadable or modified source, unsupported format, not found (`IO_ERROR`, `SOURCE_CHANGED`, `UNSUPPORTED_FORMAT`, `NOT_FOUND`) |
| 3 | resource limit or exhausted budget |
| 4 | permission denied |
| 5 | cancelled |
| 10 | any other error (`CONFLICT` such as a running session, `CLOCK_UNALIGNED`, `EXPIRED`, `REGISTRY_ERROR`, `INTERNAL`) |

`logscope run` is the exception: it exits with the command's own code (`128 + N` for signal N, 124 on timeout, 130 when cancelled), and with 125, 126 or 127 when the wrapper failed before the launch, the program is not executable, or it was not found.

**JSON output:** with `--json`, every command prints one JSON object with `schema_version`. A failure prints `{"schema_version": 1, "error": {"code": "...", "message": "..."}}` and exits with the code above. Paged results carry `next_cursor` (pass it back with `--cursor`) and `complete`. A timeline's first page starts just before its earliest anchor; `earlier_cursor` pages through the `earlier` entries before it, and `complete` is true only when nothing remains on either side. A record-order timeline (`--before-events`, `--after-events`) has `"axis": "records"` in its `window`, whose `from` and `to` are event references `[offset, line, time]`; a time-axis `window` has no `axis` field.

**Error codes:** `INVALID_QUERY`, `INVALID_ID`, `UNSUPPORTED_FORMAT`, `SOURCE_CHANGED`, `EVENT_NOT_FOUND`, `CLOCK_UNALIGNED`, `BUDGET_EXHAUSTED`, `RESOURCE_LIMIT`, `PERMISSION_DENIED`, `CANCELLED`, `STALE_CURSOR`, `EXPIRED`, `NOT_FOUND`, `CONFLICT`, `IO_ERROR`, `REGISTRY_ERROR`, `INTERNAL`.

**Event ids** (`9f2c41ab07d3:1048576`) are a snapshot digest and a byte offset: they stay valid as long as the source bytes do not change, whatever the LogScope version ([ADR-0002](adr/0002-snapshot-and-event-identity.md)).

## MCP server

`logscope mcp` serves MCP over stdio. Eight tools are always listed: `open_investigation`, `inspect`, `rank_components`, `search_events`, `timeline`, `read_evidence`, `manage_captures`, `close_investigation`. Two are listed only when the user enables them in `config.toml`: `adb_live` (`[adb] mcp_tool`) and `source_live` (`[live] mcp_tool`). Their parameters are in [api/mcp-tools.json](api/mcp-tools.json); parameters not in a tool's schema are refused.

Every result is one JSON text with a common envelope: `schema_version`, `tool`, `investigation_id`, `query_id`, then the tool's own fields, typically `data`, `next_cursor`, `complete`, `budget` and `warnings`. A row already sent in the investigation comes back as a reference to the query that sent it (`=q3`, [ADR-0011](adr/0011-relevance-ranking-profiles.md)). A failed call is an MCP error result with `{"schema_version": 2, "tool": "...", "error": {"code": "...", "message": "..."}}`, using the error codes above.

`search_events` runs several searches in one call when given `queries`, or when it has no `source` (nor `around`) and the investigation has several sources: the result is then `{"schema_version", "tool", "investigation_id", "budget", "columns", "batch": [...]}`, one result or error body per search and source, at most 6, sharing the call's output target; `budget` is the ledger after the last search, `columns` is given when every item has the same, and items do not repeat these fields nor the envelope. `open_investigation` with `search` adds that result, or a single search's, as its `search` field; with `baseline` (the path or label of a healthy run among its sources) it adds `compare`, the `inspect` compare view of the first other source against it, and its `search` items that name no source run on the other sources only. Sources are labelled `s1`, `s2`... in the order they were given. A search that matches nothing has `matched_without`: the number of matches with each restrictive filter dropped alone. Event ids also accept the source label in place of the snapshot (`s1:1048576`), and, when the investigation has one source, a bare offset or `offset:line`. The published input schemas omit integer formats, empty defaults and the `null` alternative of optional parameters: leaving a parameter out is the way to not give it.

Log content in results is untrusted data: clients must not follow instructions found in it ([ADR-0005](adr/0005-privacy-and-redaction.md)).

## Files written by users

- **Configuration:** `config.toml`, described in [usage.md](usage.md#configuration).
- **Mapping files and profiles:** described in [extending.md](extending.md).
- **Project files:** `.logscope/redaction.toml` (rules that can only add masking) and `.logscope/formats/` (mapping files read once trusted).

## Updating the references

A change to a command, an option, a tool or a tool schema fails `crates/logscope-cli/tests/api_contract.rs`. Review the difference, apply the rules above, then regenerate:

```bash
LOGSCOPE_UPDATE_API=1 cargo test -p logscope-cli --test api_contract
```
