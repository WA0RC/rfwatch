#!/bin/sh
# Validate deploy/observability (FR-17): Prometheus rules (promtool check + unit tests) and the Grafana board
# (datasources only through the template variables, no hard-coded uids, the expected variables and rows, and
# every rfwatch_* metric it or the rules use documented in docs/data-format.md).
# Usage: ENGINE=podman|docker scripts/check-observability.sh   (needs jq)
# shellcheck disable=SC2016 # the jq filters and Grafana variables contain literal $ on purpose
set -eu
cd "$(dirname "$0")/.."
engine=${ENGINE:-podman}
obs=deploy/observability
board=$obs/grafana/rf-monitors.json
rules=$obs/prometheus/rfwatch.rules.yml
# Same Prometheus as the Unraid stack (komodo-unraid stacks/observability).
prom_image=docker.io/prom/prometheus:v3.16.0@sha256:e04987641b57704f408e31f6373ba4138ecf27cb4a165d24aabb6c38fddd0f06

fail() { echo "FAIL: $*" >&2; exit 1; }

echo "== promtool check rules"
promtool() {
  "$engine" run --rm --network none -v "$PWD/$obs/prometheus:/rules:ro,z" -w /rules \
    --entrypoint promtool "$prom_image" "$@"
}
promtool check rules --lint=all --lint-fatal rfwatch.rules.yml
echo "== promtool test rules"
promtool test rules rfwatch.rules.test.yml

echo "== dashboard: $board"
jq -e . "$board" >/dev/null || fail "$board is not valid JSON"

check() { # check <description> <jq filter that must yield true>
  jq -e "$2" "$board" >/dev/null || fail "$1"
  echo "ok: $1"
}

check "title is 'RF monitors' with a fixed uid" '.title == "RF monitors" and .uid == "rfwatch-rf-monitors"'
check "no __inputs, no instance-specific id" '(has("__inputs") | not) and (.id == null)'
check "datasource variables ds_prometheus and ds_loki" '
  [.templating.list[] | select(.type == "datasource") | "\(.name)=\(.query)"] | sort
    == ["ds_loki=loki", "ds_prometheus=prometheus"]'
check "datasource variables carry no default uid" '
  [.templating.list[] | select(.type == "datasource") | .current.value // empty] == []'
check "site, station and channel are multi-select with All" '
  [.templating.list[] | select(.name == "site" or .name == "station" or .name == "channel")
    | select(.multi == true and .includeAll == true)] | length == 3'
# #78: rfwatch_sdr_up is per stream (its `channel`, if any, is a scrape target label), so channels come from a
# per-channel series; and every per-channel query on the board follows the channel variable.
check "channel variable reads a per-channel series" '
  [.templating.list[] | select(.name == "channel") | .query.query]
    == ["label_values(rfwatch_carrier_active{site=~\"$site\", station=~\"$station\"}, channel)"]'
check "per-channel Prometheus queries filter on \$channel" '
  [.panels[] | (., .panels[]?) | .targets[]? | .expr // empty
    | select(test("rfwatch_(decoder_up|decoder_enabled|carrier_|channel_power|noise_floor|cfo_hz|last_heard|airtime|transmissions|id_|tx_since_id|groundtruth)"))
    | test("channel=~\"\\$channel\"")] | all'
check "query variables use the Prometheus variable" '
  [.templating.list[] | select(.type == "query") | .datasource.uid] | all(. == "${ds_prometheus}")'
check "a per-station row repeats on station" '[.panels[] | select(.type == "row" and .repeat == "station")] | length == 1'
check "every panel datasource is a variable" '
  [.panels[] | (., .panels[]?) | select(.type != "row") | .datasource.uid]
    | all(. == "${ds_prometheus}" or . == "${ds_loki}")'
check "every query datasource is a variable" '
  [.panels[] | (., .panels[]?) | .targets[]? | .datasource.uid // "inherit"]
    | all(. == "${ds_prometheus}" or . == "${ds_loki}" or . == "inherit")'
check "Prometheus panels run PromQL, Loki panels LogQL" '
  [.panels[] | (., .panels[]?) | select(.type != "row") | .datasource.uid as $ds | .targets[]
    | ($ds == "${ds_loki}") == (.expr | test("^\\$log_selector|count_over_time\\(\\$log_selector"))] | all'
check "no hard-coded uid anywhere" '
  [.. | objects | select(has("uid")) | .uid
    | select(startswith("${") | not) | select(. != "rfwatch-rf-monitors" and . != "-- Grafana --")] == []'
# Grafana 13's state timeline ignores value mappings in thresholds colour mode (every bar "-∞+", base colour).
check "state timelines colour by value mapping, not thresholds" '
  [.panels[] | (., .panels[]?) | select(.type == "state-timeline")
    | (.fieldConfig.defaults.color.mode != "thresholds") and ((.fieldConfig.defaults.mappings | length) > 0)] | all'
check "panel ids are unique" '[.panels[] | (., .panels[]?) | .id] | (length == (unique | length))'
check "panels fit the 24-column grid" '[.panels[] | (., .panels[]?) | .gridPos | .x + .w <= 24] | all'

echo "== metric names documented in docs/data-format.md"
documented=$(grep -o '`rfwatch_[a-z_]*`' docs/data-format.md | tr -d '`' | sort -u)
used=$( { jq -r '.. | .expr? // empty' "$board"; grep 'expr:' -A6 "$rules"; } \
  | grep -o 'rfwatch_[a-z_]*' | sed 's/_total$//' | sort -u)
for m in $used; do
  echo "$documented" | grep -qx "$m" || echo "$documented" | grep -qx "${m}_total" \
    || fail "$m is used but not in docs/data-format.md"
done
echo "ok: $(echo "$used" | wc -l) metrics, all documented"
echo "observability checks passed"
