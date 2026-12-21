import { Fragment } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import {
  fetchJson,
  withChannel,
  type ChannelSummary,
  type ChannelsResponse,
  type HeardPage,
  type IdEstimate,
  type IdSummary,
  type IdsResponse,
  type TxSinceId,
  type RfEvent,
  type RfSummary,
  type Status,
} from "./api";
import {
  ID_MODE_LABEL,
  idPatternText,
  KIND_LABEL,
  airDetail,
  fmtAgo,
  fmtCfo,
  fmtClock,
  fmtCountdown,
  fmtDb,
  fmtDbfs,
  fmtDuration,
  fmtFreq,
  fmtGain,
  fmtPeriod,
  fmtPpm,
  kindOf,
  target,
  who,
} from "./format";

const PAGE = 15;
const SPARK_POINTS = 300; // 5 min of 1 s status ticks
/** Events after which /ids and /rf have changed: refetched once per burst, not polled. */
const REFRESH_ON = new Set(["rf_end", "call", "cw_id", "id_overdue", "id_ok", "id_gap", "id_gap_end"]);

interface Sample {
  power: number | null;
  floor: number | null;
}

/** `?channel=` of the page URL, or null. */
export function urlChannel(): string | null {
  return new URLSearchParams(window.location.search).get("channel");
}

/**
 * The channel list (`/api/v1/channels`; `[]` from a server without it) and the selected channel, which lives in
 * the URL (`?channel=`) so a view can be bookmarked and back/forward switch channels.
 */
function useChannels() {
  const [list, setList] = useState<ChannelSummary[] | null>(null);
  const [wanted, setWanted] = useState<string | null>(urlChannel);
  useEffect(() => {
    let cancelled = false;
    fetchJson<ChannelsResponse>("/api/v1/channels")
      .then((r) => !cancelled && setList(Array.isArray(r.channels) ? r.channels : []))
      .catch(() => !cancelled && setList([]));
    const onPop = () => setWanted(urlChannel());
    window.addEventListener("popstate", onPop);
    return () => {
      cancelled = true;
      window.removeEventListener("popstate", onPop);
    };
  }, []);
  const select = (name: string) => {
    const shown = wanted !== null && list?.some((c) => c.name === wanted) ? wanted : list?.[0]?.name;
    if (name === shown) return;
    const url = new URL(window.location.href);
    if (list && list[0]?.name === name) url.searchParams.delete("channel");
    else url.searchParams.set("channel", name);
    window.history.pushState(null, "", url);
    setWanted(name);
  };
  // Without `?channel=` the server's default (the first channel) is shown and nothing waits for the list. With
  // one, the list must confirm the name first; an unknown name falls back to the default.
  const known = wanted !== null && list !== null && list.some((c) => c.name === wanted);
  const ready = wanted === null || list !== null;
  const channel = known ? wanted : null;
  return { list, channel, ready, select };
}

