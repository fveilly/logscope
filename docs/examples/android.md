# Example: a playback freeze on an Android TV device

This walk-through uses `i01-playback-freeze.log` from the deterministic corpus: an Android TV logcat of about 2 MB (18,245 events), in which a video stops while plenty of unrelated noise goes on. The outputs below were produced by LogScope on that file; event ids are stable because they are derived from the file's bytes. To reproduce, from the repository root:

```bash
cargo run --release -p logscope-corpus -- generate
cd corpus/generated/logs
```

The same steps work through the MCP tools in Claude Code (`open_investigation`, `inspect`, `rank_components`, `search_events`, `timeline`, `read_evidence`). The `investigate` Skill follows this order.

## 1. Overview

```text
$ logscope overview i01-playback-freeze.log
i01-playback-freeze.log  snapshot d08065415267  1956800 bytes  format logcat  18245 events  (index built)
time (Partial, clock 0): 11-20 10:35:00.032 → 11-20 10:41:12.487  (18243 events)
events without time: 2
severity: debug=7074 error=511 info=8671 none=2 warn=1987
parse quality: {"fallback":0,"full":18245,"partial":0,"unparsed":0}
components: 19 (2 events without component), processes: 10
top components (events, warn/error/fatal):
  ActivityManager                  3398  694/0/0
  CCodec                           1827  0/0/0
  ...
  bt_hci                           742  233/509/0
  ...
```

511 errors, most of them from Bluetooth, and 1,987 warnings: reading the errors first would lead away from the playback problem. The time is "Partial" because threadtime logcat lines have no year or zone. Nothing is invented for them.

## 2. Rank the components against the symptom

```text
$ logscope rank i01-playback-freeze.log -t "freeze,stall,no key" -p android.playback --max-tokens 600
20 group(s) scored; profiles: android.playback, android.drm, android.network; 35 term(s)
 1. 0.731 ExoPlayerImplInternal  matched 41/42  refs d08065415267:1609594 d08065415267:1612128 d08065415267:1590653
    41 event(s) match 4 term(s): buffering, playback error, bufferedDuration, timeout; in profile android.playback; 0 warning(s), 1 error(s), 0 fatal
 2. 0.686 MediaCodec  matched 1/1  refs d08065415267:1593291
    1 event(s) match 2 term(s): dequeue, timed out; in profile android.playback; 1 warning(s), 0 error(s), 0 fatal
 3. 0.667 Cronet  matched 3/1321  refs d08065415267:1609431 d08065415267:1534381 d08065415267:1566354
    3 event(s) match 2 term(s): retry, giving up; in profile android.network; 2 warning(s), 1 error(s), 0 fatal
 ...
```

The playback profile brings its terms and its related profiles (DRM, network). The busiest component with the most errors (`bt_hci`) is not in the top three.

## 3. Search the top component

```text
$ logscope search i01-playback-freeze.log -t buffering -c ExoPlayerImplInternal --max-tokens 400
matched 9 of 42 candidate events (showing up to 5)
d08065415267:1590653  L14818  11-20 10:40:01.241  info ExoPlayerImplInternal[2104/2131]: state change READY -> BUFFERING positionUs=29240000
d08065415267:1612128  L15019  11-20 10:40:05.500  debug ExoPlayerImplInternal[2104/2131]: doSomeWork positionUs=29240000 bufferedDurationUs=0 state=BUFFERING
...
remaining: 4 event(s); D 4; 1 component(s): ExoPlayerImplInternal 4; from 11-20 10:40:09.500 to 11-20 10:40:12.500
next page: --cursor c1.878d506829f6f840.15174
```

The output is cut to its budget. `remaining` gives the exact counts of what the next page holds, so the assistant can decide without reading it.

## 4. What led to the stall

```text
$ logscope timeline i01-playback-freeze.log --anchor d08065415267:1609594 --before 30s --after 2s --mode summary -p android.playback --max-tokens 600
timeline (summary) 11-20 10:39:35.014 -> 11-20 10:40:07.007: 1624 events, 33 entries
{"counts":{"debug":655,"error":44,"info":757,"warn":168},"kind":"severity"}
{"first":[10240000.0,[1451900,13528,"11-20 10:39:36.000"]],"first_zero":[1590533,14817,"11-20 10:40:01.240"],"kind":"metric",...,"name":"buffered_duration",...,"trend":"decreasing","unit":"us"}
...
{"changes":[[[1451900,13528,"11-20 10:39:36.000"],"READY"],[[1590653,14818,"11-20 10:40:01.241"],"BUFFERING"]],"critical":[[[1590653,14818,"11-20 10:40:01.241"],"BUFFERING"]],...,"name":"player_state",...}
...
```

The profile's metrics and states turn about 1,600 events into a few facts:

- the buffered duration falls from 10.24 s to zero at 10:40:01.240;
- one millisecond later the player enters `BUFFERING`, a critical state;
- the playback error at the anchor comes about four seconds after that.

## 5. Exact lines

```text
$ logscope evidence i01-playback-freeze.log -e d08065415267:1593291 --context-lines 2
== d08065415267:1593291 (lines 14843-14843)
    14841  11-20 10:40:01.752   612   701 I ActivityManager: Killing 1209:com.google.android.youtube.tv/u0a58 (adj 921): empty 5087
    14842  11-20 10:40:01.769  2390  2390 D ORB     : bridge request getCurrentChannel id=9755
>   14843  11-20 10:40:01.800   455  1201 W MediaCodec: dequeueOutputBuffer timed out after 1000ms (no input queued)
    14844  11-20 10:40:01.802   900   900 D WifiStateMachine: L2ConnectedState !CMD_RSSI_POLL rssi=-54 linkspeed=6334 freq=5180
    14845  11-20 10:40:01.805   612   612 I ActivityManager: Start proc 3611:com.android.tv.settings/1000 for service {com.android.tv.settings/.TvSettingsService}
```

The search for the playback error gives its full line:

```text
$ logscope search i01-playback-freeze.log -c ExoPlayerImplInternal --severity-min warn
d08065415267:1609594  L14995  11-20 10:40:05.010  error ExoPlayerImplInternal[2104/2131]: Playback error: HttpDataSource$HttpDataSourceException: java.net.SocketTimeoutException: timeout (seg_00015.m4s)
```

The chain, each step with its line:

1. the buffer drains to zero (L14817);
2. the player stalls (L14818);
3. the decoder gets no input (L14843);
4. the segment download times out (L14995).

Cronet's `giving up` retries (rank 3) fit the network side of the same story; they are the next lead to check with `timeline`. Every claim points to a line that a person can open.

## On a real device

The same queries work on a live session. These commands need a device; their output is not shown here:

```bash
logscope adb devices
logscope adb follow --serial emulator-5554 --max-size 512m      # prints the session id
logscope adb mark live_3f9c0a1b2c4d5e6f "tap play"
logscope adb snapshot live_3f9c0a1b2c4d5e6f                     # frozen segments, indexed
logscope adb stop live_3f9c0a1b2c4d5e6f
```

A one-off dump is captured like any command: `logscope adb dump --serial emulator-5554`, or `logscope run -- adb logcat -d -v threadtime`.
