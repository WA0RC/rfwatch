# Architecture

```
                     ┌──────────────────────── rfwatch container (one per dongle) ────────────────────────┐
 RTL-SDR ──USB──▶ rtl_tcp (child) ──TCP──▶ source ──IQ chunks──▶ DSP thread (rfwatch-dsp MultiReceiver:
                     │                                             │  convert + clip count once, then per channel:)
 or any SoapySDR device ──USB──▶ rfwatch-soapy-rx (child, RX only) ──stdout──▶ source
                     │                                             │  mixer → FIR decimators (→ fractional resampler) → 48 kHz channel
                     │                                             │  power/noise floor/carrier detector
                     │                                             │  FM discriminator → CFO, CW tone + Morse
                     │                                             ├──▶ 48 kHz s16 audio ──UDP──▶ DSD-neo (child per digital channel)
                     │                                             │                                  │ NDJSON API (loopback)
                     │                                             ▼                                  ▼
                     │                                     Monitor (per channel: carrier ↔ decode matching,
                     │                                     ID learners, counters; per stream: SDR, history)
                     │                                             │
                     │          ┌──────────────┬──────────────────┼─────────────────┐
                     │          ▼              ▼                  ▼                 ▼
                     │     stdout JSON    OTLP/HTTP          /api/v1 + SSE       /metrics
                     └─────────────────────────────────────────────────────────────────────────────┘
```

## Components

| Crate / dir | Role |
|---|---|
| `crates/rfwatch-config` | Config model (`[channel]` or `[[channel]]`, normalised to a list), TOML + env overrides, validation and the channel plan, `rtl_tcp` / DSD-neo argument builders |
| `crates/rfwatch-dsp` | Pure DSP, no I/O: `Receiver` (IQ bytes + `IqFormat` in → audio + carrier/CW events), `MultiReceiver` (one IQ stream, N channels), sample formats (`iq`), filters, discriminator, carrier detector, CW decoder, carrier frequency meter for `calibrate` (`calibrate`), synthesizer (one channel, or several in one stream with `MultiSynth`; any sample format) |
| `crates/rfwatch-learn` | `IdLearner`: ID period, mode, pattern (periodic / activity / deferred), after-traffic delay, next expected, overdue |
| `crates/rfwatch` | The service: sources, DSP thread, decoder supervisor, `Monitor`, ground-truth client and correlator, exporters, web server, CLI |
| `web/` | Preact UI, embedded into the binary at build time (`rust-embed`) |
| `upstream/` | DSD-neo and mbelib-neo submodules, built into the image |
| `patches/dsd-neo/` | RFWatch's additive DSD-neo patches, applied on the pinned submodule at image build (decision 40) |
| `helpers/soapy-rx` | `rfwatch-soapy-rx`, the receive-only SoapySDR helper (C, against Debian's `libsoapysdr0.8`; decision 24), built into the image |
| `deploy/observability` | Not built into the image: the "RF monitors" Grafana board and the Prometheus alert rules (FR-17, decision 26), copied into the observability stacks; checked in CI against the metric names |

## Data flow details

One instance owns one SDR and watches one or more fixed channels inside its span ([multichannel.md](multichannel.md),
decisions 17 and 28).

- **Channels**: `channel` is one `[channel]` table or a `[[channel]]` list (at most 8); the config crate normalises
  both to `Config::channels`. A single table keeps the single-channel rules and its `name` defaults to
  `station.name`; a list needs a unique `name` per channel (`[a-z0-9_-]{1,32}`) and passes the channel-plan rules
  (inside `0.375 × sample_rate` with half the bandwidth, off DC by a bandwidth, `(bw_a + bw_b)/2 + 12.5 kHz` apart,
  unique frequencies; IQ-image pairs and more than five channels only warn). `check-config` appends the plan
  (offsets, edge margins, nearest neighbour, decoder ports) as `#` comments. Per-channel `callsign`, `decoder`,
  `decoder_pcm_port`/`decoder_api_port` and `[channel.id]` override the instance-wide keys.
- **Fan-out**: the DSP thread runs `MultiReceiver`: the chunk is converted and its clipping counted once, then each
  channel's `Receiver` mixes, decimates and detects on its own. Events go to the `Monitor` tagged with the channel
  index; stats carry every channel's power, floor, carrier and CFO plus the stream's sample and clip counts.


- **Source**: `rtl_tcp` client (12-byte greeting, then tuning commands: sample rate, frequency, ppm, gain mode/gain,
  AGC off; always cu8), the SoapySDR helper's stdout (see below; cu8, cs8, cs16 or cf32 as its header says), or IQ
  file replay (optionally paced in real time at `sample_rate` × bytes per sample).
  Chunks of up to 32 KiB, always whole samples, go into a bounded channel tagged with their `IqFormat`; a full
  channel drops the chunk and counts it (`dropped_chunks` in the `stats` event). Each (re)connect sends a `Reset` with
  the wall-clock time of stream second 0.
- **Sample formats** (`rfwatch_dsp::iq::IqFormat`): `cu8`, `cs8`, `cs16` (LE) and `cf32` (LE), interleaved I/Q.
  Raw bytes stay raw until the `Receiver`, which counts clipped components on the raw values and converts to
  `Complex32` once (full scale = 1.0 per component, so dBFS readings match across formats). Clipped component:
  cu8 code 0 or 255; cs8 -128 or 127; cs16 \|x\| ≥ 32440 (99 % of full scale, just under the top code of a
  left-justified 12/14/16-bit ADC); cf32 \|x\| ≥ 1.0 or NaN. `rfwatch_adc_clip_ratio` is clipped components /
  (2 × samples) for every format, since the stream started; `rfwatch_adc_samples_total` and
  `rfwatch_adc_clipped_total` count the same over the process's life (the monitor carries a finished stream's counts
  forward when the receiver restarts), for windowed ratios. A file's format is `sdr.file_format`, or inferred from
  the extension.
