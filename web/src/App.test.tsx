import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { App, PAGE_NAMES } from "./App";
import type { Status } from "./api";
import { instances, lookup } from "./fixtures/real-rf";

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
  static urls: string[] = [];
  constructor(url: string) {
    FakeEventSource.urls.push(url);
  }
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  addEventListener() {}
  close() {}
}

beforeEach(() => {
  vi.stubGlobal("EventSource", FakeEventSource);
  vi.stubGlobal(
    "fetch",
    // An older server: no /ids or /rf yet.
    vi.fn(async (url: string) => ({
      ok: !url.includes("/ids") && !url.includes("/rf"),
      status: 404,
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
  FakeEventSource.urls = [];
  window.history.replaceState(null, "", "/");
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
    expect(screen.getByText("TG 9990")).toBeTruthy();
    expect(screen.getByText("TS2")).toBeTruthy();
    // Without /rf the receiver card says so instead of showing empty numbers.
    expect(screen.getByText("Not available from this server.")).toBeTruthy();
  });

  it("flags an overdue ID", async () => {
    status.ids.cw = { ...status.ids.cw, overdue: true, late_s: 130, expected_in_s: -190 };
    render(<App />);
    await waitFor(() => expect(screen.getByText("2 min overdue")).toBeTruthy());
  });

  it("has keyboard page buttons for the phone pages", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByText("ferro-pi5")).toBeTruthy());
    const nav = screen.getByRole("navigation", { name: "Pages" });
    const buttons = within(nav).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual(PAGE_NAMES);
    expect(buttons[0].getAttribute("aria-current")).toBe("page");
    fireEvent.click(buttons[2]);
    expect(buttons[2].getAttribute("aria-current")).toBe("page");
    expect(buttons[0].getAttribute("aria-current")).toBeNull();
    expect(screen.getByRole("group", { name: "Receiver" })).toBeTruthy();
  });
});

describe("App with the recorded test-bed fixture", () => {
  beforeEach(() => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        const path = new URL(url, "http://x").pathname as keyof typeof instances.dmr;
        return { ok: path in instances.dmr, status: 200, json: async () => instances.dmr[path] };
      }),
    );
  });

  it("hides the channel switcher on a single-channel monitor and sends no channel parameter", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
    expect(screen.queryByRole("navigation", { name: "Channels" })).toBeNull();
    const urls = (fetch as unknown as { mock: { calls: string[][] } }).mock.calls.map((c) => c[0]);
    expect(urls.some((u) => u.includes("channel="))).toBe(false);
    expect(FakeEventSource.urls).toEqual(["/api/v1/events"]);
  });

  it("shows decoded calls, the beacon, both ID cards with the CW decode, and the tuner", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
    expect(screen.getAllByText("TG 313136").length).toBeGreaterThan(0);
    expect(screen.getAllByText("beacon").length).toBe(2);
    expect(screen.getByRole("region", { name: "DMR beacon" })).toBeTruthy();
    await waitFor(() => expect(screen.getByText(/24 wpm · 800 Hz/)).toBeTruthy());
    expect(screen.getByText("R828D")).toBeTruthy();
    expect(screen.getByText("29.7 dB (set 30 dB)")).toBeTruthy();
    expect(screen.getByText("Last 10 transmissions")).toBeTruthy();
  });
});

