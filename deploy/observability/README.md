# RFWatch observability: "RF monitors" board and alert rules

FR-17, issue #13, decision 26. These files are not part of the image. The observability stacks copy them, pinned
to an RFWatch commit, and this repo checks them in CI against the metric and event names in
[docs/data-format.md](../../docs/data-format.md).

| File | What |
|---|---|
| `grafana/rf-monitors.json` | Grafana dashboard "RF monitors" (uid `rfwatch-rf-monitors`) |
| `prometheus/rfwatch.rules.yml` | Prometheus alert rules (group `rfwatch`, evaluated every 15 s) |
| `prometheus/rfwatch.rules.test.yml` | `promtool test rules` cases: stuck carrier, ID overdue (single- and two-channel), SDR down, TX without ID, down (scrape and no samples), ground truth missing and down (single- and two-channel), frequency offset, decoder down, ADC clipping |
| [`../../scripts/check-observability.sh`](../../scripts/check-observability.sh) | The CI check: promtool check + tests, dashboard lint, metric names documented |

Why here and not in the observability repos: the names are this repo's interface (NFR-6). With the board and
rules next to them, one PR changes both and CI catches drift. The stacks still decide what gets deployed and when.

Run the checks locally (needs jq and podman or docker):

```sh
ENGINE=podman scripts/check-observability.sh
```

## Import into a stack

**Unraid (komodo-unraid `stacks/observability`).** Grafana provisions every JSON under `dashboards/`, one folder
per subdirectory, read-only. Prometheus loads `rule_files: ["/etc/prometheus/rules/*.yml"]`. Copy both at a
pinned commit:

```sh
rev=<rfwatch commit>
base=https://raw.githubusercontent.com/WA0RC/rfwatch/$rev/deploy/observability
curl -fsSLo stacks/observability/dashboards/RF/rf-monitors.json "$base/grafana/rf-monitors.json"
curl -fsSLo stacks/observability/prometheus/rules/rfwatch.rules.yml "$base/prometheus/rfwatch.rules.yml"
```