- **Calibration** (`rfwatch calibrate`, decision 32): a one-shot run of the same source code (`spawn_source`) with
  `sdr.center_hz` set `--tune-offset-hz` below the reference (files keep their centre). Chunks go straight to
  `rfwatch_dsp::calibrate::CarrierMeter` (no `Monitor`, decoder, web server or exporters): mixer and
  `DecimationChain` to 48 kHz, then a coarse averaged spectrum and per-second zero-padded spectra at 1 kHz. The
  result (offset, `suggested_ppm` and `suggested_ppm_fine`, residual per channel, spread, confidence) is printed as
  text or `--json`.
- **Fine frequency correction** (`sdr.ppm_fine`, decision 33): the tuner only takes whole ppm (`sdr.ppm`), so the
  sub-ppm remainder is applied in software. `Config::mixer_offset_hz` adds `-ppm_fine × freq_hz / 10⁶` to each
  channel's mixer offset (and to `calibrate`'s meter), so the channel filter, CFO and decoder audio all sit in the
  corrected frame; using the channel's RF frequency also covers the sample-clock share of the error to first order.
  It is the same for every source (`rtl_tcp`, `soapy`, `file`); only `sdr.ppm` goes to the hardware. With
  `ppm_fine = 0` the offset is bit-for-bit `freq_hz - center_hz`, so the DSP output is unchanged.
- **Source limits** (`SourceKind::limits`, decision 24): `Config::validate` checks `sdr.sample_rate`,
  `channel.freq_hz` and `sdr.gain_db` against the configured source. `rtl_tcp`: the RTL2832U rate ranges
  (225-300 kS/s, 0.9-3.2 MS/s), 24-1766 MHz, -10..50 dB. `soapy`: 48 kS/s-61.44 MS/s, 1 MHz-6 GHz,
  -20..100 dB (overall gain), with the device's own ranges checked by the helper when it opens. `file`: 48 kS/s-61.44 MS/s,
  1 MHz-6 GHz. Any rate inside the ranges works (decision 29): multiples of 48 kHz decimate by integers only, other
  rates (RTL 2.048 MS/s, Airspy 2.5/3/10 MS/s, HackRF, other Soapy devices) add a fractional stage per channel.
