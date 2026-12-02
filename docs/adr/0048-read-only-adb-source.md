# ADR-0048: Read-only ADB source with explicit selection and capability detection (M12)

- Status: Accepted
- Date: 2026-12-02
- Spec: sections 10.3, 13.4, 16 (M12); ADR-0014

## Context

The first M12 item asks for a "read-only ADB source with explicit selection, device and capability detection". Section 13.4 adds:

- a fixed-argument command such as `adb -s SERIAL logcat -v threadtime -b all` "when supported";
- never clear the buffers (`logcat -c`) and never run an arbitrary shell command;
- no tag filtering at acquisition, since unknown evidence would be lost.

Until now, a device log came through `logscope run -- adb logcat -d`. The user chose the device and the arguments, and nothing recorded which device or Android version the log came from.

The live parts of M12 (segmented spool, rotation, reconnection, start, stop and status tools) build on this source. They are separate items.

## Decision

### Commands

| Command | Device commands run |
| --- | --- |
| `logscope adb devices` | `adb devices -l` |
| `logscope adb dump` | `adb devices -l`, then `adb -s SERIAL shell getprop KEY` for five properties, then `adb -s SERIAL logcat -d -v threadtime [-b all]` |

- **Fixed arguments:** the device commands are built in `logscope_process::adb`. The user chooses only the serial and the `adb` program (`--adb`, else `adb` from `PATH`).
- **Read-only:**
  - no `logcat -c`;
  - no other `shell` command than `getprop` with a fixed key;
  - no `root`, `remount`, `install` or other device command.
- **No tag filter:** the whole of the buffers is dumped. Filtering happens on the index.
- **Dump only:** `-d` dumps and exits. Following a device's log is the live part of M12, still to come.

### Device selection

- **The serial is always explicit on the device:** every device command passes `-s SERIAL`, which overrides `$ANDROID_SERIAL`.
- **Choosing it:**

| Devices attached | `--serial` | Result |
| --- | --- | --- |
| One | Not given | That device |
| Several | Not given | `INVALID_QUERY`, listing them and asking for `--serial`; nothing else is run |
| Any | Not attached | `NOT_FOUND`, listing the attached devices |
| Any | In another state (`unauthorized`, `offline`) | `INVALID_QUERY`, naming the state |
| None | Any | `NOT_FOUND` |

- **The device list** comes from `adb devices -l`: serial, state, and the `product`, `model`, `device` and `transport_id` fields. Unknown fields are ignored, and daemon lines starting with `*` are skipped.

### Capabilities

- **Properties:** `ro.product.manufacturer`, `ro.product.model`, `ro.build.version.release`, `ro.build.version.sdk` and `ro.build.type`. They are recorded as the capture's conditions `manufacturer`, `model`, `android`, `sdk` and `build_type`, before the user's own `--condition` items.
- **All buffers:** whether the device accepts `logcat -b all` is detected by trying it. A dump with `-b all` is started and stopped after 4 KiB. The device accepts it if the probe exits with 0, or if it was stopped after writing output.
  - If it does, the dump reads all buffers, with the condition `buffers=all`.
  - Otherwise, it reads the default buffers, with `buffers=default`.
- **Why a probe:** the documented options vary by Android version. Inferring support from the API level would need a version table LogScope cannot verify. A failed probe costs one short command.
- **Bounds:** each small command (device list, property, probe) is stopped after 10 seconds and 64 KiB.

### Capture

- **The dump is a `logscope run`** with the format `logcat` and the conditions above (ADR-0014). It gets the same spool, index, bounded and redacted preview, exit code, `--timeout`, `--investigation` and `--max-tokens`.
- **Conditions in captures:** a capture's conditions are now in `logscope captures status`, `captures list` and the MCP `manage_captures` items. Before, they were shown only in comparisons.
- **Errors:**
  - selection and detection errors are reported like the other commands' errors (exit 1 or 2), before any capture;
  - an `adb` that cannot be found gives `NOT_FOUND` with a hint to install the platform tools or give `--adb`.

### MCP

No ADB tool is added. Section 10.1 adds the opt-in ADB tools only with live collection (M12, start, stop and status). An agent can already run `logscope adb dump` and attach the capture with `manage_captures`.

## Consequences

- A device log is captured with its device and Android version recorded, so two captures from different devices or builds compare with their conditions shown.
- **Tests:** `fake-adb` (`tools/fixture-cmd`) answers only the commands above and refuses the others with exit code 2. The tests:
  - list devices in two states, as JSON and text;
  - check selection: several devices without `--serial` (nothing read), an unknown serial, an unauthorized device, no device;
  - report a missing `adb`;
  - capture a dump: indexed as logcat, with the five properties, `buffers=all` and the user's condition;
  - fall back to the default buffers when `-b all` is refused;
  - capture a 60 000-line dump whole, with a preview within its budget;
  - log every `adb` call and check that each is one of the read-only commands, names the device, and never clears a buffer.
- **Not covered:**
  - live following, rotation, reconnection and capture gaps (later M12 items);
  - a device disconnected during the dump is reported like any command failure, through `adb`'s exit code;
  - dumpsys and bug reports (deferred).

## Rejected alternatives

- **`logcat -g` to detect the buffers:** it is not in the documented options checked for this ADR. A probe dump uses only documented flags.
- **Choosing the first device when several are attached:** a wrong device gives a plausible log of the wrong run.
- **Honouring `$ANDROID_SERIAL` silently:** the device would depend on the environment, and the capture would not say which device was meant. The serial is always passed.
- **An MCP tool now:** section 10.1 ties ADB tools to live collection, and the dump is already reachable through the CLI and `manage_captures`.
