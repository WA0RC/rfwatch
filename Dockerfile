# syntax=docker/dockerfile:1
#
# RFWatch image: one container per SDR dongle. `rfwatch` is PID 1's child
# (tini reaps) and supervises its two helpers itself: `rtl_tcp` for the dongle
# and DSD-neo for digital decoding. Runs as a non-root user.
#
# Base images are pinned by tag + digest directly in the FROM lines so
# Dependabot can bump them. Keep the Debian release identical across stages.

FROM --platform=$BUILDPLATFORM docker.io/tonistiigi/xx:1.10.0@sha256:40fe21f44bb8cddf1eb1226db190d0a984118f62ee02a91b77d99448d28264a6 AS xx

# --- Web UI (platform independent) ------------------------------------------
FROM --platform=$BUILDPLATFORM docker.io/library/node:26.15.0-trixie-slim@sha256:d1bc497dd8ceb2b022365a924f667bca16d1cfe64079911ede70f426a8346818 AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-fund --no-audit
COPY web/ ./
RUN npm run build

# --- rfwatch (Rust), cross-compiled -------------------------------------------
FROM --platform=$BUILDPLATFORM docker.io/library/rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS rust
COPY --from=xx / /
RUN apt-get update \
 && apt-get install -y --no-install-recommends clang lld \
 && rm -rf /var/lib/apt/lists/*
# cargo-auditable records the crate list in the binary for the image scan.
ARG CARGO_AUDITABLE_VERSION=0.7.8
RUN cargo install --locked --version "${CARGO_AUDITABLE_VERSION}" cargo-auditable \
 && rm -rf /usr/local/cargo/registry
ARG TARGETPLATFORM
RUN xx-apt-get install -y --no-install-recommends gcc libc6-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock clippy.toml ./
COPY crates crates
COPY examples examples
COPY --from=web /src/web/dist web/dist
RUN set -e; \
    xx-cargo auditable build --release --locked -p rfwatch; \
    xx-verify "target/$(xx-cargo --print-target-triple)/release/rfwatch"; \
    install -D -m 0755 "target/$(xx-cargo --print-target-triple)/release/rfwatch" /out/usr/local/bin/rfwatch

# --- DSD-neo + mbelib-neo at the pinned submodule commits ---------------------
# Built for the target platform (emulated on multi-arch builds). Headless:
# no audio backend, no terminal UI, no SDR backends (RFWatch feeds it audio
# over UDP), API on. mbelib-neo fetches pffft-neo at configure time; its CMake
# pins that download by SHA-512, so the build stays verified.
# Both projects tune Release builds for the *build* CPU by default
# (-march=native / -mcpu=native). Under emulation that is QEMU's "max" CPU, so
# the arm64 binary died with SIGILL on a Pi 5, and the amd64 one would on the
# Wyse 5070 (no AVX). Native tuning stays off, and the cache check below fails the
# build if an upstream bump turns it back on.
FROM docker.io/library/debian:trixie-20261218-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS dsdneo
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates cmake ninja-build patch pkg-config \
      libsndfile1-dev libssl-dev \
 && rm -rf /var/lib/apt/lists/*
COPY upstream/mbelib-neo /src/mbelib-neo
COPY upstream/dsd-neo /src/dsd-neo
# RFWatch's patches to DSD-neo (patches/dsd-neo/README.md, decision 40), applied in
# order with no fuzz: a patch that no longer applies exactly after a submodule bump
# fails the build, and so does a missing one (the API must carry rpt1/rpt2).
COPY patches/dsd-neo /src/patches/dsd-neo
RUN set -e; \
    for p in /src/patches/dsd-neo/*.patch; do patch -d /src/dsd-neo -p1 --batch --forward --fuzz=0 < "$p"; done; \
    grep -q 'dsd_json_kv_strn(w, "rpt1"' /src/dsd-neo/src/api/api_feed.c; \
    cmake -S /src/mbelib-neo -B /build/mbe -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr/local \
      -DMBELIB_ENABLE_NATIVE=OFF; \
    grep -qx 'MBELIB_ENABLE_NATIVE:BOOL=OFF' /build/mbe/CMakeCache.txt; \
    cmake --build /build/mbe; \
    cmake --install /build/mbe; \
    DESTDIR=/out cmake --install /build/mbe; \
    cmake -S /src/dsd-neo -B /build/dsd -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr/local \
      -DCMAKE_PREFIX_PATH=/usr/local -DDSD_AUDIO_BACKEND=none -DDSD_ENABLE_TERMINAL_UI=OFF \
      -DDSD_ENABLE_RTLSDR=OFF -DDSD_ENABLE_AIRSPY=OFF -DDSD_ENABLE_SOAPYSDR=OFF \
      -DDSD_WARNINGS_AS_ERRORS=OFF -DBUILD_TESTING=OFF -DDSD_ENABLE_NATIVE=OFF; \
    grep -qx 'DSD_ENABLE_NATIVE:BOOL=OFF' /build/dsd/CMakeCache.txt; \
    cmake --build /build/dsd; \
    DESTDIR=/out cmake --install /build/dsd; \
    rm -rf /out/usr/local/include /out/usr/local/lib/cmake /out/usr/local/lib/pkgconfig /out/usr/local/share/man; \
    test -x /out/usr/local/bin/dsd-neo

# --- rfwatch-soapy-rx: receive-only SoapySDR helper (decision 24) --------------
# A ~25 KB C program against Debian's libSoapySDR, built for the target platform
# (emulated on multi-arch builds, like DSD-neo). Generic -O2, no -march, so it
# runs on the Pi and the Wyse 5070. The RX-only check (NFR-1) runs on the source
# and on the linked symbols before the binary can reach the runtime stage.
FROM docker.io/library/debian:trixie-20261218-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS soapyrx
RUN apt-get update \
 && apt-get install -y --no-install-recommends gcc libc6-dev libsoapysdr-dev binutils \
 && rm -rf /var/lib/apt/lists/*
COPY helpers/soapy-rx/rfwatch-soapy-rx.c /src/rfwatch-soapy-rx.c
COPY scripts/check-soapy-rx-only.sh /src/check-soapy-rx-only.sh
RUN set -e; \
    cc -std=c11 -O2 -Wall -Wextra -Wpedantic -Wshadow -Wconversion -Wno-sign-conversion -Werror \
      -o /src/rfwatch-soapy-rx /src/rfwatch-soapy-rx.c -lSoapySDR -lm; \
    sh /src/check-soapy-rx-only.sh /src/rfwatch-soapy-rx.c /src/rfwatch-soapy-rx; \
    install -D -m 0755 /src/rfwatch-soapy-rx /out/usr/local/bin/rfwatch-soapy-rx

# --- Runtime ------------------------------------------------------------------
FROM docker.io/library/debian:trixie-20261218-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
ARG RFW_UID=1000
# `upgrade` pulls Debian security fixes published after the base snapshot.
# rtl-sdr provides rtl_tcp and librtlsdr; tini reaps the helper processes.
# libsoapysdr0.8 and the open rtlsdr/hackrf/airspy modules serve sdr.source = "soapy"
# (about 0.9 MB installed). The SDRplay module and API are not bundled (#22): mount
# them, see docs/host-prep.md.
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends ca-certificates rtl-sdr libsndfile1 libssl3t64 tini \
      libsoapysdr0.8 soapysdr0.8-module-rtlsdr soapysdr0.8-module-hackrf soapysdr0.8-module-airspy \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid "${RFW_UID}" rfwatch \
 && useradd --uid "${RFW_UID}" --gid rfwatch --no-create-home --home-dir /data --shell /usr/sbin/nologin rfwatch \
 && mkdir -p /config /data \
 && chown rfwatch:rfwatch /config /data \
 && find / -xdev -perm /6000 -exec chmod a-s {} +
COPY --from=dsdneo /out/ /
COPY --from=soapyrx /out/ /
COPY --from=rust /out/ /
# Fail the build if a shared library is missing (helpers and Soapy modules).
RUN set -e; ldconfig; \
    for b in /usr/local/bin/dsd-neo /usr/local/bin/rfwatch /usr/bin/rtl_tcp /usr/local/bin/rfwatch-soapy-rx \
             /usr/lib/*/SoapySDR/modules0.8/*.so; do \
      ldd "$b" > /tmp/ldd.txt; \
      if grep -q 'not found' /tmp/ldd.txt; then cat /tmp/ldd.txt; exit 1; fi; \
    done; \
    rm /tmp/ldd.txt
COPY examples/ /usr/share/rfwatch/examples/

LABEL org.opencontainers.image.title="RFWatch" \
      org.opencontainers.image.description="Receive-only over-the-air monitor for repeaters and hotspots" \
      org.opencontainers.image.source="https://github.com/WA0RC/rfwatch" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"

ENV RFWATCH_CONFIG=/config/rfwatch.toml
EXPOSE 8090
# USB access to the dongle is granted at runtime (device + group_add), see compose.example.yaml.
USER ${RFW_UID}:${RFW_UID}
VOLUME ["/config", "/data"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/rfwatch"]
CMD ["run"]
