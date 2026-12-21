# Methodology

## Tracking

GitHub issues, one milestone per phase (0 spike on real RF, 1 MVP, 2 ID learning, 3 dashboards/alerts/correlation,
4 WA0RC deployment), labels for type (`bug`, `feature`, `docs`), `area: dsp|decoder|web|export|image` and
`hardware`. Open design questions are `decision` issues; outcomes go to `decisions.md`. PRs say `Closes #N`.

## Gates (run before every push; CI runs the same)

| Gate | Command |
|---|---|
| Rust fmt, clippy `-D warnings`, tests | `scripts/rust-gates.sh` |
| End-to-end replay (synthetic recording through the real binary) | `scripts/e2e-synth.sh`, `scripts/e2e-multich.sh` (three channels on one 2.4 MS/s stream) |
| Web lint, typecheck, tests, build, audit | `scripts/web-gates.sh` |
| Image smoke test | `ENGINE=podman scripts/smoke-test.sh <image>` |
| arm64 portability (Cortex-A53, needs arm64 binfmt) | `ENGINE=podman scripts/arm64-check.sh <arm64 image>` |
| amd64 portability (no-AVX Denverton, needs `qemu-x86_64`) | `ENGINE=podman scripts/amd64-check.sh <amd64 image>` |
| Shell | `shellcheck scripts/*.sh` |
| Secrets | `gitleaks dir .` |

## Testing strategy

- **DSP without a radio:** every block (mixer, decimators, discriminator, carrier detector, CW detector and decoder)
  has unit tests on synthesized signals, and `Receiver` has an end-to-end test from cu8 bytes (carrier timing, CW
  text/speed/pitch, CFO within 5 Hz).
- **Calibration:** the carrier meter is tested on synthetic carriers with known offsets at 960 k, 1.024 M, 250 k and
  2.4 MS/s (the fractional resampler included), on cu8, on an FM-modulated reference, and on noise, drifting,
  mostly-off and sideband-dominated signals that must be rejected. `rfwatch calibrate` is tested end to end on
  synthetic file recordings of a dongle with a known ppm error: the suggestion is re-applied, and the re-run must
  read the predicted residual and suggest the same ppm. A fake `rtl_tcp` checks that it tunes below the reference.
- **Service:** `Monitor` is synchronous and takes `now`, so carrier/decode matching, learners and overdue
  transitions are tested without a clock; router tests use `tower::ServiceExt::oneshot`.
- **Whole binary:** `scripts/e2e-synth.sh` replays a 150 s synthetic hotspot recording and checks the JSON events;
  `scripts/e2e-multich.sh` replays three hotspots in one 2.4 MS/s recording (two on adjacent 25 kHz channels) and
  checks that each channel reports only its own carriers, CW IDs and CFO.
- **Event-level replays of real traffic:** `crates/rfwatch/src/testdata/id-gap-overnight.txt` is five hours of
  the home test bed's two hotspots (06:02-11:08 UTC on 2026-12-20, from the live `/api/v1/history`: carrier start
  and end, kind, CW decodes; no callsigns of users or radio IDs). The `id_gap` tests feed it through `Monitor` as
  receiver and decoder events with a 1 s tick and check the gaps against the figures worked out from the same data
  by hand: ferro-2w 5 runs and 41 transmissions past 10 min, ferro-pi5 5 runs (worst 1859 s between CW IDs), or 2
  runs and 4 transmissions when beacons count as IDs. The ID learner's test (decision 38) replays the same night with
  and without the rigs' `expected_interval_s = 600` and pins every CW `id_overdue`: start-up (nothing learned yet),
  one ID on pi5 that came 93 s later than the learned after-traffic delay, and the replay's silent last 25 min,
  where the IDs really stop. Recording events instead of IQ keeps a night in 13 KB; take a
  new dump with `GET /api/v1/history?since=...&limit=5000` when a detector needs the timing of real traffic.
  `crates/rfwatch/src/testdata/beacon-busy-day.txt` (same format) is ferro-pi5's busy 2026-12-21, 06:13-16:23
  UTC, taken from the rig's event log (`[record]`, decision 39) for one uninterrupted run between two
  restarts. Replayed with the rig's `expected_interval_s = 600` it reproduces the live instance's 9 beacon
  `id_overdue`, each within a second, before the change. It pins decision 41 (an ID due in traffic may be inside
  it): beacon `id_overdue` 9 → 5, plus 4 → 1 on the overnight fixture, and every one left was idle at the due time.
  Decision 43 (a carrier that began in time and may be the beacon holds `overdue`) takes it to 4: the 08:34 one,
  a beacon that began 0.8 s before its deadline and counted only once its carrier ended and the decode wait was
  over. The test pins each remaining overdue's length too (7 s, 381 s, 16 s and the tail), so a new blip shows.
  The first CW start-up overdue on each rig went as well, because it fell due during a run of calls. Cut a new
  fixture from the event log by run (between `stats` `change: sdr_up` lines), because a restart resets the learners.
- **Real RF (phase 0):** record IQ from the home rigs with `rtl_sdr`, keep the captures as fixtures, and check the
  decoder path against what the rigs logged (FerroSpot MQTT `received network` lines = transmitted to RF).

## Rules for agents

In [`AGENTS.md`](../AGENTS.md) at the repo root (decision 34).
