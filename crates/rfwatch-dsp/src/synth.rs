//! Synthetic IQ for tests, demos and the screenshot fixture: FM carriers
//! with optional CW ID keying, or 4FSK digital-voice-like bursts (DMR, YSF), on a
//! noise floor, in any [`IqFormat`]. Deterministic (seeded LCG); every format
//! carries the same signal.
//!
//! [`Synth`] is one channel; [`MultiSynth`] sums several independent channels
//! (own offset, bursts, CW IDs and CFO) into one IQ stream, as one dongle would
//! hear several hotspots (issue #28, `docs/multichannel.md`).

use std::f64::consts::TAU;

use crate::IqFormat;
use crate::cw::keying;

/// One transmission in a synthetic recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Burst {
    /// Start, seconds from the beginning of the recording.
    pub start_s: f64,
    /// Carrier length when `cw` is `None`.
    pub dur_s: f64,
    /// CW text to key (20 wpm, 800 Hz tone); the carrier spans the ID plus 0.3 s each side.
    pub cw: Option<String>,
    /// Frequency error of this transmitter.
    pub cfo_hz: f64,
    /// Peak amplitude (0..1 full scale).
    pub amplitude: f64,
    /// Modulate the carrier with random 4FSK symbols for `dur_s` (ignored with `cw`).
    pub fsk4: Option<Fsk4>,
}

/// Continuous 4FSK, symbols at ±dev/3 and ±dev (DMR: 4800 Bd, 1944 Hz; YSF C4FM: 4800 Bd, 1800 Hz).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fsk4 {
    pub symbol_rate: f64,
    /// Outer deviation in Hz; the inner symbols sit at a third of it.
    pub deviation_hz: f64,
}

impl Fsk4 {
    pub const DMR: Self = Self {
        symbol_rate: 4_800.0,
        deviation_hz: 1_944.0,
    };
    pub const YSF: Self = Self {
        symbol_rate: 4_800.0,
        deviation_hz: 1_800.0,
    };
}

#[derive(Debug, Clone, PartialEq)]
pub struct Synth {
    pub sample_rate: u32,
    /// Channel offset from the tuner centre.
    pub offset_hz: f64,
    pub total_s: f64,
    /// Noise amplitude (uniform, per I and Q).
    pub noise: f64,
    pub seed: u64,
    pub bursts: Vec<Burst>,
}

impl Burst {
    fn span(&self) -> f64 {
        match &self.cw {
            Some(t) => 0.6 + keying(t, 6).len() as f64 * 0.01,
            None => self.dur_s,
        }
    }
}

impl Synth {
    /// Write the recording as cu8 bytes through `sink` in chunks (keeps memory flat).
    pub fn render(&self, sink: impl FnMut(&[u8])) {
        self.render_as(IqFormat::Cu8, sink);
    }

    /// Write the recording in `format` through `sink`, in chunks of whole samples.
    /// Integer formats saturate at their rails like an ADC; cf32 keeps overdrive.
    pub fn render_as(&self, format: IqFormat, sink: impl FnMut(&[u8])) {
        MultiSynth {
            sample_rate: self.sample_rate,
            total_s: self.total_s,
            noise: self.noise,
            seed: self.seed,
            channels: vec![SynthChannel {
                offset_hz: self.offset_hz,
                bursts: self.bursts.clone(),
            }],
        }
        .render_as(format, sink);
    }

    /// A hotspot-like recording: CW ID every `id_every_s`, a few carriers in between.
    #[must_use]
    pub fn hotspot(
        sample_rate: u32,
        offset_hz: f64,
        total_s: f64,
        id_every_s: f64,
        callsign: &str,
    ) -> Self {
        let ch = SynthChannel::hotspot(offset_hz, total_s, id_every_s, callsign, 180.0, 2.0);
        Self {
            sample_rate,
            offset_hz,
            total_s,
            noise: 0.02,
            seed: 7,
            bursts: ch.bursts,
        }
    }
}

