// Shapes of the RFWatch API (crates/rfwatch/src/monitor.rs `status`, event.rs).

export interface SdrStatus {
  up: boolean;
  since: number | null;
  last_data: number | null;
  samples: number;
  clipped: number;
  floor_dbfs: number | null;
  power_dbfs: number | null;
  carrier: boolean;
  cfo_hz: number | null;
  stream_lag_s: number;
  message: string | null;
  /** From the `rtl_tcp` greeting; null before the first connection and for file sources. */
  tuner?: string | null;
  /** `sdr.gain_db` as configured; null = AGC. */
  gain_requested_db?: number | null;
  /** Gain the tuner actually uses (nearest supported step); null = AGC or not connected. */
  gain_db?: number | null;
  bias_tee?: boolean;
}

/** `per_transmission`: the `inband` kind only (decision 40), an ID in every header. */
export type IdPattern = "periodic" | "activity" | "deferred" | "per_transmission";

export interface IdEstimate {
  mode: "learning" | "periodic" | "activity_triggered" | "configured";
  /** Learned ID pattern (decision 38); null while learning, absent on older servers. */
  pattern?: IdPattern | null;
  /** Learned delay from the end of traffic to the ID, when steady. */
  after_traffic_s?: number | null;
  period_s: number | null;
  learned_period_s: number | null;
  tolerance_s: number;
  confidence: number;
  samples: number;
  last: string | null;
  expected_next: string | null;
  expected_in_s: number | null;
  overdue: boolean;
  late_s: number;
  count: number;
}

export interface Decoded {
  src?: string;
  dst?: string;
  my?: string;
  ur?: string;
  src_id?: number;
  dst_id?: number;
  slot?: number;
  cc?: number;
}

/** One entry of `/api/v1/channels` and of `status.channels`. */
export interface ChannelSummary {
  name: string;
  freq_hz: number;
  offset_hz: number;
  mode: string;
  /** `on_air` during a carrier, `idle`, or `sdr_down` while the stream is down. */
  state?: "on_air" | "idle" | "sdr_down";
  carrier: boolean;
  decoder: { enabled: boolean; up: boolean };
  last_heard: string | null;
  last_heard_ago_s: number | null;
  groundtruth?: { up: boolean; matched: number; missing: number; unexpected: number } | null;
}

/** `/api/v1/channels`. */
export interface ChannelsResponse {
  station: string;
  default: string;
  channels: ChannelSummary[];
}

export interface Status {
  station: string;
  /** The channel this snapshot is about (servers from #48 on). */
  channel?: string;
  /** Every channel's summary (servers from #48 on). */
  channels?: ChannelSummary[];
  site: string;
  mode: string;
  freq_hz: number;
  callsign: string;
  now: string;
  uptime_s: number;
  sdr: SdrStatus;
  decoder: { enabled: boolean; up: boolean; message: string | null };
  on_air: null | { start: string; dur: number; rssi_dbfs: number; decoded: Decoded | null; cw: string | null };
  last_heard: string | null;
  last_heard_ago_s: number | null;
  ids: Record<string, IdEstimate>;
  transmissions: Record<string, number>;
  airtime_s: number;
  cw_unmatched: number;
}

/** One event row (rf_end, call, cw_id, ...). Extra fields depend on the event. */
export interface RfEvent {
  ts: string;
  event: string;
  station: string;
  mode: string;
  kind?: string;
  start?: string;
  dur?: number;
  rssi_dbfs?: number;
  snr_db?: number;
  cfo_hz?: number;
  src?: string;
  dst?: string;
  my?: string;
  ur?: string;
  src_id?: number;
  dst_id?: number;
  slot?: number;
  cc?: number;
  protocol?: string;
  crc_err?: boolean;
  /** D-Star RPT1/RPT2 (YSF uplink/downlink), from the patched DSD-neo (decision 40). */
  rpt1?: string;
  rpt2?: string;
  alias?: string;
  /** Set when this transmission's header named the station (`id.inband_id`). */
  inband_field?: string;
  cw_text?: string;
  cw_match?: boolean;
  text?: string;
  [key: string]: unknown;
}

/** `/api/v1/ids`, one per kind (docs/data-format.md). */
export interface IdSummary {
  enabled: boolean;
  count: number;
  last: string | null;
  last_ago_s: number | null;
  period_s: number | null;
  learned_period_s: number | null;
  configured_period_s: number | null;
  id_mode: IdEstimate["mode"];
  pattern?: IdPattern | null;
  after_traffic_s?: number | null;
  confidence: number;
  expected_next: string | null;
  expected_in_s: number | null;
  tolerance_s: number;
  overdue: boolean;
  late_s: number;
  /** `cw`: last plausible decode, matched or not; `inband`: last header that named the station. */
  last_decode?: CwDecode | InbandDecode | null;
  /** `inband` only: `id.inband_id` in force and the event fields it reads (decision 40). */
  inband_id?: "off" | "dstar_rpt" | "callsign";
  fields?: string[];
}

/** `/api/v1/ids` `ids.inband.last_decode`: the field that named the station, as decoded. */
export interface InbandDecode {
  ts: string;
  field: string;
  value: string;
}

export interface CwDecode {
  ts: string;
  text: string;
  wpm: number;
  pitch_hz: number;
  match: boolean;
}

export interface IdsResponse {
  station: string;
  channel?: string;
  callsign: string;
  now: string;
  ids: Record<string, IdSummary>;
  /** Transmitting-without-ID detector (decision 37); absent on older servers. */
  tx_since_id?: TxSinceId;
}

/** `/api/v1/ids` `tx_since_id`: time from the last ID to the end of the latest transmission. */
export interface TxSinceId {
  enabled: boolean;
  limit_s?: number;
  idle_s?: number;
  id_kinds?: string[];
  last_id?: string | null;
  last_id_kind?: string | null;
  /** 0 when no communication is open. */
  since_id_s?: number;
  over_limit?: boolean;
  /** A carrier on the air counts towards since_id_s (decision 45). */
  on_air?: boolean;
  /** `id_gap` events since start-up. */
  gaps?: number;
  run?: {
    start: string;
    clock_start: string;
    clock_from: "id" | "run_start";
    last_tx_end: string;
    transmissions: number;
    airtime_s: number;
    over_limit_transmissions: number;
    max_since_id_s: number;
    flagged: boolean;
    ends_in_s: number;
  } | null;
}

/** `{count, last, median, p95}` of one series. */
export interface Stat {
  count: number;
  last: number | null;
  median: number | null;
  p95: number | null;
}

/** `/api/v1/rf`: rolling summary of the last transmissions. */
export interface RfSummary {
  freq_hz: number;
  ppm: number;
  /** `sdr.ppm_fine`, applied in software; absent from servers before decision 33. */
  ppm_fine?: number;
  /** Mixer shift from `ppm_fine` at this channel, Hz. */
  fine_correction_hz?: number;
  n: number;
  count: number;
  first: string | null;
  last: string | null;
  cfo_hz: Stat;
  rssi_dbfs: Stat;
  snr_db: Stat;
  now?: string;
}

export interface HeardPage {
  total: number;
  offset: number;
  limit: number;
  rows: RfEvent[];
}

/** `path` with `?channel=` (or `&channel=`) appended; unchanged when `channel` is null. */
export function withChannel(path: string, channel: string | null): string {
  if (channel === null) return path;
  return `${path}${path.includes("?") ? "&" : "?"}channel=${encodeURIComponent(channel)}`;
}

export async function fetchJson<T>(url: string): Promise<T> {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return (await r.json()) as T;
}
