#!/bin/sh
# Portability guard for the amd64 image (NFR-3, issue #18): run its binaries
# on an emulated CPU without AVX, like the Wyse 5070's Pentium Silver J5005
# (Goldmont Plus: SSE4.2, AES, SHA; no AVX/AVX2/FMA/BMI). The CI runner is
# amd64 and its CPU has AVX2, so native runs hide -march=native and AVX code;
# binfmt never sees native binaries, so qemu-x86_64 is invoked explicitly on
# the image's extracted rootfs (-L), not through the container engine.
# The CPU model must take effect, and two checks prove it does: a built-in
# AVX2 canary has to run on QEMU's "max" CPU and die with SIGILL on the model,
# and glibc's own CPUID probe (ld.so --help) must report x86-64-v2 but not v3.
# Denverton is QEMU's Goldmont model (Atom C3000): the J5005's ISA minus a few
# Goldmont Plus extras (RDPID, UMIP) that compilers don't emit for -march=x86-64.
# Usage: ENGINE=docker|podman [CHECK_CPU=Denverton-v2] [QEMU=qemu-x86_64] \
#   scripts/amd64-check.sh <image>
set -eu
image=${1:?usage: amd64-check.sh <image>}
engine=${ENGINE:-docker}
cpu=${CHECK_CPU:-Denverton-v2}
# Debian/Ubuntu >= trixie/26.04 ship a static qemu-x86_64 in qemu-user; older
# releases and Fedora call it qemu-x86_64-static.
qemu=${QEMU:-$(command -v qemu-x86_64-static || command -v qemu-x86_64 || echo qemu-x86_64)}
fail() { echo "FAIL: $*" >&2; exit 1; }

command -v "$qemu" >/dev/null || fail "$qemu not found (apt-get install qemu-user, or qemu-user-static before Ubuntu 26.04)"
"$qemu" --version | head -1
"$qemu" -cpu help | grep -Eq "(^| )$cpu( |\$)" || fail "$qemu has no CPU model $cpu"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root=$work/root
mkdir "$root"
cid=$("$engine" create --platform linux/amd64 "$image")
"$engine" export "$cid" | tar -x -C "$root" --exclude='dev/*' || { "$engine" rm "$cid" >/dev/null; fail "could not export $image"; }
"$engine" rm "$cid" >/dev/null
[ -x "$root/usr/local/bin/rfwatch" ] || fail "no /usr/local/bin/rfwatch in $image"

# qemu with the image's libraries: -L makes the ELF interpreter, ld.so.cache
# and shared libraries resolve inside the extracted rootfs.
emu() { c=$1; shift; "$qemu" -cpu "$c" -L "$root" "$@"; }

# 1a. The CPU model must reject AVX: vpxor ymm0,ymm0,ymm0; exit(0).
canary=$work/avx2-canary
echo 'f0VMRgIBAQAAAAAAAAAAAAIAPgABAAAAeABAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAEAAOAABAAAAAAAAAAEAAAAFAAAAAAAAAAAAAAAAAEAAAAAAAAAAQAAAAAAAhQAAAAAAAACFAAAAAAAAAAAQAAAAAAAAxf3vwLg8AAAAMf8PBQ==' |
  base64 -d >"$canary"
chmod +x "$canary"
rc=0; emu max "$canary" 2>/dev/null || rc=$?
[ "$rc" -eq 0 ] || fail "AVX2 canary rc $rc on QEMU 'max' (expected 0; is TCG AVX2 supported?)"
rc=0; emu "$cpu" "$canary" 2>/dev/null || rc=$?
[ "$rc" -eq 132 ] || fail "AVX2 canary rc $rc on $cpu (expected 132 = SIGILL): CPU model not enforced"
echo "AVX2 canary: max rc 0, $cpu rc 132 (SIGILL)"

# 1b. glibc's CPUID view (glibc-hwcaps levels) on the model: v2 yes, v3 no.
levels() { emu "$1" "$root/lib64/ld-linux-x86-64.so.2" --help 2>/dev/null | awk '/^ +x86-64-v[0-9]/ && /supported/ { print $1 }' | tr '\n' ' '; }
max_lv=$(levels max)
cpu_lv=$(levels "$cpu")
echo "glibc-hwcaps supported: max=[${max_lv}] $cpu=[${cpu_lv}]"
case " $max_lv" in *" x86-64-v3 "*) ;; *) fail "QEMU 'max' does not report x86-64-v3; CPUID probe unreliable" ;; esac
case " $cpu_lv" in *" x86-64-v2 "*) ;; *) fail "$cpu does not report x86-64-v2 (SSE4.2/POPCNT); wrong model" ;; esac
case " $cpu_lv" in *" x86-64-v3 "*) fail "$cpu reports x86-64-v3 (AVX2): CPU model not in effect" ;; esac

# 2. The binaries themselves, on that CPU. 132 = 128 + SIGILL.
check() {
  what=$1; shift
  rc=0
  out=$(emu "$cpu" "$@" 2>&1) || rc=$?
  echo "$out" | grep -v "TCG doesn't support requested feature" | head -5
  [ "$rc" -lt 128 ] || fail "$what killed by signal $((rc - 128)) (rc $rc) on $cpu"
  echo "ran: $what (rc $rc)"
  return "$rc"
}
check "rfwatch --version" "$root/usr/local/bin/rfwatch" --version || fail "rfwatch --version rc $?"
# dsd-neo -h prints usage and exits 0 (runtime/cli/args.c).
check "dsd-neo -h" "$root/usr/local/bin/dsd-neo" -h || fail "dsd-neo -h rc $?"
# rtl_tcp -h exits non-zero by design; only a signal death is fatal.
check "rtl_tcp -h" "$root/usr/bin/rtl_tcp" -h || true
# The SoapySDR helper: --version loads libSoapySDR; driver=null makes a device,
# which loads every bundled module (rtlsdr, hackrf, airspy) and fails cleanly
# with rc 2 (the null device has no RX channel). Module search paths resolve
# inside the rootfs through QEMU's -L.
check "rfwatch-soapy-rx --version" "$root/usr/local/bin/rfwatch-soapy-rx" --version ||
  fail "rfwatch-soapy-rx --version rc $?"
rc=0; check "rfwatch-soapy-rx driver=null" "$root/usr/local/bin/rfwatch-soapy-rx" \
  --args driver=null --rate 960000 --freq 433550000 || rc=$?
[ "$rc" -eq 2 ] || fail "rfwatch-soapy-rx driver=null rc $rc (expected 2)"
# Exercise the Rust DSP path too: synthesize a short recording.
export RFWATCH_CONFIG=/nonexistent RFWATCH_STATION_NAME=amd64 RFWATCH_STATION_CALLSIGN=NZ0P \
  RFWATCH_CHANNEL_FREQ_HZ=433650000 RFWATCH_CHANNEL_MODE=dmr RFWATCH_SDR_SAMPLE_RATE=240000
check "rfwatch synth" "$root/usr/local/bin/rfwatch" synth --out "$work/s.cu8" --seconds 2 ||
  fail "rfwatch synth rc $?"
[ -s "$work/s.cu8" ] || fail "rfwatch synth wrote no samples"
echo "AMD64 CHECK OK ($image on $cpu, no AVX)"
