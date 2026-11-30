# ADR-0001 — Source / format / profile / index / client separation and crate layout

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 2, 3.1, 5

## Context

The word "backend" covers five distinct responsibilities: acquiring bytes (source), parsing (format), domain knowledge (profile), storage and search (index), exposure (CLI/MCP/hooks client). Merging them would make the engine depend on Android and duplicate the ranking logic in the adapters.

## Decision

- Five separate contracts: `LogSource`, `FormatBackend`/`EventParser`, declarative profiles, an internal `store`, client adapters.
- Initial workspace of six crates:
  - `logscope-model`: shared types, no heavy dependency;
  - `logscope-core`: `ingest`, `formats`, `store`, `engine`, `profiles`, `render` modules;
  - `logscope-registry`: persistent inter-process registry (ADR-0006);
  - `logscope-process`: explicit execution and capture (`logscope run`);
  - `logscope-cli`, `logscope-mcp`: adapters.
- Boundaries inside `logscope-core` are enforced by visibility (`pub(crate)`); a module becomes a crate when compile times, publication or a heavy dependency justify it.
- `render` is the only output path to a client: budget, redaction and serialisation are applied once, for the CLI, MCP and hooks alike.
- Non-product tools live under `tools/` (`logscope-corpus`, `fixture-cmd`, `hook-probe`); they are never dependencies of the product crates.

## Consequences

- No Android logic in `model`, `store` or `engine` (checked by review and by the multi-format tests of M2/M3).
- Adding a format means registering a backend, without touching ranking or the MCP tools.
- The M0 skeleton crates deliberately declared no API: interfaces arrived in M1 together with their tests.

## Rejected alternatives

- Nine crates from the start (spec v0.2): compile and maintenance cost with no benefit before M10.
- A single crate: unverifiable boundaries, risk of storage types leaking into parsers and MCP.
