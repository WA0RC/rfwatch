# Several channels per dongle (design)

Status: **runtime phases 1-3 done** (decisions 17, 28 and 30): `[[channel]]` config and plan validation, DSP fan-out
with a phasor NCO, one DSD-neo per digital channel, per-channel events, learners and metric labels,
`scripts/e2e-multich.sh` in CI, `?channel=` on every API route, `/api/v1/channels`, the UI channel switcher and
ground truth per channel. Still open: overload flags, Pi measurements and the real-RF check (section 10). Example: `examples/home-testbed-multichannel.toml`. Tracking: #28.

**Goal:** one RTL-SDR, one RFWatch instance, several fixed channels inside the dongle's span. The first user is
the FerroSpot test bed: ferro-pi5 (DMR duplex, TX 438.650 MHz), ferro-2w (YSF simplex, TX 438.750 MHz) and later
three SX1255 M17 boards (planned 438.700 / 438.800 / 438.850 MHz, not transmitting yet). This isn't scanning: the
tuner never retunes, and every channel is watched all the time.

## 1. Config shape

One `[sdr]` table (device, centre, rate, gain, ppm: shared by all channels) and a `[[channel]]` list. Per channel:

| Key | Default | Notes |
|---|---|---|
| `name` | required in a list | Label value (`channel`), `[a-z0-9_-]{1,32}`, unique. Use the monitored station's name |
| `freq_hz` | required | |
| `mode` | `auto` | As today (`dmr`, `dstar`, `ysf`, `m17`, `fm`, `auto`) |
| `callsign` | `station.callsign` | CW match target for this channel |
| `bandwidth_hz` | 12 500 | Channel filter |
| `squelch_db`, `hang_ms` | 10, 400 | As today |
| `decoder` | `true` for digital modes | `false` = CW/carrier only, no DSD-neo child |
| `decoder_pcm_port`, `decoder_api_port` | allocated (section 4) | Overrides |
| `[channel.id]` | the global `[id]` | Any `[id]` key (`cw`, `expected_interval_s`, `beacon`, ...) per channel |

```toml
[station]
name = "ferro-bed"            # the monitor instance
site = "home"
callsign = "NZ0P"

[sdr]
device = "00001090"
center_hz = 438_550_000       # all channels on one side of DC
sample_rate = 2_400_000       # 2.048 MS/s works too (see section 3)
gain_db = 0.0

[[channel]]
name = "ferro-pi5"
freq_hz = 438_650_000
mode = "dmr"

[[channel]]
name = "ferro-2w"
freq_hz = 438_750_000
mode = "ysf"
[channel.id]
beacon = false

[[channel]]
name = "m17-a"
freq_hz = 438_700_000
mode = "m17"
```

**Backward compatibility.** A single `[channel]` table (today's configs) loads as a one-element list. Its `name`
defaults to `station.name`; nothing else changes. TOML can't mix `[channel]` and `[[channel]]` for one key, so the
two shapes can't be confused. The config crate parses `channel` as "table or array of tables" (serde untagged
enum), then normalises to `Vec<Channel>`; everything downstream sees only the list. Environment overrides:
`RFWATCH_CHANNEL_<KEY>` keeps working for the single-table shape; for a list, `RFWATCH_CHANNEL_<NAME>_<KEY>`
(name upper-cased, `-` → `_`). `check-config` prints the normalised list and the channel plan (offsets, distances
to DC, edges and neighbours, allocated ports).

## 2. Channel-plan validation

Rules use `fs = sdr.sample_rate`, `o = freq_hz − center_hz` and `bw = bandwidth_hz`. Errors are path-addressed
(`channel[2].freq_hz: ...`) like the rest of the validator.

