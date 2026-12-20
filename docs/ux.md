# Web UI

One page per monitor; the several-monitors view is the Grafana board. Operate only, nothing to configure in the UI
(the TOML is the configuration).

- **Status bar** (sticky): station, frequency, mode, callsign; pills for SDR, decoder, overload, live connection.
- **Cards:**
  - On air (live highlight while a carrier is up).
  - Station ID per kind (CW ID, DMR beacon): countdown to the next expected ID or "overdue", a state line in words
    (on time / late within tolerance / overdue / learning), last ID with its age, next expected, the configured and
    the learned period side by side (FR-9), the period in force with its mode, confidence and tolerance, IDs heard.
    The CW card adds the last plausible decode: text, wpm, pitch and whether it matches the station callsign.
  - Last heard (15 rows per page, newest first): time; decoded identity (DMR: source ID → TG, with slot and colour
    code under it; YSF/M17: source callsign → destination, the `**********` all-call shown as `ALL`; D-Star: MY →
    UR); kind as icon plus text (call, beacon, CW ID, carrier); duration; SNR and level; frequency offset. A CRC error
    or a CW ID that doesn't match the callsign is said in words under the identity.
  - Signal (5-minute sparkline of channel power against the noise floor, current offset, stream lag).
  - Receiver: tuner, effective gain against the requested one (or AGC), bias tee, ppm correction, and median and p95
    of offset, level and SNR over the last 20 transmissions (`/api/v1/rf`).
  - Totals since start.
- **Layouts:** wide desktop (≥ 1200 px) = 4 columns: overview | Last heard (two) | Signal, Receiver, Totals, so
  everything is above the fold at 1280×800; desktop = 3-column grid with Last heard spanning two; tablet = 2 columns;
  phone = three horizontally swipeable pages (scroll-snap): 1 On air + ID, 2 Last heard, 3 Signal, Receiver,
  totals, with a tab row (Overview / Last heard / Receiver) above them so the pages work by keyboard and screen
  reader too. On the phone the offset moves under SNR and level. No page or card scrolls sideways.
- **Live data:** SSE `status` every second and `event` per event; no polling. `/api/v1/ids` and `/api/v1/rf` are
  fetched at load and again 0.5 s after an event that changes them (`rf_end`, `call`, `cw_id`, `id_overdue`,
  `id_ok`); an older server without them (404) leaves those fields as "–".
- **Accessibility:** every theme colour has ≥ 4.5:1 contrast on the card and page background in both themes (checked
  by `scripts/screenshots.cjs`); state is never colour alone (text and a glyph); icons are `aria-hidden` next to
  their text; no hover-only controls; smooth page scrolling only without `prefers-reduced-motion`.
- Later: drag-zoom charts, command palette and card arrangement are not needed for a single-channel status page.
