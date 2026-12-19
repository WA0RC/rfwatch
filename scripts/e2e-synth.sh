#!/bin/sh
# End-to-end check without a radio: synthesize a hotspot recording, replay it
# through the real binary (file source, no decoder), and check the JSON events.
# Runs inside the Rust dev container. Usage: scripts/e2e-synth.sh
set -eu
cd "$(dirname "$0")/.."
img=${RUSTDEV_IMAGE:-localhost/ohs-rustdev:latest}
podman run --rm -v "$PWD:/src:Z" -v ferrospot-cargo-registry:/usr/local/cargo/registry \
  -v rfwatch-target:/tgt -e CARGO_TARGET_DIR=/tgt -w /src "$img" sh -c '
set -eu
cargo build --release -q -p rfwatch
bin=/tgt/release/rfwatch
d=$(mktemp -d)
export RFWATCH_STATION_NAME=synth RFWATCH_STATION_CALLSIGN=NZ0P \
  RFWATCH_CHANNEL_FREQ_HZ=433650000 RFWATCH_CHANNEL_MODE=dmr \
  RFWATCH_SDR_SAMPLE_RATE=240000 RFWATCH_SDR_SOURCE=file RFWATCH_SDR_FILE=$d/synth.cu8 \
  RFWATCH_SDR_REALTIME=false RFWATCH_DECODER_ENABLED=false RFWATCH_ID_MIN_SAMPLES=4 RFWATCH_ID_BEACON=false \
  RFWATCH_WEB_LISTEN=127.0.0.1:18090 RFWATCH_LOG=warn
$bin --config /nonexistent synth --out $d/synth.cu8 --seconds 150 --id-every 20
start=$(date +%s)
$bin --config /nonexistent run --exit-at-eof > $d/events.jsonl
echo "replayed 150 s of IQ in $(( $(date +%s) - start )) s"
for e in rf_start rf_end cw_id; do printf "%-9s %s\n" "$e" "$(grep -c "\"event\":\"$e\"" $d/events.jsonl)"; done
grep "\"event\":\"cw_id\"" $d/events.jsonl | head -2
grep "\"kind\":\"carrier\"" $d/events.jsonl | head -1
n_cw=$(grep -c "\"event\":\"cw_id\".*\"match\":true.*\"text\":\"NZ0P\"" $d/events.jsonl || true)
n_car=$(grep -c "\"kind\":\"carrier\"" $d/events.jsonl || true)
cfo_ok=$(grep "\"kind\":\"carrier\"" $d/events.jsonl | grep -cE "\"cfo_hz\":1(7[5-9]|8[0-5])" || true)
test "$n_cw" -eq 8 || { echo "FAIL: expected 8 matched CW IDs, got $n_cw"; exit 1; }
test "$n_car" -eq 4 || { echo "FAIL: expected 4 plain carriers, got $n_car"; exit 1; }
test "$cfo_ok" -eq 4 || { echo "FAIL: carrier CFO not within 175-185 Hz (true 180)"; exit 1; }
echo "E2E OK"
'
