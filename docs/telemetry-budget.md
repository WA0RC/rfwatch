# Telemetry budget (NFR-5, WA0RC LTE)

The WA0RC site (wa0rc5070) reaches vm01 over metered LTE. Off-site shipping has a budget of **300 MB per 30-day
cycle**, and after the 2026-11-17 trim the station already used about **280 MB** of it (261 MB measured on the Wyse's
`tailscale0` plus WireGuard overhead; vault note "WA0RC off-site observability"). That leaves **about 20 MB/month**
for both RFWatch monitors. This page measures what RFWatch produces and says which export path fits.

Short answer: send **events only** to vm01, through the site Alloy's existing 5-minute Loki batches, without
`rf_start`. That's about **8 MB/month for both WA0RC monitors**, or 14 MB at the home bed's traffic. Metrics stay on
the station: the Wyse Prometheus scrapes `/metrics` on the LAN, and no RFWatch series cross the LTE link by default.

## How this was measured

- **Source:** the two live home monitors on ferro-pi5, read with GET requests only:
  `ferro-pi5` (DMR, 438.650, `:8090`) and `ferro-2w` (YSF, 438.750, `:8091`). Both ran from 2026-12-20 00:02 CST, so
  the window is **5.2 h (00:02-05:15 CST, overnight)**, not 8 h. Daytime KC Wide bridge traffic is probably heavier, so
  treat the home figures as a typical night rather than a peak.
- **Events:** `/api/v1/history?since=now-8h&channel=*` (every row in the window; nothing was evicted or truncated).
  History doesn't keep `rf_start` or `stats`. They're rebuilt from real data instead: one `rf_start` per `rf_end`,
  using its labels, `freq_hz` and `rssi_dbfs`, and one `stats` every 10 min with the single-channel field set.
