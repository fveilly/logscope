# ADR-0008 — Toolchain, MSRV and dependency policy

- Status: Accepted (amended in M1)
- Date: 2026-11-30
- Spec: sections 3.2, 16 (M0)

## Context

Spec v0.3 planned an MSRV >= 1.85 (2024 edition). The official MCP SDK `rmcp` 3.12.0 declares `rust-version = 1.88`. Reproducibility requires a pinned toolchain and no floating dependency.

## Decision

- **Development and CI toolchain** pinned in `rust-toolchain.toml`: Rust **1.100.1** (stable of 2026-11-25), with the `rustfmt` and `clippy` components.
- **MSRV: 1.88**, declared in `[workspace.package] rust-version` and checked by a dedicated CI job (`cargo check` with that version). Raised to 1.89 in M1, see the amendment below.
- 2024 edition, resolver 3.
- `rmcp` 3.12 without default features: `macros`, `server` and `transport-io` only (avoids `chrono`, see RUSTSEC-2026-0543 cited by `rmcp`).
- Dependencies: published crates.io versions only, never a git branch; `Cargo.lock` is versioned; a new heavy dependency is justified in its PR. Crates with C code (`libsqlite3-sys`, `blake3` with assembly) are accepted, but their impact on cross-compilation is documented.
- Workspace lints: `unsafe_code = "deny"` (local exceptions must be justified, for example for `pre_exec` in M5.1), clippy `-D warnings` in CI.

## Consequences

- Windows hosts whose default rustup host is `windows-gnu`: `rust-toolchain.toml` selects `1.100.1-x86_64-pc-windows-gnu`. To build with MSVC, set `RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-msvc` (documented in the README).
- Every toolchain upgrade goes through a PR changing `rust-toolchain.toml` and this ADR.

## Rejected alternatives

- An unpinned `stable` channel: builds are not reproducible.
- MSRV 1.85: incompatible with `rmcp` 3.x.

## M1 amendment (2026-11-30)

- **MSRV raised to 1.89**: `rusqlite` 0.43 (registry, ADR-0006) declares `rust-version = 1.89`. Keeping 1.88 would have required an older `rusqlite` with no concrete benefit, since the working toolchain is 1.100.1.
- **`blake3` with the `pure` feature**: Rust implementations (SIMD intrinsics) with no C or assembly, so no C compiler is needed for snapshot digests, including for cross-checks.
- **M5.1:** `libc` (Unix only) for `killpg`, the workspace's single `unsafe` call, justified in `logscope-process` (ADR-0014).
- **M6.2 (2026-12-01):** `windows-sys` 0.61 (Windows only, already locked through other dependencies) for Job Objects; the second local `unsafe` exception, confined to `logscope-process/src/windows.rs` (ADR-0017).
- **M8 (2026-12-01):** `logscope-core` uses the same `libc` (Unix) and `windows-sys` (Windows, feature `Win32_System_Memory`, no new download) to map index files read-only; the third local `unsafe` exception, confined to `logscope-core/src/store/mmap.rs` (ADR-0022). No mapping crate is added.
- **`rusqlite` with `bundled`** compiles SQLite in C: the Linux cross-check from Windows (`cargo clippy --target x86_64-unknown-linux-gnu`) excludes `logscope-registry` for lack of a C cross-compiler, and from M3 also `logscope-cli`, which depends on it, and from M3.5 `logscope-mcp`; Linux CI builds all of them natively.