| Rule | Check | Why |
|---|---|---|
| Usable span | `abs(o) + bw/2 ≤ 0.375·fs` (±900 kHz at 2.4 MS/s, ±864 kHz at 2.304, ±756 kHz at 2.016) | RTL2832U decimator and R820T IF roll-off; the outer ~12 % on each side is attenuated and aliased |
| Off DC | `abs(o) − bw/2 ≥ bw` (12.5 kHz channel: `abs(o) ≥ 18.75 kHz`) | DC spike and LO leakage; also keeps 1/f noise out of the channel |
| Spacing | `abs(f_a − f_b) ≥ (bw_a + bw_b)/2 + 12.5 kHz` (25 kHz for 12.5 kHz channels) | The 63-tap channel filter needs a guard band; tested by the fixtures (section 9) |
| IQ image (warning) | `abs(o_a + o_b) ≥ bw` | R820T IQ imbalance puts an image of a strong channel at `−o` (typically −30 to −40 dBc); keeping all channels on one side of DC avoids it |
| Rate | `fs` inside the source's range (no multiple-of-48 kHz rule since decision 29) | Non-multiples of 48 kHz add a fractional resampler per channel (section 3) |
| Names | unique, label-safe; unique `freq_hz` | Metric label and API key |
| Ports | allocated ports unique and not equal to the web port | Section 4 |
| Count | ≤ 8 channels (warning above 5) | CPU budget (section 3) |

For the test bed, `center_hz = 438.550 MHz` at 2.4 MS/s puts every channel at +100…+300 kHz: inside the span,
≥ 100 kHz from DC, 50 kHz apart (25 kHz once all five run), no images on another channel.

## 3. DSP fan-out

One source, one conversion (cu8 → complex once per chunk, shared), clipping counted once per IQ stream, then N
per-channel `Receiver`s, each with its own mixer, decimator chain, power/noise floor/carrier detector,
discriminator, CFO and CW decoder. That's today's `Receiver`, split into a shared front part and a per-channel part.

### Cost per channel (multiply-accumulates per second)

Today's chain: mixer (one complex multiply per input sample, about 4 MACs, plus one `sin_cos` in f64), then FIR
stages with `8·f + 1` taps (complex sample × real tap = 2 MACs per tap per output), and a 63-tap channel filter at
48 kHz.

| Input rate | Stages | Mixer | Stage 1 | Stage 2 | Last (63 taps @ 48 k) | Total |
|---|---|---|---|---|---|---|
| 2.4 MS/s | 5, 5, 2 | 9.6 M | 41 × 480 k × 2 = 39.4 M | 41 × 96 k × 2 = 7.9 M | 6.0 M | **≈ 63 M MAC/s** |
| 2.304 MS/s | 4, 4, 3 | 9.2 M | 33 × 576 k × 2 = 38.0 M | 33 × 144 k × 2 = 9.5 M | 6.0 M | **≈ 63 M MAC/s** |
| 2.048 MS/s | 5, 4, 2 to 51.2 k, then 16:15 resampler | 8.2 M | 41 × 409.6 k × 2 = 33.6 M | 33 × 102.4 k × 2 = 6.8 M | 6.5 M + 1.7 M | **≈ 57 M MAC/s** |
| 2.5 MS/s | 5, 5, 2 to 50 k, then 25:24 resampler | 10.0 M | 41 × 500 k × 2 = 41.0 M | 41 × 100 k × 2 = 8.2 M | 6.3 M + 1.7 M | **≈ 67 M MAC/s** |

Rates that aren't multiples of 48 kHz (2.048 MS/s, Airspy's 2.5/3/10 MS/s) decimate by integers to the nearest
rate at or above 48 kHz whose factor is made of 2, 3 and 5, then a polyphase resampler (`filter::Resampler`, 12 taps
there, 3 MACs per tap per output) takes the channel to 48 kHz: about 1.7 M MAC/s, 3 % of the chain (decision 29).
2.048 MS/s is therefore no longer a reason to pick 2.016 or 2.304 MS/s; multiples of 48 kHz keep the integer chain
bit for bit. In every case about 55–67 M MAC/s per channel, ~75 % of it in the mixer and the first stage, plus
2–2.4 M `sin_cos` calls per second. At ~1 MAC per cycle (conservative scalar f32), five channels are ≈ 315 M MAC/s:
about 13 % of a Pi 5 core (A76, 2.4 GHz) or 17 % of a Pi 4 core (A72, 1.8 GHz), *plus* 12 M `sin_cos`/s, which at
20–40 ns each would be 25–50 % of a core on its own. The oscillator, not the FIR, is the first thing to fix.

