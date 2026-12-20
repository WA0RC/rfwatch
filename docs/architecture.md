# Architecture

```
                     ┌──────────────────────── rfwatch container (one per dongle) ────────────────────────┐
 RTL-SDR ──USB──▶ rtl_tcp (child) ──TCP──▶ source ──IQ chunks──▶ DSP thread (rfwatch-dsp Receiver)
                     │                                             │  mixer → FIR decimators → 48 kHz channel
                     │                                             │  power/noise floor/carrier detector
                     │                                             │  FM discriminator → CFO, CW tone + Morse
                     │                                             ├──▶ 48 kHz s16 audio ──UDP──▶ DSD-neo (child)
                     │                                             │                                  │ NDJSON API (loopback)
                     │                                             ▼                                  ▼
                     │                                     Monitor (state: carrier ↔ decode matching,
                     │                                     ID learners, history, counters)
                     │                                             │
                     │          ┌──────────────┬──────────────────┼─────────────────┐
                     │          ▼              ▼                  ▼                 ▼
                     │     stdout JSON    OTLP/HTTP          /api/v1 + SSE       /metrics
                     └─────────────────────────────────────────────────────────────────────────────┘
```

## Components

| Crate / dir | Role |
|---|---|
| `crates/rfwatch-config` | Config model, TOML + env overrides, validation, `rtl_tcp` / DSD-neo argument builders |
| `crates/rfwatch-dsp` | Pure DSP, no I/O: `Receiver` (IQ bytes + `IqFormat` in → audio + carrier/CW events), sample formats (`iq`), filters, discriminator, carrier detector, CW decoder, synthesizer (one channel, or several in one stream with `MultiSynth`; any sample format) |
| `crates/rfwatch-learn` | `IdLearner`: ID period, mode, next expected, overdue |
| `crates/rfwatch` | The service: sources, DSP thread, decoder supervisor, `Monitor`, ground-truth client and correlator, exporters, web server, CLI |
| `web/` | Preact UI, embedded into the binary at build time (`rust-embed`) |
| `upstream/` | DSD-neo and mbelib-neo submodules, built into the image |

## Data flow details

One channel per instance today; several channels per dongle are designed in [multichannel.md](multichannel.md).


- **Source**: `rtl_tcp` client (12-byte greeting, then tuning commands: sample rate, frequency, ppm, gain mode/gain,
  AGC off; always cu8), or IQ file replay (optionally paced in real time at `sample_rate` × bytes per sample).
  Chunks of up to 32 KiB, always whole samples, go into a bounded channel tagged with their `IqFormat`; a full
  channel drops the chunk and counts it (`dropped_chunks` in the `stats` event). Each (re)connect sends a `Reset` with
  the wall-clock time of stream second 0.
- **Sample formats** (`rfwatch_dsp::iq::IqFormat`): `cu8`, `cs8`, `cs16` (LE) and `cf32` (LE), interleaved I/Q.
  Raw bytes stay raw until the `Receiver`, which counts clipped components on the raw values and converts to
  `Complex32` once (full scale = 1.0 per component, so dBFS readings match across formats). Clipped component:
  cu8 code 0 or 255; cs8 -128 or 127; cs16 \|x\| ≥ 32440 (99 % of full scale, just under the top code of a
  left-justified 12/14/16-bit ADC); cf32 \|x\| ≥ 1.0 or NaN. `rfwatch_adc_clip_ratio` is clipped components /
  (2 × samples) for every format. A file's format is `sdr.file_format`, or inferred from the extension. Sample-rate
  limits are still the RTL2832U's, in `Config::validate`; per-source capabilities come with SoapySDR (#20, #21).
- **Receiver**: the channel is shifted to 0 Hz and decimated in stages (factors 5/4/3/2) to 48 kHz; the last stage
  is the channel filter (`channel.bandwidth_hz`). Power is measured per 10 ms block. The noise floor follows drops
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
- **Decoder**: DSD-neo runs as a child with `-i udp:127.0.0.1:<pcm_port> -s 48000 -o null --api <api_port> -f<mode>`
  and gets our discriminator audio in 20 ms datagrams. RFWatch subscribes to the API's `event` topic. A decoded row
  arriving during a carrier is attached to it; a carrier that ends without one waits `DECODE_WAIT_S` (2.5 s) for a
  late row, then is reported without it. A decode without a carrier we saw becomes a standalone `call` event.
- **Kinds** (`rf_end.kind`): `call` (decoded), `cw_id` (a plausible CW message decoded on it; also when the text
  does not match the callsign, then `cw_match` is false and the ID learner is not fed), `beacon` (DMR channel, undecoded,
  0.3-5 s, if `id.beacon`), `carrier` (anything else).
- **ID learners**: one per ID kind (`cw`, `beacon`). `call` and `carrier` transmissions count as activity, which
  separates periodic IDs from activity-triggered ones. `tick` (every 0.5 s) emits `id_overdue` / `id_ok` on changes.
