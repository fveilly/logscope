# ADR-0057: Release files, license notices, SBOM and update policy (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 15, 16 (M13), 17, 18 (license); ADR-0008, ADR-0015, ADR-0017

## Context

The first M13 item asks for "release CI, cross-platform binaries, checksums, SBOM, license notices, update policy". `.github/workflows/release.yml` already built and smoke-tested Linux x86_64, Linux aarch64 and Windows x86_64 archives on every push to `main`, and made a draft GitHub release from a `v*` tag. Each archive had a `.sha256` file.

What was missing:

- **License notices:** the binary links about 130 third-party crates. Most are under MIT or Apache-2.0, which require their notices to travel with every copy. The archives had only LogScope's own `LICENSE`.
- **SBOM:** there was no list of the components of a binary.
- **Release checksums:** there was no single list of all release files.
- **Version check:** nothing compared the tag with the plugin version. Today `plugin.json` says 0.1.0 and the workspace says 0.0.1.
- **Update policy:** none was written down.

## Decision

### `tools/logscope-release`

A workspace tool with two commands, `sbom --target T` and `notices --target T`. Both read:

- `cargo metadata --format-version 1 --locked --filter-platform T`, from which they keep the packages reachable from `logscope-cli` through **normal** dependencies on that target. Dev and build dependencies are left out, so `proptest`, `tempfile` and `cc` are not listed. Proc-macro crates and their dependencies are kept, since they produce code compiled into the binary.
- `Cargo.lock`, for the SHA-256 checksum of every registry crate.

It adds no dependency to the workspace: it uses `serde_json`, `toml`, `clap` and `anyhow`, which are already there. It downloads nothing beyond what `cargo metadata` needs.

**The SBOM** is CycloneDX 1.5 JSON. Its field names were checked against the published `bom-1.5.schema.json`.

- `metadata.component` is the `logscope` application, and `metadata.tools.components` names the generator.
- Every crate is a `library` component with:
  - a `bom-ref` of `name@version`;
  - a `purl` `pkg:cargo/name@version` (crates.io crates only);
  - its license as an SPDX expression, with the old `MIT/Apache-2.0` spelling rewritten as `OR`;
  - its `Cargo.lock` checksum as a `SHA-256` hash.
- `dependencies` gives the graph.
- The file has no timestamp or serial number, and every list is sorted, so the same commit and target always give the same file.

**The notices** (`THIRD-PARTY-LICENSES.txt`) start with:

- the list of crates with their license expressions;
- a note that the bundled SQLite is in the public domain.

Each license text follows once, with the crates that ship it. The texts are the license files found at the root of each crate's package, plus a `LICENSES` directory and the manifest's `license-file`. About 270 KB result. A crate that ships no license file is listed apart; none does today.

**License check:** `notices` fails when a crate's license expression cannot be satisfied with the allowed licenses: 0BSD, Apache-2.0, BSD-2-Clause, BSD-3-Clause, BSL-1.0, CC0-1.0, ISC, MIT, MIT-0, Unicode-3.0, Unlicense and Zlib, with the LLVM exception. An `OR` needs one allowed side; an `AND` needs both. A new dependency under a copyleft or unknown license therefore stops the release until it is reviewed.

### Release workflow

- **Version check:** a tag must match the workspace version (as before) and the version of `plugin/.claude-plugin/plugin.json`.
- **Per target, after the build:**
  - `notices` and `sbom` write `THIRD-PARTY-LICENSES.txt` and `logscope.cdx.json` into the archive directory;
  - the SBOM is also published as `logscope-<version>-<target>.cdx.json`.
- **Release job:** `SHA256SUMS` lists every archive and SBOM. The per-archive `.sha256` files stay, since the installation steps use them.

### Update policy

This policy is written in `plugin/README.md` for users.

- **No update check:** LogScope never looks for updates, in line with "no unrequested network access" (section 17). Users update by hand from a release.
- **Updating:**
  1. stop live sessions and quit Claude Code;
  2. replace the binary and the plugin directory;
  3. check `logscope --version`.
- **Local data is kept:**
  - the registry is migrated forward, and an older binary refuses a newer registry;
  - index files are keyed by the LogScope version, so they are rebuilt, and older-format files are swept;
  - captures and live sessions stay.
- **Versioning:** Semantic Versioning. Before 1.0, a minor version may break commands, outputs, MCP tools or configuration keys, and the release notes say so. From 1.0, that takes a major version.
- **Support:** only the latest release gets fixes. A security fix is a patch release of the latest version. Dependencies are updated, and their licenses checked, when a release is prepared.

### Not done

- **Signed releases or build provenance:** checksums protect against a damaged download only. Signing needs a key or an identity to manage, which is a distribution decision (next M13 item).
- **An automatic vulnerability scan** of dependencies, such as `cargo audit` against the RustSec database. It needs a tool and an advisory database that this item did not add; the SBOM can be fed to a scanner.
- **macOS binaries:** still not targeted (section 18).
- **The version mismatch:** `plugin.json` (0.1.0) and the workspace (0.0.1) disagree today. Choosing the release version is left to the release itself; a tag fails until both agree.

## Consequences

- New workspace member `tools/logscope-release`.
- Its tests check:
  - the license expression rules;
  - on the workspace itself: normal dependencies only, checksums equal to `Cargo.lock`, every reference resolved, and notices that pass the check.
- The release workflow runs both commands for every target. A disallowed license fails the build.
- `plugin/README.md` describes the release files, verification with `SHA256SUMS`, updates and support. `README.md` points to it.

## Amendment (2026-12-08): versions aligned at 0.1.0 (M13.2)

- **Release version:** the workspace moves from 0.0.1 to 0.1.0, the version of `plugin.json` and of the planned `v0.1.0` alpha (spec section 16, M13.2). The binary, the MCP server info and the plugin now report the same version.
- **Earlier check:** the release workflow already compared a tag with both versions, but only when a tag was pushed. The plugin layout test now requires `plugin.json` to carry the workspace version, so a mismatch fails the tests on every push, before tagging.
- **Caches:** index files are keyed by the LogScope version, so indexes built by 0.0.1 are rebuilt on first use.
- Version numbers in earlier benchmark reports stay as measured (0.0.1).

## Rejected alternatives

- **`cargo-about`, `cargo-cyclonedx` or `cargo-deny`:** they are maintained tools, but each is a new download for every release run and a new version to follow. The data they need is already in `cargo metadata` and `Cargo.lock`.
- **SPDX instead of CycloneDX:** both are accepted by common scanners. CycloneDX JSON is smaller for a flat crate graph and needs no document namespace.
- **One SBOM for all targets:** the dependency sets differ (`windows-sys` on Windows, `libc` on Linux), so the SBOM is per target, like the archive.
- **Notices with every license text per crate:** about 130 copies of the Apache license. Identical texts are printed once, with the crates that ship them.
- **An update check in the binary:** it would be a network access that nobody asked for. Updates stay manual.
