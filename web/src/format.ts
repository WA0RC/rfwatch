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
  if (e.cw_text) return e.cw_text;
  if (e.text) return e.text;
  return "—"; // an undecoded carrier or beacon: the Kind column says what it was
}

/** An ID period, exact to the second: 600 -> "10 min", 597 -> "9 min 57 s", 45 -> "45 s". */
export function fmtPeriod(s: number | null | undefined): string {
  if (s === null || s === undefined) return "–";
  const r = Math.round(s);
  if (r < 90) return `${r} s`;
  const m = Math.floor(r / 60);
  const sec = r % 60;
  return sec === 0 ? `${m} min` : `${m} min ${sec} s`;
}

/** Destination: talkgroup / UR call / YSF destination ("**********" is YSF's all-call). */
export function target(e: RfEvent): string {
  const t = e.ur ?? e.dst;
  if (t) return /^\*+$/.test(t.trim()) ? "ALL" : t.trim();
  if (e.dst_id) return `TG ${e.dst_id}`;
  return "";
}

/** DMR air details: "TS2 · CC1", plus "CRC error" when the decoder flagged one. */
export function airDetail(e: RfEvent): string {
  const parts: string[] = [];
  if (e.mode === "dmr" && e.slot !== undefined && (e.src_id !== undefined || e.dst_id !== undefined)) {
    parts.push(`TS${e.slot + 1}`);
  }
  if (e.cc !== undefined) parts.push(`CC${e.cc}`);
  // D-Star: the repeater the header names (RPT1, module included; decision 40).
  if (e.mode === "dstar" && e.rpt1?.trim()) parts.push(`via ${e.rpt1.trim().replace(/\s+/g, " ")}`);
  if (e.crc_err) parts.push("CRC error");
  return parts.join(" · ");
}

/** Row kind: `kind` of an rf_end, else the event name (`call`, `cw_id`). */
export function kindOf(e: RfEvent): string {
  return e.kind ?? e.event;
}

/** Signed with a real minus: -164.7 -> "−165 Hz", 131.6 -> "+132 Hz". */
export function fmtCfo(hz: number | null | undefined): string {
  if (hz === null || hz === undefined || Number.isNaN(hz)) return "–";
  const r = Math.round(hz);
  if (r === 0) return "0 Hz";
  return `${r > 0 ? "+" : "−"}${Math.abs(r)} Hz`;
}

/** -29.46 -> "−29.5 dBFS" (one decimal, real minus). */
export function fmtDbfs(v: number | null | undefined): string {
  if (v === null || v === undefined || Number.isNaN(v)) return "–";
  const s = Math.abs(v).toFixed(1);
  return `${v < 0 && s !== "0.0" ? "−" : ""}${s} dBFS`;
}

/** "29.7 dB" (one decimal, trailing .0 dropped). */
export function fmtDb(v: number): string {
  const s = (Math.round(v * 10) / 10).toFixed(1).replace(/\.0$/, "");
  return `${s.startsWith("-") ? `−${s.slice(1)}` : s} dB`;
}

/** Effective vs requested tuner gain. */
export function fmtGain(requested: number | null | undefined, effective: number | null | undefined): string {
  if (requested === null || requested === undefined) return "AGC";
  if (effective === null || effective === undefined) return `${fmtDb(requested)} set, not applied yet`;
  if (Math.abs(effective - requested) < 0.05) return fmtDb(effective);
  return `${fmtDb(effective)} (set ${fmtDb(requested)})`;
}

/** `sdr.ppm` (whole, in the tuner) plus `sdr.ppm_fine` (software, decision 33). */
export function fmtPpm(ppm: number, fine: number | null | undefined): string {
  if (!fine) return String(ppm);
  const signed = (x: number) => `${x < 0 ? "−" : "+"}${Math.abs(x).toFixed(4)}`;
  return `${signed(ppm + fine)} ppm (tuner ${ppm}, software ${signed(fine)})`;
}

export const KIND_LABEL: Record<string, string> = {
  call: "call",
  carrier: "carrier",
  cw_id: "CW ID",
  beacon: "beacon",
};

/** The learned ID pattern in words (decision 38). */
export function idPatternText(pattern: string | null | undefined, afterTraffic: number | null | undefined): string | null {
  const after = afterTraffic === null || afterTraffic === undefined ? null : fmtPeriod(afterTraffic);
  switch (pattern) {
    case "periodic":
      return "periodic";
    case "activity":
      return after ? `after traffic only (${after} after it ends)` : "after traffic only";
    case "deferred":
      return `periodic when idle, deferred while busy${after ? `, ${after} after traffic` : ""}`;
    case "per_transmission":
      return "in every transmission's header";
    default:
      return null;
  }
}

export const ID_MODE_LABEL: Record<string, string> = {
  learning: "learning",
  periodic: "periodic",
  activity_triggered: "after traffic",
  configured: "configured",
};