- **SoapySDR helper** (`rfwatch-soapy-rx`, `helpers/soapy-rx`): RFWatch starts it with arguments from
  `Config::soapy_args` (`rfwatch soapy-args` prints them): device string, rate, centre, ppm (if the device supports
  correction), overall gain or per-element `sdr.gains` (neither = AGC; SDRplay: below), antenna, bandwidth, driver settings and
  format. The helper applies them to RX channel 0, sets up one RX stream (the only stream API it uses, NFR-1),
  writes a header line `RFWSOAPY1\tformat=…\tfull_scale=…\tdriver=…\thardware=…\trate=…\tfreq=…\tgain=…\tantenna=…\tbandwidth=…`,
  then raw IQ. Format: `sdr.stream_format`, or the device's native one if it is cu8/cs8/cs16/cf32, else cs16, else
  cf32. A narrower native cs16 (12-bit, full scale 2048) is shifted left to 16-bit full scale, so clipping and dBFS
  mean the same as on other devices. RFWatch checks the header against the config (rate within 0.5 S/s, format if
  pinned) and stays down with a message if it doesn't match. The header fills the status `sdr` block (`tuner` = Soapy
  hardware key, `driver`, `antenna`, `iq_format`, `gain_db`). Helper logs go to RFWatch's stderr.
