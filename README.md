# RFWatch

[![䷼ AI-DECLARATION: auto](https://img.shields.io/badge/䷼%20AI--DECLARATION-auto-ede9fe?labelColor=ede9fe)](AI-DECLARATION.md)

> **Built with AI.** Most of RFWatch's code, tests and docs were written by an AI agent
> ([Hermes Agent](https://hermes-agent.nousresearch.com) running Claude) for the WA0RC
> station team. The maintainer delegated development decisions and merging to the agent, behind the CI gates; see
> [AI-DECLARATION.md](AI-DECLARATION.md) and the agent rules in [AGENTS.md](AGENTS.md).

**Receive-only, over-the-air monitor for amateur repeaters and hotspots.** One small container per
RTL-SDR dongle (or other SoapySDR radio, such as a HackRF or an SDRplay RSP; experimental, see
[host prep](docs/host-prep.md#8-soapysdr-devices-hackrf-airspy-sdrplay-)) listens to one station's output
frequency and reports what actually went out on the air, independent of the station's own logs:

- **Last heard on RF**: carriers, decoded DMR / D-Star / YSF / M17 calls (via [DSD-neo](https://github.com/arancormonk/dsd-neo)),
  signal level, SNR and the transmitter's frequency offset.
- **Station ID**: decodes CW IDs (and counts DMR roaming beacons), **learns the ID interval** from what it
  hears, shows the next expected ID, and flags an overdue one.
- **Exports**: one JSON line per event on stdout, OTLP/HTTP logs and metrics to a collector (Grafana
  Alloy), and Prometheus text on `/metrics`.
- **Web UI**: status, on air now, last heard, ID countdown, signal; live over SSE.

It never transmits and never connects to BrandMeister, reflectors or any other network.

## Screenshots

The web UI of one monitor watching the home test bed's DMR hotspot (438.650 MHz): on air now, the DMR beacon and CW ID
countdowns with the decoded ID, last heard with decoded DMR IDs and talkgroups, signal, receiver and totals.

![RFWatch web UI, desktop, dark theme](img/screenshots/dashboard-desktop.png)

<details>
<summary>Light theme</summary>

![RFWatch web UI, desktop, light theme](img/screenshots/dashboard-desktop-light.png)

</details>

On a phone the cards become swipeable pages (Overview, Last heard, Receiver):

<p>
  <img src="img/screenshots/dashboard-mobile.png" alt="Phone: overview page" width="260">
  <img src="img/screenshots/dashboard-mobile-heard.png" alt="Phone: last heard, DMR" width="260">
  <img src="img/screenshots/dashboard-mobile-receiver.png" alt="Phone: receiver page" width="260">
</p>

On a monitor with several channels on one dongle, a switcher row under the header picks the channel the cards show
(here the YSF hotspot of three):

![RFWatch web UI, desktop, three channels on one dongle](img/screenshots/dashboard-desktop-multichannel.png)

The screenshots come from recorded test-bed API responses (`scripts/screenshots.sh --fixture`); see
[img/screenshots/CAPTURED.md](img/screenshots/CAPTURED.md).

## Quick start

```sh
# One-time: give each dongle a serial so containers can tell them apart.
rtl_eeprom -d 0 -s RFW-A

cp examples/home-dmr.toml config/a.toml        # set freq, callsign, device serial
docker compose -f compose.example.yaml up -d rfwatch-a
open http://127.0.0.1:8090
```

No radio yet? Replay a synthetic hotspot recording:

```sh
rfwatch --config examples/home-dmr.toml synth --out /tmp/demo.cu8 --seconds 300 --id-every 60
RFWATCH_SDR_SOURCE=file RFWATCH_SDR_FILE=/tmp/demo.cu8 RFWATCH_DECODER_ENABLED=false \
  rfwatch --config examples/home-dmr.toml run
```

Replay also reads `.cs8`, `.cs16` (little-endian) and `.cf32` (little-endian) captures, e.g. from a HackRF,
SDRplay or Airspy; the format comes from the extension, or set it with `sdr.file_format` /
`RFWATCH_SDR_FILE_FORMAT` (`cu8`, `cs8`, `cs16`, `cf32`). `synth --format cs16` (or `--out demo.cs16`) writes the
synthetic recording in another format. Any sample rate inside the source's range works (RTL2832U ranges for
`rtl_tcp`, 48 kS/s-61.44 MS/s for files and SoapySDR); rates that aren't multiples of 48 kHz, like 2.048 or
2.5 MS/s, go through a fractional resampler.

## Configuration

A TOML file (`/config/rfwatch.toml`), and every key can be overridden with
`RFWATCH_<SECTION>_<KEY>` (e.g. `RFWATCH_SDR_GAIN_DB=8.7`, `RFWATCH_WEB_LISTEN=0.0.0.0:8090`).
Annotated examples: [`examples/`](examples/), including several channels on one dongle
([`home-testbed-multichannel.toml`](examples/home-testbed-multichannel.toml), `[[channel]]` list). `rfwatch
check-config` validates a file and prints the effective settings and the channel plan.

CFO readings include the dongle's own crystal error. `rfwatch calibrate --freq 162550000` measures it on a
reference carrier (NOAA Weather Radio, a GPSDO-locked generator) and prints the `sdr.ppm` and `sdr.ppm_fine` to set; stop the instance
using the dongle first ([host-prep.md](docs/host-prep.md#9-calibrate-sdrppm-against-a-known-carrier)).

## Analyze mode: learn the channel, then set the alerts

The thresholds out of the box (10-minute ID, 60 s grace, 3-minute stuck carrier, ±1.5 kHz CFO, 0.1 % clipping) are
starting points. To fit them to a real channel, let RFWatch log for **1-2 weeks**, then ask it:

```sh
# On the monitor's host: a /data volume, and the log on
RFWATCH_RECORD_ENABLED=true        # [record] enabled = true; files in /data/events, about 0.3-0.6 MB/day
# ... a week or two later
docker compose exec rfwatch-a rfwatch analyze --days 14 --utc-offset-h -6
rfwatch analyze --url http://monitor:8090 --remote     # from elsewhere: the instance's own report, a few tens of kB
rfwatch analyze --url http://monitor:8090              # no log yet: what the in-memory history holds
```

The report shows traffic by hour and weekday and every ID mechanism it finds (CW, callsign in decoded headers,
beacons, periodic short carriers, courtesy tones), with timing and class. It checks Part 97.119(a) (an ID within 10
minutes during a communication), lists anomalies, and gives a ready-to-paste `[id]`/squelch snippet and an alert
values table. With under 7 days of data it says how many more days it needs. `--json` for scripts, `--out` to keep
a copy. See decision 39 and [data-format.md](docs/data-format.md#rfwatch-analyze---json).

## Documentation

| Document | Content |
|---|---|
| [docs/requirements.md](docs/requirements.md) | Goal, requirements with status, out of scope |
| [docs/architecture.md](docs/architecture.md) | Components, data flow, API, build |
| [docs/data-format.md](docs/data-format.md) | Event fields, metrics, LogQL/PromQL examples |
| [docs/host-prep.md](docs/host-prep.md) | Dongle serials, udev, DVB blacklist, placement near transmitters, ppm calibration, event-log volume |
| [docs/decisions.md](docs/decisions.md) | Design decisions and why |
| [docs/methodology.md](docs/methodology.md) | Tracking, gates, testing |
| [AGENTS.md](AGENTS.md) | Rules for AI agents working in this repo |
| [docs/ux.md](docs/ux.md) | Web UI design |

## License

GPL-3.0-or-later. The image bundles DSD-neo and mbelib-neo (GPL / ISC, see their `LICENSE` and
`COPYRIGHT` files under `upstream/`) and Debian's `rtl-sdr`. DSD-neo is built with RFWatch's small,
additive patches from [`patches/dsd-neo/`](patches/dsd-neo/README.md) applied on top of the pinned commit.
