# ADR-0059: User docs, extension guide, versioned API, examples and changelog (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 10.2, 10.3, 16 (M13), 17; ADR-0002, ADR-0011, ADR-0037, ADR-0057

## Context

The third M13 distribution item asks for "user docs, extension guide, versioned API, Android and non-Android examples, changelog". What existed:

- **Usage and configuration:** `README.md` showed every command, and the configuration in one block. `plugin/README.md` covered installation, permissions and the opt-in features.
- **Formats:** `docs/backend-authoring.md` covered mapping files and compiled backends. Profiles were documented only by pointing at the built-in files.
- **Versions:** CLI JSON outputs carried a version, but under two names: `schema_version` for the analysis commands and `output_schema_version` for the `adb` and `live` session commands. MCP results carried `schema_version` 2.
- **API description:** none. A change to a command or a tool schema could pass unnoticed.
- **Changelog:** none.

## Decision

### Versioned API

- **One name:** `schema_version` everywhere. The session commands are renamed. No release used the old name, so the CLI schema version stays 1, and the change is in the changelog.
- **`docs/api.md`** states, for each surface, its version field and current value:
  - CLI JSON 1;
  - MCP 2;
  - mapping files 1;
  - profiles 1;
  - the configuration, which needs no version since it is strict.

  It also gives:
  - the compatibility rules: additive changes are compatible, and clients ignore unknown fields. An incompatible change bumps the surface's `schema_version`, needs a major release from 1.0 (a minor one before), and goes into the changelog;
  - the exit codes, the error codes and the JSON shapes;
  - what is internal (registry, index files, manifests, journals).
- **References generated from the binary:**
  - `docs/api/cli.txt`: the help of every command and subcommand, walked from `logscope --help`;
  - `docs/api/mcp-tools.json`: `tools/list` with both opt-in tools enabled, sorted by name, with the MCP schema version.
- **`tests/api_contract.rs`** compares the binary with both references. A change fails until it is reviewed and the references are regenerated with `LOGSCOPE_UPDATE_API=1`, like the golden fixtures. It also checks that `docs/api.md` states the versions the binary actually prints.
  - Help texts are part of the reference, so a reworded option also needs a regeneration. That is the price of a reference that cannot drift. Wording changes are allowed in any release by the rules, so they need no version bump.
  - The usage line names the executable (`logscope.exe` on Windows). The test normalises it, so one reference serves both platforms.

### Documentation

- **`docs/user-guide.md`:**
  - the concepts (source, snapshot and event id, index, investigation, budget, capture, live session);
  - use with Claude Code and on the command line;
  - data and privacy;
  - a troubleshooting table by error code.

  It points to `README.md` and `plugin/README.md` rather than repeating them.
- **`docs/extending.md`:** the five extension points, where each file goes, and what a project may and may not declare:
  - formats;
  - profiles, with every field and its limits;
  - redaction rules;
  - named live sources;
  - wrap candidates.

  The profile example was loaded by `logscope profiles` and run on the corpus. Doing so showed that `protected_fields` is validated but used by nothing, which the guide now says.
- **Examples:** `docs/examples/android.md` (a playback freeze) and `docs/examples/non-android.md` (a JSON Lines service whose database pool is exhausted, and a failing `cargo test` run).
  - They use files of the deterministic corpus, so anyone can regenerate them and get the same event ids.
  - Every output shown was produced by LogScope on those files, shortened only where marked with `...`.
  - Commands that need a device are shown without output.
- **`CHANGELOG.md`:** no version is released yet, so one "Unreleased" section summarises the milestones with their ADRs, the session JSON rename and the fixes of the privacy and hardening audits.

## Consequences

- **New files:** `docs/api.md`, `docs/api/cli.txt`, `docs/api/mcp-tools.json`, `docs/user-guide.md`, `docs/extending.md`, `docs/examples/android.md`, `docs/examples/non-android.md` and `CHANGELOG.md`.
- **New test:** `crates/logscope-cli/tests/api_contract.rs` (three tests).
- **Rename:** the `adb` and `live` session commands now print `schema_version`.
- **Maintenance:**
  - any change to the CLI or MCP surface regenerates the references in the same commit and adds a changelog entry;
  - an incompatible change also bumps a schema version.

## Rejected alternatives

- **A JSON Schema for every CLI output:** about thirty shapes to write and keep in step by hand, for consumers that are mostly scripts reading a few fields. The version field and the rules cover them; the MCP side, which clients do parse, already has machine-readable input schemas.
- **Documentation generated from the code (rustdoc) for users:** it describes crates, not commands, tools or files.
- **Examples on synthetic one-line inputs:** they would not show ranking, budgets or summaries. The corpus files are large enough to show why those exist, and they are reproducible.
- **Keeping `output_schema_version` for the session commands:** two names for the same thing in one API, for no client that depends on it.
