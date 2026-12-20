# Data format

These names are an interface: the Grafana boards and alert rules depend on them. Change one only with a decision
(`decisions.md`) and a migration note here.

## Events

One JSON object per line on stdout (Docker logs → Alloy → Loki), the same object as the body of each OTLP log
record, and the same rows in `/api/v1/heard` and the SSE `event` stream.

Common fields: `ts` (RFC 3339 UTC), `event`, `app` = `rfwatch`, `station`, `site`, `mode`, `source` = `rf-monitor`.

| `event` | When | Fields |
|---|---|---|
| `rf_start` | A carrier opened | `freq_hz`, `rssi_dbfs` |
| `rf_end` | A transmission ended (after the decoder had its chance) | `kind` (`call` / `cw_id` / `beacon` / `carrier`), `start`, `dur` (s), `freq_hz`, `rssi_dbfs` (mean), `peak_dbfs`, `floor_dbfs`, `snr_db` (peak − floor), `cfo_hz`; decoded: `src_id`, `dst_id`, `slot` (0 = TS1), `cc`, `protocol`, `crc_err`, and `src`/`dst` (YSF, M17) or `my`/`ur` (D-Star); CW: `cw_text`, `cw_match` |
| `call` | DSD-neo decoded a call while no carrier was detected (weak signal) | the decoded fields above |
| `cw_id` | A plausible CW message was decoded (implausible decodes, e.g. from 4FSK, are dropped and logged at debug) | `text`, `match` (contains `station.callsign`), `wpm`, `pitch_hz`, `dur` |
| `id_overdue` / `id_ok` | An ID kind became overdue / recovered | `id_kind` (`cw`, `beacon`), `expected`, `late_s`, `period_s`, `id_mode` |
| `stats` | Every 10 min, and on SDR up/down (`change` = `sdr_up` / `sdr_down`) | `sdr_up`, `decoder_up`, `samples`, `clip_ppm`, `floor_dbfs`, `stream_lag_s`, `transmissions`, `dropped_chunks` |

Example:

```json
{"ts":"2026-12-19T12:17:17.596Z","event":"rf_end","app":"rfwatch","station":"ferro-pi5","site":"home","mode":"dmr","source":"rf-monitor","cc":1,"cfo_hz":179.4,"dst_id":313136,"dur":3.5,"floor_dbfs":-50.1,"freq_hz":438650000,"kind":"call","peak_dbfs":-7.9,"rssi_dbfs":-8.0,"slot":1,"snr_db":42.2,"src_id":3192577,"start":"2026-12-19T12:17:14.086Z"}
```

## Metrics

Labels on every series: `station`, `site` (OTLP: resource attributes). Counters end in `_total` in Prometheus.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `rfwatch_sdr_up` | gauge | | 1 while IQ arrives |
| `rfwatch_decoder_up` | gauge | | 1 while DSD-neo runs and its API is connected |
| `rfwatch_carrier_active` | gauge | | 1 during a carrier |
| `rfwatch_noise_floor_dbfs` | gauge | | channel noise floor |
| `rfwatch_channel_power_dbfs` | gauge | | channel power, last 10 ms |
| `rfwatch_cfo_hz` | gauge | | frequency offset of the current carrier |
| `rfwatch_adc_clip_ratio` | gauge | | share of ADC samples at the rails (overload): clipped I/Q components / (2 × samples); per-format thresholds in [architecture](architecture.md#data-flow-details) |
| `rfwatch_stream_lag_seconds` | gauge | | wall minus stream time (sample loss) |
| `rfwatch_last_heard_timestamp_seconds` | gauge | | Unix time of the last carrier |
| `rfwatch_airtime_seconds_total` | counter | | carrier seconds heard |
| `rfwatch_transmissions_total` | counter | `kind` | transmissions by kind |
| `rfwatch_id_overdue` | gauge | `id_kind` | 1 when overdue |
| `rfwatch_id_confidence` | gauge | `id_kind` | 0-1 |
| `rfwatch_id_period_seconds` | gauge | `id_kind` | period in force |
| `rfwatch_id_last_timestamp_seconds` | gauge | `id_kind` | last ID |
| `rfwatch_id_expected_next_timestamp_seconds` | gauge | `id_kind` | next ID due |

## Query examples

```logql
# Last heard on RF, all monitors
{app="rfwatch"} | json | event="rf_end"

# D-Star: what the gateway sent to RF but the monitor didn't hear (per minute, join in Grafana)
sum(count_over_time({app="rfwatch", station="WA0RC-B"} | json | event="rf_end" [1m]))
```

```promql
# Transmitter silent while the D-Star gateway is relaying network audio (sketch; FR-16 adds a direct signal)
rfwatch_carrier_active{station="WA0RC-B"} == 0
# ID overdue, only when the monitor itself is healthy
max by (station, id_kind) (rfwatch_id_overdue) == 1 and on (station) rfwatch_sdr_up == 1
# Time until the next ID
rfwatch_id_expected_next_timestamp_seconds - time()
```
