# ADR-0043: Bounded literal search in source roots, with Git versions read from the Git directory (M11)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 13.3, 14, 16 (M11)

## Context

M11 links log evidence to the code that wrote it. The first step is a bounded literal search in the allowed roots that follows ignore rules and states the Git version of what it found (spec section 13.3: "Always state the Git revision or file hash"). The workspace code may differ from the binary that produced the log, so the result must say whether a file is the version Git knows.

Constraints:

- Read only, and nothing outside the roots is searched or returned.
- Bounded in matches, files, bytes and time.
- No arbitrary command.

Running `git` was considered and rejected. A repository's own configuration (`core.fsmonitor`, for example) can make `git status` run a program, so a search in an untrusted checkout would execute code chosen by that checkout.

## Decision

### Search (`logscope_core::code`)

- **Walk:** the `ignore` crate (ripgrep's walker), with ripgrep's default filters:
  - `.gitignore`, `.ignore` and `.git/info/exclude`;
  - hidden files and directories skipped, `.git` included.
- **Walk restrictions:**
  - no ignore file above a root (`parents(false)`) and no global Git excludes, so the walk reads nothing outside the roots;
  - `.gitignore` applies in roots that are not Git repositories too;
  - symbolic links are not followed;
  - files are sorted by name, so results are deterministic.
- **Files:**
  - a file with a NUL byte in its first 8 KiB is binary;
  - binary files and files over the size limit (2 MiB) are skipped and counted.
- **Matching:**
  - the literal is one non-blank line of at most 1024 bytes, matched as bytes, optionally case-insensitive;
  - one result per matching line, with its 1-based line and byte column;
  - the excerpt is the line, cut to 240 bytes around the match.
- **Bounds:**
  - 50 matches, 20,000 files read, 256 MiB read and 5 seconds by default;
  - the first bound reached stops the search and is reported as `limit`;
  - cancellation is checked between files.
- **Roots:** callers pass canonical allowed roots, and a root inside an earlier one is searched once.

### Git versions, without running Git

- **Repository discovery:** a repository is a directory holding `.git` between a file and its root, never above the root. A nested working tree (a submodule) uses its own index. A `.git` file (`gitdir:`) and `commondir` are followed, so worktrees and submodules work.
- **Files read:** `HEAD`, loose refs, `packed-refs`, `config` (object format only) and `index`. These may sit outside the root for a worktree or submodule. They are Git metadata of the root's own working tree, and their content is never returned.
- **Revision per root:** the commit of `HEAD` and its branch (`None` before the first commit or when detached).
- **Status per file:** the file's SHA-1 blob id is compared with the stage-0 entry of the index (versions 2 to 4):
  - `unchanged`, `modified` or `untracked`;
  - `no_repository` outside any working tree;
  - `unknown` when the index cannot be read (SHA-256 repositories included).
- **CRLF:** with `core.autocrlf`, the working file has CRLF while the index has LF. A file is therefore also compared after CRLF to LF conversion.
- **Blob id per file:** the index's when unchanged (the id `git hash-object` gives), otherwise the id of the content as read.
- **Comparison base:** the index, not the `HEAD` tree. Reading the tree means inflating objects. A staged change therefore counts as unchanged against the index.

### Output

The core returns raw excerpts. The adapters that expose the search (M11, "source search view") render them through the shared renderer, with redaction and byte cap, like any other output.

### Dependencies

- `ignore` 0.4.35 (with `globset` and `bstr`);
- `sha1_smol` 1 (Git blob ids, no dependencies).

## Consequences

- A log message can be traced to its file and line, with the revision of the working tree and whether the file differs from what Git has.
- Tests cover:
  - ignore rules, skips, bounds and nested roots;
  - a hand-built `.git` (packed refs, a nested repository, a CRLF file);
  - a comparison with real `git` (`rev-parse`, `hash-object`) when it is installed.
- **Not done:**
  - exposure through the CLI and MCP (the "source search view" item);
  - logging-wrapper mapping and confidence levels;
  - comparison with the binary's version.

## Rejected alternatives

- **Running `git status` or `git rev-parse`:** a repository's configuration can make Git run commands.
- **`git2` or `gix`:** large dependencies, while this step needs only `HEAD`, refs and the index.
- **A hand-written `.gitignore` matcher:** Git's rules (negation, anchoring, `**`, directory-only patterns, nested files) are easy to get subtly wrong. `ignore` is the walker the spec names ("ripgrep or equivalent").
- **Reading ignore files above the root:** they are outside the allowed roots.
