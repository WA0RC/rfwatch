# Requirements

**Goal:** know what a repeater or hotspot actually transmits, from an independent receiver, so a station that
looks healthy in its own logs but is off the air, late with its ID, drifting or overloaded gets noticed.

Status is against `main`: **done** (implemented and tested), **partial**, **planned**.

## Functional

| ID | Requirement | Phase | Status |
|---|---|---|---|
| FR-1 | One instance owns one SDR and watches one channel, or several fixed channels inside the SDR's span (decision 17, [multichannel.md](multichannel.md)). The SDR is an RTL-SDR through `rtl_tcp`, selected by serial or index, or any SoapySDR device (`HackRF`, SDRplay, Airspy, ...) through the receive-only `rfwatch-soapy-rx` helper, selected by `sdr.args` (decision 24). Any sample rate inside the source's range; rates that aren't multiples of 48 kHz go through a fractional resampler (decision 29, #20) | 1; several channels: 2; SoapySDR: 2 | RTL-SDR, one channel: done; several: partial (#28, decision 28: `[[channel]]` config and plan validation, DSP fan-out, one DSD-neo per digital channel, per-channel events, learners and metrics done and tested on synthetic IQ; per-channel API (`?channel=`, `/api/v1/channels`), UI switcher and ground truth per channel done, decision 30; Pi CPU measurement and real RF open); SoapySDR: partial (source, helper and image done and tested with a fake helper; untested on hardware; SDRplay RSPs: host-provided API, gain-reduction model and checks done, decision 36, RSPdx run open in #22) |
| FR-2 | Configuration from TOML, every key overridable by `RFWATCH_<SECTION>_<KEY>`; path-addressed validation errors | 1 | done |
| FR-3 | Detect carriers (noise-floor-relative squelch with hysteresis and hang time); report start, end, duration, level, SNR | 1 | done |
| FR-4 | Measure the transmitter's frequency offset (CFO) per transmission; `rfwatch calibrate` measures the dongle's own error on a reference carrier and suggests `sdr.ppm`, with the sub-ppm remainder corrected in software by `sdr.ppm_fine` (decisions 32, 33) | 1 | done (calibration tested on synthetic recordings; not yet run on real RF) |
| FR-5 | Decode DMR (BS and MS), D-Star, YSF and M17 headers/IDs through DSD-neo and attach them to the transmission | 1 | partial: wired and unit-tested on synthetic API rows; not yet verified on real RF |
| FR-6 | Decode CW IDs (auto pitch 400-1300 Hz, adaptive speed) and match the station callsign; only plausible CW (5-45 wpm, ≥ 3 characters, narrowband tone, stable pitch off the band edges, Morse timing) counts, so digital voice (DMR/YSF 4FSK) never becomes a CW ID | 2 | done (synthetic); false positives on real DMR/YSF RF fixed, real CW ID still to verify on RF |
| FR-7 | Count MMDVM DMR roaming beacons (short undecoded DMR carriers) as IDs | 2 | partial: heuristic, needs real-RF check |
| FR-8 | Learn the ID interval per ID kind (median of regular gaps, tolerance from spread); tell the ID pattern apart: periodic, activity-triggered, or periodic with a ceiling but deferred while busy (`pattern` in `/api/v1/ids`, decision 38); next expected ID; overdue flag, which means "idle long enough that an ID was due and none came", busy time discounted, and never with a carrier on the air at the due time (an ID due in traffic may be inside it, `hidden_gaps`, decision 41), nor while a carrier that began in time may still turn out to be the ID (decision 43); transmitting without an ID is FR-18 | 2 | done (overnight replay of both test-bed hotspots: CW `id_overdue` 5 → 2-3 per rig in 5 h, all at start-up or on the longest gaps, decision 38; DMR beacon `id_overdue` with the rig's config 4 → 1 overnight and 9 → 5 on a busy day, all left idle at the due time, decision 41; 5 → 4 with decision 43, the one beacon that began before its deadline) |
| FR-9 | Allow a configured ID interval that overrides the learned one (both shown); it is the ceiling while idle, and a learned after-traffic delay still defers it while busy | 2 | done |
| FR-10 | Events as JSON lines on stdout, field names compatible with the station's `dstar-rf` parser | 1 | done |
| FR-11 | OTLP/HTTP logs and metrics to a collector | 1 | done; logs verified against Alloy on ferro-pi5 2026-12-21 (#7), metrics there by scrape (`otlp_metrics = false`) |
| FR-12 | Prometheus text on `/metrics` | 1 | done |
| FR-13 | Web UI: status bar, on air, last heard (paginated, decoded identity, kind, duration, level/SNR, offset), ID cards (countdown, configured and learned period, last CW decode), signal, receiver (tuner, gain, bias tee, RF summary), totals; live via SSE; phone layout as swipeable pages | 1 | done |
| FR-14 | Read-only JSON API: `/api/v1/status`, `/api/v1/heard`, `/api/v1/events` (SSE); query endpoints for after-the-fact checks: `/api/v1/history`, `/api/v1/ids`, `/api/v1/rf` (decision 20) | 1 | done |
| FR-15 | Replay IQ recordings in cu8, cs8, cs16 or cf32 (`.cu8`/`.cs8`/`.cs16`/`.cf32`, or `sdr.file_format`) for fixtures and demos, and synthesize test recordings in each format | 1 | done |
| FR-16 | Correlate with ground truth ("station should be on air"): FerroSpot feed, Loki query (dstar-mon), BrandMeister | 3 | partial: FerroSpot SSE (`groundtruth.source = "ferrospot-sse"`, decision 23; per channel with `[channel.groundtruth]`, decision 30) done, unit-tested on recorded and synthetic stream payloads, not yet run against the rigs; Loki and BrandMeister planned (#12) |
| FR-17 | Grafana board for several monitors side by side; alert rules | 3 | partial: "RF monitors" board and alert rules in `deploy/observability` (decision 26), promtool unit tests and a dashboard lint in CI, every panel query run against a replay stack and the rigs' Loki; not yet imported into the Unraid stack, thresholds still to be set from 1-2 weeks of baseline (#13) |
| FR-18 | Detect a station transmitting more than 10 minutes without an ID during a communication (Part 97.119(a)): `id_gap` / `id_gap_end` events, `rfwatch_tx_since_id_seconds` and `rfwatch_id_gap_total`, `/api/v1/ids` `tx_since_id`, `?kind=id_gap`, a warning line on the CW ID card and the `RFWatchTxWithoutId` alert (decision 37); a carrier still on the air counts, so one long carrier is flagged when it crosses 10 min (decision 45, #80) | 2 | done (event-level replay of the test bed's real overnight traffic, both hotspots; seen live 2026-12-22, which found #80; the on-air path not yet seen live after deploy) |
| FR-19 | Analyze mode: a durable local event log (`[record]`) over days or weeks, and `rfwatch analyze`. It reports traffic by hour and weekday, discovers and classifies each ID mechanism, checks 97.119(a) with every accepted ID, and summarises durations, noise floor, SNR, CFO, clipping and decoder up time. It recommends `[id]`, squelch and alert thresholds as TOML and a values table, with a minimum-data rule | 3 | done (decision 39); recommends `id.inband_id` from the share of headers naming the station (decision 40) |
| FR-20 | In-band digital ID: decoded identity fields in call events (D-Star RPT1/RPT2, DMR talker alias), and an opt-in `id.inband_id` (off by default) that counts a decoded header naming the station's base callsign as an ID of kind `inband` for the learner (pattern `per_transmission`), the `id_gap` detector and `rfwatch analyze`. DMR radio IDs are never matched (not a callsign, Part 97.119(b)) | 3 | done (decision 40): unit tests, and the patched DSD-neo's `rpt1`/`rpt2` checked on upstream's D-Star IQ fixture; not yet seen live on WA0RC-B |

## Non-functional

| ID | Requirement | Status |
|---|---|---|
| NFR-1 | Receive only: never transmits, never connects to an amateur network | done (no TX code; DSD-neo built without SDR backends, fed audio only; the ground-truth client only reads the station's own read-only web API; the SoapySDR helper opens only an RX stream, enforced by `scripts/check-soapy-rx-only.sh` in CI and the image build, and by a cargo test, decision 24) |
| NFR-2 | Non-root container, read-only root filesystem, no capabilities, no `--privileged` | done |
| NFR-3 | Runs on a Wyse 5070 (J5005, no AVX) and on arm64 SBCs; two instances on one host | partial: amd64 and arm64 images built in CI; both run on emulated baseline CPUs (amd64: no-AVX Goldmont `Denverton-v2`; arm64: Cortex-A53), not yet two instances on real Wyse hardware |
| NFR-4 | Survives dongle unplug, `rtl_tcp`, `rfwatch-soapy-rx` or decoder crash: reconnect/restart with backoff, state shown in UI and metrics | done (code; Soapy helper restart covered by a fake-helper test); unplug test on hardware pending |
| NFR-5 | Low telemetry volume (the WA0RC site is on metered LTE): events per transmission, metrics every 30 s | done; measured 2026-12-20 on the home bed ([telemetry budget](telemetry-budget.md)): ~2 100 events/day, 18 MB/month raw per monitor; the WA0RC plan (events only via the site Alloy's 5-min batches, no `rf_start`, metrics scraped locally) is ~8 MB/month for both monitors. `export.otlp_events` and `export.otlp_metrics` (decision 35). To re-measure on `tailscale0` after commissioning (#16) |
| NFR-6 | Event and metric names are a stable interface (dashboards and alerts depend on them) | process rule |

## Out of scope (v1)

Transmitting or interrogating a repeater; voice audio decoding or recording; trunked systems; scanning or
retuning (several *fixed* channels inside one dongle's span are in scope, decision 17; channels beyond one span
need another dongle and instance); TLS for OTLP (the collector runs on the same host or LAN).