/// One channel of a [`MultiSynth`] recording.
#[derive(Debug, Clone, PartialEq)]
pub struct SynthChannel {
    /// Channel offset from the tuner centre.
    pub offset_hz: f64,
    pub bursts: Vec<Burst>,
}

impl SynthChannel {
    /// A hotspot-like channel: CW ID every `id_every_s` starting at `first_s`,
    /// a carrier halfway to the next ID on every other cycle, all with `cfo_hz`.
    #[must_use]
    pub fn hotspot(
        offset_hz: f64,
        total_s: f64,
        id_every_s: f64,
        callsign: &str,
        cfo_hz: f64,
        first_s: f64,
    ) -> Self {
        let mut bursts = Vec::new();
        let mut t = first_s;
        let mut k = 0u32;
        while t + 5.0 < total_s {
            bursts.push(Burst {
                start_s: t,
                dur_s: 0.0,
                cw: Some(callsign.to_string()),
                cfo_hz,
                amplitude: 0.4,
                fsk4: None,
            });
            // A "call" halfway to the next ID on every other cycle.
            let mid = t + id_every_s / 2.0;
            if k.is_multiple_of(2) && mid + 4.0 < total_s {
                bursts.push(Burst {
                    start_s: mid,
                    dur_s: 3.5,
                    cw: None,
                    cfo_hz,
                    amplitude: 0.4,
                    fsk4: None,
                });
            }
            t += id_every_s;
            k += 1;
        }
        Self { offset_hz, bursts }
    }
}

/// Several channels in one IQ stream. Each channel keeps its own oscillator and
/// CW tone phase; at most one burst per channel is on air at a time (the first
/// that covers the instant). Amplitudes add, so keep their sum below 1 to avoid
/// clipping, unless clipping is what the fixture is for.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiSynth {
    pub sample_rate: u32,
    pub total_s: f64,
    /// Noise amplitude (uniform, per I and Q), shared by all channels.
    pub noise: f64,
    pub seed: u64,
    pub channels: Vec<SynthChannel>,
}

/// `--channel` spec for the CLI: `FREQ_HZ[,CALLSIGN[,CFO_HZ[,ID_EVERY_S[,FIRST_S]]]]`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelSpec {
    pub freq_hz: u64,
    pub callsign: Option<String>,
    pub cfo_hz: Option<f64>,
    pub id_every_s: Option<f64>,
    pub first_s: Option<f64>,
}

impl std::str::FromStr for ChannelSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut it = s.split(',').map(str::trim);
        let freq_hz = it
            .next()
            .unwrap_or_default()
            .replace('_', "")
            .parse::<u64>()
            .map_err(|e| format!("channel frequency in {s:?}: {e}"))?;
        let callsign = it.next().filter(|c| !c.is_empty()).map(str::to_string);
        let mut num = |what: &str| -> Result<Option<f64>, String> {
            it.next()
                .filter(|v| !v.is_empty())
                .map(|v| {
                    v.parse::<f64>()
                        .map_err(|e| format!("{what} in {s:?}: {e}"))
                })
                .transpose()
        };
        let cfo_hz = num("CFO")?;
        let id_every_s = num("ID interval")?;
        let first_s = num("first ID time")?;
        Ok(Self {
            freq_hz,
            callsign,
            cfo_hz,
            id_every_s,
            first_s,
        })
    }
}

impl MultiSynth {
    /// Write the recording as cu8 bytes through `sink` in chunks (keeps memory flat).
    pub fn render(&self, sink: impl FnMut(&[u8])) {
        self.render_as(IqFormat::Cu8, sink);
    }

