import { Fragment } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import {
  fetchJson,
  type HeardPage,
  type IdEstimate,
  type IdSummary,
  type IdsResponse,
  type RfEvent,
  type RfSummary,
  type Status,
} from "./api";
import {
  ID_MODE_LABEL,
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
  kindOf,
  target,
  who,
} from "./format";

const PAGE = 15;
const SPARK_POINTS = 300; // 5 min of 1 s status ticks
/** Events after which /ids and /rf have changed: refetched once per burst, not polled. */
const REFRESH_ON = new Set(["rf_end", "call", "cw_id", "id_overdue", "id_ok"]);

interface Sample {
  power: number | null;
  floor: number | null;
}

/** Status + last heard, pushed over SSE (`/api/v1/events`), with an initial fetch. */
function useLive() {
  const [status, setStatus] = useState<Status | null>(null);
  const [heard, setHeard] = useState<RfEvent[]>([]);
  const [connected, setConnected] = useState(false);
  const [spark, setSpark] = useState<Sample[]>([]);
  const [ids, setIds] = useState<Record<string, IdSummary> | null>(null);
  const [rf, setRf] = useState<RfSummary | null>(null);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Servers without /ids and /rf answer 404: the cards then fall back to /status alone.
    const loadSummaries = () => {
      fetchJson<IdsResponse>("/api/v1/ids").then((r) => !cancelled && setIds(r.ids)).catch(() => {});
      fetchJson<RfSummary>("/api/v1/rf").then((r) => !cancelled && setRf(r)).catch(() => {});
    };
    fetchJson<Status>("/api/v1/status").then((s) => !cancelled && setStatus(s)).catch(() => {});
    fetchJson<HeardPage>("/api/v1/heard?limit=200").then((h) => !cancelled && setHeard(h.rows)).catch(() => {});
    fetchJson<[number, number, number][]>("/api/v1/signal")
      .then((rows) => !cancelled && setSpark(rows.map(([, power, floor]) => ({ power, floor }))))
      .catch(() => {});
    loadSummaries();
    const es = new EventSource("/api/v1/events");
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
  }, []);
  return { status, heard, connected, spark, ids, rf };
}

function Pill({ ok, label, title }: { ok: boolean | null; label: string; title?: string }) {
  const cls = ok === null ? "pill" : ok ? "pill ok" : "pill bad";
  return (
    <span class={cls} title={title}>
      {label}
    </span>
  );
}

function StatusBar({ s, connected }: { s: Status; connected: boolean }) {
  const clip = s.sdr.samples > 0 ? s.sdr.clipped / (2 * s.sdr.samples) : 0;
  return (
    <header class="statusbar">
      <div class="title">
        <strong>{s.station}</strong>
        <span class="muted">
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

/** One ID kind: live countdown from /status; configured period and last CW decode from /ids. */
export function IdCard({
  kind,
  e,
  extra,
  callsign,
  now,
}: {
  kind: string;
  e: IdEstimate;
  extra?: IdSummary;
  callsign?: string;
  now?: string;
}) {
  const label = kind === "cw" ? "CW ID" : kind === "beacon" ? "DMR beacon" : kind;
  // Past due but within tolerance: amber, not green; overdue (beyond tolerance): red.
  const late = e.expected_in_s !== null && e.expected_in_s <= -2;
  const learning = e.mode === "learning";
  const state = e.overdue ? "bad" : learning ? "" : late ? "warn" : "ok";
  const stateText = e.overdue ? "Overdue" : learning ? "Learning the period" : late ? "Late, within tolerance" : "On time";
  const stateMark = e.overdue ? "✕" : learning ? "…" : late ? "!" : "✓";
  const configured = extra ? extra.configured_period_s : e.mode === "configured" ? e.period_s : null;
  const learned = e.learned_period_s ?? extra?.learned_period_s ?? null;
  const dec = extra?.last_decode;
  const call = callsign || "the callsign";
  return (
    <section class={`card id ${state}`} aria-label={label}>
      <h2>{label}</h2>
      <div class="big">{e.overdue ? `${fmtDuration(e.late_s)} overdue` : fmtCountdown(e.expected_in_s)}</div>
      <div class={`state ${state}`}>
        <span aria-hidden="true">{stateMark}</span> {stateText}
      </div>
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
            <dd>{rf.ppm}</dd>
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
  const { status, heard, connected, spark, ids: idsExtra, rf } = useLive();
  const pagesRef = useRef<HTMLElement>(null);
  if (!status) return <div class="loading">Connecting to RFWatch…</div>;
  const ids = Object.entries(status.ids);
  return (
    <div class="app">
      <StatusBar s={status} connected={connected} />
      <PageNav pagesRef={pagesRef} />
      <main class="pages" ref={pagesRef}>
        <div class="page" role="group" aria-label={PAGE_NAMES[0]}>
          <OnAir s={status} />
          {ids.map(([k, e]) => (
            <IdCard key={k} kind={k} e={e} extra={idsExtra?.[k]} callsign={status.callsign} now={status.now} />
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
