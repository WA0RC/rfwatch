# Decisions

| # | Topic | Decision | Why |
|---|---|---|---|
| 1 | Stack | Rust backend + Preact web UI, on the FerroSpot scaffold (Derek, 2026-12-19) | Low CPU on SBCs and the Wyse; one house style with FerroSpot (CI, image, gates) |
| 2 | Repo | `WA0RC/rfwatch`, a club project (Derek, 2026-12-19) | Club station tooling; members can contribute |
| 3 | Hardware | Nooelec NESDR SMArt (RTL2832U + R820T2, 0.5 ppm TCXO), one per channel (Derek, 2026-12-19) | Stable enough to read transmitter drift; cheap |
| 4 | Receive only | No TX path in v1; interrogation (D-Star `I`/`E` from a duplex hat) needs its own decision, including the Part 97 automatic-control review | Keep the monitor passive and unquestionably legal; transmitting is a different product |
| 5 | Decoder | DSD-neo as a child process, fed 48 kHz discriminator audio over UDP; events read from its NDJSON API. digiham rejected (its README lists D-Star as planned) | DSD-neo decodes DMR BS/MS, D-Star, YSF, M17 and has a machine API; feeding audio lets RFWatch keep the IQ for its own measurements |
| 6 | Who owns the dongle | RFWatch (through `rtl_tcp`), not DSD-neo | Power, clipping, CFO, CW detection and IQ replay need the raw samples. If decoding from our audio turns out worse than DSD-neo's own RTL input, revisit (DSD-neo owning the dongle, losing CW detection) |
| 7 | Supervision | `rfwatch` supervises `rtl_tcp` and DSD-neo itself; `tini` as PID 1; no s6 | Two helpers with arguments derived from the same config; one supervisor is simpler than s6 for this and keeps the image small |
| 8 | OTLP client | Minimal HTTP/1.1 POST with OTLP JSON over plain TCP; no TLS | The collector (Alloy) runs on the same host/LAN; avoids pulling a TLS and HTTP client stack in |
| 9 | Event schema | Flat JSON, `dstar-rf` names where they overlap (`my`, `ur`, `dur`), D-Star callsigns as `my`/`ur`, other modes `src`/`dst` | Existing station LogQL and "last heard" unions can include RFWatch with few changes |
| 10 | Upstream pins | DSD-neo and mbelib-neo as git submodules; mbelib-neo at the commit DSD-neo pins; pffft-neo fetched by mbelib-neo's CMake with its SHA-512 check | Dependabot bumps submodules; GPL corresponding source; verified download |
| 11 | ID learning | Median of regular gaps (within ±20 % of the overall median), tolerance max(3×MAD, grace), confidence from the share of regular gaps and sample count; overdue only at confidence ≥ 0.6 | Robust to a missed ID or a duplicate report; no paging on a guess |
| 12 | Tracking | GitHub issues with phase milestones; this file for decisions | Derek's standard for app repos |
| 13 | AGENTS.md | Agent rules live in `docs/methodology.md` until AGENTS.md is written (that write needs Derek at the screen) | Protected-file write needs his click |
| 14 | Portable DSD-neo build | `-DDSD_ENABLE_NATIVE=OFF -DMBELIB_ENABLE_NATIVE=OFF`, checked in CMakeCache at build time (Hermes, delegated by Derek, 2026-12-19) | Upstream defaults tune for the build CPU; the emulated arm64 build ran SIGILL on the Pi 5 and the amd64 build risks the Wyse 5070 (no AVX). The images must run on any CPU of their architecture |
| 15 | css-what override | `overrides: {"css-select": {"css-what": "^8.1.0"}}` in `web/package.json` (Hermes, delegated by Derek, 2026-12-19) | The patched css-what (>= 8.1.0) is out of reach upstream: `@preact/preset-vite` → `vite-prerender-plugin` → `node-html-parser@6` → `css-select@5` pins `css-what@^6`. css-select 5.2.2 only uses `parse`, `isTraversal`, `SelectorType` and `AttributeAction`, unchanged in 8.x, and Node 26 loads the ESM-only package via `require`. Build-time only. Drop the override when vite-prerender-plugin moves to node-html-parser 7+ |
| 17 | Several channels per dongle | Amends FR-1 and the out-of-scope line: one instance owns one RTL-SDR and watches one or more fixed channels inside its span (`[[channel]]` list; a single `[channel]` stays valid). Plan rules: `abs(offset) + bw/2 ≤ 0.375·sample_rate`, nearest edge ≥ `bw` from DC, spacing ≥ `(bw_a + bw_b)/2 + 12.5 kHz`, IQ-image warning; one DSD-neo child per digital channel; `channel` label on per-channel events and metrics, none renamed; N mixer + decimator chains first, shared front end or channeliser only if measurements need it. Design: `docs/multichannel.md` (Hermes, delegated by Derek, 2026-12-19) | FerroSpot's test bed (#28) puts several hotspots in one 300 kHz segment; one dongle gives an independent check of all of them. About 63 M MAC/s per channel at 2.4 MS/s keeps five channels well inside a Pi core; per-channel chains reuse the tested receiver |
| 18 | CW plausibility | A CW decode becomes a `cw_id` event and `rf_end.kind = cw_id` only if it passes a narrowband tone test per block (tone bin ≥ 25× the off-tone bank bins) and message checks: 5-45 wpm, ≥ 3 characters, auto pitch not on a band edge and stable, Morse timing. Implausible decodes emit no event (debug log only). Plausible but unmatched CW stays `cw_id` with `match` / `cw_match` false and does not feed the ID learner (Hermes, delegated by Derek, 2026-12-19) | Real RF: DMR (438.650) and YSF (438.750) voice decoded as "E E" at 120 wpm, pitch 400 / 1250 Hz. Unmatched-but-plausible CW is still evidence of a CW ID (another station, a garbled callsign) worth seeing; noise is not |

## Open

| Topic | Options | Notes |
|---|---|---|
| Home test-bed placement | Dongles on Unraid USB, or a small host next to the rigs | Depends on where the rigs sit; Unraid is the central observability host |
| LTE telemetry budget (WA0RC) | Keep 300 MB/month, or raise it | Measure RFWatch's volume at home first |
| Ground-truth correlation (FR-16) | FerroSpot SSE, Loki query, BrandMeister API | Phase 3 |
