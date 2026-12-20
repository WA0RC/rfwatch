#!/bin/sh
# Receive-only guard for the SoapySDR helper (NFR-1, decision 24). HackRF,
# PlutoSDR, LimeSDR and bladeRF can transmit; the helper must only ever open an
# RX stream. Fails if the source names a TX direction or a transmit API, if
# SOAPY_SDR_RX is used other than through the single RFW_RX define, if the
# stream is set up with anything but RFW_RX, or (given the built binary) if it
# links a SoapySDR transmit symbol.
# Usage: scripts/check-soapy-rx-only.sh [helper.c] [built-binary]
set -eu
src=${1:-helpers/soapy-rx/rfwatch-soapy-rx.c}
bin=${2:-}
fail() { echo "FAIL: $*" >&2; exit 1; }
[ -r "$src" ] || fail "cannot read $src"

# Transmit directions and APIs of the SoapySDR C and C++ interfaces.
tx='SOAPY_SDR_TX|writeStream|acquireWriteBuffer|releaseWriteBuffer|readStreamStatus|SOAPY_SDR_END_BURST|SOAPY_SDR_HAS_TIME'
if grep -En "$tx" "$src"; then
  fail "$src uses a transmit direction or API (above)"
fi
n=$(grep -c 'SOAPY_SDR_RX' "$src" || true)
[ "$n" -eq 1 ] || fail "$src: SOAPY_SDR_RX must appear only in the RFW_RX define (found $n)"
grep -Eq '^#define RFW_RX SOAPY_SDR_RX$' "$src" || fail "$src: no '#define RFW_RX SOAPY_SDR_RX'"
# Raw direction numbers (SOAPY_SDR_TX is 0, SOAPY_SDR_RX is 1) instead of RFW_RX.
if grep -En 'SoapySDRDevice_[A-Za-z]+\(dev, *[0-9]' "$src"; then
  fail "$src passes a numeric direction (above); use RFW_RX"
fi
setups=$(grep -c 'SoapySDRDevice_setupStream(' "$src" || true)
rx_setups=$(grep -c 'SoapySDRDevice_setupStream(dev, RFW_RX,' "$src" || true)
if [ "$setups" -ne 1 ] || [ "$rx_setups" -ne 1 ]; then
  fail "$src: expected exactly one setupStream(dev, RFW_RX, ...) (found $setups, $rx_setups with RFW_RX)"
fi

if [ -n "$bin" ]; then
  [ -x "$bin" ] || fail "cannot run $bin"
  syms=$(nm -D --undefined-only "$bin") || fail "nm -D $bin"
  echo "$syms" | grep -q 'SoapySDRDevice_readStream$' || fail "$bin does not link SoapySDRDevice_readStream (wrong binary?)"
  if echo "$syms" | grep -E 'SoapySDRDevice_(writeStream|acquireWriteBuffer|releaseWriteBuffer|readStreamStatus)'; then
    fail "$bin links a SoapySDR transmit symbol (above)"
  fi
fi
echo "SOAPY RX-ONLY OK ($src${bin:+, $bin})"
