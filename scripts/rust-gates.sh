#!/bin/sh
# Rust gates in the dev container (fmt, clippy -D warnings, tests).
# Usage: scripts/rust-gates.sh [fmt-fix]
set -eu
cd "$(dirname "$0")/.."
img=${RUSTDEV_IMAGE:-localhost/ohs-rustdev:latest}
fix=${1:-}
podman run --rm -v "$PWD:/src:Z" -v ferrospot-cargo-registry:/usr/local/cargo/registry \
  -v rfwatch-target:/tgt -e CARGO_TARGET_DIR=/tgt -e FIX="$fix" -w /src "$img" sh -c '
set -e
if [ "$FIX" = fmt-fix ]; then cargo fmt --all; fi
cargo fmt --all --check
echo "GATE fmt OK"
cargo clippy --workspace --all-targets -- -D warnings
echo "GATE clippy OK"
cargo test --workspace
echo "GATE test OK"
'
