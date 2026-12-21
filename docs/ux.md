# Web UI

One page per monitor; the several-monitors view is the Grafana board. Operate only, nothing to configure in the UI
(the TOML is the configuration).

- **Status bar** (sticky): station, frequency, mode, callsign; pills for SDR, decoder, overload, live connection.
  On a multi-channel monitor it also names the shown channel.
- **Channel switcher** (several channels per dongle, decision 30): a row of links under the status bar, one per
  channel, each with its name, frequency and mode and its state in words with a glyph (● On air, ○ Idle, ✕ SDR
  down; updated by every `status` message). The shown channel has a thicker accent border, bold text,
  `aria-current` and "(shown)" for screen readers, so selection never relies on colour. Every card (on air, IDs,
  last heard, signal, receiver, totals) follows the selected channel. The selection is the URL's `?channel=` (the
  first channel has none), so views can be bookmarked or opened in a new tab and back/forward switch channels; an
  unknown name falls back to the first channel. Plain links: Tab and Enter work, modified clicks are left to the
  browser. Hidden on single-channel monitors and on servers without `/api/v1/channels`. Phone: compact chips (name
  and state; the shown channel's frequency is in the status bar) above the page tabs, wrapping instead of scrolling.
- **Cards:**
  - On air (live highlight while a carrier is up).
  - Station ID per kind (CW ID, DMR beacon): countdown to the next expected ID or "overdue", a state line in words
    (on time / late within tolerance / overdue / learning), last ID with its age, next expected, the configured and
    the learned period side by side (FR-9), the period in force with its mode, confidence and tolerance, IDs heard.
    The CW card adds the last plausible decode: text, wpm, pitch and whether it matches the station callsign.
    The in-band card (`id.inband_id`, decision 40) has no countdown: it says whether headers name the station, the
    last one that did (value and field, e.g. `WA0RC B · RPT1`), the fields it reads and how many; it carries the
    TX-since-ID line when CW detection is off.
  - Last heard (15 rows per page, newest first): time; decoded identity (DMR: source ID → TG, with slot and colour
    code under it; YSF/M17: source callsign → destination, the `**********` all-call shown as `ALL`; D-Star: MY →
    UR, with `via` RPT1 under it); kind as icon plus text (call, beacon, CW ID, carrier); duration; SNR and level; frequency offset. A CRC error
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
- **Live data:** SSE `status` every second and `event` per event, both for the selected channel
  (`/api/v1/events?channel=`); no polling. Switching channel reopens the stream and refetches the cards. `/api/v1/ids` and `/api/v1/rf` are
  fetched at load and again 0.5 s after an event that changes them (`rf_end`, `call`, `cw_id`, `id_overdue`,
  `id_ok`); an older server without them (404) leaves those fields as "–".
- **Accessibility:** every theme colour has ≥ 4.5:1 contrast on the card and page background in both themes (checked
  by `scripts/screenshots.cjs`); state is never colour alone (text and a glyph); icons are `aria-hidden` next to
  their text; no hover-only controls; smooth page scrolling only without `prefers-reduced-motion`.
- Later: drag-zoom charts, command palette and card arrangement are not needed for a status page. An overview
  row of every channel's cards (multichannel.md section 6) waits until the bed runs more than two channels.
