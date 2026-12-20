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

Not bundled: SDRplay (closed API; the host provides it, see below), PlutoSDR (trixie has no SoapyPlutoSDR package), LimeSDR and bladeRF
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

An RSP is driven by SDRplay's closed API 3.x, which comes in two halves: `sdrplay_apiService`, a root daemon that
owns the USB device, and `libsdrplay_api.so.3`, which applications load and which talks to the daemon through
POSIX shared memory in `/dev/shm`. The SoapySDRPlay3 module (MIT) sits on top of the library. The API licence only
grants use; it has no right to redistribute, so **neither the API nor the module is in the image, and there is no
`-sdrplay` image tag** (decision 36). The service runs on the host, and the container gets three read-only pieces
from the host: the API library, a module built by `scripts/build-sdrplay-module.sh`, and `/dev/shm`. The container
needs no USB device for an RSP.

Status: the config checks, the gain model, the module build and the mounts are tested (the module loads in the
image as the non-root user with a read-only root filesystem and calls `shm_open` on `/dev/shm`). Streaming from an
RSPdx is not tested yet; the hardware checklist is on #22.

**1. Install the API (3.15) on the host.** Download "Hardware API Linux" from
<https://www.sdrplay.com/hardware-api/> (`SDRplay_RSP_API-Linux-3.15.2.run`, one installer for amd64, arm64 and
armhf). Reading and accepting its licence is part of the install. It puts the library in `/usr/local/lib`, the
headers in `/usr/local/include`, the daemon in `/opt/sdrplay_api/` with a `sdrplay` systemd unit, and a udev rule
(`66-sdrplay.rules`, mode 0666 for vendor `1df7`).

- **Debian 12/13, Raspberry Pi OS (64-bit, arm64), Ubuntu:**

  ```sh
  sudo apt install libusb-1.0-0
  chmod +x SDRplay_RSP_API-Linux-3.15.2.run
  ./SDRplay_RSP_API-Linux-3.15.2.run      # shows the licence, asks for sudo
  systemctl status sdrplay                # active (running)
  ```

  The installer picks the binaries with `dpkg --print-architecture`. On a Pi it must say `arm64`: the RFWatch
  image is arm64-only, so a 32-bit (`armhf`) Raspberry Pi OS can't run it.

