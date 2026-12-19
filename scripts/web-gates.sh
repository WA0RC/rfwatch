#!/bin/sh
# Web gates in a Node container: install, lint, typecheck, test, build, audit.
# node_modules lives in a podman volume (the Unraid share loses files under npm).
# Usage: scripts/web-gates.sh [install]   (install = npm install to refresh package-lock.json)
set -eu
cd "$(dirname "$0")/../web"
img=${NODE_IMAGE:-docker.io/library/node:26.15.0-trixie-slim}
mode=${1:-ci}
podman run --rm -v "$PWD:/web:Z" -v rfwatch-node-modules:/web/node_modules -e MODE="$mode" -w /web "$img" sh -c '
set -e
if [ "$MODE" = install ]; then npm install --no-fund --no-audit; else npm ci --no-fund --no-audit; fi
npm run lint
echo "GATE lint OK"
npm run typecheck
echo "GATE typecheck OK"
npm test
echo "GATE test OK"
npm run build
echo "GATE build OK"
npm audit --audit-level=high
echo "GATE audit OK"
'
