# ADR-0078: Investigation delivery metrics in the budget ledger (M13.3)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 9.3, 9.4, 15.2.3, 16 (M13.3); ADR-0024

## Context

`logscope stats` (M8.1) reported two things:

- what the wrapper and the hooks captured and printed;
- per investigation, the number of calls and the bytes and estimated tokens delivered.

Section 9.4 asks for the full cost of an investigation, not only its compression:

- initial and follow-up output;
- evidence sent for the first time and evidence sent again;
- what was left out to fit the budget;
- elapsed time;
- the cost per operation.

It also asks to keep LogScope's estimates apart from the model's actual usage. A short first answer that leads to more retrieval is not a saving, and only these figures can show it.

The budget ledger already held one row per call, with its call id, estimated tokens and bytes.

## Decision

- **Extend the ledger, not a new store.** Registry schema 2 adds seven columns to `budget_ledger`:
  - `tool`;
  - `elapsed_ms`, from the start of the tool call, opening the investigation's sources included;
  - `follow_up`, set when the call continues a previous one with a cursor;
  - `items`, the items shown;
  - `cut`, the items of the requested page left out to fit the output budget;
  - `new_refs`, the evidence references sent for the first time in the investigation;
  - `repeated_refs`, the references sent before, either as short `={query}` rows or read again in full.

  Rows recorded before the migration keep zeros and an empty tool, reported as `unrecorded`.
- **Recorded with the debit.** The MCP server records the tool, time, follow-up flag, items and cut with the debit itself. Once the references are marked as seen, it records how many were new. An attached `logscope run` preview is debited as tool `run`. A replayed call id is neither debited nor recorded twice.
- **Reported by `logscope stats`.** It gives these sums per tool and per investigation, with the bytes of follow-up pages apart. `--json` adds `tools` and the new fields of `investigations`, and `actual_model_usage: null`.
- **Estimates stay estimates.** The note says that these figures are what LogScope rendered, never the model's actual input, cache or output tokens, which only the client reports. No transcript is read, nothing is sent anywhere, and no secret is stored: the new columns are counts.

## Consequences

- An agent's retrieval pattern becomes visible locally:
  - follow-up pages show a budget that cut answers too short;
  - repeated references show evidence asked again;
  - `cut` shows how much each answer left out.
- `read_evidence` on an event already sent counts as a repeat. Reading the context of a search row is normal use, so a repeat is not by itself a failure of the selection. The figures describe the pattern; they do not judge it.
- `inspect` lists and `rank_components` report what their renderer omitted, not rows cut before rendering. Their references are not marked as seen, as before.
- A registry migrated to schema 2 is refused by older binaries, with the existing "newer than supported" error. Index files and captures are not affected.
- Model-side figures (input, cache, output, reasoning, billing) remain for the live benchmarks of section 15.2.3, from the client's telemetry or authorised transcripts.

## Rejected alternatives

- **A separate metrics table or file:** the ledger row is already written atomically per call and keyed by call id. A second store would duplicate the call identity and could disagree with the budget.
- **Inferring model tokens from bytes:** this is what section 9.4 forbids. The bytes / 3 estimate stays labelled as an estimate.
- **Counting re-reads after compaction:** LogScope cannot see a compaction. It only sees that a reference was sent again.
