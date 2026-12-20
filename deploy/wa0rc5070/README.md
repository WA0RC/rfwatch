# wa0rc5070: RFWatch at the WA0RC club station (draft)

> **Untested.** None of this has run on the Wyse. The configs parse and pass a unit test of the LO plan
> (`wa0rc_examples_keep_the_lo_off_site_receivers`). Everything else needs commissioning on site (issue #16).

There are two monitors on the Dell Wyse 5070 (Docker CE + Komodo), one RTL-SDR (Nooelec NESDR SMArt) each:

| Container | Watches | Dongle serial | Config | Web / `/metrics` |
|---|---|---|---|---|
| `rfwatch-dstar` | WA0RC-B D-Star, out 442.525 (in 447.525) | `RFW-DSTAR` | [`examples/wa0rc-dstar.toml`](../../examples/wa0rc-dstar.toml) | `10.0.0.250:8090` |
| `rfwatch-dmr` | KD0JWD DMR (XPR 8300), out 145.230 | `RFW-DMR`, behind a 2 m band-pass | [`examples/wa0rc-dmr.toml`](../../examples/wa0rc-dmr.toml) | `10.0.0.250:8091` |

Files:
- `compose.yaml`: the Komodo stack (it belongs in `WA0RC/dell5070-komodo`, `stacks/rfwatch`). Copy the two example
  TOMLs to `config/`.
- `alloy-rfwatch.alloy`: the OTLP receiver and the forward to vm01. Also two snippets: one keeps the rfwatch Docker
  logs local, the other is an optional metric allowlist.
- `prometheus-rfwatch.yml`: a 15 s LAN scrape job for the Wyse Prometheus.

## Prerequisites

1. **Host prep playbook:** `playbooks/rfwatch-host-prep.yml` in `gx1400/semaphore-playbooks` (PR #12, merged; issue
   #15). It installs the DVB blacklist (and rebuilds the initramfs), `rtl-sdr`, and
   `/etc/udev/rules.d/60-rfwatch.rules` (0bda:2838 → `plugdev`, 0660). It ends with a read-only check that lists
   dongles and serials. Run it with `--check --diff --limit wa0rc5070` first (dry run 2026-12-19: ok=11 changed=3,
   `plugdev` = GID 46, which matches `group_add`), then for real.
2. **Dongle serials:** with only that dongle plugged in, run `rtl_eeprom -s RFW-DSTAR` (and `-s RFW-DMR` on the other),
   then replug. This is a manual step ([host prep](../../docs/host-prep.md) step 1). Check with `rtl_test -d RFW-DSTAR -t`.
3. **ppm:** for each dongle, run `docker compose run --rm rfwatch-dstar calibrate ...` on a known carrier, for example
   NOAA 162.550 (host prep section 9). Then set `sdr.ppm` and
   `sdr.ppm_fine`.
4. **Alloy OTLP receiver** (`alloy-rfwatch.alloy`):
   - publish 4318 to the rfwatch containers only;
   - set `ALLOY_OTLP_ENDPOINT` (placeholder `http://172.17.0.1:4318`, the docker0 address);
   - add the `rfwatch-*` drop rule to the off-site Docker log fan-out.
5. **Image tag:** pin a release tag or digest instead of `:main`.
6. **Event log for analyze mode** (decision 39): `install -d -o 1000 -g 1000 data/dstar data/dmr` next to
   `compose.yaml`. Both monitors log locally (`RFWATCH_RECORD_ENABLED`), about 2 MB a week each.

## Finding out how the repeaters identify

Nobody knows yet how either repeater IDs. WA0RC-B may rely on the callsign in its D-Star headers (RPT1/RPT2, which
RFWatch does not record yet: #66). KD0JWD's XPR 8300 may or may not send a MOTOTRBO CWID (TX-interval/mix-mode
timers). For the first 1-2 weeks after commissioning:

- Leave `id.cw = true` on the DMR monitor, so an analog CWID gets decoded if there is one. Consider setting it on
  the D-Star monitor for the same window too (`RFWATCH_ID_CW=true`): it costs nothing, and it proves the negative.
- Then, from home over Tailscale: `rfwatch analyze --url http://10.0.0.250:8090 --remote` (and `:8091`). This fetches
  each monitor's own report (10-40 kB), not its events. The report lists every candidate mechanism with counts,
  timing and class. It says "NO STATION ID SEEN" loudly if there is none, and recommends `[id]` settings for each
  monitor. With under 7 days it says how many more it needs.

## Frequency plan (LO leakage)

The R820T's local oscillator runs about **3.57 MHz above `center_hz`** and leaks a little from the antenna port. A
nearby receiver tuned near it, or near one of its harmonics, can lose sensitivity. The site has two receivers that
matter: the **KD0JWD-5 iGate at 446.175** and the **WA0RC-B input at 447.525**.

| Monitor | Channel | Old centre → LO | New centre (offset) | New LO | Distance to iGate 446.175 | Distance to D-Star in 447.525 |
|---|---|---|---|---|---|---|
| D-Star | 442.525 | 442.425 → 445.995 (**180 kHz** from the iGate) | **441.725** (+800 kHz) | 445.295 | 880 kHz | 2.23 MHz |
| DMR | 145.230 | 145.130 → 148.70, **3 × LO = 446.10 (75 kHz from the iGate)** | **144.530** (+700 kHz) | 148.10 (3 × LO = 444.30) | 1.88 MHz | 3.23 MHz |

- **Why D-Star goes low:** for a 442.525 channel, the LO can only sit between about 445.1 MHz (channel at the top of
  the span) and 447.1 MHz (channel at the bottom). Both receivers are in or just past that range. The low end is
  furthest from both: 880 kHz from the iGate here, against about 970 kHz with the channel at the very edge of the
  usable span.
- **Why the DMR LO's third harmonic matters:** the R820T's LO is a square-ish PLL output, so its odd harmonics are
  the likely spurs. The new 444.30 MHz harmonic is also outside the D-Star monitor's own span (440.5-442.9 MHz).
- **Sample rate:** both offsets need **2.4 MS/s**. The usable span is 0.375 × 2.4 MHz = ±900 kHz, and the channel
  plan allows 1.19 MHz. CPU use on the J5005 (no AVX) is not measured yet. Decision 28 measured 1.9 % of an i9 core
  for one channel at 2.4 MS/s, so expect a few tens of percent of a J5005 core per monitor. Check `rfwatch_stream_lag_seconds`.
- **Unit test:** the plan is pinned by `wa0rc_examples_keep_the_lo_off_site_receivers` in `rfwatch-config`. It requires
  at least 800 kHz between the LO (D-Star) or 3 × LO (DMR) and both site receivers.

**Commissioning check (not done):**
1. With an SDR or the service monitor, read the iGate's and the D-Star repeater's receive noise floor (or the
   ID-RP4000V's S-meter on the input) with each dongle unplugged, then plugged in and running.
2. Do the same with the dongle on its antenna.
3. If the floor rises, move `center_hz`. Keep the `RFW-DSTAR` LO below the iGate, keep the DMR 3 × LO off 446.175 and
   447.525, and re-run the unit test.
4. Also check overload: keep `gain_db = 0` and watch `rfwatch_adc_clip_ratio` while the 25 W D-Star transmitter and
   the XPR key up. Add an attenuator if it isn't 0.

## Export settings (LTE budget)

Measured volumes and the reasoning are in [docs/telemetry-budget.md](../../docs/telemetry-budget.md). In short:

| Path | Setting | WAN cost |
|---|---|---|
| Every event to the local Loki | `export.stdout_json = true` (default), Alloy `job=docker` | none (LAN) |
| Events to vm01 | `export.otlp_endpoint` = site Alloy; `export.otlp_events` = every kind except `rf_start`; Alloy → existing `loki.write` to vm01 (5-min batches, WAL) | ~4 MB/month per monitor (estimate) |
| Metrics | `export.otlp_metrics = false`; the Wyse Prometheus scrapes `:8090`/`:8091` every 15 s | none (LAN) |
| Metrics to vm01 (optional, later) | 10-series allowlist in Alloy's 60 s off-site scrape | +2-5 MB/month per monitor |

The off-site feed for both monitors comes to about **8 MB/month**. The station already used about 280 of its 300 MB
(measured 2026-11-17), so this fits, but with little room to spare. After commissioning, measure `tailscale0` for an
hour with the monitors on and then off (the 2026-11-17 method). Expect about 3 B/s.

## Open

- Ground truth: the D-Star Loki correlator (dstar-mon `ctrl_tx_voice_pkts`) and the BrandMeister one for KD0JWD
  (#12) aren't in these configs yet.
- DMR input frequency and colour code: to be confirmed from BrandMeister or the repeater.
- Whether the XPR sends a CW ID (the learner will show it).
- Placement: antennas, the band-pass filter, any attenuator.
