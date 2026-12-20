// API responses recorded from the home test bed (DMR hotspot on 438.650 MHz, YSF on 438.750 MHz), trimmed and
// re-timed to one fixed instant. Used by the tests and by scripts/fixture-server.ts for the screenshots.
// Event rows keep the real field set of each kind (DMR call, YSF call, DMR beacon, CW ID, carrier).
import type { HeardPage, IdsResponse, RfEvent, RfSummary, Status } from "../api";

export const NOW = "2026-12-19T21:30:00.000Z";

const at = (secondsBefore: number) => new Date(Date.parse(NOW) - secondsBefore * 1000).toISOString();

const common = { app: "rfwatch", site: "home", source: "rf-monitor" };

function dmrCall(endAgo: number, dur: number, srcId: number, rssi: number, cfo: number): RfEvent {
  return {
    ...common,
    ts: at(endAgo),
    start: at(endAgo + dur),
    event: "rf_end",
    station: "ferro-pi5",
    mode: "dmr",
    kind: "call",
    freq_hz: 438_650_000,
    cc: 1,
    slot: 1,
    src_id: srcId,
    dst_id: 313136,
    protocol: "DMR_CC_1",
    crc_err: false,
    cfo_hz: cfo,
    rssi_dbfs: rssi,
    peak_dbfs: rssi + 0.2,
    floor_dbfs: -67.1,
    snr_db: Math.round((rssi + 0.2 + 67.1) * 10) / 10,
    dur,
  };
}

function plain(kind: "beacon" | "cw_id" | "carrier", endAgo: number, dur: number, cfo: number, extra: Partial<RfEvent> = {}): RfEvent {
  return {
    ...common,
    ts: at(endAgo),
    start: at(endAgo + dur),
    event: "rf_end",
    station: "ferro-pi5",
    mode: "dmr",
    kind,
    freq_hz: 438_650_000,
    cfo_hz: cfo,
    rssi_dbfs: -29.5,
    peak_dbfs: -29.3,
    floor_dbfs: -66.5,
    snr_db: 37.2,
    dur,
    ...extra,
  };
}

export const dmrHeard: RfEvent[] = [
  dmrCall(4, 7.3, 3131177, -29.5, -164.7),
  plain("beacon", 46, 3.1, -227.9),
  plain("cw_id", 205, 3.6, 131.6, { cw_text: "NZ0P", cw_match: true, snr_db: 38.7 }),
  dmrCall(259, 8.7, 3192577, -29.6, -188.2),
  dmrCall(305, 4.4, 3131177, -29.6, -144.1),
  { ...dmrCall(371, 1.2, 3131177, -52.8, -151.0), crc_err: true },
  plain("carrier", 498, 0.6, 12.4, { rssi_dbfs: -58.2, peak_dbfs: -57.9, snr_db: 9.2 }),
  plain("beacon", 646, 3.1, -219.5),
  plain("cw_id", 805, 3.6, 140.2, { cw_text: "NZ0P", cw_match: true, snr_db: 38.5 }),
  dmrCall(861, 5.1, 3192577, -29.4, -170.3),
];

export const ysfHeard: RfEvent[] = [
  {
    ...common,
    ts: at(7),
    start: at(10.9),
    event: "rf_end",
    station: "ferro-2w",
    mode: "ysf",
    kind: "call",
    freq_hz: 438_750_000,
    src: "W0CES",
    dst: "**********",
    protocol: "YSF",
    crc_err: false,
    slot: 0,
    cfo_hz: -75.0,
    rssi_dbfs: -28.8,
    peak_dbfs: -28.3,
    floor_dbfs: -66.4,
    snr_db: 38.1,
    dur: 3.9,
  },
  {
    ...common,
    ts: at(206),
    start: at(209.6),
    event: "rf_end",
    station: "ferro-2w",
    mode: "ysf",
    kind: "cw_id",
    freq_hz: 438_750_000,
    cw_text: "NZ0P",
    cw_match: true,
    cfo_hz: 297.5,
    rssi_dbfs: -28.6,
    peak_dbfs: -28.0,
    floor_dbfs: -66.3,
    snr_db: 38.4,
    dur: 3.6,
  },
  {
    ...common,
    ts: at(262),
    start: at(267.3),
    event: "rf_end",
    station: "ferro-2w",
    mode: "ysf",
    kind: "call",
    freq_hz: 438_750_000,
    src: "NZ0P",
    dst: "**********",
    protocol: "YSF",
    crc_err: false,
    slot: 0,
    cfo_hz: -81.0,
    rssi_dbfs: -28.5,
    peak_dbfs: -28.2,
    floor_dbfs: -66.4,
    snr_db: 38.2,
    dur: 5.3,
  },
];

