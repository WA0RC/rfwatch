import { useEffect, useRef, useState } from "preact/hooks";
import { fetchJson, type HeardPage, type IdEstimate, type RfEvent, type Status } from "./api";
import { ID_MODE_LABEL, KIND_LABEL, fmtAgo, fmtClock, fmtCountdown, fmtDuration, fmtFreq, target, who } from "./format";

const PAGE = 15;
const SPARK_POINTS = 300; // 5 min of 1 s status ticks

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

  useEffect(() => {
    let cancelled = false;
    fetchJson<Status>("/api/v1/status").then((s) => !cancelled && setStatus(s)).catch(() => {});
    fetchJson<HeardPage>("/api/v1/heard?limit=200").then((h) => !cancelled && setHeard(h.rows)).catch(() => {});
    fetchJson<[number, number, number][]>("/api/v1/signal")
      .then((rows) => !cancelled && setSpark(rows.map(([, power, floor]) => ({ power, floor }))))
      .catch(() => {});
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
    });
    return () => {
      cancelled = true;
      es.close();
    };
  }, []);
  return { status, heard, connected, spark };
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

function OnAir({ s }: { s: Status }) {
  const o = s.on_air;
  return (
    <section class={o ? "card onair live" : "card onair"} aria-label="On air">
      <h2>On air</h2>
      {o ? (
        <>
          <div class="big">{o.decoded?.my ?? o.decoded?.src ?? (o.decoded?.src_id ? String(o.decoded.src_id) : o.cw ? `CW ${o.cw}` : "Carrier")}</div>
          <div class="muted">
            {fmtDuration(o.dur)} · {o.rssi_dbfs.toFixed(1)} dBFS
            {o.decoded?.dst_id ? ` · TG ${o.decoded.dst_id}` : ""}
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

function IdCard({ kind, e }: { kind: string; e: IdEstimate }) {
  const label = kind === "cw" ? "CW ID" : kind === "beacon" ? "DMR beacon" : kind;
  // Past due but within tolerance: amber, not green; overdue (beyond tolerance): red.
  const late = e.expected_in_s !== null && e.expected_in_s <= -2;
  const state = e.overdue ? "bad" : e.mode === "learning" ? "" : late ? "warn" : "ok";
  return (
    <section class={`card id ${state}`} aria-label={label}>
      <h2>{label}</h2>
      <div class="big">{e.overdue ? `${fmtDuration(e.late_s)} overdue` : fmtCountdown(e.expected_in_s)}</div>
      <dl>
        <dt>Last</dt>
        <dd>{e.last ? fmtClock(e.last) : "not heard yet"}</dd>
        <dt>Every</dt>
        <dd>
          {e.period_s ? fmtDuration(e.period_s) : "–"} <span class="muted">({ID_MODE_LABEL[e.mode] ?? e.mode})</span>
        </dd>
        {e.mode === "configured" && e.learned_period_s !== null && (
          <>
            <dt>Seen</dt>
            <dd>{fmtDuration(e.learned_period_s)}</dd>
          </>
        )}
        <dt>Confidence</dt>
        <dd>
          {Math.round(e.confidence * 100)} % <span class="muted">({e.samples} intervals)</span>
        </dd>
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
        <dd>{s.sdr.floor_dbfs?.toFixed(1) ?? "–"} dBFS</dd>
        <dt>Above floor</dt>
        <dd>{snr === null ? "–" : `${snr.toFixed(1)} dB`}</dd>
        <dt>Freq. offset</dt>
        <dd>{s.sdr.cfo_hz === null ? "–" : `${s.sdr.cfo_hz.toFixed(0)} Hz`}</dd>
        <dt>Stream lag</dt>
        <dd>{s.sdr.stream_lag_s.toFixed(1)} s</dd>
      </dl>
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

function Heard({ rows }: { rows: RfEvent[] }) {
  const [page, setPage] = useState(0);
  const pages = Math.max(1, Math.ceil(rows.length / PAGE));
  const shown = rows.slice(page * PAGE, page * PAGE + PAGE);
  const showTo = shown.some((e) => target(e) !== "");
  return (
    <section class="card heard" aria-label="Last heard">
      <h2>Last heard</h2>
      {rows.length === 0 ? (
        <div class="muted">Nothing heard yet.</div>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Time</th>
              <th>Who</th>
              {showTo && <th>To</th>}
              <th>Kind</th>
              <th class="num">Dur</th>
              <th class="num">dB</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((e) => (
              <tr key={`${e.ts}-${e.start ?? ""}`}>
                <td>{fmtClock(e.start ?? e.ts)}</td>
                <td class="who">{who(e)}</td>
                {showTo && <td>{target(e)}</td>}
                <td>
                  <span class={`kind ${e.kind ?? e.event}`}>{KIND_LABEL[e.kind ?? e.event] ?? e.kind ?? e.event}</span>
                </td>
                <td class="num">{e.dur !== undefined ? `${e.dur.toFixed(1)} s` : ""}</td>
                <td class="num">{e.snr_db !== undefined ? e.snr_db.toFixed(0) : ""}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {pages > 1 && (
        <nav class="pager">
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

export function App() {
  const { status, heard, connected, spark } = useLive();
  const pagesRef = useRef<HTMLDivElement>(null);
  if (!status) return <div class="loading">Connecting to RFWatch…</div>;
  const ids = Object.entries(status.ids);
  return (
    <div class="app">
      <StatusBar s={status} connected={connected} />
      <main class="pages" ref={pagesRef}>
        <div class="page">
          <OnAir s={status} />
          {ids.map(([k, e]) => (
            <IdCard key={k} kind={k} e={e} />
          ))}
          {ids.length === 0 && (
            <section class="card id">
              <h2>Station ID</h2>
              <div class="muted">ID detection is off for this channel.</div>
            </section>
          )}
        </div>
        <div class="page">
          <Heard rows={heard} />
        </div>
        <div class="page">
          <Signal s={status} spark={spark} />
          <Totals s={status} />
        </div>
      </main>
    </div>
  );
}
