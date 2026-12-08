# ADR-0074: Static C runtime on Windows and a release smoke test (M13.2)

- Status: Accepted
- Date: 2026-12-08
- Spec: v0.4 sections 15, 16 (M13.2), 17; ADR-0007, ADR-0057, ADR-0058

## Context

M13.2 asks to review the release checks and files, and to run the release workflow and clean-machine smoke tests on the declared platforms before the `v0.1.0` alpha. The release workflow (ADR-0057) builds the archives on GitHub. Its smoke step only runs `logscope --version` and an empty hook call, on runners that have developer tools installed.

This review ran on one Windows 11 machine, without WSL and without the GitHub CLI:

- **Version checks:** a tag must match the workspace and plugin versions. Both are now 0.1.0, and the tests compare them on every push (ADR-0057 amendment).
- **Notices and SBOM:** `logscope-release` builds them offline for `x86_64-pc-windows-msvc`: CycloneDX 1.5, 130 components, 11 distinct license expressions, all allowed. The files hold no local paths.
- **Checksums:** the `.sha256` file of the zip verifies, and `SHA256SUMS` is computed by the release job from the same files.
- **Windows binary:** it imported `vcruntime140.dll`. Windows 10 and 11 ship the Universal C runtime (`api-ms-win-crt-*`) but not this file: it comes with the Visual C++ Redistributable. On a machine without it, `logscope.exe` would not start. CI runners and developer machines have it, so no check saw the dependency.
- **Migration:** an index built by 0.0.1 is not used by 0.1.0, which rebuilds it. The 0.0.1 file has the same layout, so the cache sweep keeps it; retention or the quota removes it later.
- **Purge:** `logscope purge --yes` leaves nothing in the state directory.

## Decision

- **Static C runtime on Windows.** The release build of `x86_64-pc-windows-msvc` uses `RUSTFLAGS=-C target-feature=+crt-static`. The C code of the bundled SQLite follows the same setting. The binary then imports only Windows system libraries, and it is 0.1 MB larger (13.9 MB).
- **The workflow checks it.** The Windows smoke step fails when the binary still names `vcruntime140`. Starting the binary on the runner cannot show the dependency.
- **Smoke test script.** `tools/release-smoke.ps1` packages the binary as the workflow does, or takes a downloaded archive (`-Zip`). It installs the archive into empty directories, with a `PATH` holding only the install directory and `System32`, and `LOGSCOPE_HOME`, `LOGSCOPE_CONFIG` and `LOCALAPPDATA` pointing to empty directories. It then checks:
  - the checksum, the archive contents and the absence of `vcruntime140`;
  - `--version`, the plugin version and an inert hook;
  - `overview` and `rank` on a logcat file, and `run` with its exit code;
  - the MCP server: initialize, eight tools, `open_investigation`;
  - `purge`, then that nothing is left.
- **Old index files** of the same format are left to retention and the quota. The plugin README says how to remove them at once (`logscope cache purge --older-than 0d`). Reading every index file's header at each sweep would cost more than the disk it saves for 30 days.
- Development builds keep the default dynamic runtime: they run where the compiler and its runtime are installed.

## Consequences

- Local results (Windows 11, release build at 0.1.0):
  - the script fails on the dynamic build, at the `vcruntime140` check only;
  - with the static runtime, all 25 checks pass.
- **Still open for this M13.2 item:**
  - running the release workflow, which needs a push;
  - Linux x86_64 and aarch64 smoke tests on clean machines;
  - Windows on a machine without the Visual C++ runtime.

  The temporary directories isolate LogScope's own state, not the operating system.
- The Linux archives are built on Ubuntu 24.04 and need glibc 2.39 or later (plugin README); this is unchanged.
- **Update (2026-12-08):** the release workflow ran on `main` and built the three archives. The Windows artifact passes the 25 checks in an isolated environment. A `smoke` job now installs each archive on a fresh runner of its own architecture: `ubuntu-24.04`, `ubuntu-24.04-arm` and `windows-2025`. It runs `tools/release-smoke.sh`, the Linux counterpart of the script, or `tools/release-smoke.ps1`. A tagged release waits for these jobs. All three passed on their first run (`ded7aee`). A fresh runner is a clean machine for LogScope, but it has developer tools installed, so the Visual C++ runtime check stays the import-table one.

## Rejected alternatives

- **Shipping `vcruntime140.dll` next to the binary:** a second file to install and keep at the right version, for no benefit over linking it in.
- **Requiring the Visual C++ Redistributable:** an extra download and an administrator installation for a single command-line tool.
- **Static runtime in `.cargo/config.toml` for every build:** it would rebuild every development and test build for a property that only the release archive needs.
- **Checking the imports with `dumpbin`:** it needs the Visual Studio developer environment in the smoke step. The runtime library's name appears in the binary only when it is imported.