- **Metrics:** `/metrics` from each instance.
- **Wire models:** each export path is rebuilt byte for byte where possible, then compressed with the codec that path
  really uses:
  - RFWatch's OTLP JSON (`export::logs_body` / `metrics_body`), raw and gzip;
  - Loki push protobuf with snappy, as Alloy's `loki.write` sends it;
  - Prometheus remote-write protobuf with snappy, with `job` and `instance` labels added;
  - the Prometheus text exposition (RFWatch doesn't gzip `/metrics`).
- **Overheads:** each HTTP request that a path *adds* costs about **1 KB**: request and response headers, auth and
  `X-Scope-OrgID`, and about 5 packets of IPv4/TCP + WireGuard/UDP framing. Payload bytes get +9 % for
  packet framing. Payload that rides in requests the site already makes pays only the 9 %.
- **Months** are 30 days. Scripts and raw results: `/opt/data/work/tmp/rfwatch-lte/` on the toolbox (`fetch.py`,
  `analyze.py`, `analyze2.py`, `results*.json`), not in the repo.

## What one monitor produces

### Events per hour and size (home bed, measured)

| Event | ferro-pi5 (DMR) /h | ferro-2w (YSF) /h | Mean JSON line |
|---|---:|---:|---:|
| `rf_end` `call` | 23.2 | 29.7 | 412 / 397 B |
| `rf_end` `cw_id` | 6.5 | 6.5 | 357 B |
| `rf_end` `beacon` | 5.4 | – | 326 B |
| `rf_end` `carrier` | – | 0.4 | 325 B |
| `cw_id` | 6.7 | 6.7 | 223 B |
| `call` (decode without a carrier) | 0.2 | 0.4 | 240 B |
| `id_overdue` + `id_ok` | 3.4 | 2.4 | 268 B |
| `rf_start` (rebuilt) | 35.1 | 36.6 | 199 B |
| `stats` (rebuilt) | 6 | 6 | 350 B |
| **Total** | **86.5** | **88.6** | ~290 B average |

That's about 2 100 events, or **620 KB of raw JSON, per monitor per day**, and **18 MB/month** before compression.
`rf_start` makes up 40 % of the events but only 28 % of the bytes, and `rf_end` carries the same `start` anyway.

The `id_overdue`/`id_ok` pairs on ferro-pi5 (41 a day each) are the CW learner flapping: it learned 486 s against a
configured 600 s. That's a learner/config matter, not a budget one. It costs about 0.3 MB/month. Decision 38
(#11) makes the learner defer the ID while the channel is busy; the overnight replay drops to 2-3 a rig in 5 h.

### Metrics

| | ferro-pi5 | ferro-2w |
|---|---:|---:|
| Series on `/metrics` | 32 | 27 |
| Prometheus text per scrape | 5.6 KB (1.3 KB gzip; RFWatch serves it uncompressed) | 5.0 KB (1.2 KB gzip) |
| One OTLP metrics push (JSON as RFWatch sends it) | 9.3 KB (0.86 KB gzip) | 8.2 KB (0.82 KB gzip) |
| One remote-write sample of every series (snappy) | 1.1 KB | 1.0 KB |

A WA0RC monitor has one channel and no ground-truth feed yet, so it has about 27-30 series. The ground-truth series
come later, with the Loki and BM correlators.

## Monthly volume per monitor, by export path

### Events

| Path | Kinds | Home pi5 | Home 2w | WA0RC-B (model) | KD0JWD (model) |
|---|---|---:|---:|---:|---:|
| Raw JSON (stdout, for scale) | all | 18.2 | 18.6 | 6.8 | 7.3 |
| **Site Alloy → vm01 Loki, existing 5-min batches** | all | 8.2 | 7.7 | 4.4 | 4.5 |
| **same** | **no `rf_start`** | **7.1** | **6.7** | **4.0** | **4.1** |
| Own Loki push per 5 s batch (new requests) | all | 71.6 | 65.1 | 29.8 | 29.7 |
| same | no `rf_start` | 47.5 | 49.8 | 18.9 | 18.9 |
| RFWatch OTLP straight to vm01 (JSON, uncompressed, one request per 5 s batch) | all | ~107 | ~99 | – | – |

All figures are MB/month. Snappy only gets 1.4-2.6× on these lines, because every event repeats its own field names
and labels. Batching is what really matters: the same events cost 4-9× more when each 5 s batch pays its own request.

### Metrics

| Interval | Prometheus scrape over the WAN (text) | RFWatch OTLP push (JSON) | same, if gzipped | Remote-write, all ~30 series, 5-min batches | Remote-write, 10-series allowlist |
|---:|---:|---:|---:|---:|---:|
| 15 s | 1 130-1 245 | 1 420-1 610 | 310-320 | 61-71 | 24-26 |
| 30 s | 570-620 | 710-810 | 155-160 | 35-40 | 14-15 |
| 60 s | 285-310 | 355-405 | 77-81 | 21-24 | 9-10 (**2-5** scaled) |
| 300 s | 57-62 | 71-81 | 15-16 | 11-12 | 5 |

All figures are MB/month per monitor. The remote-write model uses random sample values, so snappy can't compress
them, which makes it an upper bound. The site's measured remote-write rate (52 B/s for 300-600 allowlisted series at a
60 s scrape) works out to 0.2-0.45 MB per series per month. That gives the "scaled" 2-5 MB for 10 series.
The 10-series allowlist is:
- `sdr_up`, `decoder_up`, `decoder_enabled`;
- `adc_samples_total`, `adc_clipped_total`;
- `noise_floor_dbfs`;
- `airtime_seconds_total`;
- `last_heard_timestamp_seconds`;
- `id_overdue`;
- `transmissions_total`, which has two or three series by kind.

## WA0RC estimate (assumptions)

The two WA0RC rows above come from simulated three-day streams. They use the home bed's field sets and sizes,
relabelled for the site:

- **WA0RC-B (D-Star 442.525):** 300 transmissions a day (the scope note says "a few hundred"), each 2-40 s long, with
  `my`/`ur` in place of DMR IDs, and no CW ID (`id.cw = false`).
- **KD0JWD (DMR 145.230, XPR 8300 on BrandMeister):** 200 transmissions a day, plus an analog CW ID 4 times an hour
  (96 a day). That's the worst case. Whether the XPR sends a CWID at all is unknown, and the learner finds out.
- **Both:** `stats` every 10 min (144 a day). A few `id_*` and `gt_*` events a day are left out (under 0.1 MB).

Each WA0RC repeater produces about a third of a home hotspot's events. Even at **home-bed traffic** (about 900
transmissions a day per repeater), the batched, filtered feed is about **7 MB per monitor**.

