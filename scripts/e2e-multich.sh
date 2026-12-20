#!/bin/sh
# Multi-channel end-to-end check without a radio (issue #28, docs/multichannel.md):
# synthesize three hotspots in one 2.4 MS/s recording (two of them on adjacent
# 25 kHz channels), replay it through the real binary with a [[channel]] config,
# and check that every channel reports exactly its own carriers, CW IDs and CFO.
#   scripts/e2e-multich.sh            build + run inside the Rust dev container
#   scripts/e2e-multich.sh --native   use target/release/rfwatch (CI)
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" != --native ] && [ "${1:-}" != --inner ]; then
  img=${RUSTDEV_IMAGE:-localhost/ohs-rustdev:latest}
  exec podman run --rm -v "$PWD:/src:Z" -v ferrospot-cargo-registry:/usr/local/cargo/registry \
    -v "${E2E_TARGET_VOLUME:-rfwatch-target}:/tgt" -e CARGO_TARGET_DIR=/tgt -w /src "$img" \
    sh -c 'cargo build --release -q -p rfwatch && BIN=/tgt/release/rfwatch scripts/e2e-multich.sh --inner'
fi

bin=${BIN:-target/release/rfwatch}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
cat > "$d/rfwatch.toml" <<'EOF'
[station]
name = "bed"
callsign = "NZ0P"
[sdr]
source = "file"
realtime = false
center_hz = 438_550_000
sample_rate = 2_400_000
[[channel]]
name = "ch-a"
freq_hz = 438_650_000
mode = "dmr"
[[channel]]
name = "ch-b"
freq_hz = 438_675_000
mode = "fm"
callsign = "W0ABC"
[[channel]]
name = "ch-c"
freq_hz = 438_750_000
mode = "ysf"
callsign = "N0CALL"
[id]
beacon = false
min_samples = 4
[decoder]
enabled = false
[web]
listen = "127.0.0.1:18091"
EOF
export RFWATCH_LOG=warn RFWATCH_SDR_FILE="$d/multi.cu8"
"$bin" --config "$d/rfwatch.toml" check-config > "$d/plan.txt"
grep -q '^#   ch-b ' "$d/plan.txt" || { echo "FAIL: check-config prints no channel plan"; cat "$d/plan.txt"; exit 1; }

# Per channel: frequency, callsign, CFO. IDs every 12 s, staggered by 1.5 s.
"$bin" --config "$d/rfwatch.toml" synth --out "$d/multi.cu8" --seconds 40 --id-every 12 \
  --channel 438650000,NZ0P,-150 --channel 438675000,W0ABC,60 --channel 438750000,N0CALL,210
start=$(date +%s)
"$bin" --config "$d/rfwatch.toml" run --exit-at-eof > "$d/events.jsonl"
echo "[multich] replayed 40 s of 2.4 MS/s IQ, 3 channels, in $(( $(date +%s) - start )) s"

fail=0
check() { # channel callsign cfo
  ev=$(grep "\"channel\":\"$1\"" "$d/events.jsonl" || true)
  n_start=$(printf '%s\n' "$ev" | grep -c '"event":"rf_start"' || true)
  n_cw=$(printf '%s\n' "$ev" | grep -c "\"event\":\"cw_id\".*\"match\":true.*\"text\":\"$2\"" || true)
  n_cw_all=$(printf '%s\n' "$ev" | grep -c '"event":"cw_id"' || true)
  n_car=$(printf '%s\n' "$ev" | grep -c '"kind":"carrier"' || true)
  cfo_ok=$(printf '%s\n' "$ev" | grep '"kind":"carrier"' | sed -n 's/.*"cfo_hz":\(-\{0,1\}[0-9.]*\).*/\1/p' |
    awk -v c="$3" '{ d = $1 - c; if (d < 0) d = -d; if (d <= 5) n++ } END { print n + 0 }')
  printf '%-5s rf_start %s, cw_id %s (matched %s), carriers %s, CFO ok %s\n' "$1" "$n_start" "$n_cw_all" "$n_cw" "$n_car" "$cfo_ok"
  [ "$n_start" -eq 5 ] || { echo "FAIL [$1]: expected 5 rf_start, got $n_start"; fail=1; }
  [ "$n_cw" -eq 3 ] && [ "$n_cw_all" -eq 3 ] || { echo "FAIL [$1]: expected 3 CW IDs, all $2"; fail=1; }
  [ "$n_car" -eq 2 ] || { echo "FAIL [$1]: expected 2 plain carriers, got $n_car"; fail=1; }
  [ "$cfo_ok" -eq 2 ] || { echo "FAIL [$1]: carrier CFO not within 5 Hz of $3"; fail=1; }
}
check ch-a NZ0P -150
check ch-b W0ABC 60
check ch-c N0CALL 210
untagged=$(grep -E '"event":"(rf_start|rf_end|cw_id)"' "$d/events.jsonl" | grep -vc '"channel":"' || true)
[ "$untagged" -eq 0 ] || { echo "FAIL: $untagged per-channel events without a channel"; fail=1; }
[ "$fail" -eq 0 ] || exit 1
echo "E2E MULTICH OK"
