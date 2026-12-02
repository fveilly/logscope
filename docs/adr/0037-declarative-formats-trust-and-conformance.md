# ADR-0037: Declarative line formats, trust of project mapping files, and conformance tests (M10)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 5, 5.3, 5.4, 12, 16 (M10); ADR-0013, ADR-0022

## Context

M10 asks for backend-authoring documentation, a generic declarative mapping and shared conformance tests, and adds: "A project-local mapping applies only after the user trusts it, pinned to the file's digest; any change needs a new trust."

- Every format so far is compiled in. A team with its own service log gets generic text, whose header recognition (ADR-0013) finds a time and a level at best.
- `jsonl` already maps JSON fields through options (spec section 5.3); line formats have no equivalent.
- Configuration never runs code (spec section 5.3), and project files are untrusted by default (section 12): a cloned repository must not change how logs are read, for example by mapping errors to `info`.
- `FormatBackend::id` and `version` return `&'static str`; the index cache key (ADR-0022) covers the LogScope version, the snapshot, the format option and the parser configuration, not the set of registered formats.
- Each backend was tested with its own fixtures; nothing checked every backend against the parser contract on every input.

## Decision

### Mapping files

- **Format:** TOML, `schema_version = 1`, `id`, `name`, `line` (one regular expression), `unmatched` (`separate` or `continuation`) and a `[severity]` table. Unknown keys are refused.
- **Groups:** `time` (the generic text timestamp layouts, so no year or zone is invented), `severity` (the table, then the usual level words; the native value kept), `component`, `pid`, `tid`, `message` (to the end of the event); any other named group is a text attribute.
- **Bounds:** the expression is at most 2,048 bytes and its compiled size 1 MiB (`regex`, no backtracking); a file is at most 64 KiB, at most 64 files are read per directory, a grouped event at most 1 MiB.
- **Identity:** the id must not be a built-in one; the version is `mapping-` and the first 16 hex digits of the file's BLAKE3 digest. Ids and versions are interned once per process to fit `&'static str`.
- **Detection:** 0.9 times the share of matching lines, doubled up to 1 with continuations; the usual 0.5 score and 0.15 margin apply.
- **JSON:** not part of mapping files; the `jsonl` options already map fields.

### Loading and trust

- **User files** (`LOGSCOPE_FORMATS_DIR`, otherwise `formats/` in the configuration directory) are read like user profiles.
- **Project files** (`.logscope/formats/*.toml`) are read only when the trust store holds that file's canonical path with that content's digest.
  - The store is `trusted-formats.json` in the private state directory, never in the project.
  - `logscope formats trust <file>` validates the file and records its digest; `untrust` removes it; `logscope formats` lists every file with its status (`loaded`, `untrusted`, `changed`, `invalid`, `duplicate`).
  - The MCP server only reads the store.
- **Order:** built-in formats, then user files, then project files; a later file with a taken id is `duplicate`. A problem never fails a command: the file is skipped with its status.
- **Cache:** `FormatRegistry::fingerprint` (every `id@version`) is part of the index cache key, so an index built with a mapping is never reused once the mapping changes or disappears.

### Conformance tests

`tests/m10_conformance.rs` runs every registered backend, the built-in ones and a mapping, as an explicit format on every fixture and on edge inputs (empty, terminators only, binary, no final terminator, a 200 KiB line), with two chunk sizes. It checks:
- no error;
- ordered events, inside the source, with consistent raw bytes and message ranges;
- no overlap, and every byte but line terminators covered;
- identical events whatever the chunk size;
- probe scores within [0, 1].

All 19 backends (18 built-in and the example mapping) passed on the 49 inputs (44 fixtures, 5 edge inputs) when it was added.

### Documentation

`docs/backend-authoring.md`: mapping files, trust, compiled backends, the parser contract and the tests to add.

## Consequences

- A team can read its own line format with time, severity, component, ids and custom attributes, without a LogScope release.
- Cloning a repository that ships mapping files changes nothing until the user reviews and trusts each file; editing a trusted file withdraws it.
- The first run after this change rebuilds cached indexes once (the cache key gained a field).
- A new backend is checked against the parser contract on every fixture as soon as it is registered.
- **Not done:**
  - mapping files for multi-line headers, JSON or key=value formats;
  - a `logscope formats check <file> <log>` dry run;
  - trust of project domain profiles (spec section 12), which can reuse the same store.

## Rejected alternatives

- **Trusting a project directory as a whole:** a later file or edit would be read without review; the digest pins exactly what was reviewed.
- **The trust store in the project (`.logscope/trusted`)**: a repository could ship its own trust.
- **Changing `FormatBackend::id` to return `&str`:** every backend and the registry's callers would change for a few interned strings.
- **Several expressions per mapping (one per variant):** harder to review and to bound; two variants are two mapping files.
