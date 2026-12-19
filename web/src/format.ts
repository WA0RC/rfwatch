import type { RfEvent } from "./api";

/** 433650000 -> "433.6500 MHz" */
export function fmtFreq(hz: number): string {
  return `${(hz / 1e6).toFixed(4)} MHz`;
}

/** Seconds -> "45 s", "12 min", "3.2 h", "4 d". */
export function fmtDuration(s: number): string {
  const a = Math.abs(s);
  if (a < 90) return `${Math.round(a)} s`;
  if (a < 90 * 60) return `${Math.round(a / 60)} min`;
  if (a < 48 * 3600) return `${(a / 3600).toFixed(1)} h`;
  return `${Math.round(a / 86400)} d`;
}

export function fmtAgo(s: number | null | undefined): string {
  if (s === null || s === undefined) return "never";
  return s < 2 ? "just now" : `${fmtDuration(s)} ago`;
}

/** Countdown to the next ID: "in 4:32", "due now", or "1:10 late". */
export function fmtCountdown(inS: number | null): string {
  if (inS === null) return "not expected";
  const a = Math.abs(Math.round(inS));
  const mmss = `${Math.floor(a / 60)}:${String(a % 60).padStart(2, "0")}`;
  if (a < 2) return "due now";
  return inS > 0 ? `in ${mmss}` : `${mmss} late`;
}

/** "14:03:22" in the browser's time zone. */
export function fmtClock(iso: string | null | undefined): string {
  if (!iso) return "–";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "–" : d.toLocaleTimeString([], { hour12: false });
}

/** Who transmitted: callsign or radio ID, else the CW text, else the kind. */
export function who(e: RfEvent): string {
  const call = e.my ?? e.src;
  if (call) return call;
  if (e.src_id) return String(e.src_id);
  if (e.cw_text) return `CW ${e.cw_text}`;
  if (e.text) return `CW ${e.text}`;
  return "—"; // an undecoded carrier or beacon: the Kind column says what it was
}

/** Destination: talkgroup / UR call / YSF destination. */
export function target(e: RfEvent): string {
  const t = e.ur ?? e.dst;
  if (t) return t;
  if (e.dst_id) return `TG ${e.dst_id}${e.slot ? ` · TS${e.slot + 1}` : ""}`;
  return "";
}

export const KIND_LABEL: Record<string, string> = {
  call: "call",
  carrier: "carrier",
  cw_id: "CW ID",
  beacon: "beacon",
};

export const ID_MODE_LABEL: Record<string, string> = {
  learning: "learning",
  periodic: "periodic",
  activity_triggered: "after traffic",
  configured: "configured",
};
