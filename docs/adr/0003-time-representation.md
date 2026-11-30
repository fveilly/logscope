# ADR-0003 — Time representation and date library

- Status: Accepted (revisable before the end of M1 if a spike contradicts it)
- Date: 2026-11-30
- Spec: sections 4.1, 4.2, 6.2

## Context

Logs mix absolute times (ISO 8601 JSON), partial times (logcat `MM-DD HH:MM:SS.mmm` without year or time zone), relative times (monotonic, media PTS) and missing times. The time index must sort and filter each of them within its clock domain without inventing a year or a time zone.

## Decision

- A central representation owned by LogScope, independent of any library:
  - `Absolute { unix_nanos: i64 }` (UTC, covers 1677–2262);
  - `Partial(PartialTime)`: nanoseconds since January 1st 00:00 of a reference leap year (so that February 29 is accepted), a `rollover` counter incremented on every detected December → January pass, the clock, whether a date is present, and the UTC offset only when known;
  - `Relative { nanos: i64, clock }` and `Unknown`.
- Order key of a partial time: `(clock, rollover, within_year_nanos)`.
- Rollover detection tells a real year change (a step back of several months) apart from local disorder between logcat buffers (configurable threshold, proposed default: 30 days).
- Date library: **`jiff` 1.x** for ISO 8601/RFC 3339 parsing, time zones and display. It is maintained, pure Rust, handles time zones correctly and is already a transitive dependency of `rmcp` 3.x.
- Hot parsers (logcat) parse numeric fields by hand, without going through `jiff`, for performance.

## Consequences

- No year and no time zone is ever invented; converting `Partial` to `Absolute` is a declared transformation, fed by user metadata and reported in the results.
- Time windows and histograms work on a logcat without a year.
- The exact `jiff` version is locked in `Cargo.lock` (1.0.3 as of M2).

## Rejected alternatives

- Keeping the original string (`StringId`) as in v0.2: not orderable, rules out a time index.
- `chrono`: security advisory RUSTSEC-2026-0543 reported by `rmcp`, less rigorous time zone handling.
- `time`: viable, but less complete for IANA time zones and without the shared-dependency benefit.
- `i128`: doubles the size of the time column for a useless range.