## Budget

| Item | MB/month |
|---|---:|
| Station shipping today (measured 2026-11-17, incl. WireGuard) | ~280 |
| RFWatch events, both monitors, no `rf_start`, 5-min batches (WA0RC estimate) | **~8** |
| Same at home-bed traffic (busy case) | ~14 |
| Optional: 10-series metric allowlist at 60 s, both monitors | +4-10 |
| Event log for analyze mode (`[record]`, decision 39): local files only | 0 |
| `rfwatch analyze --remote` over Tailscale, both monitors, weekly (10-40 kB per report) | <0.5 |
| **Total with events only** | **~288 (busy: ~294)** |

Events alone fit, with little room to spare. The allowlisted metrics only fit on a quiet month, or after something
else is trimmed. The scope's earlier guess ("under 10 MB/month") holds for events. Whether to raise the budget is
still an open decision (Derek's to make).

## Recommendation

0. **Analyze mode adds nothing to the link by default.** The event log (`[record]`) is written on the Wyse (about
   2 MB per monitor per week at the WA0RC estimate; host-prep section 10). Its extra snapshot fields stay in the
   files, and stdout/OTLP `stats` keep their field set. Look at it with `rfwatch analyze` on site, or with
   `rfwatch analyze --url ... --remote`, which fetches only the finished report. Don't pull the raw log
   (`--url` without `--remote` pulls `/api/v1/history`, up to 20 000 events, about 8 MB) over LTE.

1. **Off site, events only, via the site Alloy.** Point `export.otlp_endpoint` at the Wyse Alloy's OTLP/HTTP receiver.
   Forward those logs to vm01 through the existing `loki.write` with its 5-minute batches. RFWatch then adds bytes to
   requests the site already sends, not requests of its own. Never send RFWatch's own OTLP across the LTE link: it is
   uncompressed JSON, one request per 5 s batch, on a new connection each time.
2. **Leave `rf_start` out of the off-site feed** with `export.otlp_events` (decision 35). The examples list every
   event kind except `rf_start`. This saves 10-25 %, and `rf_end` carries the `start` time anyway.
3. **Keep `stats`.** At 144 a day (~0.9 MB/month compressed per monitor), they are the heartbeat that lets vm01 tell
   "quiet repeater" from "monitor gone". They also carry `sdr_up`, the floor, clipping and `decoder_up`, so the
   off-site "monitor not reporting", SDR-fault and noise-floor alerts can run on Loki without any metrics.
4. **Metrics stay local.** The Wyse Prometheus scrapes `:8090`/`:8091` every 15 s on the LAN, which costs nothing on
   LTE. Set `export.otlp_metrics = false` (decision 35). The collector then only has to accept logs, and the same series
   don't also arrive in a second copy over OTLP. Prometheus scraping over the WAN (285-1 245 MB) and direct OTLP metric
   pushes (155-1 610 MB) are both out.
5. **If vm01 needs RFWatch graphs later:** add the 10-series allowlist to Alloy's existing 60 s off-site scrape
   (+2-5 MB per monitor). Turn off remote-write metadata (`metadata_config { send = false }`) if it isn't already off.
   Do this only after the re-measure below shows headroom.
6. **Don't ship the rfwatch containers' Docker logs.** The site Alloy fans every container's Docker logs (`job=docker`)
   out to vm01. Those logs would ship every event a second time, plus RFWatch's and DSD-neo's own log lines, whose
   volume isn't measured. Keep `job=docker` for `rfwatch-*` local only.
7. **Re-measure after commissioning.** Measure `tailscale0` bytes for 60 minutes the same way as on 2026-11-17, with
   the monitors on and then off. Expect about 3 B/s for both monitors together.

`deploy/wa0rc5070/` has the compose draft, the Alloy and Prometheus snippets, and the commissioning steps.