- **Ground truth** (FR-16, decision 23; off unless `groundtruth.source` is set): a client task reads FerroSpot's
  typed SSE stream (`/api/v1/stream?topics=calls,modem,health`, anonymous, HTTPS through rustls/ring with the
  system CA bundle, or plain HTTP) and hands its events to the `Monitor`'s correlator (`groundtruth/`). It reconnects
  with backoff (1 s → 60 s), sends `Last-Event-ID` so FerroSpot replays a gap, and drops a stream that is silent
  for 20 s. Each FerroSpot call is a window `[started, started + duration_s]` on the hotspot's clock; each carrier
  (from `rf_start`, closed by `rf_end`) or carrier-less decoded `call` is a heard interval. A window matches a heard
  interval when they overlap after widening the window by `tolerance_ms` each way, so one long DMR carrier can cover
  several network calls. Expected on air: network calls, and RF calls while FerroSpot reports `radio.duplex`
  (`rejected` calls never). Judged on `tick` at end + tolerance + 1 s: an expected window without a match is
  `gt_missing` (only if the SDR was up since the window began); a `call`/`carrier` transmission that no call of
  either source overlaps is `gt_unexpected` (only if the stream was up since before it; `cw_id` and `beacon` are
  exempt, since FerroSpot reports neither). Snapshots open windows for active calls and close known ones, but
  ended calls in them are not judged (they may predate RFWatch). Windows without an end are dropped after 15 min.

## HTTP API (read-only)

| Route | Content |
|---|---|
| `GET /api/v1/status` | Snapshot (see `Monitor::status`); `groundtruth` is `null` when off |
| `GET /api/v1/heard?offset=&limit=` | Last-heard rows (rf_end/call events), newest first, limit ≤ 500 |
| `GET /api/v1/signal` | Channel power and noise floor, 1 s samples, last 5 minutes (sparkline) |
| `GET /api/v1/history?since=&until=&kind=&min_dur_s=&after=&limit=` | Kept events (`rf_end`, `cw_id`, `call`, `id_overdue`, `id_ok`, `gt_missing`, `gt_unexpected`), oldest first, cursor pages; `oldest` and `truncated` report retention. Ring of `web.query_history` events (default 20 000, ≥ 24 h of a busy hotspot), memory only. Limit 1-5000, default 500 |
| `GET /api/v1/ids` | Per ID kind (`cw`, `beacon`): last, count, period (in force / learned / configured), next expected, overdue; for CW the last decode (text, wpm, pitch, match) |
| `GET /api/v1/rf?n=&kind=` | Last, median and p95 of `cfo_hz`, `rssi_dbfs` and `snr_db` over the last `n` transmissions (1-500, default 20), plus the configured `ppm` |
| `GET /api/v1/events` | SSE: `status` immediately and every second; `event` for each event; max 16 subscribers |
| `GET /metrics` | Prometheus text (`export.prometheus`) |
| `GET /healthz` | `ok` |
| anything else | Embedded web UI (SPA fallback to `index.html`) |

Query parameters are validated: a bad or unknown parameter is HTTP 400 with `{"error": "..."}`. Field docs for the
query endpoints are in [data-format.md](data-format.md#query-api).

## Processes and supervision

`tini` is PID 1 and runs `rfwatch`, which supervises its two helpers with exponential backoff (1 s → 60 s):
`rtl_tcp` (when `sdr.run_rtl_tcp`) and DSD-neo (when the decoder is enabled for a digital mode). Children are
killed when RFWatch exits.

On each `rtl_tcp` connection RFWatch reads the greeting (tuner type, gain count), snaps `sdr.gain_db` to the
nearest step in librtlsdr's table for that tuner, logs requested and effective gain, and reports both in the status
`sdr` block and `rfwatch_sdr_gain_db` (decision 22). Bias tee (`-T` on the child, command 0x0e on the connection) is
sent only when `sdr.bias_tee = true`.

## Build and CI

- Image stages: web (Node) → rust (cross-compiled with `tonistiigi/xx`, `cargo auditable`) → dsdneo (CMake/Ninja,
  headless, no SDR or audio backends) → runtime (Debian trixie slim, `rtl-sdr`, `tini`, non-root UID 1000).
- CI (`.github/workflows/ci.yml`): Rust fmt/clippy/test + end-to-end replay, cargo-deny, web lint/typecheck/test/
  build/audit, actionlint/hadolint/shellcheck, gitleaks, image build + smoke test, aggregated as `CI OK`.
- Portability (NFR-3): DSD-neo and mbelib-neo build without `-march/-mcpu=native` (decision 14), and both image
  architectures run their binaries on a conservative emulated CPU, failing on SIGILL or any signal death.
  arm64: `scripts/arm64-check.sh` under `QEMU_CPU=cortex-a53` (ARMv8.0, decision 16). amd64:
  `scripts/amd64-check.sh` extracts the image rootfs and runs the binaries with `qemu-x86_64 -cpu
  Denverton-v2 -L <rootfs>` (Goldmont, no AVX/AVX2/FMA/BMI, standing in for the Wyse 5070's J5005; decision 21).
  CI runs both on PRs that touch the image build; the Image workflow runs both before it publishes.
- Image workflow: Grype scan (high, fixed only) and both portability checks gate; push to `ghcr.io/wa0rc/rfwatch` for amd64 + arm64 from `main`,
  tags and the weekly rebuild, with SBOM and provenance attestation.
