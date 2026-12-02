# ADR-0045: Confidence levels of source candidates, and ambiguous lookups (M11)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 13.3, 16 (M11); ADR-0043, ADR-0044

## Context

ADR-0044 lists the statements that may have written a log line, ordered by template match, tag, level and kind. An agent still has to know how much to trust the first one, and whether another one is just as likely. Spec section 13.3 asks for wrappers and tag constants to be resolved "with a confidence level". The M11 item asks to "offer several matches when ambiguous".

## Decision

### Confidence per candidate (`Candidate::confidence`, `Candidate::reasons`)

- **High**, when all of these hold:
  - the whole message has the template's form;
  - the template's texts cover at least 30 % of the message;
  - the statement is a logging call or a wrapper;
  - its level and tag do not contradict the line;
  - its tag is the line's when the line has one.
- **Medium:**
  - the whole message matches, but one of the other conditions fails: another statement (an exception message, a constant), a contradiction, little constant text, or an unknown tag;
  - or at least half of the template's texts appear, in a logging call that contradicts nothing.
- **Low:** the rest, such as a fragment found in a statement whose form does not match.
- **Reasons:** listed for every candidate, as stable words:
  - template: `full_template`, `partial_template`, `fragment_only`, `little_constant_text`;
  - statement: `log_call`, `wrapper`, `not_a_log_call`;
  - tag: `tag_agrees`, `tag_differs`, `tag_unknown`;
  - level: `level_agrees`, `level_differs`;
  - file: `file_modified`, `file_untracked`.
- **File status:** a modified or untracked file is a reason, not a downgrade. The working tree may differ from the binary that wrote the log, which the agent weighs with the revision (spec section 13.3).
- **Order:** candidates are ordered by confidence first, then by the order of ADR-0044.

### Resolution per lookup (`Located::resolution`)

| Resolution | When |
| --- | --- |
| `unique` | One candidate has high confidence |
| `ambiguous` | Several have high confidence (a statement duplicated across modules, or similar statements). All are returned and none is preferred |
| `weak` | No candidate has high confidence |
| `not_found` | No candidate |

The resolution counts every candidate, before the list is cut to 20.

## Consequences

- An agent can cite a `unique` statement, present the alternatives of an `ambiguous` one, and treat a `weak` one as a lead.
- **Tests:**
  - a unique match;
  - a statement duplicated in two modules (ambiguous, both returned);
  - a contradicted tag, and then a contradicted level (medium, weak);
  - a line without a tag (unique);
  - a message absent from the sources (not found).
- **Not done:** the comparison with the binary's version (acceptance of M11), and exposure through the CLI and MCP.

## Rejected alternatives

- **A numeric score:** its scale would suggest a precision that lexical signals do not have. Three levels with explicit reasons are easier to act on and to test.
- **Picking the first of several high candidates:** in duplicated code, the order of paths says nothing about which module ran.
- **Downgrading modified files:** the log may come from a build of the modified file. The status is reported instead.