export const dmrStatus: Status = {
  station: "ferro-pi5",
  site: "home",
  mode: "dmr",
  freq_hz: 438_650_000,
  callsign: "NZ0P",
  now: NOW,
  uptime_s: 1260,
  sdr: {
    up: true,
    since: Date.parse(NOW) / 1000 - 1260,
    last_data: Date.parse(NOW) / 1000,
    samples: 1_208_647_680,
    clipped: 0,
    floor_dbfs: -67.09,
    power_dbfs: -66.39,
    carrier: false,
    cfo_hz: null,
    stream_lag_s: 0,
    message: null,
    tuner: "R828D",
    gain_requested_db: 30,
    gain_db: 29.7,
    bias_tee: false,
  },
  decoder: { enabled: true, up: true, message: null },
  on_air: null,
  last_heard: at(4),
  last_heard_ago_s: 4,
  ids: {
    beacon: {
      mode: "configured",
      period_s: 600,
      learned_period_s: 600.2,
      tolerance_s: 60,
      confidence: 1,
      samples: 2,
      last: at(49.1),
      expected_next: at(49.1 - 600),
      expected_in_s: 550.9,
      overdue: false,
      late_s: 0,
      count: 3,
    },
    cw: {
      mode: "configured",
      period_s: 600,
      learned_period_s: 599.8,
      tolerance_s: 60,
      confidence: 1,
      samples: 1,
      last: at(208.6),
      expected_next: at(208.6 - 600),
      expected_in_s: 391.4,
      overdue: false,
      late_s: 0,
      count: 2,
    },
  },
  transmissions: { beacon: 3, call: 11, cw_id: 2, carrier: 1 },
  airtime_s: 100.1,
  cw_unmatched: 0,
};

export const dmrIds: IdsResponse = {
  station: "ferro-pi5",
  callsign: "NZ0P",
  now: NOW,
  ids: {
    beacon: {
      enabled: true,
      count: 3,
      last: at(49.1),
      last_ago_s: 49.1,
      period_s: 600,
      learned_period_s: 600.2,
      configured_period_s: 600,
      id_mode: "configured",
      confidence: 1,
      expected_next: at(49.1 - 600),
      expected_in_s: 550.9,
      tolerance_s: 60,
      overdue: false,
      late_s: 0,
    },
    cw: {
      enabled: true,
      count: 2,
      last: at(208.6),
      last_ago_s: 208.6,
      period_s: 600,
      learned_period_s: 599.8,
      configured_period_s: 600,
      id_mode: "configured",
      confidence: 1,
      expected_next: at(208.6 - 600),
      expected_in_s: 391.4,
      tolerance_s: 60,
      overdue: false,
      late_s: 0,
      last_decode: { ts: at(206), text: "NZ0P", wpm: 24, pitch_hz: 800, match: true },
    },
  },
};

export const dmrRf: RfSummary = {
  freq_hz: 438_650_000,
  ppm: 0,
  n: 20,
  count: 10,
  first: at(861),
  last: at(4),
  cfo_hz: { count: 10, last: -164.7, median: -157.9, p95: 140.2 },
  rssi_dbfs: { count: 10, last: -29.5, median: -29.5, p95: -29.4 },
  snr_db: { count: 10, last: 37.9, median: 37.6, p95: 38.7 },
  now: NOW,
};

export const dmrHeardPage: HeardPage = { total: dmrHeard.length, offset: 0, limit: 200, rows: dmrHeard };

/** Five minutes of 1 s [t, power, floor] samples, with the last call and the beacon visible. */
export const signal: [number, number, number][] = Array.from({ length: 300 }, (_, i) => {
  const t = Date.parse(NOW) / 1000 - 299 + i;
  const ago = 299 - i;
  const floor = -67.1 + 0.4 * Math.sin(i / 7);
  const on = (ago >= 4 && ago < 11.3) || (ago >= 46 && ago < 49.1) || (ago >= 205 && ago < 208.6) || (ago >= 259 && ago < 267.7);
  return [t, on ? -29.5 : floor + 0.7 + 0.3 * Math.cos(i / 3), floor];
});

/** The YSF instance: same shapes, no beacon. */
export const ysfStatus: Status = {
  ...dmrStatus,
  station: "ferro-2w",
  mode: "ysf",
  freq_hz: 438_750_000,
  sdr: { ...dmrStatus.sdr, tuner: "R820T", gain_requested_db: 25, gain_db: 25.4, bias_tee: true },
  last_heard: at(7),
  last_heard_ago_s: 7,
  ids: { cw: dmrStatus.ids.cw },
  transmissions: { call: 15, cw_id: 2 },
  airtime_s: 51.4,
};

export const ysfIds: IdsResponse = {
  ...dmrIds,
  station: "ferro-2w",
  ids: { cw: dmrIds.ids.cw, beacon: { ...dmrIds.ids.beacon, enabled: false, count: 0, last: null, last_ago_s: null } },
};

export const ysfRf: RfSummary = {
  ...dmrRf,
  freq_hz: 438_750_000,
  count: 3,
  cfo_hz: { count: 3, last: -75, median: -75, p95: 297.5 },
  rssi_dbfs: { count: 3, last: -28.8, median: -28.6, p95: -28.5 },
  snr_db: { count: 3, last: 38.1, median: 38.2, p95: 38.4 },
};

export const ysfHeardPage: HeardPage = { total: ysfHeard.length, offset: 0, limit: 200, rows: ysfHeard };

/** URL path (without query) -> body, per instance. */
export const instances = {
  dmr: {
    "/api/v1/status": dmrStatus,
    "/api/v1/heard": dmrHeardPage,
    "/api/v1/ids": dmrIds,
    "/api/v1/rf": dmrRf,
    "/api/v1/signal": signal,
  },
  ysf: {
    "/api/v1/status": ysfStatus,
    "/api/v1/heard": ysfHeardPage,
    "/api/v1/ids": ysfIds,
    "/api/v1/rf": ysfRf,
    "/api/v1/signal": signal,
  },
} as const;
