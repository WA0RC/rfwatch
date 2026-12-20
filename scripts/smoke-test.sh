#!/bin/sh
# Smoke test for the RFWatch image, no radio needed: synthesize a recording
# inside the container, replay it in real time with the decoder on (DSD-neo
# starts and its API answers), and check the API, metrics, web UI and events.
# Usage: ENGINE=podman|docker scripts/smoke-test.sh <image>
set -eu
image=${1:?usage: smoke-test.sh <image>}
engine=${ENGINE:-podman}
port=${SMOKE_PORT:-18190}
name=rfwatch-smoke-$$
fail() { echo "FAIL: $*" >&2; "$engine" logs "$name" 2>&1 | tail -40 >&2; exit 1; }
cleanup() { "$engine" rm -f "$name" >/dev/null 2>&1 || true; }
trap cleanup EXIT

env_args="-e RFWATCH_STATION_NAME=smoke -e RFWATCH_STATION_CALLSIGN=NZ0P \
 -e RFWATCH_CHANNEL_FREQ_HZ=433650000 -e RFWATCH_CHANNEL_MODE=dmr \
 -e RFWATCH_SDR_SAMPLE_RATE=240000 -e RFWATCH_SDR_SOURCE=file -e RFWATCH_SDR_FILE=/tmp/synth.cu8 \
 -e RFWATCH_ID_BEACON=false -e RFWATCH_WEB_LISTEN=127.0.0.1:$port -e RFWATCH_CONFIG=/nonexistent"

log_args=""
[ "$engine" = podman ] && log_args="--log-driver k8s-file"  # journald logs are unreadable in some rootless setups
# shellcheck disable=SC2086 # word splitting of env_args/log_args is intended
"$engine" run -d --name "$name" --network host --read-only --tmpfs /tmp --cap-drop ALL \
  --security-opt no-new-privileges $log_args $env_args --entrypoint /bin/sh "$image" \
  -c 'rfwatch synth --out /tmp/synth.cu8 --seconds 60 --id-every 20 && exec rfwatch run' >/dev/null

ok=""
for _ in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1; then ok=1; break; fi
  sleep 1
done
[ -n "$ok" ] || fail "API did not come up"

uid=$("$engine" exec "$name" id -u)
[ "$uid" != 0 ] || fail "runs as root"
"$engine" exec "$name" sh -c 'command -v rtl_tcp && command -v dsd-neo && command -v rfwatch-soapy-rx' >/dev/null || fail "helpers missing"
# SoapySDR helper: opens the null device (loads every bundled module), finds no RX
# channel and exits 2 without writing to stdout.
soapy=$("$engine" exec "$name" sh -c 'rfwatch-soapy-rx --args driver=null --rate 960000 --freq 433550000 2>&1 >/tmp/soapy.out; echo "rc=$?"; wc -c </tmp/soapy.out')
echo "$soapy" | grep -q 'no RX channel\|0 RX channel' || fail "rfwatch-soapy-rx: $soapy"
echo "$soapy" | grep -q '^rc=2$' || fail "rfwatch-soapy-rx rc: $soapy"
echo "$soapy" | grep -qx '0' || fail "rfwatch-soapy-rx wrote to stdout: $soapy"

# Let the first CW ID (at 2 s) go by in real time, and the decoder start.
sleep 12
status=$(curl -fsS "http://127.0.0.1:$port/api/v1/status")
echo "$status" | grep -q '"station":"smoke"' || fail "status: $status"
echo "$status" | grep -q '"decoder":{"enabled":true,"message":null,"up":true}' || fail "decoder not up: $status"
curl -fsS "http://127.0.0.1:$port/metrics" | grep -q '^rfwatch_sdr_up{station="smoke",site="default"} 1' || fail "metrics"
curl -fsS "http://127.0.0.1:$port/" | grep -q '<div id="app">' || fail "web UI not served"
"$engine" logs "$name" 2>/dev/null | grep -q '"event":"cw_id".*"match":true' || fail "no CW ID event"
echo "SMOKE OK ($image)"