### Options

1. **N independent mixer + decimator chains (chosen first).** Reuses the tested `Receiver`; cost is linear in N.
   Two cheap fixes before anything else: a phasor-rotation NCO (complex multiply per sample, renormalised every
   block) instead of `sin_cos`; and one `cu8_to_iq` per chunk instead of one per channel.
2. **Shared front end (first optimisation if needed).** The FerroSpot channels sit in a 200–300 kHz segment.
   Mix the segment centre to DC once and decimate by 5 once (2.4 MS/s → 480 kS/s, ±190 kHz usable), then run the
   per-channel mixer at 480 kS/s and stages 2–3. Shared ≈ 49 M MAC/s, per channel ≈ 16 M MAC/s: five channels
   ≈ 130 M instead of 315 M. Requires every channel inside the segment (an extra plan rule when enabled).
3. **Polyphase channeliser / FFT filter bank.** Cost is roughly fixed (≈ 90–130 M MAC/s at 2.4 MS/s for a 2×
   oversampled bank on a 25 kHz raster, M = 96) regardless of N, so it only wins above ~6–8 channels. It forces
   channels onto the bank's raster (a 12.5 kHz raster doubles M), needs an FFT dependency and fine mixers for
   off-raster channels anyway. Not worth it for ≤ 5 channels; revisit only if measurements say so.

**Implemented** (option 1): `MultiReceiver` converts each chunk once and counts clipping once, then runs one
`Receiver` per channel. The mixer is a rotating phasor (one complex multiply per sample) re-anchored to the exact
`sin_cos` phase every 4096 samples, so it neither drifts in phase nor in magnitude (`phasor_nco_matches_exact_oscillator`:
error < 1e-5 over one second at 2.4 MS/s). The FIR decimators keep their delay line twice so every window is one
contiguous slice, with four partial sums the compiler vectorises on the SSE2/NEON baseline (no AVX assumed).

**Measured** (`cargo test --release -p rfwatch-dsp -- --ignored --nocapture bench`, toolbox container on an
Intel i9-13900KS, x86-64 baseline target, 10 s of the 5-channel test-bed plan at 2.4 MS/s, best of 3, decoders and
monitor excluded):

| Channels | Needed (M MAC/s) | CPU time per 10 s of IQ | Share of one core | Achieved (G MAC/s) |
|---|---|---|---|---|
| 1 | 72.5 | 0.191 s | 1.9 % | 3.8 |
| 2 | 145.0 | 0.348 s | 3.5 % | 4.2 |
| 3 | 217.4 | 0.504 s | 5.0 % | 4.3 |
| 5 | 362.4 | 0.818 s | 8.2 % | 4.4 |

Fractional rates (`bench_fanout_fractional`, same machine and method, with 2.4 MS/s in the same run):

| Rate | Channels | Needed (M MAC/s) | CPU time per 10 s of IQ | Share of one core |
|---|---|---|---|---|
| 2.4 MS/s (integer) | 1 / 5 | 72.5 / 362.4 | 0.193 / 0.826 s | 1.9 / 8.3 % |
| 2.048 MS/s | 1 / 5 | 64.9 / 324.5 | 0.175 / 0.752 s | 1.7 / 7.5 % |
| 2.5 MS/s | 1 / 5 | 77.2 / 386.1 | 0.208 / 0.900 s | 2.1 / 9.0 % |

The resampler is 1.7 M of the 64.9 M MAC/s per channel at 2.048 MS/s; CPU scales with the input rate as before.

"Needed" counts the mixer as 8 MACs per sample (signal and oscillator multiply) plus the FIR taps, hence 72.5 rather
than the 63 M above. Fit: about 1.6 % of a core per channel plus 0.3 % for the shared conversion. Before the FIR
change the same run took 15 % for five channels; with `sin_cos` per sample it would add the 25-50 % estimated above.