- **SDRplay** (`driver=sdrplay`, decision 36, `rfwatch_config::sdrplay`): the closed API and the SoapySDRPlay3 module
  come from the host (mounted library, module from `scripts/build-sdrplay-module.sh`, `/dev/shm` for the API's
  shared memory to the host's `sdrplay_apiService`); the image has none of it. `soapy_args` always sends both
  gain-reduction elements (`IFGR`, `RFGR`; defaults 40 / 4) and `Antenna A` unless set, never `--gain`, so the AGC
  stays off. `check_device` checks `RFGR` against the LNA states of the reported model at the tuned band and refuses
  an RSP opened without `driver=sdrplay`.
- **Receiver**: the channel is shifted to 0 Hz (a phasor NCO: one complex multiply per sample, re-anchored to
  the exact phase every 4096 samples) and decimated in stages (factors 5/4/3/2) to 48 kHz; the last stage
  is the channel filter (`channel.bandwidth_hz`). If `sdr.sample_rate` isn't a multiple of 48 kHz, the stages
  decimate by the largest factor M made of 2, 3 and 5 with rate/M ≥ 48 kHz (2.048 MS/s: 40, to 51.2 kHz;
  2.5, 3 and 10 MS/s: to 50 kHz), and a polyphase resampler takes the filtered channel to exactly 48 kHz
  (`filter::Resampler`: Blackman-windowed sinc, 128 phases with linear interpolation between them, 12 taps at
  51.2/50 kHz; output instants are exact fractions of input samples, so it never drifts). Flat to 12 kHz,
  -6 dB at 24 kHz; tones across the channel come out within -75 to -84 dB of their exact values (images,
  interpolation error and ripple together).
  It costs about 1.7 M MAC/s per channel (3 % of the chain). Multiples of 48 kHz skip it and give bit-identical
  output to the integer chain (golden-hash test). Power is measured per 10 ms block. The noise floor follows drops
  quickly, rises about 3 dB per minute, and is frozen during carriers. A carrier opens at `squelch_db` above the
  floor, closes 3 dB lower after `hang_ms`, and must last 30 ms to count. The CFO is the mean discriminator output
  over the blocks with signal. CW: the discriminator is averaged down to 8 kHz; a Goertzel bank over 400-1300 Hz
  (50 Hz steps; one fixed pitch if `cw_pitch_hz` is set) decides tone on/off per 10 ms. A block is "on" when the
  tone bin holds ≥ 20 % of the block energy, the tone deviates ≥ 150 Hz, and the tone bin has ≥ 25× the mean power of
  the bank bins ≥ 200 Hz away (narrowband test: a tone scores ~200, a tone at the ratio limit in white noise ~27,
  while 4FSK blocks that pass the ratio test mostly score 9-20). A Morse decoder estimates the dot length from the
  marks and ends a message after 1 s of silence or at carrier end. Each message then has to look like a CW ID
  (`CwMessage::check`): 5-45 wpm, at least three characters, and, with auto pitch, a median pitch not on a band
  edge with ≥ 75 % of the tone blocks within 50 Hz of it; and ≥ 80 % of marks and gaps fitting Morse timing (marks
  1 or 3 units, gaps 1, 3 or ≥ 5). Messages that fail become `RxEvent::CwRejected`, which the monitor only logs at
  debug (`implausible CW decode ignored`, with the reason). Why: DMR and YSF 4FSK voice occasionally trips single
  tone blocks, which decoded as "E E" at 120 wpm with the pitch on a band edge (real RF, decision 18).
- **Times**: event time = stream-start wall time + stream seconds. `rfwatch_stream_lag_seconds` (wall minus stream
  time) grows if samples are lost.
- **Decoder**: one DSD-neo child per channel with a digital mode and the decoder on, each with
  `-i udp:127.0.0.1:<pcm_port> -s 48000 -o null --api <api_port> -f<mode>` (ports `decoder.pcm_port + i` and
  `decoder.api_port + i` for channel `i`, unless the channel sets its own; validation rejects collisions and the web
  port), supervised and restarted on its own, and fed that channel's discriminator audio in 20 ms datagrams: s16 at 8 kHz full scale (`AUDIO_FULL_SCALE_HZ`), limited
  to ±6.5 kHz (`AUDIO_LIMIT_HZ`, -1.8 dBFS; decision 27). The audio is not squelched: between carriers it is
  discriminator noise, which in a 12.5 kHz channel goes past 8 kHz on 5-10 % of samples. Clamped at the s16 rail,
  that made DSD-neo warn `Input Level CLIP` (it counts samples at +32767/-32768 per 20 ms block and warns at 0.1 %;
  `HOT` at a peak of -1 dBFS). The limit is below both thresholds and above every digital voice signal (4FSK peaks
  1.8-2.4 kHz plus CFO; on real RF 99.9 % of in-carrier samples stay under 3.2 kHz on DMR and 4.0 kHz on YSF), so
  only noise and clicks at carrier edges are cut.
  DSD-neo's level warnings therefore never fire on RFWatch audio; RF overload shows as `rfwatch_adc_clip_ratio`.
  RFWatch subscribes to the API's `event` topic. Its rows give the identity fields (`src_str`/`tgt_str`, ids,
  `alias`) and, from RFWatch's DSD-neo patch (`patches/dsd-neo`, decision 40), the route `rpt1`/`rpt2`. A decoded row
  arriving during a carrier is attached to it; a carrier that ends without one waits `DECODE_WAIT_S` (2.5 s) for a
  late row, then is reported without it. A decode without a carrier we saw becomes a standalone `call` event. Matching is per channel: a decode only
  meets carriers of its own channel.
- **Kinds** (`rf_end.kind`): `call` (decoded), `cw_id` (a plausible CW message decoded on it; also when the text
  does not match the callsign, then `cw_match` is false and the ID learner is not fed), `beacon` (DMR channel, undecoded,
  0.3-5 s, if `id.beacon`), `carrier` (anything else).
- **In-band ID** (decision 40, off unless `id.inband_id` is set): a decoded transmission whose identity field
  (`dstar_rpt`: RPT1/RPT2; `callsign`: also MY/`src`/talker alias; never a destination or a DMR radio ID) names
  the channel's base callsign is an ID of kind `inband` at its start. Its learner is given the pattern
  `per_transmission` (never due, never overdue), and the `id_gap` tracker resets its clock there.
