# Development

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1); the MSRV is 1.89 ([ADR-0008](adr/0008-toolchain-msrv-dependencies.md)).

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p logscope-corpus -- verify
```

On Windows, if rustup's default host is `windows-gnu` and you build with MSVC, select the toolchain explicitly:

```powershell
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-msvc"
```

## API references

`docs/api/cli.txt` and `docs/api/mcp-tools.json` are generated from the binary and checked by `crates/logscope-cli/tests/api_contract.rs`. After a reviewed change to a command or a tool ([api.md](api.md)):

```bash
LOGSCOPE_UPDATE_API=1 cargo test -p logscope-cli --test api_contract
```

## Release files

`tools/logscope-release` writes the CycloneDX SBOM and the third-party license notices of one target, and fails on a dependency license outside the allowed list ([ADR-0057](adr/0057-release-files-and-update-policy.md)):

```bash
cargo run -p logscope-release -- sbom --target x86_64-unknown-linux-gnu
cargo run -p logscope-release -- notices --target x86_64-unknown-linux-gnu
```

`tools/release-smoke.ps1` packages the Windows binary as the release workflow does, installs the archive into empty directories with a minimal `PATH`, and checks the archive contents, the absence of a `vcruntime140.dll` dependency, the CLI, `run`, the MCP server and `purge` ([ADR-0074](adr/0074-static-c-runtime-and-release-smoke-test.md)). Build the binary with the workflow's flags first; `-Zip` tests a downloaded archive instead:

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"; cargo build --release --locked -p logscope-cli --target x86_64-pc-windows-msvc; Remove-Item Env:RUSTFLAGS
powershell -File tools/release-smoke.ps1
```

`tools/release-smoke.sh` runs the same checks, except the C runtime one, on a Linux archive and its `.sha256` file. The release workflow runs it on a fresh runner of each Linux architecture, and the PowerShell script on a fresh Windows runner:

```bash
tools/release-smoke.sh dist/logscope-0.1.0-x86_64-unknown-linux-gnu.tar.gz
```

## Golden fixtures

`crates/logscope-core/tests/m2_golden.rs` ingests every fixture of `tests/fixtures/` and compares the result with `tests/golden/`. After an intentional change, regenerate and review the diff:

```bash
LOGSCOPE_UPDATE_GOLDEN=1 cargo test -p logscope-core --test m2_golden
```

## Corpus and baselines

```bash
cargo run --release -p logscope-corpus -- generate --noise-mib 100
```

Generated logs go to `corpus/generated/logs/`; annotations, which must never be given to the system under test, go to `corpus/generated/annotations/`. See [docs/benchmarks.md](benchmarks.md).

Quality benchmark: `bash docs/benchmarks/scripts/quality.sh "<machine>"` replays the scripted investigations of every incident and fails on a regression against `docs/benchmarks/data/quality-baseline.json`. CI runs it. The holdout incidents (`h01` to `h09`) must never be used to tune profiles, weights, budgets or strategies ([ADR-0060](adr/0060-holdout-corpus-and-quality-baseline.md)).

Real logs: `sh corpus/fetch-loghub.sh` (or `corpus/fetch-loghub.ps1`) downloads the loghub 2k samples of 16 systems into `corpus/external/loghub` (not committed; research use, see the fetched `LICENSE`), then `cargo run --release -p logscope-corpus -- loghub-eval` measures parsing and grouping against their ground truth ([ADR-0013](adr/0013-real-log-evaluation.md)).

## MCP server and Claude Code plugin

```bash
cargo install --path crates/logscope-cli --locked
claude --plugin-dir ./plugin
```

Release archives (Linux x86_64 and aarch64, Windows x86_64), with third-party license notices, a CycloneDX SBOM and `SHA256SUMS`, are built by `.github/workflows/release.yml` on a `v*` tag ([ADR-0057](adr/0057-release-files-and-update-policy.md)); installation, update and support policy are in [plugin/README.md](../plugin/README.md). The server reads files under the project directory only (`CLAUDE_PROJECT_DIR`, plus `[access] allowed_roots` and `LOGSCOPE_ALLOWED_ROOTS`); the repository is also a plugin marketplace (`claude plugin marketplace add fveilly/logscope`), and `logscope purge` removes the local state before an uninstall ([ADR-0058](adr/0058-marketplace-and-purge.md)); investigations, their budget and the history of evidence already sent live in the registry, so a new server process resumes them. stdout is reserved for the protocol; diagnostics go to stderr (`LOGSCOPE_LOG=info`). See [plugin/README.md](../plugin/README.md).
