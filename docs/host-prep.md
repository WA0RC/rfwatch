# Host and dongle preparation

## 1. Give each dongle a serial (once)

With only that dongle plugged in, on any machine with `rtl-sdr` installed:

```sh
rtl_eeprom                 # shows the current serial (often 00000001 on every dongle)
rtl_eeprom -s RFW-A        # write a new one; replug afterwards
```

Use the serial as `sdr.device`. Containers then pick the right dongle however the USB bus is numbered.

## 2. Keep the DVB driver off the dongles

```sh
echo 'blacklist dvb_usb_rtl28xxu' | sudo tee /etc/modprobe.d/rtl-sdr-blacklist.conf
sudo modprobe -r dvb_usb_rtl28xxu || true
```

## 3. Let the container user open the dongle

The container runs as UID 1000 without capabilities, so the USB device node must be group-accessible:

```
# /etc/udev/rules.d/60-rfwatch.rules  (Nooelec NESDR SMArt: 0bda:2838)
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2838", GROUP="plugdev", MODE="0660"
```

`sudo udevadm control --reload && sudo udevadm trigger`, then put that group's GID in the compose file's `group_add`
(`getent group plugdev`). The compose example passes `/dev/bus/usb` so a replug doesn't need a container restart.

## 4. Placement near transmitters

