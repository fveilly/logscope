# Examples outside Android: a service and a test run

Two incidents from the deterministic corpus. The outputs below were produced by LogScope on these files. To reproduce, from the repository root:

```bash
cargo run --release -p logscope-corpus -- generate
cd corpus/generated/logs
```

## A service that times out: JSON Lines

`i06-jsonl-pool-exhaustion.jsonl` is about 9 minutes of a web service's structured log (16,694 events). The fields are read without any configuration: `ts`, `level`, `logger`, `msg`, and the others as attributes.

```text
$ logscope overview i06-jsonl-pool-exhaustion.jsonl --max-tokens 400
i06-jsonl-pool-exhaustion.jsonl  snapshot db2945b014d9  2904705 bytes  format jsonl  16694 events  (index built)
time (Absolute, clock 0): 2026-11-20T13:55:00.034Z → 2026-11-20T14:03:58.517Z  (16694 events)
severity: debug=5020 error=41 info=10744 warn=889
components: 6 (0 events without component), processes: 0
top components (events, warn/error/fatal):
  http                             10769  848/40/0
  db.pool                          3406  40/0/0
  ...
```

Without a symptom yet, ask what changed:

```text
$ logscope anomalies i06-jsonl-pool-exhaustion.jsonl --max-tokens 400
4 anomaly(ies) in 4 component(s) examined; buckets of 10.0s; origin 2026-11-20T13:55:00.034Z (db2945b014d9:0)
observations, not causes: check each one with timeline and evidence
0.91 new_pattern payment-client +3.0m..+9.0m: new message (error) first seen at +3.0 min, 1 occurrence(s), absent from the first 2.2 min
     evidence db2945b014d9:961311
0.76 new_pattern cache +6.8m..+9.0m: new message (warn) first seen at +6.8 min, 1 occurrence(s), absent from the first 2.2 min
     evidence db2945b014d9:2205204
0.59 new_pattern http +7.0m..+9.0m: new message (error) first seen at +7.0 min, 40 occurrence(s), absent from the first 2.2 min
     evidence db2945b014d9:2258262 db2945b014d9:2585010
0.45 new_pattern db.pool +7.0m..+9.0m: new message (warn) first seen at +7.0 min, 40 occurrence(s), absent from the first 2.2 min
     evidence db2945b014d9:2258119 db2945b014d9:2584679
```

The http errors and the pool warnings start together at +7.0 min. One pool warning, with its neighbours:

```text
$ logscope evidence i06-jsonl-pool-exhaustion.jsonl -e db2945b014d9:2258119 --context-lines 1
== db2945b014d9:2258119 (lines 12976-12976)
    12975  {"duration_ms":157,"level":"info","logger":"http","method":"GET","msg":"request completed","path":"/healthz","status":200,"trace_id":"83b33bbc301aac9d","ts":"2026-11-20T14:01:59.975Z"}
>   12976  {"active":20,"level":"warn","logger":"db.pool","max":20,"msg":"acquire timeout","ts":"2026-11-20T14:02:00.000Z","waited_ms":5000,"waiting":30}
    12977  {"duration_ms":5003,"level":"error","logger":"http","method":"GET","msg":"request failed","path":"/api/orders","status":504,"ts":"2026-11-20T14:02:00.020Z"}
```

The pool is full (`active` 20 of `max` 20) and 30 requests wait. The request that waited 5 s fails 20 ms later with a 504.

With a small profile for this service (the `payments.api` example of [extending.md](../extending.md#profiles)), ranking and summaries speak its language:

```text
$ logscope rank i06-jsonl-pool-exhaustion.jsonl -p payments.api -t timeout --max-tokens 300
6 group(s) scored; profiles: payments.api, android.network; 14 term(s)
 1. 0.683 payment-client  matched 1/1  refs db2945b014d9:961311
    1 event(s) match 2 term(s): upstream error, 502; in profile payments.api; 0 warning(s), 1 error(s), 0 fatal
 2. 0.656 db.pool  matched 40/3406  refs db2945b014d9:2258119
    40 event(s) match 2 term(s): timeout, acquire timeout; in profile payments.api; 40 warning(s), 0 error(s), 0 fatal
 3. 0.519 http  matched 40/10769  refs db2945b014d9:2258262 db2945b014d9:2821
    40 event(s) match 1 term(s): 504; in profile payments.api, android.network; 848 warning(s), 40 error(s), 0 fatal
...
$ logscope timeline i06-jsonl-pool-exhaustion.jsonl --anchor db2945b014d9:2258119 --before 30s --after 30s --mode summary -p payments.api --max-tokens 500
timeline (summary) 2026-11-20T14:01:30.009Z -> 2026-11-20T14:02:30Z: 1888 events, 17 entries
{"counts":{"debug":536,"error":20,"info":1222,"warn":110},"kind":"severity"}
{"critical_points":21,"first":[30.0,[2258119,12976,"2026-11-20T14:02:00Z"]],"first_critical":[2258119,12976,"2026-11-20T14:02:00Z"],"kind":"metric",...,"name":"pool_waiting",...,"trend":"increasing",...}
...
```

The `payment-client` upstream error at +3.0 min ranks first but stands alone. The pool's waiting queue grows from 30 to 50 in the 30 seconds after the first timeout.

## A failing test run

`i18-libtest-port-in-use.log` is the output of a Rust `cargo test` run. The `libtest` backend reads test names as components and outcomes as severities:

```text
$ logscope search i18-libtest-port-in-use.log --severity-min error --max-tokens 400
matched 11 of 11 candidate events (showing up to 6)
e4f133785764:2775  L70  -  error serves_metrics: serves_metrics ... FAILED
e4f133785764:2806  L71  -  error health_reports_version: health_reports_version ... FAILED
e4f133785764:2845  L72  -  error posts_transfer: posts_transfer ... FAILED
e4f133785764:2876  L73  -  error lists_accounts: lists_accounts ... FAILED
e4f133785764:2907  L74  -  error rejects_oversized_body: rejects_oversized_body ... FAILED
e4f133785764:2958  L78-83  -  error health_reports_version: health_reports_version: starting test server on 127.0.0.1:8080
    
    thread 'health_reports_version' (48214) panicked at tests/server.rs:41:58:
    called `Result::unwrap()` on an `Err` value: Os { code: 98, kind: AddrInUse, message: "Address already in use" }
...
```

Five tests fail for one reason: their server cannot bind port 8080. The panic event keeps its continuation lines (L78-83).

In practice the output comes from the command itself, captured by `logscope run`:

```bash
logscope run -- cargo test        # bounded preview, outcome line, the command's own exit code
logscope captures list
logscope search cap_8d2e71f0a3c94b15 --severity-min error
```

The same holds for other builds and tests:

- CTest and JUnit reports;
- GCC, Clang, MSVC, javac, Gradle and Cargo diagnostics;
- server logs: syslog, journald, Docker, CRI, OpenTelemetry and Windows events.

`logscope formats` lists them all.
