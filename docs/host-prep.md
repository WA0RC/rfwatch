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

- **Overload:** a dongle in the same room as a repeater sees a very strong signal. Start with `gain_db = 0`, watch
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