- **Overload:** a dongle in the same room as a repeater sees a very strong signal. Start with `gain_db = 0` (steps:
  [Gain](#gain)), watch
  `rfwatch_adc_clip_ratio` (and the "Overload" pill), add an inline attenuator if it stays above 0. A VHF dongle next
  to UHF transmitters needs a band-pass filter.
- **LO leakage:** the R820T's local oscillator runs about 3.6 MHz above the tuned frequency and leaks a little from
  the antenna port. If another receiver at the site is near `center_hz + 3.6 MHz`, measure its noise floor with the
  dongle on and off, and move `center_hz` (the channel can sit anywhere within the usable bandwidth).
- **DC spike:** keep the channel 50-200 kHz away from `center_hz` (the default is 100 kHz below the channel).

## 5. Check

```sh
rtl_test -d RFW-A -t      # finds the dongle by serial
docker compose up -d rfwatch-a && curl -s localhost:8090/api/v1/status | jq .sdr
```

`.sdr.tuner` and `.sdr.gain_db` show what the dongle reported and the gain actually in use.

## 6. Dongles

Any RTL2832U dongle that librtlsdr drives works through `rtl_tcp`. The crystal matters: RFWatch measures each
transmitter's frequency offset (CFO, decision 3), so the dongle's own error adds to every reading. With a TCXO
(≤ 1 ppm, about ±440 Hz at 440 MHz) `sdr.ppm = 0` is usually fine; a plain crystal needs `sdr.ppm` measured
against a known carrier and drifts with temperature. `rfwatch calibrate` measures it (section 9).

| Dongle | Tuner (greeting) | Reference | Bias tee | Status |
|---|---|---|---|---|
| Nooelec NESDR SMArt v5 | R820T2 (`R820T`, 5) | 0.5 ppm TCXO | no | **tested** (decision 3; test-bed dongles, 29 gain steps) |
| Generic R820T/R820T2 clone | `R820T` (5) | plain 28.8 MHz crystal, typically tens of ppm, drifts while warming up | no | **tested** on ferro-pi5, 2026-12-19 (29 gain steps); set `sdr.ppm`, expect CFO readings to wander a little |
| Nooelec NESDR SMArt v4 | R820T2 (`R820T`) | 0.5 ppm TCXO | no | expected to work (same tuner and table as v5) |
| Nooelec NESDR Nano 3 | R820T2 (`R820T`) | 0.5 ppm TCXO | no | expected to work; small enclosure runs warm |
| RTL-SDR Blog V3 | R820T2 (`R820T`) | 1 ppm TCXO | yes, 4.5 V (`sdr.bias_tee`) | expected to work |
| RTL-SDR Blog V4 | R828D (`R828D`, 6) | 1 ppm TCXO | yes, 4.5 V 180 mA (`sdr.bias_tee`) | expected to work with the image's `rtl-sdr` 2.0.2, see below |
| RTL-SDR Blog V4L ("V4 Lite") | R828S, reports as `R820T` | 1 ppm TCXO | yes | **not supported** by `rtl-sdr` 2.0.2 (#39), see below |
| E4000 / FC0012 / FC0013 sticks | `E4000` / `FC0012` / `FC0013` | plain crystal | no | old; gain tables handled, otherwise untested |

Sources: Nooelec product pages ([SMArt v5](https://www.nooelec.com/store/sdr/sdr-receivers/nesdr-smart-sdr.html),
[Nano 3](https://www.nooelec.com/store/nesdr-nano-three.html)),
[RTL-SDR Blog V3 datasheet](https://www.rtl-sdr.com/wp-content/uploads/2018/02/RTL-SDR-Blog-V3-Datasheet.pdf),
[RTL-SDR Blog V4 datasheet](https://www.rtl-sdr.com/wp-content/uploads/2024/12/RTLSDR_V4_Datasheet_V_1_0.pdf).

### Gain

`sdr.gain_db` accepts -10 to 50 dB (every librtlsdr tuner table fits inside). The tuner only has discrete steps, so
once `rtl_tcp` reports the tuner, RFWatch sends the nearest step (ties go to the lower one) and logs both values
(`rtl_tcp connected ... requested_gain_db=10.0 gain_db=8.7`). A request more than 1 dB from any step (e.g. 50 dB on an
E4000) logs a warning. Tables, in dB, from librtlsdr 2.0.2 `rtlsdr_get_tuner_gains`:

| Tuner | Steps |
|---|---|
| R820T, R828D | 0.0 0.9 1.4 2.7 3.7 7.7 8.7 12.5 14.4 15.7 16.6 19.7 20.7 22.9 25.4 28.0 29.7 32.8 33.8 36.4 37.2 38.6 40.2 42.1 43.4 43.9 44.5 48.0 49.6 |
| E4000 | -1.0 1.5 4.0 6.5 9.0 11.5 14.0 16.5 19.0 21.5 24.0 29.0 34.0 42.0 |
| FC0012 | -9.9 -4.0 7.1 17.9 19.2 |
| FC0013 | -9.9 -7.3 -6.5 -6.3 -6.0 -5.8 -5.4 5.8 6.1 6.3 6.5 6.7 6.8 7.0 7.1 17.9 18.1 18.2 18.4 18.6 18.8 19.1 19.7 |
| FC2580, unknown | none: the configured value is sent unchanged (warning logged) |

### Bias tee

`sdr.bias_tee` (default `false`) powers the antenna port for an LNA or active antenna on dongles that have one
(RTL-SDR Blog V3/V4). It is **off unless configured**: only with `bias_tee = true` does RFWatch add `-T` to the
`rtl_tcp` it starts and send command 0x0e (bias tee on) after connecting. With `false` RFWatch sends nothing about the
bias tee, so a remote `rtl_tcp` started with `-T` by its own host keeps it on. Never enable it with a plain antenna
that is a DC short (a folded dipole, some loops) or through a filter or attenuator that doesn't pass DC.

### RTL-SDR Blog V4 (R828D) and V4L

The runtime image installs Debian trixie's `rtl-sdr` **2.0.2-2**. Finding (checked 2026-12-19):

- **V4 is supported.** Upstream osmocom rtl-sdr added it in
  [`1261fbb` "add rtl-sdr blog v4 support"](https://gitea.osmocom.org/sdr/rtl-sdr/commit/1261fbb285297da08f4620b18871b6d6d9ec2a7b)
  (2023-08-23: R828D detection by EEPROM strings `RTLSDRBlog` / `Blog V4`, HF upconversion, band filter switching)
  and [`138cd05` "add blog v4 upconverter gpio switch"](https://gitea.osmocom.org/sdr/rtl-sdr/commit/138cd052f5345990507de630001421dc49937b20)
  (2023-11-02). Both are ancestors of tag `v2.0.2` (`git merge-base --is-ancestor`). Debian has carried V4 support
  since 0.6.0-5 ([changelog](https://metadata.ftp-master.debian.org/changelogs/main/r/rtl-sdr/rtl-sdr_2.0.2-2_changelog):
  "add-rtl-sdr-blog-v4-support (Closes: #1050345)"; [bug #1050345](https://bugs.debian.org/1050345)), and 2.0.2-2 is
  the [trixie package](https://packages.debian.org/trixie/rtl-sdr). The greeting reports tuner 6 (`R828D`), which
  uses the same gain table as the R820T. `rtl_tcp` 2.0.2 has `-T` and command 0x0e for the bias tee.
- **V4L is not supported by 2.0.2.** The V4 Lite uses an R828S (the R828D is out of production) that presents itself
  as an R820T; its input switching came in
  [`0204c9c` "Add RTL-SDR Blog V4L Support"](https://gitea.osmocom.org/sdr/rtl-sdr/commit/0204c9cfb1c5ff7bd64f466ce5b8fe53b40a636a)
  (2026-08-11), released in v2.0.3 and not in trixie. On 2.0.2 it would be driven as a plain R820T on the wrong
  input. Options, tracked in [#39](https://github.com/WA0RC/rfwatch/issues/39) rather than done here: (a) wait for 2.0.3 in Debian (forky or a
  trixie backport) and keep the distro package; (b) build `rtl_tcp`/librtlsdr from osmocom `v2.0.3`, or from
  [rtl-sdr-blog](https://github.com/rtlsdrblog/rtl-sdr-blog), pinned as a git submodule under `upstream/` like
  DSD-neo (decision 10), in a separate image stage. Prefer osmocom `v2.0.3`: it has both V4 and V4L and stays the
  upstream Debian tracks.
- The V4 has no hardware yet on the test bed: "expected to work" until someone runs it.

## 7. Remote `rtl_tcp`: dongle near the antenna, RFWatch elsewhere

RFWatch talks to the dongle only through `rtl_tcp`, so the dongle can sit on a small board (a Pi) next to the
antenna and RFWatch can run on another host (useful for #5). On the dongle host, `rtl-sdr` from the distro is enough:

```sh
# Pi near the antenna (10.0.0.5): serve dongle RFW-A on the LAN.
rtl_tcp -a 10.0.0.5 -p 1234 -d RFW-A -s 960000 -f 438550000
```

```toml
# rfwatch.toml on the RFWatch host
[sdr]
run_rtl_tcp = false          # don't start a local rtl_tcp
rtl_tcp = "10.0.0.5:1234"    # IP:port (a hostname is rejected)
center_hz = 438_550_000
gain_db = 0.0
```

- RFWatch sends sample rate, frequency, ppm and gain (snapped to the remote tuner) on every connection, so the
  `rtl_tcp` arguments on the Pi only matter until it connects. RFWatch itself ignores `sdr.device` and
  `sdr.rtl_tcp_path` here; with `sdr.device` set, `rfwatch rtl-tcp-args` prints a matching command line for the Pi.
- Bandwidth: cu8 at 960 kS/s is 1.92 MB/s (about 15.4 Mbit/s) without compression. Fine on a LAN or wired
  link; not over the WA0RC site's metered LTE. Wi-Fi drops show up as `rfwatch_stream_lag_seconds` and reconnects
  (RFWatch reconnects after 5 s without IQ, backing off 1 s → 30 s).
- `rtl_tcp` has no authentication: anyone who reaches the port can retune the dongle or switch the bias tee.
  Bind it to a LAN or VPN address (not `0.0.0.0` on a routed network) and firewall the port to the RFWatch host.
  It serves one client at a time.
- Run `rtl_tcp` under systemd (`Restart=always`) on the Pi; RFWatch cannot restart a remote server.
- Bias tee: set `sdr.bias_tee = true` in RFWatch (command 0x0e) or start the remote `rtl_tcp` with `-T`; RFWatch
  never turns it off on a remote server.

## 8. SoapySDR devices (HackRF, Airspy, SDRplay, ...)

`sdr.source = "soapy"` drives any device with a SoapySDR module through the image's `rfwatch-soapy-rx` helper,
which only ever opens an RX stream (NFR-1, decision 24). The image ships `libsoapysdr0.8` with these open modules
from Debian trixie:

| Module (Debian package) | Devices | `sdr.args` | Native format |
|---|---|---|---|
| `soapysdr0.8-module-rtlsdr` | RTL-SDR (prefer `rtl_tcp`; Soapy is for testing) | `driver=rtlsdr,serial=RFW-A` | cs8 |
| `soapysdr0.8-module-hackrf` | HackRF One | `driver=hackrf,serial=...` | cs8 |
| `soapysdr0.8-module-airspy` | Airspy R2, Mini | `driver=airspy,serial=...` | cs16 / cf32 |

Not bundled: SDRplay (closed API, see below), PlutoSDR (trixie has no SoapyPlutoSDR package), LimeSDR and bladeRF
(their modules pull large libraries; ask if you need them). All of this is **untested on hardware** so far.

Each device needs a udev rule like the RTL one in [step 3](#3-let-the-container-user-open-the-dongle), with the
same group in `group_add`:

```
# /etc/udev/rules.d/60-rfwatch.rules (add to the RTL-SDR line)
# HackRF One
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="6089", GROUP="plugdev", MODE="0660"
# Airspy R2 / Mini
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="60a1", GROUP="plugdev", MODE="0660"
# SDRplay RSP family (RSP1A/1B, RSP2, RSPduo, RSPdx/dx-R2): vendor 1df7, all products
SUBSYSTEM=="usb", ATTRS{idVendor}=="1df7", GROUP="plugdev", MODE="0660"
```

No kernel driver needs blacklisting for these. `SoapySDRUtil` isn't in the image: run
`SoapySDRUtil --find` and `SoapySDRUtil --probe="driver=hackrf"` on the host (Debian: `soapysdr-tools`) for serials,
gain elements, antennas, rates and formats. To check that the container can open the device (prints the header to
stderr, then streams to `/dev/null`; stop it with Ctrl-C):

```sh
docker run --rm -it --device /dev/bus/usb --group-add 46 --entrypoint sh ghcr.io/wa0rc/rfwatch:main \
  -c 'rfwatch-soapy-rx --args driver=hackrf --rate 2016000 --freq 433550000 >/dev/null'
```

The `rfwatch-soapy-rx: streaming ...` log line shows what the device actually runs. So does `/api/v1/status` →
`sdr` (`tuner` = hardware, `driver`, `antenna`, `iq_format`, `gain_db`).

Settings:

- `sdr.sample_rate` must be a rate the device accepts exactly. If the driver rounds it, RFWatch stays down with
  "runs N S/s, sdr.sample_rate is M". Any rate works for the DSP: a multiple of 48 kHz (2 016 000, 2 304 000,
  2 400 000, 8 064 000) keeps the decimators integer; any other rate adds a fractional resampler that costs about
  3 % more per channel (decision 29). HackRF: 2-20 MS/s (e.g. 2 016 000 or 8 000 000). Airspy has fixed rates only:
  2.5/10 MS/s on the R2, 3/6 MS/s on the Mini; use 2.5 or 3 MS/s. RTL dongles through Soapy: 2.048 or 2.4 MS/s.
  Higher rates cost CPU (NFR-3): stay near 2-3 MS/s on the Wyse and Pis (10 MS/s is about 4× the cost of 2.5).
- Gain: `sdr.gain_db` sets the overall gain, which the driver spreads over its stages. `sdr.gains` sets elements
  directly (HackRF: `{ AMP = 0, LNA = 16, VGA = 20 }`) and replaces `gain_db`. Near transmitters, start low and
  watch `rfwatch_adc_clip_ratio`. Leave HackRF's `AMP` at 0 next to a repeater.
- Antenna power: `sdr.bias_tee` is for `rtl_tcp` only. Use the driver's setting instead, e.g.
  `settings = { bias_tx = "true" }` (HackRF) or `{ biastee = "true" }` (rtlsdr), and only with an LNA or active
  antenna that wants it.
- HackRF, PlutoSDR, LimeSDR and bladeRF can transmit. RFWatch's helper never opens a TX stream. Don't run other
  SoapySDR tools against the same device while RFWatch has it open.

### SDRplay (RSPdx and family, #22)

The SDRplay API 3.x is closed source, and whether its licence allows shipping it in this GPL image is open (#22).
Until that's settled, neither the API nor the SoapySDRPlay3 module is bundled. #22 also has to decide where the
service runs (in the container, or on the host with its IPC shared). Meanwhile, a user who wants to try it provides
both:

1. On the host, install the SDRplay API (it installs `sdrplay_apiService` and starts it as a systemd service) and
   build [SoapySDRPlay3](https://github.com/pothosware/SoapySDRPlay3) against SoapySDR 0.8 for the same Debian
   release and architecture as the image (trixie, amd64 or arm64).
2. Mount the library and the module read-only, and point SoapySDR at them:

   ```yaml
   volumes:
     - /usr/local/lib/libsdrplay_api.so.3.15:/opt/sdrplay/lib/libsdrplay_api.so.3:ro
     - /usr/local/lib/SoapySDR/modules0.8/libsdrPlaySupport.so:/opt/sdrplay/modules/libsdrPlaySupport.so:ro
   environment:
     LD_LIBRARY_PATH: /opt/sdrplay/lib
     SOAPY_SDR_PLUGIN_PATH: /opt/sdrplay/modules
   ```

3. The module talks to `sdrplay_apiService`. Whether it reaches the host's service from inside the container (it
   may need `ipc: host`) is the open question in #22. That needs checking on the RSPdx before this path counts as
   supported.

[`examples/soapy-rspdx.toml`](../examples/soapy-rspdx.toml) is an untested starting point. It sets
`args = "driver=sdrplay"`, `antenna = "Antenna A"`, the `IFGR`/`RFGR` gain-reduction elements, and 2.016 MS/s with
the 1.536 MHz IF filter.

## 9. Calibrate `sdr.ppm` against a known carrier

RFWatch's CFO readings are the transmitter's error plus the dongle's own. A 0.5 ppm TCXO alone can put ±220 Hz on
every reading at 438 MHz (the home test bed reads -95 to -240 Hz on 438.6-438.75 MHz, mostly dongle). `rfwatch
calibrate` tunes the configured source to a reference whose frequency you trust, measures its carrier for
`--seconds`, and prints the `sdr.ppm` and `sdr.ppm_fine` to set (decisions 32 and 33).

**References.** Anything steady whose frequency is known better than the error you want to remove:

- NOAA Weather Radio (US; Canada's Weatheradio uses the same channels): 162.400, 162.425, 162.450, 162.475,
  162.500, 162.525 and 162.550 MHz. FM voice around the clock; the carrier line is what gets measured, and the voice
  sidebands sit hundreds of hertz away. The NWS doesn't publish these transmitters as frequency standards, so
  measure two stations: they should agree within the reported spread, and if they don't, one of them is off.
- A GPSDO-locked signal generator or beacon (best: an unmodulated carrier, known to millihertz). Keep it weak
  (a dummy load or a short wire), receive only on RFWatch's side.
- A transmitter you trust, e.g. a repeater whose frequency was set against a GPSDO.

**Procedure.** The dongle opens once, so stop the instance that uses it (a remote `rtl_tcp` also serves one client
at a time). `calibrate` reads the same config as `run` (source, device, gain, ppm), tunes 100 kHz below the
reference (`--tune-offset-hz`) to keep the DC spike away, and runs the local `rtl_tcp` itself when
`sdr.run_rtl_tcp` is on:

```sh
docker compose stop rfwatch-a
docker compose run --rm rfwatch-a calibrate --freq 162550000 --seconds 30 --gain-db 30
#   offset       -103.610 Hz (-0.6374 ppm)   measured - reference, same sign as CFO
#   dongle       +0.6374 ppm with no correction (crystal fast, hears signals low; ...)
#   suggested    sdr.ppm = 1, sdr.ppm_fine = -0.3626   (total +0.6374 ppm)
#                without ppm_fine the residual is +0.3626 ppm: +58.9 Hz here
#                residual at a (438600000 Hz): +159.0 Hz, which ppm_fine removes
#   config       paste into [sdr]:
#                  ppm = 1
#                  ppm_fine = -0.3626
# Paste both lines into [sdr] in config/a.toml, then check: the offset should now be about 0.
docker compose run --rm rfwatch-a calibrate --freq 162550000 --seconds 30 --gain-db 30
docker compose start rfwatch-a
```

`--ppm N` and `--ppm-fine X` measure with another correction without editing the file (`--ppm 0 --ppm-fine 0`
measures the dongle uncorrected). `--json` prints the result for scripts
([data-format.md](data-format.md#rfwatch-calibrate---json)). The exit status is 1 when the measurement is rejected:
no carrier above `--min-snr-db` (15 dB over the noise in 11.7 Hz bins), the carrier in fewer than half of the
one-second segments, a second line within 6 dB (a strongly modulated reference, or another signal; narrow
`--search-hz`, default ±10 kHz), or segments spreading more than `--max-spread-hz` (3 Hz). A clean carrier reads to
millihertz; NOAA voice to a few tenths of a hertz.

**Signs.** `offset_hz = measured - reference`, the same sign as CFO. A crystal running fast tunes high and hears
everything low: negative offset, positive ppm (librtlsdr models the crystal as `nominal × (1 + ppm/10⁶)`). The
total correction in force is `sdr.ppm + sdr.ppm_fine`; the suggestion is that total minus the measured offset in
ppm, split into the rounded whole part (`sdr.ppm`) and the remainder (`sdr.ppm_fine`, the same sign convention).

**Whole ppm in the tuner, the rest in software.** `rtl_tcp` takes an integer, so one step is 438 Hz at 438 MHz; a
TCXO dongle usually needs 0 or ±1 and would keep a residual of up to ±0.5 ppm (±219 Hz at 438 MHz). `sdr.ppm_fine`
(-1..1, default 0, decision 33) removes it: RFWatch moves each channel's mixer by `-ppm_fine × freq_hz / 10⁶` Hz
(+162.3 Hz at 438.65 MHz for `ppm_fine = -0.37`), so CFO, the channel filter and the decoder audio are all in the
corrected frame. It works the same for `rtl_tcp`, `soapy` and `file` (only `sdr.ppm` goes to the hardware, also for
Soapy drivers that would take a fractional ppm, so one convention covers every source). `calibrate` still prints
the whole-ppm residual per channel: it is what CFO keeps if you leave `ppm_fine` at 0. `/api/v1/status` (`sdr.ppm`,
`sdr.ppm_fine`, `fine_correction_hz`), `/api/v1/rf` and `rfwatch_sdr_ppm_correction` show the correction in force.
Record both values with the dongle.

**Temperature.** Calibrate at the dongle's working temperature: let it stream 15-20 minutes first, in its
enclosure. A TCXO stays within its 0.5-1 ppm over its range, but a plain crystal moves several ppm while it warms
up and with the seasons; re-check it after moving the dongle or when CFO readings of every station shift together.

**Files and other sources.** With `sdr.source = "file"`, `calibrate` measures the recording as it is
(`sdr.center_hz` must be the recording's centre, `sdr.ppm` the correction that was in force when it was recorded;
`sdr.ppm_fine` is applied in software on replay, like live);
CI tests it this way on synthetic recordings. For `soapy`, `sdr.ppm` only takes effect when the driver supports
frequency correction; re-run with `--ppm` to check that it moves the offset.