describe("App on a multi-channel monitor", () => {
  const fetched = () => (fetch as unknown as { mock: { calls: string[][] } }).mock.calls.map((c) => c[0]);
  beforeEach(() => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        const body = lookup(instances.bed, url);
        return { ok: body !== undefined && body !== null, status: body === null ? 400 : 200, json: async () => body };
      }),
    );
  });

  const switcher = async () => {
    const nav = await screen.findByRole("navigation", { name: "Channels" });
    return { nav, links: within(nav).getAllByRole("link") };
  };

  it("lists every channel with its state in words; the first is shown by default", async () => {
    render(<App />);
    const { links } = await switcher();
    expect(links.map((l) => l.querySelector(".chan-name")?.textContent)).toEqual(["ferro-pi5", "ferro-2w", "m17-a"]);
    expect(links[0].getAttribute("aria-current")).toBe("true");
    expect(links[1].getAttribute("aria-current")).toBeNull();
    // State is text next to a decorative glyph, not colour alone.
    expect(links[1].textContent).toContain("On air");
    expect(links[0].textContent).toContain("Idle");
    expect(links[1].querySelector(".chan-state [aria-hidden=true]")?.textContent).toBe("●");
    expect(links[0].textContent).toContain("(shown)");
    // Real links: keyboard-focusable and URL-addressable.
    expect(links[1].getAttribute("href")).toBe("?channel=ferro-2w");
    expect(links[0].getAttribute("href")).toBe("?");
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
    expect(fetched().some((u) => u.includes("channel="))).toBe(false);
  });

  it("switches every card to the chosen channel and puts it in the URL", async () => {
    render(<App />);
    const { links } = await switcher();
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
    fireEvent.click(links[1]);
    expect(window.location.search).toBe("?channel=ferro-2w");
    await waitFor(() => expect(screen.getAllByText("W0CES").length).toBeGreaterThan(0));
    // Status bar, on-air card, last heard, ID cards and receiver all follow.
    expect(screen.getByText(/ferro-2w · 438\.7500 MHz · YSF/)).toBeTruthy();
    expect(screen.queryByText("3131177")).toBeNull();
    expect(screen.queryByRole("region", { name: "DMR beacon" })).toBeNull();
    for (const path of ["status", "heard", "ids", "rf", "signal"]) {
      expect(fetched().some((u) => u.startsWith(`/api/v1/${path}`) && u.includes("channel=ferro-2w"))).toBe(true);
    }
    expect(FakeEventSource.urls.at(-1)).toBe("/api/v1/events?channel=ferro-2w");
    await waitFor(() => expect(screen.getByText("Last 3 transmissions")).toBeTruthy());
    const nav = screen.getByRole("navigation", { name: "Channels" });
    expect(within(nav).getAllByRole("link")[1].getAttribute("aria-current")).toBe("true");
    // Back to the first channel: the parameter goes away again.
    fireEvent.click(within(nav).getAllByRole("link")[0]);
    expect(window.location.search).toBe("");
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
  });

  it("opens the channel named in the URL, and follows back/forward", async () => {
    window.history.replaceState(null, "", "/?channel=m17-a");
    render(<App />);
    await waitFor(() => expect(screen.getByText(/m17-a · 438\.7000 MHz · M17/)).toBeTruthy());
    const { links } = await switcher();
    expect(links[2].getAttribute("aria-current")).toBe("true");
    expect(fetched().filter((u) => u.startsWith("/api/v1/status"))).toEqual(["/api/v1/status?channel=m17-a"]);
    await waitFor(() => expect(screen.getAllByText("Nothing heard yet.").length).toBe(2));
    window.history.pushState(null, "", "/?channel=ferro-2w");
    window.dispatchEvent(new PopStateEvent("popstate"));
    await waitFor(() => expect(screen.getAllByText("W0CES").length).toBeGreaterThan(0));
  });

  it("falls back to the first channel for an unknown name in the URL", async () => {
    window.history.replaceState(null, "", "/?channel=nope");
    render(<App />);
    const { links } = await switcher();
    expect(links[0].getAttribute("aria-current")).toBe("true");
    await waitFor(() => expect(screen.getAllByText("3131177").length).toBeGreaterThan(0));
    expect(fetched().some((u) => u.includes("channel=nope"))).toBe(false);
  });

  it("leaves new-tab clicks to the browser", async () => {
    render(<App />);
    const { links } = await switcher();
    fireEvent.click(links[1], { ctrlKey: true });
    expect(window.location.search).toBe("");
  });
});
