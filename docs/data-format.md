# Data format

These names are an interface: the Grafana boards and alert rules depend on them. Change one only with a decision
(`decisions.md`) and a migration note here. The board and rules kept in this repo are in
[`deploy/observability`](../deploy/observability/README.md); CI fails if they use a metric this page doesn't list.

## Events

One JSON object per line on stdout (Docker logs → Alloy → Loki), the same object as the body of each OTLP log
record (only the kinds listed in `export.otlp_events`, when it is set; decision 35), and the same rows in
`/api/v1/heard` and the SSE `event` stream.

Common fields: `ts` (RFC 3339 UTC), `event`, `app` = `rfwatch`, `station`, `channel`, `site`, `mode`, `source` = `rf-monitor`.

`channel` is the configured channel name on every per-channel event (`rf_start`, `rf_end`, `call`, `cw_id`,
`id_overdue`, `id_ok`, `id_gap`, `id_gap_end`; also `gt_missing`/`gt_unexpected`, which belong to the channel whose ground-truth feed
judged them, decision 30). A single `[channel]`
table is named after `station.name` unless it sets `name`, so single-channel output gains this one field and loses
none. Stream events (`stats`) have no `channel`, and their `mode` is the channels' common mode or `mixed`
(decision 28).

| `event` | When | Fields |
|---|---|---|
| `rf_start` | A carrier opened | `freq_hz`, `rssi_dbfs` |
| `rf_end` | A transmission ended (after the decoder had its chance) | `kind` (`call` / `cw_id` / `beacon` / `carrier`), `start`, `dur` (s), `freq_hz`, `rssi_dbfs` (mean), `peak_dbfs`, `floor_dbfs`, `snr_db` (peak − floor), `cfo_hz`; decoded: `src_id`, `dst_id`, `slot` (0 = TS1), `cc`, `protocol`, `crc_err`, and `src`/`dst` (YSF, M17) or `my`/`ur` (D-Star), `rpt1`/`rpt2` (D-Star RPT1/RPT2 as sent, e.g. `WA0RC  B`; YSF uplink/downlink; from a DSD-neo with RFWatch's patch, decision 40), `alias` (talker alias, DMR/P25); with `id.inband_id` on, `inband_field` (the field that named the station: the transmission is an `inband` ID); CW: `cw_text`, `cw_match` |
| `call` | DSD-neo decoded a call while no carrier was detected (weak signal) | the decoded fields above |
| `cw_id` | A plausible CW message was decoded (implausible decodes, e.g. from 4FSK, are dropped and logged at debug) | `text`, `match` (contains `station.callsign`), `wpm`, `pitch_hz`, `dur` |
| `id_overdue` / `id_ok` | An ID kind became overdue / recovered | `id_kind` (`cw`, `beacon`; never `inband`, which is never due), `expected`, `late_s`, `period_s`, `id_mode`, `pattern` (once learned), `after_traffic_s` (when steady; decision 38) |
| `id_gap` | A transmission ended more than `id.max_tx_without_id_s` (default 600 s, Part 97.119(a)) after the clock start of the current communication; once per communication (decision 37). `ts` is that transmission's end; a carrier still on the air counts once it has been up 30 s, with `ts` = the moment it crossed the limit (decision 45). The clock starts at the last ID when the communication began within `id.id_gap_idle_s` of it, else at the communication's first transmission (`clock_from`) | `since_id_s` (end minus clock start), `limit_s`, `last_id`, `last_id_kind` (`cw`, `cw_unmatched`, `beacon`, `inband`; both absent before the first ID since start-up), `clock_start`, `clock_from` (`id` / `run_start`), `run_start` (first transmission after the ID), `tx_start`, `transmissions` and `airtime_s` (since the ID, this one included, up to `ts`), `on_air` (`true`: sent while that carrier was still up, decision 45) |
| `id_gap_end` | The communication of an `id_gap` ended: an ID came (`ts` = the ID) or the channel was idle for `id.id_gap_idle_s` (`ts` = last end + idle) | `reason` (`id` / `idle`), `id_kind` (with `reason = id`), `since_id_s` (ID minus clock start; for `idle`, the worst reading), `max_since_id_s` (worst transmission end), `limit_s`, `clock_start`, `clock_from`, `run_start`, `last_tx_end`, `transmissions`, `over_limit_transmissions`, `airtime_s` |
| `gt_missing` | The station reported a transmission (FerroSpot: a network call, or an RF call it repeats while duplex) and no carrier overlapped it within ± `groundtruth.tolerance_ms`. Judged tolerance + 1 s after its end, only if the SDR was up from its start (decision 23) | `gt_source` (`ferrospot-sse`), `gt_kind` (`network_call` / `rf_repeat`), `expected` (start, station clock), `dur` (s), `fs_mode` (FerroSpot's mode: `DMR`, `YSF`, …), `slot`, `from`, `to`, `tolerance_s`. `ts` is the expected end |
| `gt_unexpected` | A `call` or `carrier` transmission that no station report overlaps (any FerroSpot call, also an RF call it did not repeat). Same delay; only if the ground-truth stream was up from before it. `cw_id` and `beacon` transmissions are never unexpected (FerroSpot does not report them) | `gt_source`, `rf_kind` (`call` / `carrier`), `start`, `dur`, `tolerance_s`. `ts` is the end |
| `stats` | Every 10 min, and on SDR up/down (`change` = `sdr_up` / `sdr_down`) | per stream: `sdr_up`, `samples`, `clip_ppm`, `stream_lag_s`, `dropped_chunks`; per channel: `channels` = `{ "<name>": { "decoder_up", "floor_dbfs", "transmissions" } }`. Single-channel configs also keep `decoder_up`, `floor_dbfs` and `transmissions` at the top level |

Example:

```json
{"ts":"2026-12-19T12:17:17.596Z","event":"rf_end","app":"rfwatch","station":"ferro-pi5","channel":"ferro-pi5","site":"home","mode":"dmr","source":"rf-monitor","cc":1,"cfo_hz":179.4,"dst_id":313136,"dur":3.5,"floor_dbfs":-50.1,"freq_hz":438650000,"kind":"call","peak_dbfs":-7.9,"rssi_dbfs":-8.0,"slot":1,"snr_db":42.2,"src_id":3192577,"start":"2026-12-19T12:17:14.086Z"}
```

## Metrics

Labels on every series: `station`, `site` (OTLP: resource attributes). Per-channel series also carry `channel` (the
configured name; single `[channel]` configs: `station.name`). `station` is the monitor instance (one receiver, one
IQ stream) and `channel` the watched hotspot or repeater (decision 44), so per-channel alerts and panels group by
both. Counters end in `_total` in Prometheus.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `rfwatch_sdr_up` | gauge | | 1 while IQ arrives |
| `rfwatch_channel_info` | gauge | `channel`, `freq_hz`, `mode` | 1 per configured channel |
| `rfwatch_decoder_up` | gauge | `channel` | 1 while that channel's DSD-neo runs and its API is connected; only on channels that run a decoder (digital mode, decoder on) |
| `rfwatch_decoder_enabled` | gauge | `channel` | 1 on a channel that runs a decoder (digital mode and decoder on), 0 otherwise; on every channel, fixed by the config. Join on it (`on (station, site, channel)`) to tell "decoder down" from "no decoder here" (issue #44, decision 31) |
| `rfwatch_carrier_active` | gauge | `channel` | 1 during a carrier |
| `rfwatch_carrier_duration_seconds` | gauge | `channel` | seconds the current carrier has been on, 0 when idle |
| `rfwatch_carrier_undecoded_seconds` | gauge | `channel` | seconds of the current carrier since its last decode, or since its start when nothing decoded; 0 when idle. On every channel: equal to `rfwatch_carrier_duration_seconds` where nothing decodes (FM, decoder off or down). The stuck-carrier signal: a duplex hotspot keeps one carrier up through a busy talkgroup, but each network call decodes and restarts it (decision 42, #64) |
| `rfwatch_noise_floor_dbfs` | gauge | `channel` | channel noise floor |
| `rfwatch_channel_power_dbfs` | gauge | `channel` | channel power, last 10 ms |
| `rfwatch_cfo_hz` | gauge | `channel` | frequency offset of the current carrier |
| `rfwatch_adc_clip_ratio` | gauge | | share of ADC samples at the rails (overload): clipped I/Q components / (2 × samples); per-format thresholds in [architecture](architecture.md#data-flow-details). Per stream: all channels share the ADC. Cumulative since the stream started (each SDR (re)connect), so it reacts slowly; alert and graph on the counters below |
| `rfwatch_adc_samples_total` | counter | | complex IQ samples received from the ADC, since RFWatch started (survives SDR reconnects). Per stream, present from start-up (0 before the first sample) |
| `rfwatch_adc_clipped_total` | counter | | I/Q components received at the rails (up to two per sample), same thresholds and scope as `rfwatch_adc_clip_ratio`. Clipped share over a window: `rate(rfwatch_adc_clipped_total[15m]) / (2 * rate(rfwatch_adc_samples_total[15m]))` (issue #44, decision 31) |
| `rfwatch_stream_lag_seconds` | gauge | | wall minus stream time (sample loss) |
| `rfwatch_sdr_ppm_correction` | gauge | | frequency correction in force, ppm: `sdr.ppm` (sent to the tuner) plus `sdr.ppm_fine` (applied in the channel mixers, decision 33) |
| `rfwatch_sdr_gain_db` | gauge | | tuner gain in use: `sdr.gain_db` snapped to the nearest step the tuner supports; for `soapy`, the overall gain the driver reports (SDRplay: IFGR + RFGR, two reductions added, not a gain; absent with AGC, file sources, or before the source first connects) |
| `rfwatch_last_heard_timestamp_seconds` | gauge | `channel` | Unix time of the last carrier |
| `rfwatch_airtime_seconds_total` | counter | `channel` | carrier seconds heard |
| `rfwatch_transmissions_total` | counter | `channel`, `kind` | transmissions by kind |
| `rfwatch_id_overdue` | gauge | `channel`, `id_kind` | 1 when overdue |
| `rfwatch_id_confidence` | gauge | `channel`, `id_kind` | 0-1 |
| `rfwatch_id_period_seconds` | gauge | `channel`, `id_kind` | period in force |
| `rfwatch_id_last_timestamp_seconds` | gauge | `channel`, `id_kind` | last ID |
| `rfwatch_id_expected_next_timestamp_seconds` | gauge | `channel`, `id_kind` | next ID due |
| `rfwatch_tx_since_id_seconds` | gauge | `channel` | seconds from the clock start (the last ID, or the start of a new communication) to the end of the latest transmission of the open communication, or to now while a carrier of it is on the air (from 30 s after it came up, unless an ID was heard on it; decision 45); 0 when none is open (no transmission since the ID, or `id.id_gap_idle_s` of silence). Between carriers it changes only at the end of a transmission and at an ID, so `> 600` holds from the moment a transmission crossed 10 min until the ID. Only on channels with the detector on (`id.max_tx_without_id_s > 0`, decision 37) |
| `rfwatch_id_gap_total` | counter | `channel` | `id_gap` events since start: communications in which a transmission ended past `id.max_tx_without_id_s`. Same channels |
| `rfwatch_groundtruth_up` | gauge | `channel` | 1 while that channel's ground-truth stream is connected. This and the next two only exist for channels with a feed (`[channel.groundtruth]`, or `[groundtruth]` on a single channel; decision 30) |
| `rfwatch_groundtruth_events_total` | counter | `channel`, `result` (`matched` / `missing` / `unexpected`) | station TX reports heard on RF, station TX reports not heard (`gt_missing`), carriers no report explains (`gt_unexpected`) |
| `rfwatch_groundtruth_clock_offset_seconds` | gauge | `channel` | station clock minus RFWatch's, from the last FerroSpot heartbeat (includes the network delay); absent until one arrived. Keep it well inside the tolerance |

**Migration (decision 28, issue #28).** No metric or event was renamed or removed. The `channel` label was added to
the per-channel series above (`rfwatch_decoder_up`, `rfwatch_carrier_active`, `rfwatch_carrier_duration_seconds`,
`rfwatch_noise_floor_dbfs`, `rfwatch_channel_power_dbfs`, `rfwatch_cfo_hz`, `rfwatch_last_heard_timestamp_seconds`,
`rfwatch_airtime_seconds_total`, `rfwatch_transmissions_total`, the five `rfwatch_id_*`), and
`rfwatch_channel_info` is new. Existing selectors keep matching (`{station="ferro-pi5"}`), but series identity
changes once: graphs show a break and counters start a new series at the upgrade. On multi-channel monitors, joins
between two per-channel metrics need `on (station, channel)`; a join with a per-stream metric (`rfwatch_sdr_up`)
keeps `on (station)`. `rfwatch_decoder_up` now only exists on channels that run a decoder: an FM or
`decoder = false` channel no longer exports a constant 0 (`max by (station)` keeps the old meaning). Dashboards add a
`channel` variable. Events gain the `channel` field; `stats` moves
`decoder_up`, `floor_dbfs` and `transmissions` under `channels` (kept at the top level for single-channel configs).

**Migration (decision 30).** Ground truth is correlated per channel, so the three `rfwatch_groundtruth_*` series
gain the `channel` label too (one more series identity break, same rules as above; the shipped alert rules joined `on
(station, site)` and kept working; since decision 44 the ground-truth stream gate joins `on (station, site,
channel)`). Nothing else changed in the metrics.

**Additions (decision 31, issue #44).** `rfwatch_decoder_enabled`, `rfwatch_adc_samples_total` and
`rfwatch_adc_clipped_total` are new; nothing was renamed, relabelled or changed in meaning (`rfwatch_channel_info`
keeps its labels and `rfwatch_adc_clip_ratio` stays cumulative per stream). The shipped `RFWatchDecoderDown` and
`RFWatchADCClipping` rules use the new series, so they need an image with them: on an older image those two rules
stay silent.

**Additions (decision 37).** `rfwatch_tx_since_id_seconds` and `rfwatch_id_gap_total` (per channel, `channel` label as
in decision 28) and the `id_gap` / `id_gap_end` events are new; nothing was renamed or changed in meaning. The
`RFWatchTxWithoutId` rule uses the gauge, so it stays silent on an older image.

**Change (decision 45, #80).** `rfwatch_tx_since_id_seconds` and `tx_since_id.since_id_s` also run while a carrier
of the open communication is on the air, and `id_gap` can come before that carrier's `rf_end`. New fields `id_gap`
`on_air` and `tx_since_id.on_air`; nothing renamed. On an older image a long carrier shows only at its end.

**Additions (decision 40).** `rf_end` / `call` fields `rpt1`, `rpt2`, `alias` and `inband_field`; the ID kind
`inband` (`/api/v1/ids` `ids.inband`, `/api/v1/status` `ids.inband` and the `id_kind="inband"` series of the
`rfwatch_id_*` gauges, the last two only where `id.inband_id` is on); the pattern `per_transmission`; `inband` in
`tx_since_id.id_kinds`, `last_id_kind` and `id_kind`. Nothing was renamed or changed in meaning. `rpt1`/`rpt2` need
the image's patched DSD-neo (`patches/dsd-neo`); with a stock DSD-neo they are absent.

**Additions (decision 42, #64).** The gauge `rfwatch_carrier_undecoded_seconds` (per channel) and, in
`/api/v1/status` `on_air`, `last_decode` (RFC 3339, `null` before the carrier's first decode) and `undecoded_s` (the
gauge's value). Nothing was renamed or changed in meaning. `RFWatchStuckCarrier` now fires on the new gauge, with the
old duration rule for monitors that don't export it yet and a 30 min backstop on the duration.

`/api/v1/status` has a `groundtruth` object for the selected channel (`null` when it has no feed): `source`, `url`, `up`, `up_since`, `message` (why
the stream is down), `broker_connected` (FerroSpot's MQTT feed), `duplex`, `tolerance_s`, `clock_offset_s`,
`active` (expected calls in progress), `pending` (expected, not yet matched), `matched`, `missing`, `unexpected`,
`bad_events` (unreadable stream events). Each entry of `status.channels` and `/api/v1/channels` carries a short
`groundtruth` (`up`, `matched`, `missing`, `unexpected`, or `null`).

## Query API

Read-only JSON for checks that start after the fact (e.g. FerroSpot's test bed: "was the ID heard since the image
update?", "any carrier over 180 s with no decoded call?"). Times in requests are RFC 3339 (`2026-12-19T20:00:00Z`,
`2026-12-19T14:00:00-06:00`) or Unix seconds (`1798200000.5`); times in responses are RFC 3339 UTC. A bad or unknown
parameter returns HTTP 400 with `{"error": "..."}`.

### Channels (`?channel=`)

`/api/v1/status`, `/heard`, `/history`, `/ids`, `/rf`, `/signal` and the SSE `/events` take `channel=<name>` (a
configured name, as in the `channel` label). Without it they answer for the **first** channel, so a single-channel
client sees exactly what it saw before. `heard`, `history` and `events` also take `channel=*` for every channel
(rows carry `channel`; `events` then sends the first channel's `status`). An unknown name, an empty value, or `*`
on another route is a 400 `{"error": "unknown channel 'x' (channels: a, b)"}`. Events without a channel (none of
the kept kinds today) pass every filter. `heard` and `history` answers add `channel` (the name, or `*`). Decision 29.

### `GET /api/v1/channels`

`{station, default, now, channels: [...]}`: `default` is the channel answered without `?channel=` (the first), and
`channels` lists every channel in config order, the same objects as `status.channels`:

| Field | Meaning |
|---|---|
| `name`, `freq_hz`, `offset_hz`, `mode` | configuration (`offset_hz` = `freq_hz − sdr.center_hz`) |
| `fine_correction_hz` | software mixer shift from `sdr.ppm_fine` at this channel, `-ppm_fine × freq_hz / 10⁶` (0 when unset; decision 33) |
| `state` | `on_air` (a carrier is open), `idle`, or `sdr_down` (the stream is down) |
| `carrier`, `floor_dbfs`, `power_dbfs`, `cfo_hz` | the receiver's last readings |
| `decoder` | `{enabled, up}` |
| `last_heard`, `last_heard_ago_s` | last carrier or decode |
| `transmissions`, `airtime_s` | counters since start |
| `groundtruth` | `{up, matched, missing, unexpected}`, or `null` without a feed |

### `GET /api/v1/history`

The events above, kept in memory: `rf_end`, `cw_id`, `call`, `id_overdue`, `id_ok`, `gt_missing`, `gt_unexpected`,
`id_gap`, `id_gap_end` (not `rf_start` or `stats`). The
ring holds `web.query_history` events (default 20 000, 100-200 000; about 1 KB each), so retention depends on traffic.
Nothing survives a restart; `[record]` keeps a durable log for `rfwatch analyze` (decision 39).

| Parameter | Meaning |
|---|---|
| `since` | events with `ts >= since` |
| `until` | events with `ts < until` (must not be before `since`) |
| `kind` | comma list of `call`, `cw_id`, `beacon`, `carrier`, `id`, `gt_missing`, `gt_unexpected`, `id_gap`. `rf_end` matches its `kind`; the `cw_id`, `call`, `gt_missing` and `gt_unexpected` events match their own name; `id_overdue` / `id_ok` match `id`; `id_gap` / `id_gap_end` match `id_gap`. `/api/v1/rf` rejects `id`, `id_gap` and the `gt_` kinds |
| `min_dur_s` | only events with `dur >= min_dur_s` (`rf_end`, `cw_id`, `gt_missing`, `gt_unexpected`) |
| `after` | cursor: events with `seq > after`; pass the previous page's `next` |
| `limit` | rows per page, 1-5000, default 500 |
| `channel` | a channel name (default: the first channel) or `*` for all; the cursor is global, so `next` works the same with a filter |

`ts` of an `rf_end` is the end of the transmission (its `start` is a field). Rows are in arrival order, which is time
order except that an `rf_end` can follow the `cw_id` decoded on it.

| Field | Meaning |
|---|---|
| `rows` | matching events, oldest first: the event object as on stdout plus `seq` |
| `count` | rows in this page |
| `next` | `seq` to pass as `after` for the next page; `null` when this is the last page |
| `oldest` | `ts` of the oldest event still kept (`null` if none) |
| `oldest_seq` | its `seq` |
| `retained`, `capacity` | events kept now, ring size |
| `dropped` | events evicted since start |
| `truncated` | `true` when events were evicted and the window reaches before `oldest` (no `since`, or `since < oldest`), or the cursor's next event was evicted. The answer is then incomplete |
| `now` | server time |

Unidentified carriers since T: `?since=T&kind=carrier&min_dur_s=180`. Ground-truth mismatches since T:
`?since=T&kind=gt_missing,gt_unexpected`. Transmitting without an ID since T: `?since=T&kind=id_gap`.

### `GET /api/v1/analysis`

`rfwatch analyze` run by the instance on its own event log (decision 39). The answer is `{"report": <the --json report>, "text": "<the human report>"}`, usually 10-40 kB, so a site on a metered link can be checked over Tailscale without pulling its events (`rfwatch analyze --url http://host:8090 --remote`). One analysis runs at a time (HTTP 429 otherwise). HTTP 404 when `[record]` is off.

| Parameter | Meaning |
|---|---|
| `days` | only the last N days (0-400); default: everything in the log |

### `GET /api/v1/ids`

`{station, channel, callsign, now, ids: {cw: {...}, beacon: {...}, inband: {...}}, tx_since_id: {...}}` for the
selected channel (`?channel=`). All three kinds are always present (`inband` since decision 40).

| Field | Meaning |
|---|---|
| `enabled` | the kind is detected on this channel (`id.cw`; `id.beacon` on DMR; `id.inband_id` not `off`, with the decoder on) |
| `count` | IDs heard since start (CW: matched only) |
| `last`, `last_ago_s` | last ID |
| `period_s` | period in force (configured, else learned) |
| `learned_period_s` | learned period, also when a configured one is in force |
| `configured_period_s` | `id.expected_interval_s`, `null` when 0 (learn) |
| `id_mode` | `learning` / `periodic` / `activity_triggered` / `configured` (as `mode` in `/status`); a `deferred` station shows `periodic` |
| `pattern` | learned ID pattern (decision 38), also when a configured period is in force: `periodic` (steady period, traffic or not), `activity` (only after traffic), `deferred` (a period while idle, held while busy and sent a steady delay after traffic: MMDVMHost's CW ID); `per_transmission` (`inband` only: the ID rides in each transmission's header, never due and never overdue; `id_mode` `activity_triggered`, decision 40); `null` while learning |
| `after_traffic_s` | learned delay from the end of the last transmission to the ID, when steady (always for `deferred`); else `null` |
| `hidden_gaps` | long gaps (over 1.2 periods and over period + tolerance) explained by an ID sent inside the traffic on the air when it fell due, the period restarting at that traffic's end (decision 41); counted for `periodic` and `activity` without a steady `after_traffic_s`, else 0 |
| `confidence` | 0-1 |
| `expected_next`, `expected_in_s` | next ID due (`null` when none is due). With a steady `after_traffic_s`: the later of `last + period_s` and the end of traffic since the last ID + `after_traffic_s` (`now` while a carrier is on). Otherwise `last + period_s`, moved to a carrier's end + `period_s` whenever a carrier is on the air within 10 s of it, as often as it takes (decision 41) |
| `tolerance_s` | allowed lateness in force: from the spread of gaps (configured: `id.grace_s`); when the ID is due after traffic, at least the longest after-traffic delay seen minus the usual one (up to that delay again) |
| `overdue`, `late_s` | as `rfwatch_id_overdue`; seconds past `expected_next + tolerance`. A `beacon` is not overdue while a carrier that began by then may still turn out to be it (beacon-length so far, or in the decode wait after a beacon-length end; decision 43) |
| `last_decode` (`cw`, `inband`) | `cw`: last plausible CW decode, matched or not: `ts`, `text`, `wpm`, `pitch_hz`, `match`. `inband`: last transmission whose header named the station: `ts` (its start), `field` (`rpt1`, `rpt2`, `my`, `src`, `alias`), `value` as decoded. `null` if none |
| `inband_id`, `fields` (`inband` only) | `id.inband_id` in force (`off`, `dstar_rpt`, `callsign`) and the event fields it reads |

`/api/v1/status` `ids.<kind>` carries `pattern`, `after_traffic_s` and `hidden_gaps` too. `overdue` (and `rfwatch_id_overdue`) asks
"was the channel idle long enough that an ID was due, and none came?"; transmitting too long without an ID is
`tx_since_id` / `id_gap`, a separate detector.

`tx_since_id` (decision 37) is `{"enabled": false}` when the detector is off (`id.max_tx_without_id_s = 0`, or no
ID kind that could reset it), else:

| Field | Meaning |
|---|---|
| `enabled` | `true` |
| `limit_s`, `idle_s` | `id.max_tx_without_id_s`, `id.id_gap_idle_s` |
| `id_kinds` | what resets the clock: `cw` (matched CW), `cw_unmatched` (`id.id_gap_unmatched_cw`), `beacon` (`id.id_gap_beacon`, DMR with beacons on), `inband` (`id.inband_id`: a decoded header naming the station, at the transmission's start, decision 40) |
| `last_id`, `last_id_kind` | the last ID that reset the clock; `null` before the first since start-up |
| `since_id_s` | as `rfwatch_tx_since_id_seconds` (0 with no open communication) |
| `over_limit` | `since_id_s > limit_s` |
| `on_air` | `true` while a carrier on the air counts towards `since_id_s` (decision 45) |
| `gaps` | as `rfwatch_id_gap_total` |
| `run` | the open communication, or `null`: `start`, `clock_start`, `clock_from` (`id` / `run_start`), `last_tx_end`, `transmissions`, `airtime_s`, `over_limit_transmissions`, `max_since_id_s`, `flagged` (an `id_gap` was sent), `ends_in_s` (idle time left before it closes) |

### `GET /api/v1/rf`

Rolling summary of one channel's finished transmissions (the last 500 are kept per channel). Parameters: `n` (1-500,
default 20), `kind` (as for history, without `id`) and `channel`.

| Field | Meaning |
|---|---|
| `freq_hz`, `ppm` | channel frequency and configured `sdr.ppm` correction (whole ppm, sent to the tuner) |
| `ppm_fine`, `fine_correction_hz` | configured `sdr.ppm_fine` (applied in software, decision 33) and its mixer shift at this channel in Hz; `cfo_hz` is already corrected by both |
| `n`, `count` | requested and used transmissions |
| `first`, `last` | end time of the oldest and newest used |
| `cfo_hz`, `rssi_dbfs`, `snr_db` | each `{count, last, median, p95}` (nearest-rank p95 of the signed value, 0.1 rounding). `cfo_hz.count` can be lower when no offset was measured |

## Status `sdr` block

`/api/v1/status` → `sdr` carries the receiver health fields (`up`, `since`, `last_data`, `samples`, `clipped`,
`floor_dbfs`, `power_dbfs`, `carrier`, `cfo_hz`, `stream_lag_s`, `message`; `floor_dbfs`, `power_dbfs`, `carrier`
and `cfo_hz` are the selected channel's, the rest the stream's) and, from the `rtl_tcp` greeting or the SoapySDR
helper's header (decision 24):

| Field | Meaning |
|---|---|
| `tuner` | `rtl_tcp`: `R820T`, `R828D`, `E4000`, `FC0012`, `FC0013`, `FC2580` or `unknown`. `soapy`: the SoapySDR hardware key (`RSPdx`, `HackRF One`, ...). `null` before the first connection and for file sources |
| `driver` | `soapy` only: SoapySDR driver key (`sdrplay`, `hackrf`, `airspy`, `rtlsdr`); otherwise `null` |
| `antenna` | `soapy` only: RX antenna in use; otherwise `null` |
| `iq_format` | `soapy` only: `cu8`, `cs8`, `cs16` or `cf32` as streamed; otherwise `null` |
| `gain_requested_db` | `sdr.gain_db` as configured (`null` = AGC, or `soapy` with per-element `sdr.gains`) |
| `gain_db` | `rtl_tcp`: gain sent to the tuner, the nearest supported step. `soapy`: overall gain the driver reports (SDRplay: the sum of the `IFGR` and `RFGR` reductions, not a gain; read `sdr.gains`). `null` = AGC or not connected |
| `bias_tee` | `true` only when `sdr.bias_tee` is set and RFWatch switched it on |
| `ppm`, `ppm_fine` | frequency correction in force (decision 33): `sdr.ppm` (tuner) and `sdr.ppm_fine` (software); the total is their sum |
| `fine_correction_hz` | the selected channel's software mixer shift, `-ppm_fine × freq_hz / 10⁶` Hz |

## `rfwatch calibrate --json`

One JSON object on stdout (decision 32, [host-prep.md](host-prep.md#9-calibrate-sdrppm-against-a-known-carrier));
logs go to stderr. The exit status is 0 when `ok`, 1 when the measurement was rejected (the object is still printed)
or failed (no IQ, bad options: no object). Frequencies in Hz, `*_ppm` in parts per million. Sign: offsets are
`measured - reference`, the same sign as `cfo_hz`; negative means the dongle hears low (crystal fast).

| Field | Meaning |
|---|---|
| `ok`, `reason` | accepted, or why not (`reason` is `null` when `ok`) |
| `source`, `center_hz`, `sample_rate`, `seconds` | what was measured: `rtl_tcp`/`soapy`/`file`, tuner centre used, rate, seconds analysed |
| `reference_hz` | `--freq` |
| `measured_hz` | carrier frequency as the dongle hears it with the correction in force, `sdr.ppm` and `sdr.ppm_fine` (median of the one-second segments) |
| `offset_hz`, `offset_ppm` | `measured_hz - reference_hz`, and that over `reference_hz` × 10⁶ |
| `applied_ppm` | `sdr.ppm` (or `--ppm`) in force while measuring |
| `applied_ppm_fine` | `sdr.ppm_fine` (or `--ppm-fine`) in force while measuring (software, decision 33) |
| `dongle_ppm` | the dongle's error with no correction: `applied_ppm + applied_ppm_fine - offset_ppm` (positive = crystal fast) |
| `suggested_ppm` | `round(dongle_ppm)`, the `sdr.ppm` to set (integer: `rtl_tcp` takes whole ppm) |
| `suggested_ppm_fine` | `dongle_ppm - suggested_ppm` (4 decimals, \|x\| ≤ 0.5), the `sdr.ppm_fine` to set with it |
| `suggested_config` | the `[sdr]` lines to paste, e.g. `["ppm = 1", "ppm_fine = -0.3626"]` |
| `residual_ppm`, `residual_hz` | `suggested_ppm - dongle_ppm`: the offset still read with only `suggested_ppm` applied (`ppm_fine = 0`), in ppm and at `reference_hz`; `suggested_ppm_fine` (= `-residual_ppm`) removes it |
| `channels` | `[{ "channel", "freq_hz", "residual_hz" }]`: `residual_ppm` at each configured channel, the dongle's share of CFO there without `ppm_fine` (and the mixer shift `ppm_fine` applies there) |
| `snr_db` | carrier over the median noise bin in the search window (11.7 Hz bins) |
| `spread_hz`, `range_hz`, `stderr_hz` | standard deviation, max - min and standard error of the used segment frequencies |
| `segments`, `segments_used` | one-second segments analysed, and those above `--min-snr-db` |
| `second_line_db` | strongest other line in the search window relative to the carrier (≤ 0), `null` if none |
| `dropped_chunks` | IQ chunks the source dropped while measuring (should be 0) |
| `confidence` | `high` (SNR ≥ 25 dB, spread ≤ 0.5 Hz, ≥ 90 % of segments used), `medium` (spread ≤ 1.5 Hz, ≥ 70 %), `low`, or `none` when rejected |

Fields are only ever added. `confidence` covers the measurement, not the reference: a reference that is itself off
moves `offset_hz` with full confidence.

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
# ... per channel on a multi-channel monitor
max by (station, channel, id_kind) (rfwatch_id_overdue) == 1 and on (station) rfwatch_sdr_up == 1
# Time until the next ID
rfwatch_id_expected_next_timestamp_seconds - time()
# Carrier stuck on: nothing decoded on it for 3 min (fires during the TX; decision 42)
rfwatch_carrier_undecoded_seconds > 180
# Hotspot says it transmitted, the monitor heard nothing (FR-16), with both sides healthy
increase(rfwatch_groundtruth_events_total{result="missing"}[15m]) > 0
  and on (station) rfwatch_sdr_up == 1 and on (station) rfwatch_groundtruth_up == 1
```

## Event log (`[record]`, decision 39)

This format is an interface: `rfwatch analyze` and any other reader depend on it.

- Files: `record.dir/events-YYYY-MM-DD.ndjson`, one per UTC day of the event's `ts`. Other files in the directory
  are ignored and never deleted.
- Lines: one event per line, the same object as on stdout (`ts`, `event`, labels, fields). Every event kind except
  `rf_start` is kept; `rf_end` carries `start`. A line cut short by a power loss is ended with a newline at the
  next start, and readers skip lines that don't parse.
- `stats`: stdout's 10-minute `stats` is not logged. The recorder writes its own snapshot every
  `record.stats_interval_s` (default 300 s, and once at start-up): the stdout `stats` fields plus `record: true`,
  `clipped` (clipped I/Q components on this stream connection, with `samples`), `ppm`, `ppm_fine` and per channel
  `power_dbfs`, `carrier`, `cfo_hz` (running value during a carrier, else absent), `airtime_s` (since start).
  `stats` with `change` (`sdr_up` / `sdr_down`) is logged as on stdout. These fields appear only in the log; stdout
  and OTLP `stats` are unchanged.
- Coverage: `analyze` counts the time between consecutive snapshots no further apart than 2.5 times their usual
  spacing as monitored. Larger gaps are outages (restarts, host down), and ID gaps that span one are not ID gaps.
- Size: about 0.3 MB/day for a WA0RC repeater and 0.55 MB/day for a home hotspot (host-prep.md section 10).

## `rfwatch analyze --json`

One object: `generated_from`, `events`, `channels` (one report per channel, by name). Per channel:

| Field | Meaning |
|---|---|
| `coverage` | `first`, `last`, `span_days`, `covered_days`, `basis` (`snapshots` / `assumed` = first to last event), `outages` (`[from, to, seconds]`) |
| `need_more_days` | days still to record before the 7-day minimum (`null` when met) |
| `traffic` | `transmissions` (decoded calls and undecoded carriers over 15 s), `airtime_s`, `per_day`, `duty_pct`, `by_hour` (24) and `by_weekday` (Mon-Sun) buckets of `transmissions`, `airtime_s`, `covered_h`, `duty_pct`, `per_hour`, in `--utc-offset-h` local time; `busiest_hour` |
| `mechanisms` | candidate ID mechanisms: `name` (`cw`, `cw_unmatched`, `inband`, `beacon`, `short_carrier`, `courtesy`), `count`, `per_day`, `class` (`fixed_interval`, `after_activity`, `deferred`, `per_transmission`, `irregular`, `none`), `accepted` (counts as a station ID), `period_s`, distributions `gaps_s`, `idle_gaps_s`, `busy_gaps_s`, `after_traffic_s`, `durations_s` (each `n`, `min`, `p50`, `p90`, `p99`, `max`), the learner's `learned_period_s`, `learned_after_traffic_s`, `learner_confidence`, `detail` (decoded texts, pitch, wpm; for `inband`, `decoded_transmissions`, `share_pct`, `rpt_share_pct` (RPT1/RPT2 only), `matched_fields`, `identity_fields_seen`, `rpt_fields_seen`, `inband_id` (configured), `live_counted` (what the monitor counts with it)), `note`. In-band matching reads the transmitting side only (`rpt1`, `rpt2`, `my`, `src`, `alias`): a destination naming the station is someone calling it |
| `id_summary` | one line, e.g. `identifies by cw (deferred, 33x, period 600 s, 150 s after traffic)` or `no station ID seen ...` |
| `compliance_live`, `compliance_any` | Part 97.119(a) with the IDs the live `id_gap` detector counts, and with every accepted mechanism (in-band included): `accepted`, `limit_s`, `tx_since_id_s`, `transmissions_over_limit`, `runs_over_limit` (`clock_start`, `clock_from`, `run_start`, `worst_since_id_s`, `transmissions`, `over_limit_transmissions`, `airtime_s`, `ended_by`), `verdict` (`compliant` / `runs_over_limit` / `no_id_seen` / `no_traffic`) |
| `id_gap_events` | `id_gap` events the monitor logged |
| `durations` | `calls_s`, `undecoded_carriers_s`, `longest_call` |
| `rf` | `floor_dbfs`, `snr_db_decoded`, `snr_db_short_carriers`, `cfo_hz`, `ppm`, `ppm_fine`, `clip_pct` (per snapshot interval), `stream_lag_s`, `decoder_up_pct`, `decoder_down_runs`, `sdr_up_pct` |
| `ground_truth` | `gt_missing`, `gt_unexpected`, `rf_confirmed_pct` |
| `rules` | each matching `--rules` entry with `observed_class`, `observed_period_s`, `observed_after_traffic_s`, `class_agrees` |
| `anomalies` | strings: too little data, no ID seen, each communication over 10 min, outages over 1 h, a suspiciously long TX |
| `config`, `alerts` | recommendations: `key` (`id.cw`, `id.expected_interval_s`, `id.grace_s`, `id.id_gap_idle_s`, `id.max_tx_without_id_s`, `id.inband_id`, `id.beacon` (DMR), `channel.squelch_db`; alert names), `current`, `suggested`, `basis`, `confidence` (`high` = 7+ days and enough samples, `medium`, `low`) |

`--rules FILE` takes documented ID behaviour as TOML:

```toml
[[rule]]
channel = "*"            # or a channel name
mechanism = "cw"         # cw, inband, beacon
class = "deferred"       # optional
period_s = 600           # optional; wins over the observed period in the recommendations
after_traffic_s = 150    # optional
source = "gx1400/FerroSpot#400"
```