- **Fedora** (no `dpkg`, so the installer stops with "does not support the architecture"): unpack it and install the
  same files by hand.

  ```sh
  sudo dnf install libusb1
  sh SDRplay_RSP_API-Linux-3.15.2.run --noexec --target sdrplay-api
  cd sdrplay-api && less sdrplay_license.txt          # the licence you accept by installing
  arch=amd64                                          # or arm64
  sudo install -m 0644 $arch/libsdrplay_api.so.3.15 /usr/local/lib/
  sudo ln -sf libsdrplay_api.so.3.15 /usr/local/lib/libsdrplay_api.so.3
  sudo install -m 0644 inc/sdrplay_api*.h /usr/local/include/
  sudo install -D -m 0755 $arch/sdrplay_apiService /opt/sdrplay_api/sdrplay_apiService
  sudo tee /etc/systemd/system/sdrplay.service >/dev/null <<'EOF'
  [Unit]
  Description=SDRplay API Service
  After=network.target
  [Service]
  ExecStart=/opt/sdrplay_api/sdrplay_apiService
  Restart=on-failure
  RestartSec=1
  [Install]
  WantedBy=multi-user.target
  EOF
  sudo ldconfig && sudo systemctl daemon-reload && sudo systemctl enable --now sdrplay
  ```

  Add the `1df7` udev rule from the rules above (or the installer's `66-sdrplay.rules`), then
  `sudo udevadm control --reload && sudo udevadm trigger`.

The library needs glibc 2.14 (amd64) or 2.17 (arm64) and libstdc++, all in the image. Upgrading the API on the host
later is fine: the library is mounted from the host, so it always matches the daemon (SDRplay: "If the dll half is a
different version from the service half, the API will not function correctly"). Restart the container after an
upgrade so it mounts the new file.

**2. Build the module** (once per host and after an API upgrade; needs podman or docker and network access):

```sh
scripts/build-sdrplay-module.sh            # → /opt/rfwatch-sdrplay/modules/libsdrPlaySupport.so
```

It compiles SoapySDRPlay3 0.5.3 (pinned by commit) in the image's Debian trixie base against trixie's SoapySDR 0.8
and the host's API headers and library, and refuses to run if the API isn't installed. `SDRPLAY_INCLUDE`,
`SDRPLAY_LIB` and `ENGINE` override the defaults.

**3. Mount it.** Compose service (podman flags in the comments):

```yaml
  rfwatch-rsp:
    image: ghcr.io/wa0rc/rfwatch:main
    restart: unless-stopped
    environment:
      RFWATCH_CONFIG: /config/rfwatch.toml
      LD_LIBRARY_PATH: /opt/sdrplay/lib              # -e LD_LIBRARY_PATH=/opt/sdrplay/lib
      SOAPY_SDR_PLUGIN_PATH: /opt/sdrplay/modules    # -e SOAPY_SDR_PLUGIN_PATH=/opt/sdrplay/modules
    volumes:
      - ./config/rsp.toml:/config/rfwatch.toml:ro
      - /usr/local/lib/libsdrplay_api.so.3:/opt/sdrplay/lib/libsdrplay_api.so.3:ro
      - /opt/rfwatch-sdrplay/modules:/opt/sdrplay/modules:ro
      - /dev/shm:/dev/shm                            # -v /dev/shm:/dev/shm (the API's IPC)
    # no devices: and no group_add: the host's sdrplay_apiService owns the USB device
    ports: ["127.0.0.1:8092:8090"]
    read_only: true
    tmpfs: [/tmp]
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    # SELinux hosts (Fedora) only, if the helper logs "shm_open: Permission denied"
    # with an AVC denial: add "label=disable" here (podman: --security-opt label=disable).
    # Never put :z/:Z on /dev/shm, it would relabel the host's shared memory.
    mem_limit: 256m
```

- `/dev/shm`: the API's only IPC is POSIX shared memory (`shm_open`) between the library and the daemon, and the
  daemon creates the objects, so the container needs the host's `/dev/shm`. A bind mount is enough and works with
  `read_only: true` (it's a separate mount). `ipc: host` (podman `--ipc=host`) also works but shares System V IPC
  too, which isn't needed. Either way the container can read every process's shared memory on the host, so only
  run trusted images this way. The daemon (root) creates the objects and normal-user desktop apps open them, so
  the non-root container user (uid 1000) should get in as well; the first hardware run confirms it (#22).
- The library path on the left is the `.so.3` symlink: the bind mount follows it to the current
  `libsdrplay_api.so.3.15`.
- Check from the container (header on stderr, IQ to `/dev/null`; Ctrl-C stops it):

  ```sh
  docker compose run --rm --entrypoint sh rfwatch-rsp -c \
    'rfwatch-soapy-rx --args driver=sdrplay --rate 2016000 --freq 438550000 --gain-element IFGR=40 --gain-element RFGR=4 >/dev/null'
  ```

  Without the daemon, or without `/dev/shm`, it prints `shm_open: No such file or directory` and
  `sdrplay_api_Open() Error`; RFWatch then retries with backoff.

Rejected: the daemon inside the container as a third supervised child. It would put the closed binary in the image
(which the licence doesn't allow for a published image), run as root with the USB device, and break on the RSP's
USB re-enumeration after the daemon loads its firmware, which a container's `/dev/bus/usb` doesn't follow
(OpenWebRX and SoapySDRPlay3 maintainers' notes).

**4. Configure.** `args = "driver=sdrplay"` (add `serial=...` for one of several RSPs) turns on the SDRplay rules in
`check-config` (decision 36):

| Key | SDRplay meaning |
|---|---|
| `sdr.gains` | `{ IFGR = <20-59>, RFGR = <LNA state> }`, both or neither, whole numbers. Both are gain **reductions**: higher = less gain. Unset = `IFGR 40, RFGR 4`. Other element names are rejected. |
| `sdr.gain_db` | Ignored: there is no overall gain. RFWatch never sends `--gain`, and always sends both elements, so the AGC stays off (`calibrate --gain` is refused too). |
| `sdr.antenna` | `Antenna A` (default), `Antenna B`, `Antenna C` (RSPdx, below 200 MHz), `Hi-Z` (RSP2, below 60 MHz), `RX` (RSP1/1A/1B, which ignore the name), `Tuner 1 50 ohm`, `Tuner 2 50 ohm`, `Tuner 1 Hi-Z` (RSPduo, Hi-Z below 60 MHz). |
| `sdr.sample_rate` | 2 000 000-10 660 000 S/s, or exactly 62 500, 96 000, 125 000, 192 000, 250 000, 384 000, 500 000, 768 000 or 1 000 000. Use 2 016 000. |
| `sdr.bandwidth_hz` | 0 (picked from the rate: 1.536 MHz at 2.016 MS/s) or 200 000, 300 000, 600 000, 1 536 000, 5 000 000, 6 000 000, 7 000 000, 8 000 000, not wider than the rate. |
| `sdr.stream_format` | `cs16` (native, 14-bit ADC) or `cf32`. |
| `sdr.settings` | `"true"`/`"false"` for `rfnotch_ctrl` (FM broadcast notch; MW too on the RSPdx), `dabnotch_ctrl` (DAB, 174-240 MHz), `biasT_ctrl` (antenna power, only for an LNA), `iqcorr_ctrl`, `extref_ctrl` (RSP2, RSPduo), `hdr_ctrl` (RSPdx HDR mode, below 2 MHz only, so rejected at VHF/UHF). `agc_setpoint` is rejected: the AGC stays off. Leave the notches off unless a broadcaster is the problem. |

When the device opens, RFWatch also checks `RFGR` against the model and band the module reports (the module itself
accepts 0-27 on an RSPdx whatever the band) and stays down with, e.g., "RSPdx has LNA states 0..20 at 438.550 MHz";
an RSP found without `driver=sdrplay` in `sdr.args` is refused for the same reason (it would run on the AGC). The
"sdrplay gain reduction" log line gives the LNA reduction in dB for the RSPdx.

RSPdx / RSPdx-R2 LNA states at VHF/UHF (dB of LNA gain reduction, SDRplay API 3.15 §5):

| Band | States | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | ... | top |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 60-250 MHz (2 m: 145.230) | 0-26 | 0 | 3 | 6 | 9 | 12 | 15 | 24 | 27 | 30 | 33 | 36 | 3 dB/step | 84 |
| 250-420 MHz | 0-27 | 0 | 3 | 6 | 9 | 12 | 15 | 18 | 24 | 27 | 30 | 33 | 3 dB/step | 84 |
| 420-1000 MHz (70 cm: 438.650) | 0-20 | 0 | 7 | 10 | 13 | 16 | 19 | 22 | 25 | 31 | 34 | 37 | 3 dB/step | 67 |

Other models have fewer states at 70 cm and 2 m: RSP1A/1B and RSPduo 0-9, RSP2 0-8 (below 420 MHz) / 0-5 (above),
RSP1 0-3 (so the default `RFGR = 4` is refused on an RSP1).

Starting points near transmitters: `IFGR = 40` with `RFGR = 4` (UHF: 16 dB) for the 10 mW hotspot a few metres
away, `RFGR = 6` (VHF: 24 dB) at the repeater site. If `rfwatch_adc_clip_ratio` is above 0, raise `RFGR` first (the
LNA overloads before the ADC), then `IFGR`. If the floor (`floor_dbfs`) sits well below -60 dBFS with no clipping,
lower `IFGR` for more SNR. The status `gain_db` for an RSP is what SoapySDR reports, the sum of IFGR and RFGR,
which is not a gain; read `sdr.gains` instead. Leave `ppm`/`ppm_fine` at 0 until `rfwatch calibrate` has measured
the RSP.

[`examples/soapy-rspdx.toml`](../examples/soapy-rspdx.toml) (438.650, the home DMR hotspot) and
[`examples/soapy-rspdx-vhf.toml`](../examples/soapy-rspdx-vhf.toml) (145.230, KD0JWD) carry these settings with
comments. Both pass `check-config`; neither has run on an RSPdx yet.

RSPduo: single tuner only (`Tuner 1 50 ohm` or `Tuner 2 50 ohm`); dual-tuner mode feeding two channels is out of
scope (one SDR per instance, FR-1).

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

## 10. Event log volume (`[record]`, analyze mode)

`rfwatch analyze` needs days to weeks of events, and the in-memory history is lost on every restart (podman
auto-update restarts daily). With `record.enabled = true`, RFWatch appends them to `/data/events` (decision 39). The
image declares `/data` as a volume and runs as UID 1000. Give each instance its own host directory, owned by that
UID, so the log survives container re-creation:

```sh
sudo install -d -o 1000 -g 1000 /var/lib/rfwatch/dmr /var/lib/rfwatch/ysf
```

```ini
# Quadlet (.container), one per instance
Volume=/var/lib/rfwatch/dmr:/data:Z
Environment=RFWATCH_RECORD_ENABLED=true
```

or `volumes: ["/var/lib/rfwatch/dmr:/data"]` in compose. A read-only root filesystem is fine: only `/data` is
written.

**Size.** These are estimates from the telemetry-budget event sizes (about 400 B per `rf_end`, 470 B per record
snapshot, 288 snapshots a day):

| Monitor | Events/day | Log/day | Log/week |
|---|---:|---:|---:|
| Home hotspot (ferro-pi5: ~900 transmissions, CW + beacon every 10 min) | ~1 400 | ~0.55 MB | ~3.7 MB |
| WA0RC-B (D-Star, ~300 transmissions, no CW) | ~600 | ~0.26 MB | ~1.8 MB |
| KD0JWD (DMR, ~200 transmissions, worst case CW ID 4×/hour) | ~680 | ~0.27 MB | ~1.9 MB |

The defaults (`retention_days = 60`, `max_mb = 500`) keep two months of a busy hotspot in under 40 MB. Size isn't
the constraint, so the files aren't compressed.

**SD cards.** Lines are batched in memory and written every `record.flush_s` (default 300 s) with one `write` and
one `fdatasync`: 288 small writes a day per file. Counting a 4 KiB page plus the ext4 journal commit per sync, that
is roughly 4-5 MB/day of physical writes per instance, about the size of the data. A power cut loses at most the
last `flush_s` of events; a normal stop (SIGTERM) flushes first. Lower `flush_s` only on SSDs. A failing card or a
full volume makes RFWatch log one warning and carry on monitoring without the log.

**Metered links (WA0RC).** The log stays on the monitor's host. Nothing in it is shipped: the extra snapshot fields
exist only in the files, and stdout/OTLP `stats` are unchanged. Run `rfwatch analyze` on site, or from home over
Tailscale with `rfwatch analyze --url http://wa0rc5070:8090 --remote`. That fetches the instance's own report
(`/api/v1/analysis`, 10-40 kB per call), not its events. A weekly look costs well under 1 MB/month.

