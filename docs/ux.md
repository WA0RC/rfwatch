# Web UI

One page per monitor; the several-monitors view is the Grafana board. Operate only, nothing to configure in the UI
(the TOML is the configuration).

- **Status bar** (sticky): station, frequency, mode, callsign; pills for SDR, decoder, overload, live connection.
- **Cards:** On air (live highlight while a carrier is up), Station ID per kind (countdown to the next expected ID or
  "overdue", last ID, period and mode, confidence), Last heard (10 rows per page, newest first), Signal (5-minute
  sparkline of channel power against the noise floor, CFO, stream lag), Totals since start.
- **Layouts:** desktop = 3-column grid with Last heard spanning two; tablet = 2 columns; phone = three horizontally
  swipeable pages (scroll-snap): 1 On air + ID, 2 Last heard, 3 Signal + totals. No page scrolls sideways inside.
- **Live data:** SSE `status` every second and `event` per event; no polling.
- Later: drag-zoom charts, command palette and card arrangement are not needed for a single-channel status page.