- **ID learners**: one set per channel, one learner per ID kind (`cw`, `beacon`, `inband`), configured by `[id]` plus the
  channel's `[channel.id]`. `call` and `carrier` transmissions (start and end) and decodes without a carrier count
  as activity, and the learner is told while a carrier is on the air. `tick` (every 0.5 s) emits `id_overdue` /
  `id_ok` on changes. The learner (decision 38) looks at each gap between IDs: its length, and the delay from the
  end of its last transmission to the ID. If most of those delays agree (within 10 % or 10 s, at least 3 and 60 %),
  the station sends its ID a steady time after traffic. With idle gaps too, the pattern is `deferred`: the idle
  gaps that agree (±2 %) give the ceiling (until two agree, confidence stays under the overdue threshold), and the
  ID is due at the later of `last + period` and `end of traffic + delay`, never while a carrier is on. That is how
  MMDVMHost IDs: every 600 s when idle, else about 150 s after the last transmission, so gaps of 168-1859 s are all
  on time. Without idle gaps it is `activity`; without a steady delay it is `periodic` or `activity` as before
  (share of IDs with no traffic before them), with the median-of-regular-gaps period. A configured period
  (`id.expected_interval_s`) replaces the learned ceiling but keeps the deferral. Overdue thus means "idle long
  enough that an ID was due"; a station that keeps transmitting is never overdue here, which is what the next
  tracker is for.