/** Status + last heard of one channel (null = the server's default), pushed over SSE (`/api/v1/events`), with an initial fetch. */
function useLive(channel: string | null, ready: boolean) {
  const [status, setStatus] = useState<Status | null>(null);
  const [heard, setHeard] = useState<RfEvent[]>([]);
  const [connected, setConnected] = useState(false);
  const [spark, setSpark] = useState<Sample[]>([]);
  const [ids, setIds] = useState<Record<string, IdSummary> | null>(null);
  const [txSinceId, setTxSinceId] = useState<TxSinceId | null>(null);
  const [rf, setRf] = useState<RfSummary | null>(null);

  useEffect(() => {
    if (!ready) return undefined;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const api = (path: string) => withChannel(path, channel);
    // Another channel's rows must not linger; the status stays until the new one arrives so the page (and the
    // keyboard focus on the switcher) doesn't flash back to "Connecting".
    setHeard([]);
    setSpark([]);
    setIds(null);
    setTxSinceId(null);
    setRf(null);
    // Servers without /ids and /rf answer 404: the cards then fall back to /status alone.
    const loadSummaries = () => {
      fetchJson<IdsResponse>(api("/api/v1/ids"))
        .then((r) => {
          if (cancelled) return;
          setIds(r.ids);
          setTxSinceId(r.tx_since_id ?? null);
        })
        .catch(() => {});
      fetchJson<RfSummary>(api("/api/v1/rf")).then((r) => !cancelled && setRf(r)).catch(() => {});
    };
    fetchJson<Status>(api("/api/v1/status")).then((s) => !cancelled && setStatus(s)).catch(() => {});
    fetchJson<HeardPage>(api("/api/v1/heard?limit=200")).then((h) => !cancelled && setHeard(h.rows)).catch(() => {});
    fetchJson<[number, number, number][]>(api("/api/v1/signal"))
      .then((rows) => !cancelled && setSpark(rows.map(([, power, floor]) => ({ power, floor }))))
      .catch(() => {});
    loadSummaries();
    const es = new EventSource(api("/api/v1/events"));
    es.onopen = () => setConnected(true);
    es.onerror = () => setConnected(false);
    es.addEventListener("status", (m) => {
      const s = JSON.parse((m as MessageEvent).data) as Status;
      setStatus(s);
      setSpark((old) => [...old.slice(-(SPARK_POINTS - 1)), { power: s.sdr.power_dbfs, floor: s.sdr.floor_dbfs }]);
    });
    es.addEventListener("event", (m) => {
      const e = JSON.parse((m as MessageEvent).data) as RfEvent;
      if (e.event === "rf_end" || e.event === "call") setHeard((old) => [e, ...old].slice(0, 200));
      if (REFRESH_ON.has(e.event)) {
        clearTimeout(timer);
        timer = setTimeout(loadSummaries, 500);
      }
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      es.close();
    };
  }, [channel, ready]);
  return { status, heard, connected, spark, ids, txSinceId, rf };
}

function Pill({ ok, label, title }: { ok: boolean | null; label: string; title?: string }) {
  const cls = ok === null ? "pill" : ok ? "pill ok" : "pill bad";
  return (
    <span class={cls} title={title}>
      {label}
    </span>
  );
}

function StatusBar({ s, connected, multi }: { s: Status; connected: boolean; multi: boolean }) {
  const clip = s.sdr.samples > 0 ? s.sdr.clipped / (2 * s.sdr.samples) : 0;
  return (
    <header class="statusbar">
      <div class="title">
        <strong>{s.station}</strong>
        <span class="muted">
          {multi && s.channel ? `${s.channel} · ` : ""}
          {fmtFreq(s.freq_hz)} · {s.mode.toUpperCase()}
          {s.callsign ? ` · ${s.callsign}` : ""}
        </span>
      </div>
      <div class="pills">
        <Pill ok={s.sdr.up} label={s.sdr.up ? "SDR" : "SDR down"} title={s.sdr.message ?? undefined} />
        {s.decoder.enabled && (
          <Pill ok={s.decoder.up} label={s.decoder.up ? "Decoder" : "Decoder down"} title={s.decoder.message ?? undefined} />
        )}
        <Pill ok={clip < 1e-4} label={clip < 1e-4 ? "No overload" : `Overload ${(clip * 100).toFixed(2)} %`} />
        <Pill ok={connected} label={connected ? "Live" : "Reconnecting"} />
      </div>
    </header>
  );
}

/** Small glyph per kind; always next to its text label, so colour is never the only cue. */
export function KindIcon({ kind }: { kind: string }) {
  const common = { class: "icon", viewBox: "0 0 16 16", width: 14, height: 14, "aria-hidden": true as const };
  switch (kind) {
    case "call": // microphone
      return (
        <svg {...common}>
          <rect x="5.5" y="1.5" width="5" height="8" rx="2.5" />
          <path d="M3 8a5 5 0 0 0 10 0M8 13v2" />
        </svg>
      );
    case "beacon": // mast with waves
      return (
        <svg {...common}>
          <path d="M8 7v8M5 15h6M5.5 4.5a3.5 3.5 0 0 0 0 5M10.5 4.5a3.5 3.5 0 0 1 0 5M3 2.5a7 7 0 0 0 0 9M13 2.5a7 7 0 0 1 0 9" />
        </svg>
      );
    case "cw_id": // dah dit dah
      return (
        <svg {...common}>
          <path d="M1 8h5M8 8h1.5M11.5 8h3.5" stroke-width="3" />
        </svg>
      );
    default: // carrier: a plain sine
      return (
        <svg {...common}>
          <path d="M1 8c1.75-5 3.25-5 5 0s3.25 5 5 0 2.75-4 4-2" />
        </svg>
      );
  }
}

function Kind({ kind }: { kind: string }) {
  return (
    <span class={`kind ${kind}`}>
      <KindIcon kind={kind} />
      {KIND_LABEL[kind] ?? kind}
    </span>
  );
}

function OnAir({ s }: { s: Status }) {
  const o = s.on_air;
  const d = o?.decoded;
  const to = d ? target({ ts: "", event: "", station: "", mode: s.mode, ...d }) : "";
  return (
    <section class={o ? "card onair live" : "card onair"} aria-label="On air">
      <h2>On air</h2>
      {o ? (
        <>
          <div class="big">{d?.my ?? d?.src ?? (d?.src_id ? String(d.src_id) : o.cw ? `CW ${o.cw}` : "Carrier")}</div>
          <div class="muted">
            {fmtDuration(o.dur)} · {fmtDbfs(o.rssi_dbfs)}
            {to ? ` · → ${to}` : ""}
          </div>
        </>
      ) : (
        <>
          <div class="big quiet">Quiet</div>
          <div class="muted">Last heard {fmtAgo(s.last_heard_ago_s)}</div>
        </>
      )}
    </section>
  );
}

function agoFrom(now: string | undefined, iso: string): string {
  const s = now ? (Date.parse(now) - Date.parse(iso)) / 1000 : Number.NaN;
  return Number.isNaN(s) ? "" : ` (${fmtAgo(Math.max(0, s))})`;
}

/**
 * Transmitting without an ID (decision 37), on the CW ID card: a warning line in words while the latest
 * transmission ended past the limit, else how far the open communication is from it.
 */
export function TxSinceIdLine({ gap }: { gap: TxSinceId }) {
  if (!gap.enabled || gap.limit_s === undefined) return null;
  const since = gap.since_id_s ?? 0;
  const limit = fmtDuration(gap.limit_s);
  const from = gap.run?.clock_from === "run_start" ? "the start of this communication" : "the last ID";
  const gaps = gap.gaps ?? 0;
  const tally = gaps > 0 ? ` · ${gaps} ${gaps === 1 ? "gap" : "gaps"} since start` : "";
  if (gap.over_limit) {
    const n = gap.run?.over_limit_transmissions ?? 0;
    return (
      <div class="state bad txgap" role="status">
        <span aria-hidden="true">⚠</span> Transmitting without ID: the last transmission ended {fmtDuration(since)}{" "}
        after {from} (limit {limit}
        {n > 0 ? `, ${n} ${n === 1 ? "transmission" : "transmissions"} over` : ""}){tally}
      </div>
    );
  }
  return (
    <div class="muted txgap">
      {gap.run ? `TX since ID: ${fmtDuration(since)} of ${limit}` : `No transmission since the last ID (limit ${limit})`}
      {tally}
    </div>
  );
}

/** Header fields an in-band ID can come from, as the card names them. */
const INBAND_FIELD_LABEL: Record<string, string> = {
  rpt1: "RPT1",
  rpt2: "RPT2",
  my: "MY",
  src: "source",
  alias: "talker alias",
};

/**
 * The in-band ID (decision 40): a decoded header naming the station counts as its ID, so
 * there is no countdown; the card shows the last such header and the 10-minute check.
 */
function InbandCard({
  e,
  extra,
  callsign,
  now,
  gap,
}: {
  e: IdEstimate;
  extra?: IdSummary;
  callsign?: string;
  now?: string;
  gap?: TxSinceId | null;
}) {
  const dec = extra?.last_decode && "field" in extra.last_decode ? extra.last_decode : null;
  const call = callsign || "the callsign";
  const heard = e.count > 0;
  const fields = extra?.fields?.map((f) => INBAND_FIELD_LABEL[f] ?? f).join(", ");
  return (
    <section class={`card id ${heard ? "ok" : ""}`} aria-label="In-band ID">
      <h2>In-band ID</h2>
      <div class="big">{heard ? "In each header" : "No header yet"}</div>
      <div class={`state ${heard ? "ok" : ""}`}>
        <span aria-hidden="true">{heard ? "✓" : "…"}</span>{" "}
        {heard ? `Headers name ${call}` : `Waiting for a header naming ${call}`}
      </div>
      {gap && <TxSinceIdLine gap={gap} />}
      <dl>
        <dt>Last</dt>
        <dd>{e.last ? `${fmtClock(e.last)}${agoFrom(now, e.last)}` : "not heard yet"}</dd>
        <dt>Pattern</dt>
        <dd>{idPatternText("per_transmission", null)}</dd>
        {fields && (
          <>
            <dt>Reads</dt>
            <dd>{fields}</dd>
          </>
        )}
        <dt>Heard</dt>
        <dd>{e.count}×</dd>
        <dt>Decoded</dt>
        <dd class="decode">
          {dec ? (
            <>
              <strong>{dec.value.trim().replace(/\s+/g, " ")}</strong>{" "}
              <span class="muted">· {INBAND_FIELD_LABEL[dec.field] ?? dec.field}</span>
            </>
          ) : extra ? (
            "nothing decoded yet"
          ) : (
            "–"
          )}
        </dd>
      </dl>
    </section>
  );
}

/** One ID kind: live countdown from /status; configured period and last CW decode from /ids. */
export function IdCard({
  kind,
  e,
  extra,
  callsign,
  now,
  gap,
}: {
  kind: string;
  e: IdEstimate;
  extra?: IdSummary;
  callsign?: string;
  now?: string;
  /** `/api/v1/ids` `tx_since_id`, shown on the CW card (the in-band card when CW is off). */
  gap?: TxSinceId | null;
}) {
  if (kind === "inband") return <InbandCard e={e} extra={extra} callsign={callsign} now={now} gap={gap} />;
  const label = kind === "cw" ? "CW ID" : kind === "beacon" ? "DMR beacon" : kind;
  // Past due but within tolerance: amber, not green; overdue (beyond tolerance): red.
  const late = e.expected_in_s !== null && e.expected_in_s <= -2;
  const learning = e.mode === "learning";
  const state = e.overdue ? "bad" : learning ? "" : late ? "warn" : "ok";
  const stateText = e.overdue ? "Overdue" : learning ? "Learning the period" : late ? "Late, within tolerance" : "On time";
  const stateMark = e.overdue ? "✕" : learning ? "…" : late ? "!" : "✓";
  const configured = extra ? extra.configured_period_s : e.mode === "configured" ? e.period_s : null;
  const learned = e.learned_period_s ?? extra?.learned_period_s ?? null;
  const dec = extra?.last_decode && "text" in extra.last_decode ? extra.last_decode : null;
  const call = callsign || "the callsign";
  const pattern = idPatternText(e.pattern ?? extra?.pattern, e.after_traffic_s ?? extra?.after_traffic_s);
  return (
    <section class={`card id ${state}`} aria-label={label}>
      <h2>{label}</h2>
      <div class="big">{e.overdue ? `${fmtDuration(e.late_s)} overdue` : fmtCountdown(e.expected_in_s)}</div>
      <div class={`state ${state}`}>
        <span aria-hidden="true">{stateMark}</span> {stateText}
      </div>
      {kind === "cw" && gap && <TxSinceIdLine gap={gap} />}
      <dl>
        <dt>Last</dt>
        <dd>{e.last ? `${fmtClock(e.last)}${agoFrom(now, e.last)}` : "not heard yet"}</dd>
        <dt>Next</dt>
        <dd>{e.expected_next ? fmtClock(e.expected_next) : "not expected"}</dd>
        <dt>Configured</dt>
        <dd>{configured ? fmtPeriod(configured) : "– (learned period used)"}</dd>
        <dt>Learned</dt>
        <dd>
          {learned ? fmtPeriod(learned) : "not yet"}{" "}
          <span class="muted">
            ({e.samples} {e.samples === 1 ? "gap" : "gaps"})
          </span>
        </dd>
        <dt>In force</dt>
        <dd>
          {fmtPeriod(e.period_s)} <span class="muted">· {ID_MODE_LABEL[e.mode] ?? e.mode}</span>
        </dd>
        {pattern && (
          <>
            <dt>Pattern</dt>
            <dd>{pattern}</dd>
          </>
        )}
        <dt>Confidence</dt>
        <dd>
          {Math.round(e.confidence * 100)} % <span class="muted">· ±{fmtPeriod(e.tolerance_s)}</span>
        </dd>
        <dt>Heard</dt>
        <dd>{e.count}×</dd>
        {kind === "cw" && (
          <>
            <dt>Decoded</dt>
            <dd class="decode">
              {dec ? (
                <>
                  <strong>{dec.text}</strong>{" "}
                  <span class="muted">
                    · {Math.round(dec.wpm)} wpm · {Math.round(dec.pitch_hz)} Hz
                  </span>
                  <div class={dec.match ? "match ok" : "match bad"}>
                    <span aria-hidden="true">{dec.match ? "✓" : "✕"}</span>{" "}
                    {dec.match ? `matches ${call}` : `does not match ${call}`}
                  </div>
                </>
              ) : extra ? (
                "nothing decoded yet"
              ) : (
                "–"
              )}
            </dd>
          </>
        )}
      </dl>
    </section>
  );
}

function Sparkline({ data }: { data: Sample[] }) {
  const w = 300;
  const h = 60;
  const vals = data.flatMap((d) => [d.power, d.floor]).filter((v): v is number => v !== null);
  if (vals.length < 2) return <div class="muted">collecting…</div>;
  const lo = Math.min(...vals) - 3;
  const hi = Math.max(...vals) + 3;
  // Newest sample at the right edge; a short history fills from the right.
  const pad = SPARK_POINTS - data.length;
  const x = (i: number) => ((pad + i) / (SPARK_POINTS - 1)) * w;
  const y = (v: number) => h - ((v - lo) / (hi - lo)) * h;
  const path = (k: keyof Sample) =>
    data
      .map((d, i) => (d[k] === null ? "" : `${i === 0 ? "M" : "L"}${x(i).toFixed(1)},${y(d[k] as number).toFixed(1)}`))
      .join(" ");
  return (
    <svg viewBox={`0 0 ${w} ${h}`} class="spark" role="img" aria-label="Channel power and noise floor, last 5 minutes">
      <path d={path("floor")} class="floor" />
      <path d={path("power")} class="power" />
    </svg>
  );
}

function Signal({ s, spark }: { s: Status; spark: Sample[] }) {
  const snr = s.sdr.power_dbfs !== null && s.sdr.floor_dbfs !== null ? s.sdr.power_dbfs - s.sdr.floor_dbfs : null;
  return (
    <section class="card signal" aria-label="Signal">
      <h2>Signal</h2>
      <Sparkline data={spark} />
      <dl>
        <dt>Noise floor</dt>
        <dd>{fmtDbfs(s.sdr.floor_dbfs)}</dd>
        <dt>Above floor</dt>
        <dd>{snr === null ? "–" : fmtDb(snr)}</dd>
        <dt>Offset now</dt>
        <dd>{s.sdr.cfo_hz === null ? "no carrier" : fmtCfo(s.sdr.cfo_hz)}</dd>
        <dt>Stream lag</dt>
        <dd>{s.sdr.stream_lag_s.toFixed(1)} s</dd>
      </dl>
    </section>
  );
}

function StatRow({ name, v, fmt }: { name: string; v: { median: number | null; p95: number | null }; fmt: (x: number) => string }) {
  return (
    <>
      <dt>{name}</dt>
      <dd>
        {v.median === null ? (
          "–"
        ) : (
          <>
            <span class="nowrap">{fmt(v.median)} median,</span>{" "}
            <span class="muted nowrap">p95 {v.p95 === null ? "–" : fmt(v.p95)}</span>
          </>
        )}
      </dd>
    </>
  );
}

/** Tuner, gain (effective vs requested), bias tee and the /api/v1/rf summary. */
export function Receiver({ s, rf }: { s: Status; rf: RfSummary | null }) {
  const sdr = s.sdr;
  const hasGain = sdr.gain_requested_db !== undefined;
  return (
    <section class="card receiver" aria-labelledby="rx-h">
      <h2 id="rx-h">Receiver</h2>
      <dl>
        <dt>Tuner</dt>
        <dd>{sdr.tuner ?? (sdr.tuner === undefined ? "–" : "not reported (file or not connected)")}</dd>
        <dt>Gain</dt>
        <dd>{hasGain ? fmtGain(sdr.gain_requested_db, sdr.gain_db) : "–"}</dd>
        <dt>Bias tee</dt>
        <dd>{sdr.bias_tee === undefined ? "–" : sdr.bias_tee ? "on" : "off"}</dd>
        {rf && (
          <>
            <dt>PPM corr.</dt>
            <dd>{fmtPpm(rf.ppm, rf.ppm_fine)}</dd>
          </>
        )}
      </dl>
      <h3>{rf ? `Last ${rf.count} ${rf.count === 1 ? "transmission" : "transmissions"}` : "Recent transmissions"}</h3>
      {rf && rf.count > 0 ? (
        <dl>
          <StatRow name="Freq. offset" v={rf.cfo_hz} fmt={fmtCfo} />
          <StatRow name="Level" v={rf.rssi_dbfs} fmt={fmtDbfs} />
          <StatRow name="SNR" v={rf.snr_db} fmt={fmtDb} />
        </dl>
      ) : (
        <div class="muted">{rf ? "Nothing heard yet." : "Not available from this server."}</div>
      )}
    </section>
  );
}

function Totals({ s }: { s: Status }) {
  const t = s.transmissions;
  return (
    <section class="card totals" aria-label="Totals">
      <h2>
        Since start <span class="unit">({fmtDuration(s.uptime_s)})</span>
      </h2>
      <dl>
        <dt>Calls</dt>
        <dd>{t.call ?? 0}</dd>
        <dt>Carriers</dt>
        <dd>{t.carrier ?? 0}</dd>
        <dt>CW IDs</dt>
        <dd>{t.cw_id ?? 0}</dd>
        <dt>Beacons</dt>
        <dd>{t.beacon ?? 0}</dd>
        <dt>Airtime</dt>
        <dd>{fmtDuration(s.airtime_s)}</dd>
      </dl>
    </section>
  );
}

function HeardRow({ e }: { e: RfEvent }) {
  const k = kindOf(e);
  const to = target(e);
  // Each part stays on one line; a narrow cell wraps between parts.
  const detail = [...airDetail(e).split(" · "), k === "cw_id" && e.cw_match === false ? "not the station callsign" : ""].filter(
    Boolean,
  );
  return (
    <tr>
      <td>{fmtClock(e.start ?? e.ts)}</td>
      <td class="who">
        <span class="from">{who(e)}</span>
        {to && (
          <span class="to">
            <span aria-hidden="true"> → </span>
            <span class="sr-only"> to </span>
            {to}
          </span>
        )}
        {detail.length > 0 && (
          <div class="sub">
            {detail.map((d, i) => (
              <Fragment key={d}>
                {i > 0 && " "}
                <span class={d === "CRC error" || d === "not the station callsign" ? "flag" : undefined}>
                  {i > 0 ? `· ${d}` : d}
                </span>
              </Fragment>
            ))}
          </div>
        )}
      </td>
      <td>
        <Kind kind={k} />
      </td>
      <td class="num">{e.dur !== undefined ? `${e.dur.toFixed(1)} s` : ""}</td>
      <td class="num">
        {e.snr_db !== undefined ? fmtDb(e.snr_db) : ""}
        {e.rssi_dbfs !== undefined && <div class="sub">{fmtDbfs(e.rssi_dbfs)}</div>}
        {e.cfo_hz !== undefined && <div class="sub cfo-inline">{fmtCfo(e.cfo_hz)}</div>}
      </td>
      <td class="num cfo">{e.cfo_hz !== undefined ? fmtCfo(e.cfo_hz) : ""}</td>
    </tr>
  );
}

export function Heard({ rows }: { rows: RfEvent[] }) {
  const [page, setPage] = useState(0);
  const pages = Math.max(1, Math.ceil(rows.length / PAGE));
  const shown = rows.slice(page * PAGE, page * PAGE + PAGE);
  return (
    <section class="card heard" aria-labelledby="heard-h">
      <h2 id="heard-h">Last heard</h2>
      {rows.length === 0 ? (
        <div class="muted">Nothing heard yet.</div>
      ) : (
        <table aria-labelledby="heard-h">
          <thead>
            <tr>
              <th scope="col">Time</th>
              <th scope="col">From → to</th>
              <th scope="col">Kind</th>
              <th scope="col" class="num">
                Dur
              </th>
              <th scope="col" class="num">
                SNR, level<span class="phone-only">, offset</span>
              </th>
              <th scope="col" class="num cfo">
                Offset
              </th>
            </tr>
          </thead>
          <tbody>
            {shown.map((e) => (
              <HeardRow key={`${e.ts}-${e.start ?? ""}-${e.event}`} e={e} />
            ))}
          </tbody>
        </table>
      )}
      {pages > 1 && (
        <nav class="pager" aria-label="Last heard pages">
          <button type="button" disabled={page === 0} onClick={() => setPage(page - 1)}>
            ‹ Newer
          </button>
          <span class="muted">
            {page + 1} / {pages}
          </span>
          <button type="button" disabled={page >= pages - 1} onClick={() => setPage(page + 1)}>
            Older ›
          </button>
        </nav>
      )}
    </section>
  );
}

const CHANNEL_STATE: Record<string, { mark: string; text: string }> = {
  on_air: { mark: "●", text: "On air" },
  idle: { mark: "○", text: "Idle" },
  sdr_down: { mark: "✕", text: "SDR down" },
};

/**
 * Channel switcher: one link per channel (`?channel=<name>`), so it works by keyboard, opens in a new tab and is
 * bookmarkable. The selected one has `aria-current`; each says its state in words next to a glyph.
 */
export function ChannelSwitcher({
  channels,
  selected,
  onSelect,
}: {
  channels: ChannelSummary[];
  selected: string;
  onSelect: (name: string) => void;
}) {
  return (
    <nav class="channels" aria-label="Channels">
      <ul>
        {channels.map((c, i) => {
          const current = c.name === selected;
          const st = CHANNEL_STATE[c.state ?? (c.carrier ? "on_air" : "idle")] ?? CHANNEL_STATE.idle;
          const href = i === 0 ? "?" : `?channel=${encodeURIComponent(c.name)}`;
          return (
            <li key={c.name}>
              <a
                href={href}
                aria-current={current ? "true" : undefined}
                class={`chan ${c.state ?? ""}`}
                onClick={(e: MouseEvent) => {
                  if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
                  e.preventDefault();
                  onSelect(c.name);
                }}
              >
                <span class="chan-name">{c.name}</span>
                <span class="chan-meta">
                  {fmtFreq(c.freq_hz)} · {c.mode.toUpperCase()}
                </span>
                <span class="chan-state">
                  <span aria-hidden="true">{st.mark}</span> {st.text}
                  {current && <span class="sr-only"> (shown)</span>}
                </span>
              </a>
            </li>
          );
        })}
      </ul>
    </nav>
  );
}

export const PAGE_NAMES = ["Overview", "Last heard", "Receiver"];

/** Phone only: buttons for the swipe pages, so they also work by keyboard and screen reader. */
function PageNav({ pagesRef }: { pagesRef: { current: HTMLElement | null } }) {
  const [active, setActive] = useState(0);
  useEffect(() => {
    const el = pagesRef.current;
    if (!el) return undefined;
    const onScroll = () => setActive(Math.round(el.scrollLeft / Math.max(1, el.clientWidth)));
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, [pagesRef]);
  const go = (i: number) => {
    const el = pagesRef.current;
    if (!el) return;
    const reduce = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (typeof el.scrollTo === "function") el.scrollTo({ left: i * el.clientWidth, behavior: reduce ? "auto" : "smooth" });
    setActive(i);
  };
  return (
    <nav class="pagenav" aria-label="Pages">
      {PAGE_NAMES.map((n, i) => (
        <button key={n} type="button" aria-current={active === i ? "page" : undefined} onClick={() => go(i)}>
          {n}
        </button>
      ))}
    </nav>
  );
}

export function App() {
  const chans = useChannels();
  const { status, heard, connected, spark, ids: idsExtra, txSinceId, rf } = useLive(chans.channel, chans.ready);
  const pagesRef = useRef<HTMLElement>(null);
  if (!status) return <div class="loading">Connecting to RFWatch…</div>;
  const ids = Object.entries(status.ids);
  // Live states come with every status message; the list endpoint gives the order and the first paint.
  const channels = status.channels ?? chans.list ?? [];
  const multi = (chans.list?.length ?? 0) > 1 && channels.length > 1;
  const selected = chans.channel ?? chans.list?.[0]?.name ?? "";
  const stale = multi && status.channel !== undefined && status.channel !== selected;
  return (
    <div class="app">
      <StatusBar s={status} connected={connected} multi={multi} />
      {multi && <ChannelSwitcher channels={channels} selected={selected} onSelect={chans.select} />}
      <PageNav pagesRef={pagesRef} />
      <main class="pages" ref={pagesRef} aria-busy={stale ? "true" : undefined}>
        <div class="page" role="group" aria-label={PAGE_NAMES[0]}>
          <OnAir s={status} />
          {ids.map(([k, e]) => (
            <IdCard
              key={k}
              kind={k}
              e={e}
              extra={idsExtra?.[k]}
              callsign={status.callsign}
              now={status.now}
              gap={k === "cw" || (k === "inband" && !status.ids.cw) ? txSinceId : undefined}
            />
          ))}
          {ids.length === 0 && (
            <section class="card id">
              <h2>Station ID</h2>
              <div class="muted">ID detection is off for this channel.</div>
            </section>
          )}
        </div>
        <div class="page" role="group" aria-label={PAGE_NAMES[1]}>
          <Heard rows={heard} />
        </div>
        <div class="page" role="group" aria-label={PAGE_NAMES[2]}>
          <Signal s={status} spark={spark} />
          <Receiver s={status} rf={rf} />
          <Totals s={status} />
        </div>
      </main>
    </div>
  );
}