**Pi 5 extrapolation (not measured yet):** an A76 at 2.4 GHz runs this kind of 128-bit float code roughly 3-4×
slower than a 13900KS P-core (clock 2.4 vs 5.8 GHz, narrower core), so five channels should take about 25-35 % of
one Pi 5 core and one channel 6-8 %, inside the 50 % target. A Pi 4 (A72, 1.8 GHz) is perhaps twice as slow again
(50-70 %, at the limit). The shared front end (option 2) is the next step only if the Pi measurement disagrees.

Threads: one DSP thread runs all receivers per chunk. If that thread exceeds ~50 % of a core, give each receiver
its own thread fed with a shared `Arc<[C32]>` chunk (the Pi has 4 cores; DSD-neo children take the rest).

### How to measure

- `rfwatch synth --channel F,CALL,CFO ...` writes an N-channel recording at the target rate (this PR).
- Replay with `RFWATCH_SDR_SOURCE=file RFWATCH_SDR_REALTIME=false RFWATCH_DECODER_ENABLED=false rfwatch run
  --exit-at-eof` under `/usr/bin/time -v`: user+sys CPU seconds divided by recording seconds is the share of one
  core. Run N = 1…5 and fit the slope (per-channel cost) and intercept (source, conversion, monitor).
- Do it on the Pi 5, the Pi 4 and the Wyse 5070 (J5005, SSE4.2, no AVX: the arm64 and amd64 builds must not
  assume wider SIMD). Record results in this file; the target is five channels within 50 % of one core, decoders
  excluded. Pi 5 kernels use 16 KiB pages: no effect on the DSP, but the image's native helpers (DSD-neo,
  `rtl_tcp`) must be built page-size-agnostic, as they already are.
- DSD-neo cost is measured separately (one child per digital channel, top/`pidstat` on a real-RF replay).

## 4. Decoders

**Implemented.** One DSD-neo child per channel with a digital mode and `decoder = true`; CW-only/analog channels get none.
Ports, by the channel's index `i` in config order: `pcm_port = decoder.pcm_port + i`, `api_port =
decoder.api_port + i` (defaults 7355… and 9911…), unless the channel sets its own. Validation rejects collisions.
Each child has its own supervisor and backoff; a crash on one channel doesn't touch the others. Decodes are matched
to carriers per channel exactly as today (`DECODE_WAIT_S`).

## 5. Events, metrics and NFR-6

Every per-channel event gets a `channel` field (the configured name; single-channel configs: `station.name`), so
single-channel output gains one field and loses none. `freq_hz` keeps its meaning (the channel frequency).

| Event | Change |
|---|---|
| `rf_start`, `rf_end`, `call`, `cw_id`, `id_overdue`, `id_ok` | + `channel` |
| `stats` | stays per IQ stream (`clip_ppm`, `samples`, `stream_lag_s`, `dropped_chunks`, `sdr_up`); `decoder_up`, `floor_dbfs`, `transmissions` move into a `channels` object keyed by name (single-channel: also kept at top level for one release) |

Metrics: per-channel series gain a `channel` label; per-stream series don't. Adding a label keeps every existing
selector working (`{station="ferro-pi5"}` still matches) but changes series identity once (graphs show a break at
the upgrade) and can turn one-to-one joins `on (station)` between two per-channel metrics into many-to-many on
multi-channel monitors; such rules need `on (station, channel)`.

| Metric | Labels after | Impact |
|---|---|---|
| `rfwatch_sdr_up` | — | none (per stream) |
| `rfwatch_adc_clip_ratio` | — | none (per stream; clipping is shared by all channels) |
| `rfwatch_stream_lag_seconds` | — | none (per stream) |
| `rfwatch_decoder_up` | `channel` | + label; one series per digital channel; `max by (station)` for the old meaning |
| `rfwatch_carrier_active` | `channel` | + label |
| `rfwatch_noise_floor_dbfs` | `channel` | + label |
| `rfwatch_channel_power_dbfs` | `channel` | + label |
| `rfwatch_cfo_hz` | `channel` | + label |
| `rfwatch_last_heard_timestamp_seconds` | `channel` | + label |
| `rfwatch_airtime_seconds_total` | `channel` | + label (counter reset at upgrade: new series) |
| `rfwatch_transmissions_total` | `channel`, `kind` | + label (counter reset at upgrade) |
| `rfwatch_id_overdue`, `rfwatch_id_confidence`, `rfwatch_id_period_seconds`, `rfwatch_id_last_timestamp_seconds`, `rfwatch_id_expected_next_timestamp_seconds` | `channel`, `id_kind` | + label; the documented alert `max by (station, id_kind) (rfwatch_id_overdue) == 1 and on (station) rfwatch_sdr_up == 1` keeps working, `by (station, channel, id_kind)` is the multi-channel form |
| `rfwatch_channel_info` (new) | `channel`, `freq_hz`, `mode` | new, value 1 |

No metric or event is renamed. The label is emitted for single-channel configs too, so a dashboard works the same
for one or many channels. `docs/data-format.md` gets this table and a migration note when the runtime lands.

## 6. API and UI

**Implemented** (decision 30) with two changes to the design below: without `?channel=` every route answers for
the **first** channel (not a merge), so a single-channel client never sees a different shape, and `heard`,
`history` and `events` take `channel=*` for the merged view; an unknown channel is a **400** with `{"error"}` like
every other bad parameter (the query API's convention, decision 20), not a 404. The overview row of channel cards
is not built yet: the switcher shows each channel's state, and the focused channel drives every card. Fields:
[data-format.md](data-format.md#channels-channel), UI: [ux.md](ux.md).

Ground truth per channel: a channel declares its own `[channel.groundtruth]` (any `[groundtruth]` key), or, in a
single `[channel]` config only, inherits the top-level `[groundtruth]` (setting both is an error). A `[[channel]]`
list with a top-level `source` is an error: one FerroSpot stream describes one hotspot, and pinning it to "the first
channel" would silently move its reports when the list is reordered. Each feed gets its own client and correlator;
`gt_*` events and `rfwatch_groundtruth_*` series carry that channel's `channel` label.

```toml
[[channel]]
name = "ferro-pi5"
freq_hz = 438_650_000
mode = "dmr"
[channel.groundtruth]
source = "ferrospot-sse"
url = "https://pi5.ferro.example"