- **Transmitting without an ID** (`idgap.rs`, decision 37): the learners judge whether an ID came when it was due; this tracker judges the
  Part 97.119(a) rule "no transmission ends more than 10 min after the last ID during a communication". Per channel,
  a run (communication) starts with the first transmission after an ID or after `id.id_gap_idle_s` of silence and
  ends at the next ID or that much silence. The clock starts at the last ID, or at the run's first transmission when
  the run begins more than the idle time after it (a new communication). An ID is a matched CW decode, at the
  `cw_id` event (so a CW ID sent in the tail of a call counts, and that carrier doesn't start a run); optionally an
  unmatched plausible decode (`id.id_gap_unmatched_cw`), a DMR beacon (`id.id_gap_beacon`, at its end) or an in-band
  header ID (`id.inband_id`, at the transmission's start; that transmission then counts from it). Every
  other finished transmission (`rf_end` of any kind, also uncounted beacons, and carrier-less `call`s) extends the
  run; the first to end past `id.max_tx_without_id_s` emits `id_gap`, the ID or the idle timeout `id_gap_end`.
  The carrier on the air counts with now as its end once it has been up 30 s with no ID heard on it, so one
  hour-long carrier emits `id_gap` when it crosses the limit, not when it drops (decision 45).
  Exposed as `rfwatch_tx_since_id_seconds`, `rfwatch_id_gap_total` and `/api/v1/ids` `tx_since_id`.
- **Ground truth** (FR-16, decision 23; off unless `groundtruth.source` is set): a client task reads FerroSpot's
  typed SSE stream (`/api/v1/stream?topics=calls,modem,health`, anonymous, HTTPS through rustls/ring with the
  system CA bundle, or plain HTTP) and hands its events to the `Monitor`'s correlator (`groundtruth/`). It reconnects
  with backoff (1 s → 60 s), sends `Last-Event-ID` so FerroSpot replays a gap, and drops a stream that is silent
  for 20 s. Each FerroSpot call is a window `[started, started + duration_s]` on the hotspot's clock; each carrier
  (from `rf_start`, closed by `rf_end`) or carrier-less decoded `call` is a heard interval. A window matches a heard
  interval when they overlap after widening the window by `tolerance_ms` each way, so one long DMR carrier can cover
  several network calls. A carrier still open explains calls for as long as the SDR has been up since it began,
  however long (decision 46); ended ones are kept 15 min after their end. Expected on air: network calls, and RF
  calls while FerroSpot reports `radio.duplex` (`rejected` calls never). Judged on `tick` at end + tolerance + 1 s:
  an expected window without a match is `gt_missing` (only if the SDR was up since the window began); a `call`/`carrier` transmission that no call of
  either source overlaps is `gt_unexpected` (only if the stream was up since before it; `cw_id` and `beacon` are
  exempt, since FerroSpot reports neither). Snapshots open windows for active calls and close known ones, but
  ended calls in them are not judged (they may predate RFWatch). Windows without an end are dropped after 15 min.
  One correlator per channel with a feed (decision 30): a channel's `[channel.groundtruth]`, or for a single
  `[channel]` the top-level `[groundtruth]` (a `[[channel]]` list rejects a top-level source, so reordering the list
  can't move one station's reports onto another channel). Each gets its own stream client; a correlator only sees
  its channel's carriers and decodes, and its `gt_*` events and metrics carry that `channel`.
- **Exporters**: every event goes to stdout as a JSON line (`export.stdout_json`), to the history ring and the SSE
  stream. Events also go to the OTLP task, which drops any kind that isn't in `export.otlp_events` (empty = keep
  all) and posts the rest as OTLP/HTTP JSON logs every 5 s (queue capped at 2 000). Every `otlp_interval_s` it pushes
  metrics too, unless `export.otlp_metrics = false`. The OTLP client is plain HTTP with one connection per post and
  no compression, so it is meant for a collector on the LAN. Batching and compression for a metered WAN belong to
  that collector ([telemetry budget](telemetry-budget.md), decision 35).

- **Event log** (`record.rs`, `[record]`, decision 39): when enabled, the run loop queues every emitted event
  except `rf_start` and the 10-minute `stats`, plus its own `Monitor::record_snapshot` every
  `record.stats_interval_s`. It writes them every `record.flush_s` (one write and one `fdatasync` per UTC day's file
  touched, through `block_in_place`) and once more on shutdown. Retention (`retention_days`) and the size cap
  (`max_mb`) delete the oldest `events-*.ndjson` first. Errors warn once and drop the batch; the monitor carries on.
- **Analysis** (`analyze/`): `rfwatch analyze` and `GET /api/v1/analysis`. Events from the log, `/api/v1/history` or
  a test go through one pure function (`analyze::report::analyze`) into a `Report`, which renders as text with a
  TOML snippet and an alert table, or as JSON. ID mechanisms are classed over the whole window. The 97.119(a) check
  reuses the monitor's `IdGap` tracker, and the learner (`rfwatch-learn`) is run for comparison
  ([data format](data-format.md#rfwatch-analyze---json)).

## HTTP API (read-only)

| Route | Content |
|---|---|
| `GET /api/v1/channels` | Every channel in config order: name, frequency, offset, mode, `state` (`on_air` / `idle` / `sdr_down`), decoder, last heard, counters, ground-truth counts; plus `default` (the first channel) |
| `GET /api/v1/status?channel=` | Snapshot (see `Monitor::status_for`) of one channel: its frequency, mode, on air, IDs, counters, decoder, `groundtruth` (`null` without a feed) and its readings in `sdr`; the rest of `sdr` is the stream's. Plus `channel` and `channels` (every channel's summary, as in `/channels`) |
| `GET /api/v1/heard?offset=&limit=&channel=` | Last-heard rows (rf_end/call events) of one channel or `*` (all), newest first, limit ≤ 500 |
| `GET /api/v1/signal?channel=` | One channel's power and noise floor, 1 s samples, last 5 minutes (sparkline) |
| `GET /api/v1/history?since=&until=&kind=&min_dur_s=&after=&limit=&channel=` | Kept events (`rf_end`, `cw_id`, `call`, `id_overdue`, `id_ok`, `gt_missing`, `gt_unexpected`) of one channel or `*`, oldest first, cursor pages (`seq` is global); `oldest` and `truncated` report retention. Ring of `web.query_history` events across all channels (default 20 000, ≥ 24 h of a busy hotspot), memory only. Limit 1-5000, default 500 |
| `GET /api/v1/ids?channel=` | Per ID kind (`cw`, `beacon`) of one channel: last, count, period (in force / learned / configured), next expected, overdue; for CW the last decode (text, wpm, pitch, match) |
| `GET /api/v1/rf?n=&kind=&channel=` | Last, median and p95 of `cfo_hz`, `rssi_dbfs` and `snr_db` over one channel's last `n` transmissions (1-500, default 20), plus the configured `ppm` |
| `GET /api/v1/events?channel=` | SSE: `status` of the channel immediately and every second; `event` for each of its events (`*`: every channel's events, the first channel's status); max 16 subscribers |
| `GET /api/v1/analysis?days=` | `rfwatch analyze` on this instance's event log: `{report, text}` (404 with `[record]` off; decision 39) |
| `GET /metrics` | Prometheus text (`export.prometheus`) |
| `GET /healthz` | `ok` |
| anything else | Embedded web UI (SPA fallback to `index.html`) |

`?channel=` takes a configured channel name; without it every route answers for the first channel, so single-channel
clients see no change (decision 30). `channel=*` is accepted by `heard`, `history` and `events` only. An unknown
channel, like any bad parameter, is HTTP 400 with `{"error": "..."}`; `history` and `rf` also reject unknown
parameters. Field docs for the query endpoints are in [data-format.md](data-format.md#query-api).

## Processes and supervision

`tini` is PID 1 and runs `rfwatch`, which supervises its helpers with exponential backoff (1 s → 60 s):
`rtl_tcp` (when `sdr.run_rtl_tcp`) or `rfwatch-soapy-rx` (`sdr.source = "soapy"`; 1 s → 30 s, reset after a minute
of streaming), and DSD-neo (one per channel with the decoder enabled for a digital mode; a crash on one channel
does not touch the others). The Soapy helper is restarted when it
exits (unplug: `readStream` fails, exit 3), sends no IQ for 5 s, or never sends its header (20 s, enough for
slow device opens). On a stop, RFWatch closes the pipe first, so the helper hits EPIPE and closes the device
cleanly, and kills it after 3 s if it hangs. Children are killed when RFWatch exits.

On each `rtl_tcp` connection RFWatch reads the greeting (tuner type, gain count), snaps `sdr.gain_db` to the
nearest step in librtlsdr's table for that tuner, logs requested and effective gain, and reports both in the status
`sdr` block and `rfwatch_sdr_gain_db` (decision 22). Bias tee (`-T` on the child, command 0x0e on the connection) is
sent only when `sdr.bias_tee = true`.

## Build and CI

- Image stages: web (Node) → rust (cross-compiled with `tonistiigi/xx`, `cargo auditable`) → dsdneo (CMake/Ninja,
  headless, no SDR or audio backends) → soapyrx (`rfwatch-soapy-rx`, `-O2` without `-march`, RX-only check on
  source and linked symbols) → runtime (Debian trixie slim, `rtl-sdr`, `libsoapysdr0.8` with the rtlsdr, hackrf
  and airspy modules, `tini`, non-root UID 1000).
- CI (`.github/workflows/ci.yml`): Rust fmt/clippy/test + end-to-end replay, cargo-deny, web lint/typecheck/test/
  build/audit, actionlint/hadolint/shellcheck, observability (`scripts/check-observability.sh`: `promtool check
  rules` + `promtool test rules`, dashboard lint), gitleaks, image build + smoke test, aggregated as `CI OK`.
- Portability (NFR-3): DSD-neo and mbelib-neo build without `-march/-mcpu=native` (decision 14), and both image
  architectures run their binaries on a conservative emulated CPU, failing on SIGILL or any signal death.
  arm64: `scripts/arm64-check.sh` under `QEMU_CPU=cortex-a53` (ARMv8.0, decision 16). amd64:
  `scripts/amd64-check.sh` extracts the image rootfs and runs the binaries with `qemu-x86_64 -cpu
  Denverton-v2 -L <rootfs>` (Goldmont, no AVX/AVX2/FMA/BMI, standing in for the Wyse 5070's J5005; decision 21).
  CI runs both on PRs that touch the image build; the Image workflow runs both before it publishes.
- Image workflow: Grype scan (high, fixed only) and both portability checks gate; push to `ghcr.io/wa0rc/rfwatch` for amd64 + arm64 from `main`,
  tags and the weekly rebuild, with SBOM and provenance attestation.
