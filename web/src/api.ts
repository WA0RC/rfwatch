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
}

export interface IdEstimate {
  mode: "learning" | "periodic" | "activity_triggered" | "configured";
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

export interface Status {
  station: string;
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
  cw_text?: string;
  text?: string;
  [key: string]: unknown;
}

export interface HeardPage {
  total: number;
  offset: number;
  limit: number;
  rows: RfEvent[];
}

export async function fetchJson<T>(url: string): Promise<T> {
  const r = await fetch(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return (await r.json()) as T;
}
