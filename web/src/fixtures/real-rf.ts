// API responses recorded from the home test bed (DMR hotspot on 438.650 MHz, YSF on 438.750 MHz), trimmed and
// re-timed to one fixed instant. Used by the tests and by scripts/fixture-server.mts for the screenshots.
// Event rows keep the real field set of each kind (DMR call, YSF call, DMR beacon, CW ID, carrier).
// `bed` is the same two hotspots seen by one multi-channel monitor (one dongle, decision 28) plus an idle M17
// channel; its keys carry `?channel=` like the requests do.
import type { ChannelSummary, ChannelsResponse, HeardPage, IdsResponse, RfEvent, RfSummary, Status } from "../api";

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
  // Two calls since the CW ID, the latest ending 4 s ago: 3:25 into the 10 min limit (decision 37).
  tx_since_id: {
    enabled: true,
    limit_s: 600,
    idle_s: 600,
    id_kinds: ["cw"],
    last_id: at(208.6),
    last_id_kind: "cw",
    since_id_s: 204.6,
    over_limit: false,
    gaps: 0,
    run: {
      start: at(49.1),
      clock_start: at(208.6),
      clock_from: "id",
      last_tx_end: at(4),
      transmissions: 2,
      airtime_s: 10.4,
      over_limit_transmissions: 0,
      max_since_id_s: 204.6,
      flagged: false,
      ends_in_s: 596,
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

function summary(st: Status, name: string, offset: number, state: ChannelSummary["state"]): ChannelSummary {
  return {
    name,
    freq_hz: st.freq_hz,
    offset_hz: offset,
    mode: st.mode,
    state,
    carrier: state === "on_air",
    decoder: { enabled: st.decoder.enabled, up: st.decoder.up },
    last_heard: st.last_heard,
    last_heard_ago_s: st.last_heard_ago_s,
    groundtruth: null,
  };
}

const single = (st: Status): ChannelsResponse => ({
  station: st.station,
  default: st.station,
  channels: [summary(st, st.station, 100_000, "idle")],
});

/** The multi-channel monitor: ferro-pi5 and ferro-2w on one dongle (centre 438.550 MHz), plus an idle M17 channel. */
const BED = "ferro-bed";
const onBed = (rows: RfEvent[], channel: string): RfEvent[] => rows.map((r) => ({ ...r, station: BED, channel }));
const bedHeardPi5 = onBed(dmrHeard, "ferro-pi5");
const bedHeard2w = onBed(ysfHeard, "ferro-2w");
const bedPi5: Status = { ...dmrStatus, station: BED, channel: "ferro-pi5" };
const bed2w: Status = {
  ...ysfStatus,
  station: BED,
  channel: "ferro-2w",
  sdr: { ...dmrStatus.sdr, floor_dbfs: -66.4, power_dbfs: -28.9, carrier: true, cfo_hz: -78.5 },
  on_air: { start: at(3.2), dur: 3.2, rssi_dbfs: -28.9, decoded: { src: "W0CES", dst: "**********" }, cw: null },
  last_heard: NOW,
  last_heard_ago_s: 0,
};
const bedM17: Status = {
  ...dmrStatus,
  station: BED,
  channel: "m17-a",
  mode: "m17",
  freq_hz: 438_700_000,
  sdr: { ...dmrStatus.sdr, floor_dbfs: -67.4, power_dbfs: -66.8 },
  last_heard: null,
  last_heard_ago_s: null,
  ids: {
    cw: {
      mode: "learning",
      period_s: null,
      learned_period_s: null,
      tolerance_s: 60,
      confidence: 0,
      samples: 0,
      last: null,
      expected_next: null,
      expected_in_s: null,
      overdue: false,
      late_s: 0,
      count: 0,
    },
  },
  transmissions: {},
  airtime_s: 0,
};
export const bedChannels: ChannelsResponse = {
  station: BED,
  default: "ferro-pi5",
  channels: [
    summary(bedPi5, "ferro-pi5", 100_000, "idle"),
    summary(bed2w, "ferro-2w", 200_000, "on_air"),
    summary(bedM17, "m17-a", 150_000, "idle"),
  ],
};
for (const st of [bedPi5, bed2w, bedM17]) st.channels = bedChannels.channels;
const page = (rows: RfEvent[]): HeardPage => ({ total: rows.length, offset: 0, limit: 200, rows });
const quiet: RfSummary = { ...dmrRf, freq_hz: 438_700_000, count: 0, first: null, last: null, cfo_hz: { count: 0, last: null, median: null, p95: null }, rssi_dbfs: { count: 0, last: null, median: null, p95: null }, snr_db: { count: 0, last: null, median: null, p95: null } };
const m17Ids: IdsResponse = {
  station: BED,
  channel: "m17-a",
  callsign: "NZ0P",
  now: NOW,
  ids: {
    cw: { ...dmrIds.ids.cw, count: 0, last: null, last_ago_s: null, period_s: null, learned_period_s: null, configured_period_s: null, id_mode: "learning", confidence: 0, expected_next: null, expected_in_s: null, last_decode: null },
    beacon: { ...dmrIds.ids.beacon, enabled: false, count: 0, last: null, last_ago_s: null },
  },
};

/** URL path (with `?channel=` where the bed needs it) -> body, per instance. */
export const instances = {
  dmr: {
    "/api/v1/channels": single(dmrStatus),
    "/api/v1/status": dmrStatus,
    "/api/v1/heard": dmrHeardPage,
    "/api/v1/ids": dmrIds,
    "/api/v1/rf": dmrRf,
    "/api/v1/signal": signal,
  },
  ysf: {
    "/api/v1/channels": single(ysfStatus),
    "/api/v1/status": ysfStatus,
    "/api/v1/heard": ysfHeardPage,
    "/api/v1/ids": ysfIds,
    "/api/v1/rf": ysfRf,
    "/api/v1/signal": signal,
  },
  bed: {
    "/api/v1/channels": bedChannels,
    "/api/v1/status": bedPi5,
    "/api/v1/heard": page(bedHeardPi5),
    "/api/v1/ids": { ...dmrIds, station: BED, channel: "ferro-pi5" },
    "/api/v1/rf": dmrRf,
    "/api/v1/signal": signal,
    "/api/v1/status?channel=ferro-pi5": bedPi5,
    "/api/v1/heard?channel=ferro-pi5": page(bedHeardPi5),
    "/api/v1/ids?channel=ferro-pi5": { ...dmrIds, station: BED, channel: "ferro-pi5" },
    "/api/v1/rf?channel=ferro-pi5": dmrRf,
    "/api/v1/signal?channel=ferro-pi5": signal,
    "/api/v1/status?channel=ferro-2w": bed2w,
    "/api/v1/heard?channel=ferro-2w": page(bedHeard2w),
    "/api/v1/ids?channel=ferro-2w": { ...ysfIds, station: BED, channel: "ferro-2w" },
    "/api/v1/rf?channel=ferro-2w": ysfRf,
    "/api/v1/signal?channel=ferro-2w": signal,
    "/api/v1/status?channel=m17-a": bedM17,
    "/api/v1/heard?channel=m17-a": page([]),
    "/api/v1/ids?channel=m17-a": m17Ids,
    "/api/v1/rf?channel=m17-a": quiet,
    "/api/v1/signal?channel=m17-a": signal.map(([t, , f]): [number, number, number] => [t, f + 0.6, f]),
  },
} as const;

/** The fixture body for a request URL: the path plus `?channel=` if given; `undefined` = 404, `null` = 400. */
export function lookup(instance: Record<string, unknown>, url: string): unknown {
  const u = new URL(url, "http://x");
  const channel = u.searchParams.get("channel");
  if (channel === null || u.pathname === "/api/v1/channels") return instance[u.pathname];
  const key = `${u.pathname}?channel=${channel}`;
  if (key in instance) return instance[key];
  // A single-channel instance: its one channel by name, anything else is an unknown channel.
  const list = instance["/api/v1/channels"] as ChannelsResponse | undefined;
  if (list?.channels.length === 1 && list.channels[0].name === channel) return instance[u.pathname];
  return u.pathname in instance ? null : undefined;
}
