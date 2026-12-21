# RFWatch observability: "RF monitors" board and alert rules

FR-17, issue #13, decision 26. These files are not part of the image. The observability stacks copy them, pinned
to an RFWatch commit, and this repo checks them in CI against the metric and event names in
[docs/data-format.md](../../docs/data-format.md).

| File | What |
|---|---|
| `grafana/rf-monitors.json` | Grafana dashboard "RF monitors" (uid `rfwatch-rf-monitors`) |
| `prometheus/rfwatch.rules.yml` | Prometheus alert rules (group `rfwatch`, evaluated every 15 s) |
| `prometheus/rfwatch.rules.test.yml` | `promtool test rules` cases: stuck carrier, ID overdue, SDR down, down (scrape and no samples), ground truth missing, frequency offset |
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
| `station` | RFWatch (`station.name`), every series and event | `ferro-pi5`, `ferro-2w` |
| `site` | RFWatch (`station.site`) | `home` |
| `id_kind`, `kind`, `result` | RFWatch, on the metrics in data-format.md | |
| `job` | the scrape: must be `rfwatch` (`RFWatchDown` reads `up{job="rfwatch"}`) | `rfwatch` |
| `instance` | the scrape (the rig's Alloy sets the host name) | `ferro-pi5` |
| `cluster` | the rig's Alloy remote_write | `ferrospot-rigs` |
| `channel` | RFWatch, later (#28) | joins use `and on (station, site)`, so the rules keep working |

Both RFWatch instances on ferro-pi5 (`:8090` = ferro-pi5 DMR, `:8091` = ferro-2w YSF) get the same `job` and
`instance`. Without a `station` target label, their two `up` series would collide and `RFWatchDown` couldn't name
the station. Give each target its `station`, keep RFWatch's own labels (`honor_labels`), and scrape at 15 s, so
`RFWatchStuckCarrier`'s `for: 30s` sees two samples:

```alloy
prometheus.scrape "rfwatch" {
  targets = [
    {"__address__" = "127.0.0.1:8090", "station" = "ferro-pi5"},
    {"__address__" = "127.0.0.1:8091", "station" = "ferro-2w"},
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
container="rfwatch-dmr"}` and `rfwatch-ysf`). The queries then filter on `source=rf-monitor` and on the `station`
and `site` JSON fields, so stream labels don't need to carry them.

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

Overview row, across the selected stations: monitor state (SDR, decoder, ground truth), on-air timeline, the Loki
last-heard table (`rf_end` with decoded identity, SNR, CFO), the ID and ground-truth events table (`id_overdue`,
`id_ok`, `id_gap`, `id_gap_end`, `gt_missing`, `gt_unexpected`) and their hourly counts. One repeated row per station: status, last-heard
age, current carrier (red from 180 s), effective gain, stream lag, on-air timeline, carrier duration with the
180 s line, channel power vs noise floor, SNR, CFO with ±1.5/±3 kHz lines, ADC clip ratio (last 15 min, as the
alert, and since the stream started), airtime, transmissions per hour by kind, an ID table per kind (last, next
due, overdue, period, confidence), time to next ID, ID overdue timeline, TX since the last ID with the 10 min line, ground truth matched/missing/unexpected per 15 min, clock offset, stream lag.

## Alerts

| Alert | Fires when | for | Severity |
|---|---|---|---|
| `RFWatchDown` (`reason=scrape`) | `up{job="rfwatch"} == 0` | 2m | critical |
| `RFWatchDown` (`reason=no_samples`) | a station that reported in the last 6 h sends nothing (remote_write path dead, target gone) | 5m | critical |
| `RFWatchSDRDown` | `rfwatch_sdr_up == 0` | 2m | critical |
| `RFWatchDecoderDown` | `rfwatch_decoder_up == 0` on a channel with `rfwatch_decoder_enabled == 1`, SDR up | 5m | warning |
| `RFWatchStuckCarrier` (`reason=undecoded`) | `rfwatch_carrier_undecoded_seconds > 180`: a carrier still up with nothing decoded on it for 3 min (fires during the TX; a busy duplex hotspot decodes every call and doesn't fire, decision 42). Monitors without the gauge: `rfwatch_carrier_duration_seconds > 180` | 30s | critical |
| `RFWatchStuckCarrier` (`reason=long`) | `rfwatch_carrier_duration_seconds > 1800` on a carrier that still decodes (network loop, a talkgroup that never rests) | 30s | critical |
| `RFWatchIDOverdue` | `rfwatch_id_overdue == 1` while the SDR is up, per `id_kind` | 2m | warning |
| `RFWatchTxWithoutId` | `rfwatch_tx_since_id_seconds > 600` (a transmission ended more than 10 min after the last ID during a communication, Part 97.119(a)), SDR up; resolves with the ID (decision 37) | 0 | warning |
| `RFWatchADCClipping` | clipped share over 15 min (`rate(clipped) / (2 × rate(samples))`) > 0.1 % | 5m | warning |
| `RFWatchStreamLagGrowing` | stream lag rising > 1 ms/s and > 1 s, SDR up | 15m | warning |
| `RFWatchFrequencyOffset` | 1 h median of `rfwatch_cfo_hz` beyond ±1.5 kHz / ±3 kHz (≥ 4 samples) | 5m | warning / critical |
| `RFWatchGroundTruthDown` | `rfwatch_groundtruth_up == 0` | 5m | warning |
| `RFWatchGroundTruthMissing` | `increase(...{result="missing"}[15m]) > 0`, SDR and stream up | 0 | warning |
| `RFWatchGroundTruthUnexpected` | `increase(...{result="unexpected"}[15m]) > 0`, SDR and stream up | 0 | warning |
| `RFWatchClockOffset` | `abs(rfwatch_groundtruth_clock_offset_seconds) > 2` | 5m | warning |

Every summary and description names the station and site. No recording rules: each expression is cheap at a few
stations, and the board computes its own figures.

**Revisit after 1-2 weeks of baseline** (issue #13): the clip threshold (0.1 %) per dongle and format, stream-lag
slope, the CFO windows (check the rigs' `/api/v1/rf` medians, about ±300 Hz today), and whether ground-truth
`unexpected` is noisy on a shared frequency (raise it to `> 1`, or `for:`).

**Image requirement** (issue #44, decision 31): `RFWatchDecoderDown` joins on `rfwatch_decoder_enabled` and
`RFWatchADCClipping` uses `rfwatch_adc_samples_total` / `rfwatch_adc_clipped_total`. Monitors on an image without
those series (before #44) don't fire either rule; `podman auto-update` picks up `:main` within the hour.
`RFWatchStuckCarrier` (decision 42, #64) reads `rfwatch_carrier_undecoded_seconds` and falls back to the carrier
duration where that series is missing, so on an older image it behaves as before (and still fires on a busy duplex
hotspot).
