import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/preact";
import { Heard, IdCard, Receiver } from "./App";
import { dmrHeard, dmrIds, dmrRf, dmrStatus, ysfHeard, ysfStatus } from "./fixtures/real-rf";

afterEach(cleanup);

describe("Heard", () => {
  it("shows the decoded DMR identity, kind with text, duration, level, SNR and offset", () => {
    render(<Heard rows={dmrHeard} />);
    const table = screen.getByRole("table", { name: "Last heard" });
    const rows = within(table).getAllByRole("row");
    const call = rows[1];
    expect(within(call).getByText("3131177")).toBeTruthy();
    expect(within(call).getByText("TG 313136")).toBeTruthy();
    expect(call.querySelector(".sub")?.textContent).toBe("TS2 · CC1");
    expect(within(call).getByText("call")).toBeTruthy();
    expect(within(call).getByText("7.3 s")).toBeTruthy();
    expect(within(call).getByText("37.8 dB")).toBeTruthy();
    expect(within(call).getByText("−29.5 dBFS")).toBeTruthy();
    expect(within(call).getAllByText("−165 Hz").length).toBeGreaterThan(0);
    // The kind icon is decorative: the text label carries the meaning.
    expect(call.querySelector("svg.icon")?.getAttribute("aria-hidden")).toBe("true");
    const beacon = rows[2];
    expect(within(beacon).getByText("beacon")).toBeTruthy();
    expect(within(beacon).getByText("3.1 s")).toBeTruthy();
    const cw = rows[3];
    expect(within(cw).getByText("CW ID")).toBeTruthy();
    expect(within(cw).getByText("NZ0P")).toBeTruthy();
    expect(within(cw).getAllByText("+132 Hz").length).toBeGreaterThan(0);
    expect(rows[6].querySelector(".sub")?.textContent).toBe("TS2 · CC1 · CRC error");
    expect(rows[6].querySelector(".sub .flag")?.textContent).toBe("· CRC error");
    expect(screen.getByText("carrier")).toBeTruthy();
  });

  it("shows YSF callsign to destination, the all-call as ALL", () => {
    render(<Heard rows={ysfHeard} />);
    const row = screen.getAllByRole("row")[1];
    expect(within(row).getByText("W0CES")).toBeTruthy();
    // Screen readers get "to" instead of the arrow.
    expect(row.textContent).toContain("W0CES →  to ALL");
    expect(within(row).getByText("ALL")).toBeTruthy();
    expect(within(row).queryByText(/TS\d/)).toBeNull();
  });

  it("flags an unmatched CW ID in text", () => {
    render(<Heard rows={[{ ...dmrHeard[2], cw_text: "E E", cw_match: false }]} />);
    expect(screen.getByText("not the station callsign")).toBeTruthy();
  });

  it("pages by keyboard-reachable buttons", () => {
    const many = Array.from({ length: 20 }, (_, i) => ({ ...dmrHeard[0], ts: `t${i}`, src_id: 3100000 + i }));
    render(<Heard rows={many} />);
    expect(screen.getByText("3100000")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Older ›" }));
    expect(screen.getByText("3100015")).toBeTruthy();
    expect(screen.queryByText("3100000")).toBeNull();
  });
});

describe("IdCard", () => {
  it("shows last, configured and learned period, next and the last CW decode", () => {
    render(<IdCard kind="cw" e={dmrStatus.ids.cw} extra={dmrIds.ids.cw} callsign="NZ0P" now={dmrStatus.now} />);
    const card = screen.getByRole("region", { name: "CW ID" });
    expect(within(card).getByText("in 6:31")).toBeTruthy();
    expect(within(card).getByText(/On time/)).toBeTruthy();
    expect(within(card).getByText("Configured").nextElementSibling?.textContent).toBe("10 min");
    expect(within(card).getByText("Learned").nextElementSibling?.textContent).toContain("10 min");
    expect(within(card).getByText("Last").nextElementSibling?.textContent).toContain("3 min ago");
    expect(within(card).getByText("Next").nextElementSibling?.textContent).not.toBe("not expected");
    expect(within(card).getByText("NZ0P")).toBeTruthy();
    expect(within(card).getByText(/24 wpm · 800 Hz/)).toBeTruthy();
    expect(within(card).getByText(/matches NZ0P/)).toBeTruthy();
  });

  it("shows how far the open communication is from the no-ID limit", () => {
    render(<IdCard kind="cw" e={dmrStatus.ids.cw} extra={dmrIds.ids.cw} gap={dmrIds.tx_since_id} />);
    const card = screen.getByRole("region", { name: "CW ID" });
    expect(within(card).getByText("TX since ID: 3 min of 10 min")).toBeTruthy();
    expect(within(card).queryByText(/Transmitting without ID/)).toBeNull();
  });

  it("warns in words when a transmission ended past the no-ID limit, on the CW card only", () => {
    const run = { ...dmrIds.tx_since_id!.run!, transmissions: 27, over_limit_transmissions: 14, flagged: true };
    const gap = { ...dmrIds.tx_since_id!, since_id_s: 1230, max_since_id_s: 1230, over_limit: true, gaps: 1, run };
    render(<IdCard kind="cw" e={dmrStatus.ids.cw} extra={dmrIds.ids.cw} gap={gap} />);
    const card = screen.getByRole("region", { name: "CW ID" });
    const line = within(card).getByRole("status");
    expect(line.textContent).toBe(
      "⚠ Transmitting without ID: the last transmission ended 21 min after the last ID (limit 10 min, 14 transmissions over) · 1 gap since start",
    );
    expect(line.querySelector("[aria-hidden]")?.textContent).toBe("⚠");
    cleanup();
    render(<IdCard kind="beacon" e={dmrStatus.ids.beacon} extra={dmrIds.ids.beacon} gap={gap} />);
    expect(screen.queryByText(/Transmitting without ID/)).toBeNull();
    cleanup();
    // Detector off, or an older server without the block: nothing.
    render(<IdCard kind="cw" e={dmrStatus.ids.cw} extra={dmrIds.ids.cw} gap={{ enabled: false }} />);
    expect(screen.queryByText(/TX since ID|Transmitting without ID/)).toBeNull();
  });

  it("shows the in-band ID as per transmission, with the last header that named the station", () => {
    const e = {
      ...dmrStatus.ids.cw,
      mode: "activity_triggered" as const,
      pattern: "per_transmission" as const,
      period_s: null,
      expected_next: null,
      expected_in_s: null,
      count: 30,
      last: dmrStatus.now,
    };
    const extra = {
      ...dmrIds.ids.cw,
      count: 30,
      inband_id: "dstar_rpt" as const,
      fields: ["rpt1", "rpt2"],
      last_decode: { ts: dmrStatus.now, field: "rpt1", value: "WA0RC  B" },
    };
    render(<IdCard kind="inband" e={e} extra={extra} callsign="WA0RC" now={dmrStatus.now} gap={dmrIds.tx_since_id} />);
    const card = screen.getByRole("region", { name: "In-band ID" });
    expect(within(card).getByText("In each header")).toBeTruthy();
    expect(within(card).getByText(/Headers name WA0RC/)).toBeTruthy();
    expect(within(card).getByText("Pattern").nextElementSibling?.textContent).toBe("in every transmission's header");
    expect(within(card).getByText("Reads").nextElementSibling?.textContent).toBe("RPT1, RPT2");
    expect(within(card).getByText("Decoded").nextElementSibling?.textContent).toBe("WA0RC B · RPT1");
    expect(within(card).getByText("TX since ID: 3 min of 10 min")).toBeTruthy();
    expect(within(card).queryByText("Next")).toBeNull();
    expect(within(card).queryByText(/overdue/i)).toBeNull();
    cleanup();
    // Nothing heard yet.
    render(<IdCard kind="inband" e={{ ...e, count: 0, last: null }} extra={{ ...extra, count: 0, last_decode: null }} callsign="WA0RC" />);
    const empty = screen.getByRole("region", { name: "In-band ID" });
    expect(within(empty).getByText("No header yet")).toBeTruthy();
    expect(within(empty).getByText(/Waiting for a header naming WA0RC/)).toBeTruthy();
    expect(within(empty).getByText("Decoded").nextElementSibling?.textContent).toBe("nothing decoded yet");
  });

  it("says overdue in text, not only colour, and shows a learned-only period", () => {
    const e = { ...dmrStatus.ids.beacon, mode: "periodic" as const, overdue: true, late_s: 130, expected_in_s: -190, learned_period_s: 597 };
    const extra = { ...dmrIds.ids.beacon, configured_period_s: null };
    render(<IdCard kind="beacon" e={e} extra={extra} />);
    const card = screen.getByRole("region", { name: "DMR beacon" });
    expect(within(card).getByText("2 min overdue")).toBeTruthy();
    expect(within(card).getByText(/Overdue/)).toBeTruthy();
    expect(within(card).getByText("Configured").nextElementSibling?.textContent).toBe("– (learned period used)");
    expect(within(card).getByText("Learned").nextElementSibling?.textContent).toContain("9 min 57 s");
    expect(within(card).queryByText("Decoded")).toBeNull();
  });

  it("names the learned ID pattern", () => {
    const e = { ...dmrStatus.ids.cw, pattern: "deferred" as const, after_traffic_s: 150.3 };
    render(<IdCard kind="cw" e={e} extra={dmrIds.ids.cw} />);
    const card = screen.getByRole("region", { name: "CW ID" });
    expect(within(card).getByText("Pattern").nextElementSibling?.textContent).toBe(
      "periodic when idle, deferred while busy, 2 min 30 s after traffic",
    );
    cleanup();
    render(<IdCard kind="beacon" e={{ ...dmrStatus.ids.beacon, pattern: "periodic" as const }} />);
    expect(screen.getByText("Pattern").nextElementSibling?.textContent).toBe("periodic");
    cleanup();
    render(<IdCard kind="cw" e={{ ...dmrStatus.ids.cw, pattern: "activity" as const, after_traffic_s: 200 }} />);
    expect(screen.getByText("Pattern").nextElementSibling?.textContent).toBe("after traffic only (3 min 20 s after it ends)");
    cleanup();
    // Learning, or an older server without the field: no row.
    render(<IdCard kind="cw" e={{ ...dmrStatus.ids.cw, pattern: null }} />);
    expect(screen.queryByText("Pattern")).toBeNull();
  });

  it("shows an unmatched CW decode", () => {
    const extra = { ...dmrIds.ids.cw, last_decode: { ts: dmrStatus.now, text: "DE N0CALL", wpm: 18.04, pitch_hz: 812, match: false } };
    render(<IdCard kind="cw" e={dmrStatus.ids.cw} extra={extra} callsign="NZ0P" />);
    expect(screen.getByText(/does not match NZ0P/)).toBeTruthy();
    expect(screen.getByText(/18 wpm · 812 Hz/)).toBeTruthy();
  });
});

describe("Receiver", () => {
  it("shows tuner, effective vs requested gain, bias tee and the RF summary", () => {
    render(<Receiver s={dmrStatus} rf={dmrRf} />);
    const card = screen.getByRole("region", { name: "Receiver" });
    expect(within(card).getByText("R828D")).toBeTruthy();
    expect(within(card).getByText("29.7 dB (set 30 dB)")).toBeTruthy();
    expect(within(card).getByText("Bias tee").nextElementSibling?.textContent).toBe("off");
    expect(within(card).getByText("Last 10 transmissions")).toBeTruthy();
    expect(within(card).getByText("Freq. offset").nextElementSibling?.textContent).toBe("−158 Hz median, p95 +140 Hz");
    expect(within(card).getByText("Level").nextElementSibling?.textContent).toContain("−29.5 dBFS median");
  });

  it("handles AGC, bias tee on, and a server without /rf", () => {
    const s = { ...ysfStatus, sdr: { ...ysfStatus.sdr, gain_requested_db: null, gain_db: null, tuner: null } };
    render(<Receiver s={s} rf={null} />);
    expect(screen.getByText("AGC")).toBeTruthy();
    expect(screen.getByText("Bias tee").nextElementSibling?.textContent).toBe("on");
    expect(screen.getByText(/not reported/)).toBeTruthy();
    expect(screen.getByText("Not available from this server.")).toBeTruthy();
  });
});