[[channel]]
name = "ferro-2w"
freq_hz = 438_750_000
mode = "ysf"
[channel.groundtruth]
source = "ferrospot-sse"
url = "https://2w.ferro.example"
tolerance_ms = 2000
```

Original design:

- `GET /api/v1/channels` (new): names, frequencies, modes, offsets.
- `?channel=<name>` on `/api/v1/status`, `/heard`, `/events` (SSE) and `/signal`. With it, the response has
  today's shape for that channel. Without it: `heard` and `events` merge all channels (rows carry `channel`),
  `signal` returns the first channel, and `status` returns the stream-level fields plus a `channels` array of
  per-channel snapshots. For a single-channel config the default responses keep today's shape plus a `channel`
  field. An unknown name is a 404.
- UI: an overview row of channel cards (name, frequency, on air, last heard, ID countdown, clipping shared), click
  to focus a channel; the focused channel drives the existing panels. Phone layout: a channel switcher at the top
  of each swipe page. The selection lives in the URL (`?channel=`). Single-channel monitors show no switcher.

## 7. ID learner

One `IdLearner` set (`cw`, `beacon`) per channel, fed only by that channel's IDs and activity; next-expected and
overdue are per channel. `[channel.id]` overrides the global `[id]` per key. Beacons stay DMR-only per channel.

## 8. Overload

- **Shared ADC clipping.** All channels share one gain and one ADC. `clip_ppm` / `rfwatch_adc_clip_ratio` stay
  per stream; when clipping, every channel's events get `clipped: true` for that transmission, since intermod
  products land anywhere. On the bed today a single hotspot reads −27 to −33 dBFS with 34–40 dB SNR at gain
  0.9 dB; five such carriers add up to about −20 to −26 dBFS peak, still well short of clipping.
- **Strong-neighbour desense.** A strong channel can raise others' floors (phase noise, IQ image, intermod).
  Detection: while channel A's carrier is active, record the rise of every other channel's floor over its idle
  baseline; above 3 dB, mark B's transmissions in that window `desense: <A>` and count
  `rfwatch_desense_seconds_total{channel}` (new). The carrier detector's frozen floor already prevents false
  carriers from a raised floor in most cases.
- `check-config` warns on IQ-image pairs and on channels near the span edge (section 2). Per-channel gain doesn't
  exist; the remedy is placement and lower gain (#4).

## 9. Migration and test plan

Migration: nothing for single-channel users beyond the additive `channel` field/label (section 5); dashboards add
a `channel` variable. Multi-channel is opt-in via `[[channel]]`. Two dongles on one host stay two instances.

Tests:

- **Fixtures (this PR):** `MultiSynth` renders independent channels (offsets, bursts, CW IDs, CFO) into one IQ
  stream; `synth --channel FREQ,CALL,CFO,ID_EVERY,FIRST` writes them. Tests: a one-channel `MultiSynth` equals
  `Synth` byte for byte; a spectral check (Hann-windowed FFT) shows > 98 % of the energy inside the channel bands,
  each channel at its share, the carrier's peak at offset + CFO, and < −30 dB in a silent channel 25 kHz from an
  active one; three `Receiver`s on one stream each report only their own carrier, CFO (±15 Hz) and CW ID.
- Fractional rates (decision 29): five channels at 1.024 MS/s each see only their own transmission; 4FSK crosstalk
  at 2.5 MS/s stays below -30 dB (measured -59 dB); CFO, CW and 4FSK audio levels at 2.048 and 2.5 MS/s match the
  2.4 MS/s chain; multiples of 48 kHz are bit-identical to before (golden hashes); `scripts/e2e-synth.sh` replays
  2.048 MS/s cu8 and 2.5 MS/s cs16.
- Config: both shapes, every plan rule with its path, env overrides, port allocation.
- Pipeline/monitor: per-channel events, decode matching per channel, learners per channel.
- E2E: `scripts/e2e-multich.sh`: three channels via `synth --channel`, replay, per-channel event counts and CFO.
- API/UI: `?channel=` on every route, first-channel defaults (`*` merges heard/history/events), 400 on unknown,
  SSE filter, single-channel backward compatibility, switcher tests (done, decision 30).
- Performance: section 3 on Pi 5, Pi 4, Wyse 5070.
- Real RF: FerroSpot bed after the maintainer approves the frequency change (ferro-pi5 TX 438.650, ferro-2w TX
  438.750), dongle 00001090 or 00000978 on ferro-pi5.

## 10. Implementation steps

- [x] Decision 17, FR-1 and out-of-scope amended, this design
- [x] Multi-channel synthetic fixtures (`MultiSynth`, `synth --channel`) and spectral/cross-talk tests
- [x] Config: `channel` as table or list, `name`, `callsign`, `decoder`, `[channel.id]`; plan validation; `check-config` plan output; `examples/home-testbed-multichannel.toml` (decision 28)
- [x] DSP: split `Receiver` into shared front (conversion, clipping) and per-channel part; phasor NCO
- [x] Pipeline: N receivers on one DSP thread; per-channel audio to per-channel UDP ports
- [x] Decoder supervisor per digital channel; port allocation
- [x] Monitor: per-channel state, learners, history; `channel` on events; `stats` reshaped
- [x] Exporters: `channel` label, `rfwatch_channel_info`, docs/data-format.md table and migration note
- [x] API `?channel=`, `/api/v1/channels`; UI switcher; ground truth per channel (decision 30)
- [ ] UI overview row of channel cards (section 6; the switcher covers two or three channels)
- [x] `scripts/e2e-multich.sh` in CI
- [ ] Measure CPU (Pi 5, Pi 4, Wyse); shared front end only if over budget (toolbox x86 measured, section 3)
- [ ] Overload: `clipped` flag per transmission, desense detection
- [ ] Real-RF check on the FerroSpot bed (needs the maintainer's approval of the frequency move)
