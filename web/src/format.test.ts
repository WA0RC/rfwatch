import { describe, expect, it } from "vitest";
import { fmtAgo, fmtCountdown, fmtDuration, fmtFreq, target, who } from "./format";

describe("format", () => {
  it("frequency", () => {
    expect(fmtFreq(433_650_000)).toBe("433.6500 MHz");
    expect(fmtFreq(145_230_000)).toBe("145.2300 MHz");
  });

  it("durations and ages", () => {
    expect(fmtDuration(45)).toBe("45 s");
    expect(fmtDuration(600)).toBe("10 min");
    expect(fmtDuration(3 * 3600)).toBe("3.0 h");
    expect(fmtAgo(null)).toBe("never");
    expect(fmtAgo(1)).toBe("just now");
    expect(fmtAgo(125)).toBe("2 min ago");
  });

  it("ID countdown", () => {
    expect(fmtCountdown(272)).toBe("in 4:32");
    expect(fmtCountdown(-70)).toBe("1:10 late");
    expect(fmtCountdown(0.4)).toBe("due now");
    expect(fmtCountdown(null)).toBe("not expected");
  });

  it("who and target per mode", () => {
    const base = { ts: "", event: "rf_end", station: "s", mode: "dmr" };
    expect(who({ ...base, src_id: 3192577 })).toBe("3192577");
    expect(target({ ...base, dst_id: 313136, slot: 1 })).toBe("TG 313136 · TS2");
    expect(who({ ...base, mode: "dstar", my: "K1ORY /ID52" })).toBe("K1ORY /ID52");
    expect(target({ ...base, mode: "dstar", ur: "CQCQCQ" })).toBe("CQCQCQ");
    expect(who({ ...base, kind: "cw_id", cw_text: "NZ0P" })).toBe("CW NZ0P");
    expect(who({ ...base, kind: "beacon" })).toBe("—");
  });
});