Then make the rules readable by Prometheus. **Don't bind-mount the checkout directly on Unraid:** Komodo's checkout
there is root-only, and Prometheus runs as `nobody` (65534), so it would silently load no rules. komodo-unraid
(gx1400/komodo-unraid#103) copies the rules with a one-shot root step (`prometheus-rules`) into
`appdata/observability/prometheus-rules`, owned by 65534, and Prometheus mounts that copy read-only and waits for
the step. That's the same pattern as the `grafana-dashboards` step. Record the source commit next to the files
(`RFWATCH_VERSION`). Komodo doesn't restart a service
when only a mounted file changed, so run `RestartStack {services: [prometheus, grafana]}` after the deploy (the
`grafana-dashboards` copy step runs on every deploy). Then check `/api/v1/rules` and the board.

**No datasource uids to edit.** The board picks Prometheus and Loki through the `ds_prometheus` / `ds_loki`
variables, which default to the instance's default datasource of each type. On grafana.nas these are uids
`prometheus` and `loki`. Alertmanager routes on `severity` (`critical` / `warning`).

## Labels the board and rules expect

| Label | From | Values today |
|---|---|---|
| `station` | RFWatch (`station.name`), every series and event: the **monitor instance** (one receiver, one dongle; decision 44) | `ferro-bed-438`, `ferro-bed-433` |
| `channel` | RFWatch (`[[channel]] name`), per-channel series and events: the **watched hotspot or repeater** | `ferro-pi5`, `ferro-2w` (on `ferro-bed-438`); `ferro-pi4-m17`, `ferro-pi5-rx` (on `ferro-bed-433`) |
| `site` | RFWatch (`station.site`) | `home` |
| `id_kind`, `kind`, `result` | RFWatch, on the metrics in data-format.md | |
| `job` | the scrape: must be `rfwatch` (`RFWatchDown` reads `up{job="rfwatch"}`) | `rfwatch` |
| `instance` | the scrape (the rig's Alloy sets the host name) | `ferro-pi5` |
| `cluster`, `monitor` | the rig's Alloy (remote_write, target label) | `ferrospot-rigs`; `dmr` (:8090), `ysf` (:8091) |

A single-channel config names its one channel after `station.name`, so `station` and `channel` are equal there
and the old per-station view still holds. On a multi-channel monitor every alert about the watched station is per
channel (`RFWatchIDOverdue` aggregates `by (station, site, channel, id_kind)`) and names it first:
`ferro-2w (ferro-bed-438, home): cw ID overdue`; on a single-channel monitor the summary stays
`ferro-pi5 (home): ...`. Alerts about the monitor (SDR, scrape, clipping, lag) stay per `station`, and the
per-channel monitor alerts (decoder, ground-truth stream, clock offset) add the channel: `RFWatch ferro-bed-438
(home): decoder down on ferro-2w`. Joins to a per-stream series (`rfwatch_sdr_up`) use `on (station, site)`; joins
between per-channel series (the ground-truth stream gate) use `on (station, site, channel)`.

The FerroSpot rigs' Alloy copies `station` into `channel` on series that have none (the per-stream ones, such as
`rfwatch_sdr_up{station="ferro-bed-438", channel="ferro-bed-438"}`). Nothing here relies on it, but it is why the
board's `channel` variable reads `rfwatch_carrier_active` rather than `rfwatch_sdr_up`.

Both RFWatch instances on ferro-pi5 (`:8090` = `ferro-bed-438`: ferro-pi5 DMR 438.650 and ferro-2w YSF 438.750;
`:8091` = `ferro-bed-433`: ferro-pi4-m17 M17 433.450 and ferro-pi5-rx, the DMR uplink on 433.650 without ground
truth) get the same `job` and `instance`. Without a per-target label (`station`, or the rig's `monitor`), their two
`up` series would collide and `RFWatchDown` couldn't name the monitor. Give each target its `station`, keep
RFWatch's own labels (`honor_labels`), and scrape at 15 s, so `RFWatchStuckCarrier`'s `for: 30s` sees two samples
(the FerroSpot rigs scrape at 30 s today):

```alloy
prometheus.scrape "rfwatch" {
  targets = [
    {"__address__" = "127.0.0.1:8090", "station" = "ferro-bed-438"},
    {"__address__" = "127.0.0.1:8091", "station" = "ferro-bed-433"},
  ]
  scrape_interval = "15s"
  honor_labels    = true
  forward_to      = [prometheus.relabel.rfwatch.receiver]
}

prometheus.relabel "rfwatch" {
  rule {
    target_label = "instance"
    replacement  = sys.env("RIG_NAME")
  }
  rule {
    target_label = "job"
    replacement  = "rfwatch"
  }
  forward_to = [prometheus.remote_write.unraid.receiver]
}
```

Logs: the Loki panels read RFWatch's stdout JSON lines. The default stream selector, the `log_selector` variable
(`{container=~"rfwatch.*"}`), matches the rig's journal streams (`{cluster="ferrospot-rigs", job="journal",
container="rfwatch-dmr"}` and `rfwatch-ysf`). The queries then filter on `source=rf-monitor` and on the `station`,
`channel` and `site` JSON fields, so stream labels don't need to carry them.

### OTLP events on the FerroSpot rigs (logs only)

The rig's Alloy (FerroSpot team's config) runs an `otelcol.receiver.otlp` on the podman bridge gateway,
`10.88.0.1:4318`, **for logs only**: it forwards them through `otelcol.exporter.loki` to the Unraid Loki with the
static labels `job="rfwatch"`, `cluster="ferrospot-rigs"`, `host=<rig>`. It has no metrics pipeline, because the
same Alloy already scrapes `/metrics` (above). So each RFWatch config on a rig sets:

```toml
[export]
otlp_endpoint = "http://10.88.0.1:4318"
otlp_metrics  = false   # required: the receiver drops metrics posts (HTTP 404 / connection reset)
```

Without `otlp_metrics = false` the logs still arrive, but every metrics push fails and the instance logs
`OTLP export failing (events are queued) error=metrics: ...` every 30 s. Leave `stdout_json` on (the default):
the board reads the journal stream.

In Loki the stream is `{job="rfwatch", host="ferro-pi5", instance=<station>}` (`instance` comes from
`service.instance.id`). The line is the exporter's JSON envelope, and the RFWatch event is its `body`, kept as a
string, so a plain `| json` does **not** find `event`. Use either the attributes or a second parse:

```logql
sum by (resources_station) (count_over_time({job="rfwatch"} | json | attributes_event="rf_end" [1h]))
{job="rfwatch", host="ferro-pi5"} | json body | line_format "{{.body}}" | json | event="rf_end"
```

Verified on ferro-pi5 on 2026-12-21 (#7): both instances' events arrive in Loki, and there have been no export
warnings since the switch to logs only.

## Adding the WA0RC site (wa0rc5070)

1. Set `station.site = "wa0rc"` and a `station.name` per watched station (e.g. `WA0RC-B`) in each RFWatch config.
   Names must be unique across sites. The variables are built from `label_values(rfwatch_sdr_up, site)`.
2. Scrape each instance with `job="rfwatch"` and a `station` target label (as above), and remote_write to the stack
   that alerts for the site. Logs: the containers' names should start with `rfwatch`, or set `log_selector`.
3. Import the board and rules into that stack (or rely on the central Unraid copy), and route `site="wa0rc"` in
   Alertmanager if it should page differently. The site is on metered LTE (NFR-5): scrape on the station's LAN
   only. A 15 s scrape across the LTE link would be about 1.1 GB/month per instance. Off site, send events through the
   site Alloy's batched Loki feed instead ([telemetry budget](../../docs/telemetry-budget.md),
   [`deploy/wa0rc5070`](../wa0rc5070/README.md)). Logs that arrive over OTLP carry `app`, `station`, `site` and
   `mode` labels and have no `container`, so set `log_selector` to `{app="rfwatch"}` on that stack.
4. Analog (FM) channels: `RFWatchDecoderDown` skips them by itself (`rfwatch_decoder_enabled` is 0 there, and they
   export no `rfwatch_decoder_up`).

## Panels

Variables: `site`, `station` (the monitors) and `channel` (the watched stations on them, from
`label_values(rfwatch_carrier_active{site=~"$site", station=~"$station"}, channel)`); all three multi-select with
All. Every per-channel query filters on `$channel` and keeps the channel apart (#78): nothing is a `max` over two
hotspots.

Overview row, across the selected monitors and channels: monitor state (SDR per monitor, decoder and ground truth
per `station/channel`), on-air timeline per `station/channel`, the Loki last-heard table (`rf_end` with channel,
decoded identity, SNR, CFO), the ID and ground-truth events table (`id_overdue`, `id_ok`, `id_gap`, `id_gap_end`,
`gt_missing`, `gt_unexpected`, with channel) and their hourly counts per `station/channel`. One repeated row per
monitor (`station`), its panels split by channel: status (reporting and SDR for the monitor, decoder and ground
truth per channel), last-heard age and current carrier (red from 180 s) per channel, effective gain and stream lag
(per monitor), on-air timeline, carrier duration with the 180 s line, channel power vs noise floor, SNR, CFO with
±1.5/±3 kHz lines, ADC clip ratio (per monitor: last 15 min, as the alert, and since the stream started), airtime,
transmissions per hour by channel and kind, an ID table per channel and kind (last, next due, overdue, period,
confidence), time to next ID, ID overdue timeline, TX since the last ID with the 10 min line, ground truth
matched/missing/unexpected per 15 min, clock offset, stream lag. A channel without ID tracking or a ground-truth
feed (ferro-pi5-rx) simply has no rows in those panels.

## Alerts

| Alert | Fires when | for | Severity |
|---|---|---|---|
| `RFWatchDown` (`reason=scrape`) | `up{job="rfwatch"} == 0` | 2m | critical |
| `RFWatchDown` (`reason=no_samples`) | a station that reported in the last 6 h sends nothing (remote_write path dead, target gone) | 5m | critical |
| `RFWatchSDRDown` | `rfwatch_sdr_up == 0` | 2m | critical |
| `RFWatchDecoderDown` | `rfwatch_decoder_up == 0` on a channel with `rfwatch_decoder_enabled == 1`, SDR up | 5m | warning |
| `RFWatchStuckCarrier` (`reason=undecoded`) | `rfwatch_carrier_undecoded_seconds > 180`: a carrier still up with nothing decoded on it for 3 min (fires during the TX; a busy duplex hotspot decodes every call and doesn't fire, decision 42). Monitors without the gauge: `rfwatch_carrier_duration_seconds > 180` | 30s | critical |
| `RFWatchStuckCarrier` (`reason=long`) | `rfwatch_carrier_duration_seconds > 1800` on a carrier that still decodes (network loop, a talkgroup that never rests) | 30s | critical |
| `RFWatchIDOverdue` | `rfwatch_id_overdue == 1` while the SDR is up, per channel and `id_kind` (#78) | 2m | warning |
| `RFWatchTxWithoutId` | `rfwatch_tx_since_id_seconds > 600` (a transmission ended, or a carrier is still on the air, more than 10 min after the last ID during a communication, Part 97.119(a)), SDR up; resolves with the ID (decisions 37, 45) | 0 | warning |
| `RFWatchADCClipping` | clipped share over 15 min (`rate(clipped) / (2 × rate(samples))`) > 0.1 % | 5m | warning |
| `RFWatchStreamLagGrowing` | stream lag rising > 1 ms/s and > 1 s, SDR up | 15m | warning |
| `RFWatchFrequencyOffset` | 1 h median of `rfwatch_cfo_hz` beyond ±1.5 kHz / ±3 kHz (≥ 4 samples) | 5m | warning / critical |
| `RFWatchGroundTruthDown` | `rfwatch_groundtruth_up == 0` | 5m | warning |
| `RFWatchGroundTruthMissing` | `increase(...{result="missing"}[15m]) > 0`, SDR and that channel's stream up | 0 | warning |
| `RFWatchGroundTruthUnexpected` | `increase(...{result="unexpected"}[15m]) > 0`, SDR and that channel's stream up | 0 | warning |
| `RFWatchClockOffset` | `abs(rfwatch_groundtruth_clock_offset_seconds) > 2` | 5m | warning |

Every summary and description names the monitor (`station`) and site, and every per-channel alert the channel
(see the label section above). The `promtool` tests include two-channel monitors: an ID overdue on one channel and
not the other, a ground-truth stream down on one channel only, and one channel off frequency.

A renamed monitor (as on 2026-12-21, `ferro-pi5`/`ferro-2w` → `ferro-bed-438`/`ferro-bed-433`) looks like a dead
one to `RFWatchDown` `reason=no_samples` for up to 6 h: the old `station` reported in that window and sends
nothing now. Silence `station=~"<old names>"` for 6 h when renaming.

No recording rules: each expression is cheap at a few stations, and the board computes its own figures.

**Revisit after 1-2 weeks of baseline** (issue #13): the clip threshold (0.1 %) per dongle and format, stream-lag
slope, the CFO windows (check the rigs' `/api/v1/rf` medians, about ±300 Hz today), and whether ground-truth
`unexpected` is noisy on a shared frequency (raise it to `> 1`, or `for:`).

**Image requirement** (issue #44, decision 31): `RFWatchDecoderDown` joins on `rfwatch_decoder_enabled` and
`RFWatchADCClipping` uses `rfwatch_adc_samples_total` / `rfwatch_adc_clipped_total`. Monitors on an image without
those series (before #44) don't fire either rule; `podman auto-update` picks up `:main` within the hour.
`RFWatchStuckCarrier` (decision 42, #64) reads `rfwatch_carrier_undecoded_seconds` and falls back to the carrier
duration where that series is missing, so on an older image it behaves as before (and still fires on a busy duplex
hotspot).
