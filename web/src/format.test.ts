import { describe, expect, it } from "vitest";
import {
  airDetail,
  fmtAgo,
  fmtCfo,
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

  it("ID countdown and periods", () => {
    expect(fmtCountdown(272)).toBe("in 4:32");
    expect(fmtCountdown(-70)).toBe("1:10 late");
    expect(fmtCountdown(0.4)).toBe("due now");
    expect(fmtCountdown(null)).toBe("not expected");
    expect(fmtPeriod(600)).toBe("10 min");
    expect(fmtPeriod(599.8)).toBe("10 min");
    expect(fmtPeriod(597)).toBe("9 min 57 s");
    expect(fmtPeriod(60)).toBe("60 s");
    expect(fmtPeriod(null)).toBe("–");
  });

  it("who, target and air details per mode", () => {
    const base = { ts: "", event: "rf_end", station: "s", mode: "dmr" };
    expect(who({ ...base, src_id: 3131177 })).toBe("3131177");
    expect(target({ ...base, dst_id: 313136, slot: 1 })).toBe("TG 313136");
    expect(airDetail({ ...base, src_id: 3131177, dst_id: 313136, slot: 1, cc: 1 })).toBe("TS2 · CC1");
    expect(airDetail({ ...base, src_id: 1, slot: 0, cc: 3, crc_err: true })).toBe("TS1 · CC3 · CRC error");
    expect(airDetail({ ...base, kind: "beacon" })).toBe("");
    const ysf = { ...base, mode: "ysf", src: "W0CES", dst: "**********", slot: 0, protocol: "YSF" };
    expect(who(ysf)).toBe("W0CES");
    expect(target(ysf)).toBe("ALL");
    expect(target({ ...ysf, dst: "DG-ID 20" })).toBe("DG-ID 20");
    expect(airDetail(ysf)).toBe("");
    expect(who({ ...base, mode: "dstar", my: "K1ORY /ID52" })).toBe("K1ORY /ID52");
    expect(target({ ...base, mode: "dstar", ur: "CQCQCQ" })).toBe("CQCQCQ");
    expect(airDetail({ ...base, mode: "dstar", my: "K0ABC", rpt1: "WA0RC  B", rpt2: "WA0RC  G" })).toBe("via WA0RC B");
    expect(airDetail({ ...base, mode: "dstar", my: "K0ABC", rpt1: "", crc_err: true })).toBe("CRC error");
    expect(who({ ...base, kind: "cw_id", cw_text: "NZ0P" })).toBe("NZ0P");
    expect(who({ ...base, kind: "beacon" })).toBe("—");
    expect(kindOf({ ...base, kind: "beacon" })).toBe("beacon");
    expect(kindOf({ ...base, event: "call" })).toBe("call");
  });

  it("levels, offsets and gain", () => {
    expect(fmtCfo(-164.7)).toBe("−165 Hz");
    expect(fmtCfo(131.6)).toBe("+132 Hz");
    expect(fmtCfo(0.2)).toBe("0 Hz");
    expect(fmtCfo(null)).toBe("–");
    expect(fmtDbfs(-29.46)).toBe("−29.5 dBFS");
    expect(fmtDbfs(-0.01)).toBe("0.0 dBFS");
    expect(fmtDbfs(null)).toBe("–");
    expect(fmtDb(37.82)).toBe("37.8 dB");
    expect(fmtDb(30)).toBe("30 dB");
    expect(fmtDb(-1.04)).toBe("−1 dB");
    expect(fmtGain(30, 29.7)).toBe("29.7 dB (set 30 dB)");
    expect(fmtGain(49.6, 49.6)).toBe("49.6 dB");
    expect(fmtGain(null, null)).toBe("AGC");
    expect(fmtGain(30, null)).toBe("30 dB set, not applied yet");
  });

  it("shows the whole and the software ppm correction", () => {
    expect(fmtPpm(0, undefined)).toBe("0");
    expect(fmtPpm(-2, 0)).toBe("-2");
    expect(fmtPpm(1, -0.3626)).toBe("+0.6374 ppm (tuner 1, software −0.3626)");
    expect(fmtPpm(0, -0.37)).toBe("−0.3700 ppm (tuner 0, software −0.3700)");
  });
});
