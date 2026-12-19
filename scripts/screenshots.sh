#!/bin/sh
# Capture the web UI at desktop (1280x800) and phone (390x844) size into
# img/screenshots/, using a synthetic recording (no personal data, no radio).
# Usage: ENGINE=podman|docker scripts/screenshots.sh <image>
set -eu
cd "$(dirname "$0")/.."
image=${1:?usage: screenshots.sh <image>}
engine=${ENGINE:-podman}
port=${SHOT_PORT:-18290}
pw_ver=1.66.0
pw_img=mcr.microsoft.com/playwright:v${pw_ver}-noble
name=rfwatch-shots-$$
out="$PWD/img/screenshots"
mkdir -p "$out"
cleanup() { "$engine" rm -f "$name" >/dev/null 2>&1 || true; }
trap cleanup EXIT

"$engine" run -d --name "$name" --network host --read-only --tmpfs /tmp:size=256m --log-driver k8s-file \
  -e RFWATCH_STATION_NAME=ferro-pi5 -e RFWATCH_STATION_SITE=home -e RFWATCH_STATION_CALLSIGN=NZ0P \
  -e RFWATCH_CHANNEL_FREQ_HZ=433650000 -e RFWATCH_CHANNEL_MODE=dmr -e RFWATCH_SDR_SAMPLE_RATE=240000 \
  -e RFWATCH_SDR_SOURCE=file -e RFWATCH_SDR_FILE=/tmp/demo.cu8 -e RFWATCH_ID_BEACON=false \
  -e RFWATCH_ID_MIN_SAMPLES=3 -e RFWATCH_DECODER_ENABLED=false \
  -e RFWATCH_WEB_LISTEN=127.0.0.1:"$port" -e RFWATCH_CONFIG=/nonexistent \
  --entrypoint /bin/sh "$image" \
  -c 'rfwatch synth --out /tmp/demo.cu8 --seconds 240 --id-every 20 && exec rfwatch run' >/dev/null
for _ in $(seq 1 120); do curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1 && break; sleep 1; done
curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null || { "$engine" logs "$name"; exit 1; }

# Four ID gaps (about 70 s) so the learner has a period to show.
sleep "${SHOT_WAIT:-75}"
curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null

shot() { # name width height [--full-page]
  "$engine" run --rm --network host -v "$out:/out:Z" "$pw_img" \
    npx -y "playwright@${pw_ver}" screenshot --browser chromium --viewport-size "$2,$3" \
    --wait-for-timeout 2500 ${4:+"$4"} "http://127.0.0.1:$port/" "/out/$1.png" >/dev/null
}
shot dashboard-desktop 1280 800
shot dashboard-mobile 390 844

image_id=$("$engine" image inspect --format '{{.Id}}' "$image" | cut -c1-19)
{
  echo "# Captured screenshots"
  echo
  echo "- Time: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "- Image: \`$image\` (\`$image_id\`)"
  echo "- Commit: \`$(git rev-parse --short HEAD 2>/dev/null || echo uncommitted)\`"
  echo "- Data: synthetic hotspot recording (\`rfwatch synth\`), CW ID every 20 s"
} > "$out/CAPTURED.md"
cat > "$out/README.md" <<'EOF'
# Screenshots

| Desktop (1280×800) | Phone (390×844) |
|---|---|
| ![Desktop](dashboard-desktop.png) | ![Phone](dashboard-mobile.png) |

Regenerate with `ENGINE=podman scripts/screenshots.sh <image>`; see CAPTURED.md for when and from what.
EOF
echo "screenshots in $out"
