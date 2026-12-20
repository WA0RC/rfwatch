#!/bin/sh
# End-to-end check without a radio: synthesize a hotspot recording, replay it
# through the real binary (file source, no decoder) in each IQ format (cu8, cs8,
# cs16, cf32) at 240 kS/s, then at 2.048 and 2.5 MS/s (fractional resampler),
# and check the JSON events.
#   scripts/e2e-synth.sh            build + run inside the Rust dev container
#   scripts/e2e-synth.sh --native   use target/release/rfwatch (CI)
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" != --native ] && [ "${1:-}" != --inner ]; then
  img=${RUSTDEV_IMAGE:-localhost/ohs-rustdev:latest}
  exec podman run --rm -v "$PWD:/src:Z" -v ferrospot-cargo-registry:/usr/local/cargo/registry \
    -v "${E2E_TARGET_VOLUME:-rfwatch-target}:/tgt" -e CARGO_TARGET_DIR=/tgt -w /src "$img" \
    sh -c 'cargo build --release -q -p rfwatch && BIN=/tgt/release/rfwatch scripts/e2e-synth.sh --inner'
fi

bin=${BIN:-target/release/rfwatch}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
export RFWATCH_STATION_NAME=synth RFWATCH_STATION_CALLSIGN=NZ0P \
  RFWATCH_CHANNEL_FREQ_HZ=433650000 RFWATCH_CHANNEL_MODE=dmr \
  RFWATCH_SDR_SOURCE=file \
  RFWATCH_SDR_REALTIME=false RFWATCH_DECODER_ENABLED=false RFWATCH_ID_MIN_SAMPLES=4 RFWATCH_ID_BEACON=false \
  RFWATCH_WEB_LISTEN=127.0.0.1:18090 RFWATCH_LOG=warn

# case RATE FORMAT SECONDS: synthesize (ID every 20 s from 2 s, a carrier
# halfway on every other cycle, CFO 180 Hz), replay, and check the events.
case_run() {
  rate=$1 fmt=$2 secs=$3
  f="$d/synth.$fmt"
  RFWATCH_SDR_SAMPLE_RATE=$rate RFWATCH_SDR_FILE="$f" "$bin" --config /nonexistent synth --out "$f" --seconds "$secs" --id-every 20
  start=$(date +%s)
  RFWATCH_SDR_SAMPLE_RATE=$rate RFWATCH_SDR_FILE="$f" "$bin" --config /nonexistent run --exit-at-eof > "$d/events.jsonl"
  echo "[$rate $fmt] replayed $secs s of IQ in $(( $(date +%s) - start )) s"
  for e in rf_start rf_end cw_id; do
    printf '%-9s %s\n' "$e" "$(grep -c "\"event\":\"$e\"" "$d/events.jsonl" || true)"
  done
  # IDs at 2, 22, 42 ... s while t + 5 < secs; carriers at 12, 52, 92 ... while t + 4 < secs.
  want_cw=$(awk -v s="$secs" 'BEGIN { n = 0; for (t = 2; t + 5 < s; t += 20) n++; print n }')
  want_car=$(awk -v s="$secs" 'BEGIN { n = 0; for (t = 2; t + 5 < s; t += 40) if (t + 14 < s) n++; print n }')
  n_cw=$(grep -c '"event":"cw_id".*"match":true.*"text":"NZ0P"' "$d/events.jsonl" || true)
  n_car=$(grep -c '"kind":"carrier"' "$d/events.jsonl" || true)
  cfo_ok=$(grep '"kind":"carrier"' "$d/events.jsonl" | grep -cE '"cfo_hz":1(7[5-9]|8[0-5])' || true)
  test "$n_cw" -eq "$want_cw" || { echo "FAIL [$rate $fmt]: expected $want_cw matched CW IDs, got $n_cw"; exit 1; }
  test "$n_car" -eq "$want_car" || { echo "FAIL [$rate $fmt]: expected $want_car plain carriers, got $n_car"; exit 1; }
  test "$cfo_ok" -eq "$want_car" || { echo "FAIL [$rate $fmt]: carrier CFO not within 175-185 Hz (true 180)"; exit 1; }
  rm -f "$f"
}

# The same synthetic recording in every IQ sample format must give the same events.
for fmt in ${E2E_FORMATS:-cu8 cs8 cs16 cf32}; do
  case_run 240000 "$fmt" 150
done
# Rates that aren't multiples of 48 kHz go through the fractional resampler
# (#20): RTL 2.048 MS/s (cu8) and Airspy R2 2.5 MS/s (cs16).
if [ -z "${E2E_SKIP_FRACTIONAL:-}" ]; then
  case_run 2048000 cu8 60
  case_run 2500000 cs16 30
fi
echo "E2E OK"
