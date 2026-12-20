#!/bin/sh
# End-to-end check without a radio: synthesize a hotspot recording, replay it
# through the real binary (file source, no decoder) in each IQ format (cu8, cs8,
# cs16, cf32), and check the JSON events.
#   scripts/e2e-synth.sh            build + run inside the Rust dev container
#   scripts/e2e-synth.sh --native   use target/release/rfwatch (CI)
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" != --native ] && [ "${1:-}" != --inner ]; then
  img=${RUSTDEV_IMAGE:-localhost/ohs-rustdev:latest}
  exec podman run --rm -v "$PWD:/src:Z" -v ferrospot-cargo-registry:/usr/local/cargo/registry \
    -v rfwatch-target:/tgt -e CARGO_TARGET_DIR=/tgt -w /src "$img" \
    sh -c 'cargo build --release -q -p rfwatch && BIN=/tgt/release/rfwatch scripts/e2e-synth.sh --inner'
fi

bin=${BIN:-target/release/rfwatch}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
export RFWATCH_STATION_NAME=synth RFWATCH_STATION_CALLSIGN=NZ0P \
  RFWATCH_CHANNEL_FREQ_HZ=433650000 RFWATCH_CHANNEL_MODE=dmr \
  RFWATCH_SDR_SAMPLE_RATE=240000 RFWATCH_SDR_SOURCE=file \
  RFWATCH_SDR_REALTIME=false RFWATCH_DECODER_ENABLED=false RFWATCH_ID_MIN_SAMPLES=4 RFWATCH_ID_BEACON=false \
  RFWATCH_WEB_LISTEN=127.0.0.1:18090 RFWATCH_LOG=warn

# The same synthetic recording in every IQ sample format must give the same events.
for fmt in ${E2E_FORMATS:-cu8 cs8 cs16 cf32}; do
  f="$d/synth.$fmt"
  RFWATCH_SDR_FILE="$f" "$bin" --config /nonexistent synth --out "$f" --seconds 150 --id-every 20
  start=$(date +%s)
  RFWATCH_SDR_FILE="$f" "$bin" --config /nonexistent run --exit-at-eof > "$d/events.jsonl"
  echo "[$fmt] replayed 150 s of IQ in $(( $(date +%s) - start )) s"
  for e in rf_start rf_end cw_id; do
    printf '%-9s %s\n' "$e" "$(grep -c "\"event\":\"$e\"" "$d/events.jsonl" || true)"
  done

  n_cw=$(grep -c '"event":"cw_id".*"match":true.*"text":"NZ0P"' "$d/events.jsonl" || true)
  n_car=$(grep -c '"kind":"carrier"' "$d/events.jsonl" || true)
  cfo_ok=$(grep '"kind":"carrier"' "$d/events.jsonl" | grep -cE '"cfo_hz":1(7[5-9]|8[0-5])' || true)
  test "$n_cw" -eq 8 || { echo "FAIL [$fmt]: expected 8 matched CW IDs, got $n_cw"; exit 1; }
  test "$n_car" -eq 4 || { echo "FAIL [$fmt]: expected 4 plain carriers, got $n_car"; exit 1; }
  test "$cfo_ok" -eq 4 || { echo "FAIL [$fmt]: carrier CFO not within 175-185 Hz (true 180)"; exit 1; }
  rm -f "$f"
done
echo "E2E OK"
