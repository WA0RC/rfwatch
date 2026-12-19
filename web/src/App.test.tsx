import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/preact";
import { App } from "./App";
import type { Status } from "./api";

const status: Status = {
  station: "ferro-pi5",
  site: "home",
  mode: "dmr",
  freq_hz: 433_650_000,
  callsign: "NZ0P",
  now: "2026-12-19T12:00:00.000Z",
  uptime_s: 3600,
  sdr: {
    up: true,
    since: null,
    last_data: null,
    samples: 1000,
    clipped: 0,
    floor_dbfs: -62.3,
    power_dbfs: -61.9,
    carrier: false,
    cfo_hz: null,
    stream_lag_s: 0.2,
    message: null,
  },
  decoder: { enabled: true, up: false, message: "decoder exited" },
  on_air: null,
  last_heard: "2026-12-19T11:58:00.000Z",
  last_heard_ago_s: 120,
  ids: {
    cw: {
      mode: "periodic",
      period_s: 600,
      learned_period_s: 600,
      tolerance_s: 60,
      confidence: 0.9,
      samples: 9,
      last: "2026-12-19T11:55:00.000Z",
      expected_next: "2026-12-19T12:05:00.000Z",
      expected_in_s: 300,
      overdue: false,
      late_s: 0,
      count: 10,
    },
  },
  transmissions: { call: 2, cw_id: 10 },
  airtime_s: 75,
  cw_unmatched: 0,
};

class FakeEventSource {
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  addEventListener() {}
  close() {}
}

beforeEach(() => {
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => ({
      ok: true,
      json: async () =>
        url.includes("signal")
          ? [[1, -61.5, -62.3], [2, -40.1, -62.3]]
          : url.includes("heard")
          ? {
              total: 1,
              offset: 0,
              limit: 200,
              rows: [
                {
                  ts: "2026-12-19T11:58:03.000Z",
                  start: "2026-12-19T11:58:00.000Z",
                  event: "rf_end",
                  station: "ferro-pi5",
                  mode: "dmr",
                  kind: "call",
                  src_id: 3192577,
                  dst_id: 9990,
                  slot: 1,
                  dur: 3.2,
                  snr_db: 41,
                },
              ],
            }
          : status,
    })),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("App", () => {
  it("shows station, ID countdown, decoder state and last heard", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByText("ferro-pi5")).toBeTruthy());
    expect(screen.getByText(/433\.6500 MHz/)).toBeTruthy();
    expect(screen.getByText("in 5:00")).toBeTruthy();
    expect(screen.getByText("Decoder down")).toBeTruthy();
    expect(screen.getByText("Quiet")).toBeTruthy();
    await waitFor(() => expect(screen.getByText("3192577")).toBeTruthy());
    expect(screen.getByText("TG 9990 · TS2")).toBeTruthy();
  });

  it("flags an overdue ID", async () => {
    status.ids.cw = { ...status.ids.cw, overdue: true, late_s: 130, expected_in_s: -190 };
    render(<App />);
    await waitFor(() => expect(screen.getByText("2 min overdue")).toBeTruthy());
  });
});
