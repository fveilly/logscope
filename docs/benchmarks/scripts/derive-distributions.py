"""Derives the other M8 benchmark distributions from the generated logcat noise.

- JSON Lines: one object per logcat line (ts, level, component, pid, tid, msg).
- Long lines: plain text whose lines carry eight noise messages each (about 860 bytes), with
  an ISO 8601 header, so there are about 8 times fewer events per GiB.

Usage: python -I derive-distributions.py <noise.log> <out.jsonl> <out-long.log>
"""

import json
import re
import sys

LINE = re.compile(
    r"^(\d\d)-(\d\d) (\d\d:\d\d:\d\d\.\d{3})\s+(\d+)\s+(\d+) ([VDIWEF]) (.*?)\s*: (.*)$"
)
LEVELS = {"V": "trace", "D": "debug", "I": "info", "W": "warn", "E": "error", "F": "fatal"}


def main(noise, jsonl_path, long_path):
    batch = []
    with open(noise, encoding="utf-8", errors="replace") as src, open(
        jsonl_path, "w", encoding="utf-8", newline="\n"
    ) as jsonl, open(long_path, "w", encoding="utf-8", newline="\n") as long:
        for raw in src:
            m = LINE.match(raw.rstrip("\n"))
            if not m:
                continue
            month, day, clock, pid, tid, level, tag, msg = m.groups()
            ts = f"2026-{month}-{day}T{clock}Z"
            jsonl.write(
                json.dumps(
                    {
                        "ts": ts,
                        "level": LEVELS[level],
                        "component": tag,
                        "pid": int(pid),
                        "tid": int(tid),
                        "msg": msg,
                    },
                    separators=(",", ":"),
                )
                + "\n"
            )
            batch.append(f"{tag}[{pid}]: {msg}")
            if len(batch) == 8:
                long.write(f"2026-{month}-{day}T{clock}Z {LEVELS[level].upper()} {' | '.join(batch)}\n")
                batch = []


if __name__ == "__main__":
    main(*sys.argv[1:4])