    /// Write the recording in `format` through `sink`, in chunks of whole samples
    /// (integer formats saturate at their rails like an ADC; cf32 keeps overdrive).
    pub fn render_as(&self, format: IqFormat, mut sink: impl FnMut(&[u8])) {
        struct Osc<'a> {
            ch: &'a SynthChannel,
            keys: Vec<Vec<bool>>,
            spans: Vec<f64>,
            phase: f64,
            tone: f64,
            /// 4FSK: current symbol (burst, index), its deviation, and the shaped deviation.
            sym: Option<(usize, u64)>,
            sym_dev: f64,
            shaped: f64,
        }
        let rate = f64::from(self.sample_rate);
        let n = (self.total_s * rate) as u64;
        let mut seed = self.seed.max(1);
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as f64 / f64::from(1u32 << 31)) * 2.0 - 1.0
        };
        let mut oscs: Vec<Osc> = self
            .channels
            .iter()
            .map(|ch| Osc {
                ch,
                keys: ch
                    .bursts
                    .iter()
                    .map(|b| b.cw.as_deref().map_or_else(Vec::new, |t| keying(t, 6)))
                    .collect(),
                spans: ch.bursts.iter().map(Burst::span).collect(),
                phase: 0.0,
                tone: 0.0,
                sym: None,
                sym_dev: 0.0,
                shaped: 0.0,
            })
            .collect();
        // One-pole symbol shaping (~2.4 kHz), standing in for the RRC filter.
        let shape = 1.0 - (-TAU * 2_400.0 / rate).exp();
        let mut buf = Vec::with_capacity(65_536);
        for i in 0..n {
            let t = i as f64 / rate;
            let mut x = (0.0, 0.0);
            for o in &mut oscs {
                let Some((bi, b)) =
                    o.ch.bursts
                        .iter()
                        .enumerate()
                        .find(|(k, b)| t >= b.start_s && t < b.start_s + o.spans[*k])
                else {
                    continue;
                };
                let ct = t - b.start_s - 0.3;
                let key = ct >= 0.0
                    && o.keys[bi]
                        .get((ct / 0.01) as usize)
                        .copied()
                        .unwrap_or(false);
                o.tone += TAU * 800.0 / rate;
                let dev = match (&b.cw, b.fsk4) {
                    (None, Some(fsk)) => {
                        let idx = ((t - b.start_s) * fsk.symbol_rate) as u64;
                        if o.sym != Some((bi, idx)) {
                            o.sym = Some((bi, idx));
                            let level = [-3.0, -1.0, 1.0, 3.0]
                                [((rnd() + 1.0) * 2.0).clamp(0.0, 3.0) as usize];
                            o.sym_dev = level * fsk.deviation_hz / 3.0;
                        }
                        o.shaped += shape * (o.sym_dev - o.shaped);
                        o.shaped
                    }
                    _ if key => 1_500.0 * o.tone.sin(),
                    _ => 0.0,
                };
                o.phase = (o.phase + TAU * (o.ch.offset_hz + b.cfo_hz + dev) / rate) % TAU;
                x.0 += b.amplitude * o.phase.cos();
                x.1 += b.amplitude * o.phase.sin();
            }
            for v in [x.0 + self.noise * rnd(), x.1 + self.noise * rnd()] {
                format.encode(v, &mut buf);
            }
            if buf.len() >= 65_536 {
                sink(&buf);
                buf.clear();
            }
        }
        if !buf.is_empty() {
            sink(&buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_expected_length_deterministically() {
        let s = Synth::hotspot(240_000, 50_000.0, 1.0, 30.0, "NZ0P");
        let mut a = Vec::new();
        s.render(|b| a.extend_from_slice(b));
        assert_eq!(a.len(), 480_000);
        let mut b = Vec::new();
        s.render(|c| b.extend_from_slice(c));
        assert_eq!(a, b);
        for f in IqFormat::ALL {
            let mut n = 0;
            s.render_as(f, |c| {
                assert_eq!(c.len() % f.bytes_per_sample(), 0);
                n += c.len();
            });
            assert_eq!(n, 240_000 * f.bytes_per_sample(), "{f}");
        }
    }

    /// The same synthetic signal in every format gives the same events (CW text,
    /// carriers, CFO) and comparable clip counts.
    #[test]
    fn every_format_gives_the_same_events() {
        let burst = |start_s, dur_s, cw: Option<&str>, amplitude| Burst {
            start_s,
            dur_s,
            cw: cw.map(str::to_string),
            fsk4: None,
            cfo_hz: 180.0,
            amplitude,
        };
        let s = Synth {
            sample_rate: 240_000,
            offset_hz: 50_000.0,
            total_s: 11.0,
            noise: 0.02,
            seed: 3,
            bursts: vec![
                // CW ID: 1.0-5.5 s.
                burst(1.0, 0.0, Some("NZ0P"), 0.4),
                burst(6.0, 1.5, None, 0.4),
                // Overdriven: exercises each format's clip threshold.
                burst(8.5, 1.0, None, 1.2),
            ],
        };
        let cfg = crate::ReceiverConfig {
            sample_rate: 240_000,
            offset_hz: 50_000.0,
            bandwidth_hz: 12_500,
            squelch_db: 10.0,
            hang_ms: 300,
            cw: true,
            cw_pitch_hz: None,
        };
        let mut results = Vec::new();
        for f in IqFormat::ALL {
            let mut rx = crate::Receiver::new(&cfg);
            let mut events = Vec::new();
            s.render_as(f, |c| events.extend(rx.process(f, c).events));
            let cw: Vec<String> = events
                .iter()
                .filter_map(|e| match e {
                    crate::RxEvent::CwId { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect();
            let cfos: Vec<f32> = events
                .iter()
                .filter_map(|e| match e {
                    crate::RxEvent::CarrierEnd { cfo_hz, .. } => Some(cfo_hz.unwrap_or(f32::NAN)),
                    _ => None,
                })
                .collect();
            assert_eq!(cw, ["NZ0P"], "{f}: {events:?}");
            assert_eq!(cfos.len(), 3, "{f}: {events:?}");
            for c in &cfos {
                assert!((c - 180.0).abs() < 5.0, "{f}: cfo {c}");
            }
            let st = rx.stats();
            assert_eq!(st.samples, 11 * 240_000, "{f}");
            results.push((f, st.clipped));
        }
        // Clipping only in the 1 s overdriven burst (480k components); every format
        // counts about the same share (|cos| >= ~0.83 of a 1.2 amplitude carrier).
        let base = results[0].1 as f64;
        assert!(base > 100_000.0 && base < 300_000.0, "{results:?}");
        for (f, c) in &results {
            assert!((*c as f64 / base - 1.0).abs() < 0.05, "{f}: {results:?}");
        }
    }

    #[test]
    fn single_channel_render_equals_one_channel_multi() {
        let s = Synth::hotspot(240_000, -30_000.0, 3.0, 10.0, "NZ0P");
        let mut a = Vec::new();
        s.render(|b| a.extend_from_slice(b));
        let m = MultiSynth {
            sample_rate: 240_000,
            total_s: 3.0,
            noise: 0.02,
            seed: 7,
            channels: vec![SynthChannel::hotspot(
                -30_000.0, 3.0, 10.0, "NZ0P", 180.0, 2.0,
            )],
        };
        let mut b = Vec::new();
        m.render(|c| b.extend_from_slice(c));
        assert_eq!(a, b);
    }

    #[test]
    fn channel_spec_parses() {
        let c: ChannelSpec = "438_650_000,NZ0P,-120,600".parse().unwrap();
        assert_eq!(c.freq_hz, 438_650_000);
        assert_eq!(c.callsign.as_deref(), Some("NZ0P"));
        assert_eq!(c.cfo_hz, Some(-120.0));
        assert_eq!(c.id_every_s, Some(600.0));
        assert_eq!(c.first_s, None);
        let c: ChannelSpec = "438750000".parse().unwrap();
        assert_eq!((c.callsign, c.cfo_hz), (None, None));
        assert!("438.75MHz".parse::<ChannelSpec>().is_err());
        assert!("438750000,NZ0P,x".parse::<ChannelSpec>().is_err());
    }

    const RATE: u32 = 240_000;
    const HALF_BW: f64 = 6_250.0;
    /// Three channels: one far away, two on adjacent 25 kHz channels.
    const OFFSETS: [f64; 3] = [-75_000.0, 50_000.0, 75_000.0];

    fn burst(start_s: f64, dur_s: f64, cw: Option<&str>, cfo_hz: f64) -> Burst {
        Burst {
            start_s,
            dur_s,
            cw: cw.map(str::to_string),
            cfo_hz,
            amplitude: 0.3,
            fsk4: None,
        }
    }

    fn fft(buf: &mut [num_complex::Complex<f64>]) {
        let size = buf.len();
        assert!(size.is_power_of_two());
        let mut rev = 0;
        for i in 1..size {
            let mut bit = size >> 1;
            while rev & bit != 0 {
                rev ^= bit;
                bit >>= 1;
            }
            rev |= bit;
            if i < rev {
                buf.swap(i, rev);
            }
        }
        let mut len = 2;
        while len <= size {
            let root = num_complex::Complex::from_polar(1.0, -TAU / len as f64);
            for chunk in buf.chunks_mut(len) {
                let mut twiddle = num_complex::Complex::new(1.0, 0.0);
                for k in 0..len / 2 {
                    let (lo, hi) = (chunk[k], chunk[k + len / 2] * twiddle);
                    chunk[k] = lo + hi;
                    chunk[k + len / 2] = lo - hi;
                    twiddle *= root;
                }
            }
            len <<= 1;
        }
    }

    /// Hann-windowed power spectrum of 65536 samples starting at `from_s`;
    /// returns (bin frequency in Hz, power) pairs.
    fn spectrum(m: &MultiSynth, from_s: f64) -> Vec<(f64, f64)> {
        let mut bytes = Vec::new();
        m.render(|b| bytes.extend_from_slice(b));
        let n = 1usize << 16;
        let skip = (from_s * f64::from(RATE)) as usize;
        let mut iq = Vec::new();
        IqFormat::Cu8.to_iq(&bytes[2 * skip..2 * (skip + n)], &mut iq);
        let mut x: Vec<num_complex::Complex<f64>> = iq
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let w = 0.5 - 0.5 * (TAU * i as f64 / n as f64).cos();
                num_complex::Complex::new(f64::from(s.re) * w, f64::from(s.im) * w)
            })
            .collect();
        fft(&mut x);
        let df = f64::from(RATE) / n as f64;
        x.iter()
            .enumerate()
            .map(|(k, v)| {
                let f = if k < n / 2 {
                    k as f64
                } else {
                    k as f64 - n as f64
                } * df;
                (f, v.norm_sqr())
            })
            .collect()
    }

    fn band(spec: &[(f64, f64)], centre: f64) -> f64 {
        spec.iter()
            .filter(|(f, _)| (f - centre).abs() <= HALF_BW)
            .map(|(_, p)| p)
            .sum()
    }

    #[test]
    fn each_channel_energy_stays_in_its_band() {
        // All three on air together: a keyed CW ID, two plain carriers, each with its own CFO.
        let m = MultiSynth {
            sample_rate: RATE,
            total_s: 1.0,
            noise: 0.02,
            seed: 3,
            channels: vec![
                SynthChannel {
                    offset_hz: OFFSETS[0],
                    bursts: vec![burst(0.0, 0.0, Some("NZ0P"), -120.0)],
                },
                SynthChannel {
                    offset_hz: OFFSETS[1],
                    bursts: vec![burst(0.0, 1.0, None, -95.0)],
                },
                SynthChannel {
                    offset_hz: OFFSETS[2],
                    bursts: vec![burst(0.0, 0.0, Some("N0CALL"), -190.0)],
                },
            ],
        };
        let spec = spectrum(&m, 0.35);
        let total: f64 = spec.iter().map(|(_, p)| p).sum();
        let bands: Vec<f64> = OFFSETS.iter().map(|&o| band(&spec, o)).collect();
        let inside: f64 = bands.iter().sum();
        assert!(
            inside / total > 0.98,
            "only {:.4} of the energy in band",
            inside / total
        );
        for (o, e) in OFFSETS.iter().zip(&bands) {
            let share = e / total;
            assert!(
                (0.29..=0.37).contains(&share),
                "channel at {o} Hz holds {share:.3}"
            );
        }
        // The plain carrier's peak sits at offset + CFO (bin width 3.7 Hz).
        let peak = spec
            .iter()
            .filter(|(f, _)| (f - OFFSETS[1]).abs() <= HALF_BW)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert!(
            (peak.0 - (OFFSETS[1] - 95.0)).abs() < 8.0,
            "peak at {}",
            peak.0
        );

        // Silence the middle channel: its band sees only noise, not its 25 kHz neighbour.
        let mut quiet = m.clone();
        quiet.channels[1].bursts.clear();
        let spec = spectrum(&quiet, 0.35);
        let leak = band(&spec, OFFSETS[1]) / band(&spec, OFFSETS[2]);
        assert!(
            leak < 1e-3,
            "adjacent-channel leakage {:.1} dB",
            10.0 * leak.log10()
        );
    }

    #[test]
    fn receivers_see_only_their_own_channel() {
        use crate::receiver::{Receiver, ReceiverConfig, RxEvent};
        // Staggered and overlapping, as on the test bed: CW IDs on 0 and 2, a carrier on 1.
        let chans = [
            (Some("NZ0P"), -120.0, 2.0, 0.0),
            (None, -95.0, 2.5, 3.0),
            (Some("N0CALL"), -190.0, 3.0, 0.0),
        ];
        let m = MultiSynth {
            sample_rate: RATE,
            total_s: 11.0,
            noise: 0.02,
            seed: 11,
            channels: OFFSETS
                .iter()
                .zip(&chans)
                .map(|(&offset_hz, &(cw, cfo, start, dur))| SynthChannel {
                    offset_hz,
                    bursts: vec![burst(start, dur, cw, cfo)],
                })
                .collect(),
        };
        for ch in &m.channels {
            assert!(ch.bursts[0].start_s + ch.bursts[0].span() + 2.0 < m.total_s);
        }
        let mut bytes = Vec::new();
        m.render(|b| bytes.extend_from_slice(b));
        for (&offset_hz, &(cw, cfo, _, _)) in OFFSETS.iter().zip(&chans) {
            let mut rx = Receiver::new(&ReceiverConfig {
                sample_rate: RATE,
                offset_hz,
                bandwidth_hz: 12_500,
                squelch_db: 10.0,
                hang_ms: 400,
                cw: true,
                cw_pitch_hz: None,
            });
            let mut events = Vec::new();
            for c in bytes.chunks(32_768) {
                events.extend(rx.process(IqFormat::Cu8, c).events);
            }
            let ends: Vec<f32> = events
                .iter()
                .filter_map(|e| match e {
                    RxEvent::CarrierEnd { cfo_hz, .. } => *cfo_hz,
                    _ => None,
                })
                .collect();
            let ids: Vec<&str> = events
                .iter()
                .filter_map(|e| match e {
                    RxEvent::CwId { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(ends.len(), 1, "channel {offset_hz}: {events:?}");
            assert!(
                (f64::from(ends[0]) - cfo).abs() < 15.0,
                "channel {offset_hz}: CFO {} vs {cfo}",
                ends[0]
            );
            assert_eq!(
                ids,
                cw.into_iter().collect::<Vec<_>>(),
                "channel {offset_hz}"
            );
        }
    }
}
