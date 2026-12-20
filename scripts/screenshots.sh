#!/bin/sh
# Capture the web UI at desktop (1280x800, dark and light) and phone (390x844, all three swipe pages) size into
# img/screenshots/. The multi-channel desktop shots are full-page (1280 wide, taller than 800) so the switcher row
# doesn't push the last card out of the frame. Two data sources, neither needs a radio:
#   scripts/screenshots.sh --fixture   recorded test-bed API responses (web/src/fixtures/real-rf.ts): decoded DMR
#                                      and YSF calls, DMR beacons, CW decode, tuner and gain, and the same two
#                                      hotspots on one multi-channel monitor (channel switcher). No image needed.
#   scripts/screenshots.sh <image>     a running image fed a synthetic recording (`rfwatch synth`; no decoder, so
#                                      only carriers and CW IDs).
# Playwright runs as the calling user (rootless podman: --userns=keep-id) without --shm-size, which fails where the
# container shares the host IPC namespace; Chromium gets --disable-dev-shm-usage instead.
# Usage: ENGINE=podman|docker scripts/screenshots.sh --fixture | <image>
set -eu
cd "$(dirname "$0")/.."
src=${1:?usage: screenshots.sh --fixture | <image>}
engine=${ENGINE:-podman}
port=${SHOT_PORT:-18290}
pw_ver=1.66.0
pw_img=mcr.microsoft.com/playwright:v${pw_ver}-noble
node_img=${NODE_IMAGE:-docker.io/library/node:26.15.0-trixie-slim}
name=rfwatch-shots-$$
out="$PWD/img/screenshots"
mkdir -p "$out"
cleanup() { "$engine" rm -f "$name" "$name-ysf" "$name-bed" >/dev/null 2>&1 || true; }
trap cleanup EXIT

wait_up() {
  for _ in $(seq 1 120); do curl -fsS "http://127.0.0.1:$1/healthz" >/dev/null 2>&1 && return 0; sleep 1; done
  "$engine" logs "$name" || true
  exit 1
}

if [ "$src" = --fixture ]; then
  # Build the UI (node_modules in a volume: the Unraid share loses files under npm), then serve it with the fixture.
  "$engine" run --rm -v "$PWD:/src:Z" -v "${NODE_MODULES_VOLUME:-rfwatch-node-modules}:/src/web/node_modules" \
    -w /src/web "$node_img" sh -c 'npm ci --no-fund --no-audit >/dev/null && npm run build >/dev/null'
  for inst in dmr ysf bed; do
    p=$port
    n=$name
    if [ "$inst" = ysf ]; then
      p=$((port + 1))
      n=$name-ysf
    elif [ "$inst" = bed ]; then
      p=$((port + 2))
      n=$name-bed
    fi
    "$engine" run -d --name "$n" --network host -v "$PWD:/src:ro,Z" -w /src "$node_img" \
      node scripts/fixture-server.mts "$p" "$inst" >/dev/null
    wait_up "$p"
  done
  urls="http://127.0.0.1:$port/ http://127.0.0.1:$((port + 1))/ http://127.0.0.1:$((port + 2))/"
  data="recorded test-bed API responses (\`web/src/fixtures/real-rf.ts\`, served by \`scripts/fixture-server.mts\`)"
  what="fixture"
else
  "$engine" run -d --name "$name" --network host --read-only --tmpfs /tmp:size=256m --log-driver k8s-file \
    -e RFWATCH_STATION_NAME=ferro-pi5 -e RFWATCH_STATION_SITE=home -e RFWATCH_STATION_CALLSIGN=NZ0P \
    -e RFWATCH_CHANNEL_FREQ_HZ=433650000 -e RFWATCH_CHANNEL_MODE=dmr -e RFWATCH_SDR_SAMPLE_RATE=240000 \
    -e RFWATCH_SDR_SOURCE=file -e RFWATCH_SDR_FILE=/tmp/demo.cu8 -e RFWATCH_ID_BEACON=false \
    -e RFWATCH_ID_MIN_SAMPLES=3 -e RFWATCH_DECODER_ENABLED=false \
    -e RFWATCH_WEB_LISTEN=127.0.0.1:"$port" -e RFWATCH_CONFIG=/nonexistent \
    --entrypoint /bin/sh "$src" \
    -c 'rfwatch synth --out /tmp/demo.cu8 --seconds 240 --id-every 20 && exec rfwatch run' >/dev/null
  wait_up "$port"
  # Four ID gaps (about 70 s) so the learner has a period to show.
  sleep "${SHOT_WAIT:-75}"
  curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null
  urls="http://127.0.0.1:$port/"
  data="synthetic hotspot recording (\`rfwatch synth\`), CW ID every 20 s"
  what="\`$src\` (\`$("$engine" image inspect --format '{{.Id}}' "$src" | cut -c1-19)\`)"
fi

user_flags="--user $(id -u):$(id -g)"
[ "$engine" = podman ] && user_flags="--userns=keep-id $user_flags"
# shellcheck disable=SC2086 # word splitting of the flag and URL lists is intended
"$engine" run --rm --network host $user_flags -e HOME=/tmp -v "$out:/out:Z" -v "$PWD/scripts:/scripts:ro,Z" "$pw_img" \
  sh -c "cd /tmp && npm init -y >/dev/null && npm i --no-fund --no-audit playwright@${pw_ver} >/dev/null \
    && NODE_PATH=/tmp/node_modules node /scripts/screenshots.cjs /out $urls"

{
  echo "# Captured screenshots"
  echo
  echo "- Time: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "- Source: $what"
  echo "- Commit: \`$(git rev-parse --short HEAD 2>/dev/null || echo uncommitted)\`"
  echo "- Data: $data"
} > "$out/CAPTURED.md"
cat > "$out/README.md" <<'EOF'
# Screenshots

| Desktop, dark (1280×800) | Desktop, light |
|---|---|
| ![Desktop, dark](dashboard-desktop.png) | ![Desktop, light](dashboard-desktop-light.png) |

| Phone: overview | Phone: last heard (DMR) | Phone: receiver | Phone: last heard (YSF) |
|---|---|---|---|
| ![Phone, overview](dashboard-mobile.png) | ![Phone, last heard](dashboard-mobile-heard.png) | ![Phone, receiver](dashboard-mobile-receiver.png) | ![Phone, YSF](dashboard-mobile-heard-ysf.png) |

Several channels on one dongle (`?channel=ferro-2w` selected; the switcher only appears with more than one channel):

| Desktop, dark (1280 wide, full page) | Desktop, light | Phone: overview | Phone: last heard |
|---|---|---|---|
| ![Multi-channel desktop, dark](dashboard-desktop-multichannel.png) | ![Multi-channel desktop, light](dashboard-desktop-multichannel-light.png) | ![Multi-channel phone](dashboard-mobile-multichannel.png) | ![Multi-channel phone, last heard](dashboard-mobile-multichannel-heard.png) |

Regenerate with `ENGINE=podman scripts/screenshots.sh --fixture` (recorded test-bed data) or
`scripts/screenshots.sh <image>` (synthetic recording); see CAPTURED.md for when and from what.
EOF
echo "screenshots in $out"
