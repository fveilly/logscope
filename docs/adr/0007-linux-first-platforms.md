# ADR-0007 — Platforms: Linux first, Windows in M6.2

- Status: Accepted
- Date: 2026-11-30
- Spec: sections 3.2, 11.4, 15.4, 16 (M6.2)

## Context

Owner's decision: the project is Linux first, then Windows support is added. Process capture is the most OS-dependent part (argv, process groups, `.bat`/`.cmd`, Job Objects). The owner's current development environment is Windows 11 without WSL.

## Decision

- Linux x86_64/aarch64 is the reference platform of MVP 0.1: full tests, reference benchmarks, packaging.
- Windows x86_64 is added in M6.2 (release 0.2): process capture, ACLs, PowerShell hooks, packaging.
- Portability from M0: `model`, `core`, `registry`, `cli` and `mcp` use no Unix API outside isolated `#[cfg(unix)]` modules behind a `platform` interface; CI checks the Windows build and clippy on every PR.
- Data produced on Windows (CRLF, `C:\` paths) is readable on Linux from the MVP.
- macOS: not targeted, decision postponed (spec section 18).

## Consequences

- Local development on Windows: OS-independent code and tests run natively; the Linux reference tests and benchmarks run in CI, or locally once WSL2 is installed.
- Measurements taken on Windows in M0 are labelled "non-reference".

## Rejected alternatives

- Linux/Windows parity in the MVP: doubles the effort of M5.1 and M6.1 before the product's value is validated (M3.5).
