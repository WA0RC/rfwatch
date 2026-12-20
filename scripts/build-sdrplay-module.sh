#!/bin/sh
# Build the SoapySDRPlay3 module (MIT) for the RFWatch image, on the host that
# runs the RSP (decision 36, #22). The image never contains SDRplay code: the
# SDRplay API licence grants no right to redistribute it, so the API comes from
# the host's own install and this module is built locally and mounted read-only.
#
# The module is compiled in the image's base (Debian trixie, same digest as the
# Dockerfile) against trixie's libsoapysdr-dev 0.8 and the SDRplay API headers
# and library installed on this host, so it loads inside the container and
# links the same API version as the host's sdrplay_apiService.
#
# Usage: scripts/build-sdrplay-module.sh [OUTDIR]       (default /opt/rfwatch-sdrplay)
# Env:   ENGINE=podman|docker (default: podman if installed)
#        SDRPLAY_INCLUDE=/usr/local/include             (sdrplay_api*.h)
#        SDRPLAY_LIB=/usr/local/lib/libsdrplay_api.so.3 (the API library)
# Output: OUTDIR/modules/libsdrPlaySupport.so and OUTDIR/modules/LICENSE-SoapySDRPlay3.txt
# Needs network access (apt and GitHub) inside the build container.
set -eu

out=${1:-/opt/rfwatch-sdrplay}
inc=${SDRPLAY_INCLUDE:-/usr/local/include}
lib=${SDRPLAY_LIB:-/usr/local/lib/libsdrplay_api.so.3}
engine=${ENGINE:-}
if [ -z "$engine" ]; then
  if command -v podman >/dev/null 2>&1; then engine=podman; else engine=docker; fi
fi

# Debian trixie, the same image the Dockerfile builds on.
base=docker.io/library/debian:trixie-20261123-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
# SoapySDRPlay3 release 0.5.3 (SDRplay API 3.15, RSPdx-R2 support), pinned by commit.
repo=https://github.com/pothosware/SoapySDRPlay3.git
tag=soapy-sdrplay3-0.5.3
commit=6cc31316b730503cee3e30906ff1975175a16400

fail() { echo "build-sdrplay-module: $*" >&2; exit 1; }
[ -r "$inc/sdrplay_api.h" ] || fail "no $inc/sdrplay_api.h: install the SDRplay API first (docs/host-prep.md §8) or set SDRPLAY_INCLUDE"
[ -r "$lib" ] || fail "no $lib: install the SDRplay API first or set SDRPLAY_LIB"
lib=$(readlink -f "$lib")
inc=$(readlink -f "$inc")
mkdir -p "$out/modules"
out=$(readlink -f "$out")

# shellcheck disable=SC2016 # expanded inside the container
build='set -eu
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates git g++ make cmake libsoapysdr-dev >/dev/null
git -c advice.detachedHead=false clone -q --depth 1 --branch "$TAG" "$REPO" /src
[ "$(git -C /src rev-parse HEAD)" = "$COMMIT" ] || { echo "tag $TAG is not $COMMIT" >&2; exit 1; }
cmake -S /src -B /build -DCMAKE_BUILD_TYPE=Release \
  -DLIBSDRPLAY_INCLUDE_DIRS=/sdrplay/include -DLIBSDRPLAY_LIBRARIES=/sdrplay/lib/libsdrplay_api.so >/dev/null
cmake --build /build -j "$(nproc)" >/dev/null
so=/build/libsdrPlaySupport.so
[ -f "$so" ] || { echo "no $so after the build" >&2; exit 1; }
objdump -p "$so" | grep -q "NEEDED *libsdrplay_api.so.3" || { echo "$so does not link libsdrplay_api.so.3" >&2; exit 1; }
install -m 0644 "$so" /out/libsdrPlaySupport.so
install -m 0644 /src/LICENSE.txt /out/LICENSE-SoapySDRPlay3.txt
chown "$OWNER" /out/libsdrPlaySupport.so /out/LICENSE-SoapySDRPlay3.txt'

# Owner of the output: rootless podman maps the container's root to the calling
# user already; a root daemon (docker) needs the caller's uid.
owner="$(id -u):$(id -g)"
[ "$engine" = podman ] && owner=0:0

# label=disable: the host's include and lib directories must not be relabelled
# (:Z would) on SELinux hosts; the build container only reads them.
"$engine" run --rm --security-opt label=disable \
  -e REPO="$repo" -e TAG="$tag" -e COMMIT="$commit" \
  -e OWNER="$owner" \
  -v "$inc:/sdrplay/include:ro" \
  -v "$lib:/sdrplay/lib/libsdrplay_api.so:ro" \
  -v "$out/modules:/out" \
  "$base" sh -c "$build"

echo "built $out/modules/libsdrPlaySupport.so ($tag, $(uname -m))"
echo "mount it read-only with the host's API library and /dev/shm (docs/host-prep.md §8):"
echo "  - $out/modules:/opt/sdrplay/modules:ro"
echo "  - $lib:/opt/sdrplay/lib/libsdrplay_api.so.3:ro"
echo "  - /dev/shm:/dev/shm"
