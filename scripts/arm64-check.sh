#!/bin/sh
# Portability guard for the arm64 image (issue #18): run its binaries on a
# conservative emulated CPU so code tuned for the build host (-march/-mcpu=
# native under QEMU's "max" CPU) fails here with SIGILL instead of on a Pi.
# Needs arm64 binfmt (docker/setup-qemu-action); QEMU reads QEMU_CPU from the
# emulated process's environment, and the first check proves it does.
# Usage: ENGINE=docker|podman [CHECK_CPU=cortex-a53] scripts/arm64-check.sh <image>
set -eu
image=${1:?usage: arm64-check.sh <image>}
engine=${ENGINE:-docker}
cpu=${CHECK_CPU:-cortex-a53}
fail() { echo "FAIL: $*" >&2; exit 1; }
run() { "$engine" run --rm --platform linux/arm64 "$@"; }

# 1. QEMU_CPU must take effect: ARMv8.0 cores (A53) lack LSE atomics
#    (HWCAP_ATOMICS, bit 8); the default "max" CPU has them.
hwcap() {
  run "$@" -e LD_SHOW_AUXV=1 --entrypoint /bin/true "$image" | awk '$1 == "AT_HWCAP:" { print $2 }'
}
max_hwcap=$(hwcap)
cpu_hwcap=$(hwcap -e QEMU_CPU="$cpu")
echo "AT_HWCAP: default=0x${max_hwcap:-?} QEMU_CPU=$cpu=0x${cpu_hwcap:-?}"
[ -n "$max_hwcap" ] && [ -n "$cpu_hwcap" ] || fail "could not read AT_HWCAP (is arm64 binfmt set up?)"
[ $((0x$max_hwcap & 0x100)) -ne 0 ] || fail "default CPU has no LSE atomics; is this really QEMU 'max'?"
[ $((0x$cpu_hwcap & 0x100)) -eq 0 ] || fail "QEMU_CPU=$cpu not honoured by the binfmt interpreter"

# 2. The binaries themselves, on that CPU. 132 = 128 + SIGILL.
check() {
  what=$1; shift
  rc=0
  out=$(run -e QEMU_CPU="$cpu" "$@" 2>&1) || rc=$?
  echo "$out" | head -5
  [ "$rc" -lt 128 ] || fail "$what killed by signal $((rc - 128)) (rc $rc) on $cpu"
  echo "ran: $what (rc $rc)"
  return "$rc"
}
check "rfwatch --version" "$image" --version || fail "rfwatch --version rc $?"
# dsd-neo -h prints usage and exits 0 (runtime/cli/args.c).
check "dsd-neo -h" --entrypoint /usr/local/bin/dsd-neo "$image" -h || fail "dsd-neo -h rc $?"
# rtl_tcp -h exits non-zero by design; only a signal death is fatal.
check "rtl_tcp -h" --entrypoint /usr/bin/rtl_tcp "$image" -h || true
# The SoapySDR helper: --version loads libSoapySDR; driver=null makes a device,
# which loads every bundled module (rtlsdr, hackrf, airspy) and fails cleanly
# with rc 2 (the null device has no RX channel).
check "rfwatch-soapy-rx --version" --entrypoint /usr/local/bin/rfwatch-soapy-rx "$image" --version ||
  fail "rfwatch-soapy-rx --version rc $?"
rc=0; check "rfwatch-soapy-rx driver=null" --entrypoint /usr/local/bin/rfwatch-soapy-rx "$image" \
  --args driver=null --rate 960000 --freq 433550000 || rc=$?
[ "$rc" -eq 2 ] || fail "rfwatch-soapy-rx driver=null rc $rc (expected 2)"
# Exercise the Rust DSP path too: synthesize a short recording.
check "rfwatch synth" --tmpfs /tmp -e RFWATCH_CONFIG=/nonexistent \
  -e RFWATCH_STATION_NAME=arm64 -e RFWATCH_STATION_CALLSIGN=NZ0P \
  -e RFWATCH_CHANNEL_FREQ_HZ=433650000 -e RFWATCH_CHANNEL_MODE=dmr \
  -e RFWATCH_SDR_SAMPLE_RATE=240000 --entrypoint /usr/local/bin/rfwatch "$image" \
  synth --out /tmp/s.cu8 --seconds 2 || fail "rfwatch synth rc $?"
echo "ARM64 CHECK OK ($image on $cpu)"
