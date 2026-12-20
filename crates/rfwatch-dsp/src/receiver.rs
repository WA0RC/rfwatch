//! One channel's receiver: IQ bytes in, audio + carrier/CW events out.
//!
//! [`Receiver`] is the per-channel part (mixer, decimator chain, power, carrier,
//! discriminator, CFO, CW). [`MultiReceiver`] is the shared front for several
//! channels on one IQ stream (`docs/multichannel.md` section 3): it converts each
//! chunk once, counts clipping once, and fans the samples out to every channel.

use crate::carrier::{CarrierDetector, CarrierEdge};
use crate::cw::{CwMessage, MorseDecoder, TONE_BLOCK, ToneDetector};
use crate::filter::{DecimationChain, Mixer};
use crate::fm::{Discriminator, hz_to_s16};
use crate::{C32, IqFormat, power_dbfs};

/// Channel sample rate after decimation (also the decoder's audio rate).
pub const CHANNEL_RATE: u32 = 48_000;
/// Power/carrier block: 10 ms.
pub const BLOCK: usize = 480;
const BLOCK_S: f64 = BLOCK as f64 / CHANNEL_RATE as f64;

#[derive(Debug, Clone, PartialEq)]
pub struct ReceiverConfig {
    pub sample_rate: u32,
    /// Channel frequency minus tuner centre frequency.
    pub offset_hz: f64,
    pub bandwidth_hz: u32,
    pub squelch_db: f32,
    pub hang_ms: u32,
    pub cw: bool,
    pub cw_pitch_hz: Option<f32>,
}

/// Times are seconds of stream time (samples / rate) since the receiver started.
#[derive(Debug, Clone, PartialEq)]
pub enum RxEvent {
    CarrierStart {
        t_s: f64,
        rssi_dbfs: f32,
    },
    CarrierEnd {
        t_start_s: f64,
        t_end_s: f64,
        peak_dbfs: f32,
        mean_dbfs: f32,
        floor_dbfs: f32,
        cfo_hz: Option<f32>,
    },
    CwId {
        t_s: f64,
        dur_s: f32,
        text: String,
        wpm: f32,
        pitch_hz: f32,
    },
    /// A Morse decode that failed the plausibility checks (digital modulation, noise):
    /// not a CW ID, reported for debug logging only.
    CwRejected {
        t_s: f64,
        text: String,
        wpm: f32,
        pitch_hz: f32,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RxOutput {
    /// Discriminator audio at 48 kHz, s16 (for the digital decoder).
    pub audio: Vec<i16>,
    pub events: Vec<RxEvent>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RxStats {
    pub samples: u64,
    pub clipped: u64,
    pub floor_dbfs: Option<f32>,
    pub power_dbfs: f32,
    pub carrier: bool,
    /// Mean frequency offset of the current carrier so far.
    pub cfo_hz: Option<f32>,
    pub stream_s: f64,
}

#[derive(Debug)]
pub struct Receiver {
    mixer: Mixer,
    chain: DecimationChain,
    disc: Discriminator,
    carrier: CarrierDetector,
    tone: Option<ToneDetector>,
    morse: MorseDecoder,
    pending: Vec<C32>,
    pending_hz: Vec<f32>,
    blocks: u64,
    cfo: (f64, u64),
    stats: RxStats,
    iq: Vec<C32>,
    mixed: Vec<C32>,
    chan: Vec<C32>,
    hz: Vec<f32>,
}

impl Receiver {
    #[must_use]
    pub fn new(cfg: &ReceiverConfig) -> Self {
        Self {
            mixer: Mixer::new(cfg.offset_hz, f64::from(cfg.sample_rate)),
            chain: DecimationChain::new(cfg.sample_rate, CHANNEL_RATE, cfg.bandwidth_hz),
            disc: Discriminator::new(CHANNEL_RATE as f32),
            carrier: CarrierDetector::new(cfg.squelch_db, cfg.hang_ms, BLOCK_S as f32),
            tone: cfg.cw.then(|| ToneDetector::new(cfg.cw_pitch_hz)),
            morse: MorseDecoder::new(),
            pending: Vec::new(),
            pending_hz: Vec::new(),
            blocks: 0,
            cfo: (0.0, 0),
            stats: RxStats::default(),
            iq: Vec::new(),
            mixed: Vec::new(),
            chan: Vec::new(),
            hz: Vec::new(),
        }
    }

    /// Multiply-accumulates per input sample: mixer (one complex multiply, 4 MACs,
    /// plus the oscillator's own 4) and the decimator chain.
    #[must_use]
    pub fn macs_per_input_sample(&self) -> f64 {
        8.0 + self.chain.macs_per_input_sample()
    }

    #[must_use]
    pub fn stats(&self) -> RxStats {
        self.stats.clone()
    }

    /// Process raw IQ bytes in `format` (whole samples; a trailing partial sample is ignored).
    pub fn process(&mut self, format: IqFormat, bytes: &[u8]) -> RxOutput {
        self.stats.clipped += format.count_clipped(bytes) as u64;
        let mut iq = std::mem::take(&mut self.iq);
        iq.clear();
        format.to_iq(bytes, &mut iq);
        let out = self.process_iq(&iq);
        self.iq = iq;
        out
    }

    /// Process complex samples already converted by a shared front end
    /// ([`MultiReceiver`]); `iq` is left untouched.
    pub fn process_iq(&mut self, iq: &[C32]) -> RxOutput {
        self.stats.samples += iq.len() as u64;
        self.mixer.process_into(iq, &mut self.mixed);
        self.chan.clear();
        self.chain.process(&self.mixed, &mut self.chan);
        self.hz.clear();
        self.disc.process(&self.chan, &mut self.hz);

        let mut out = RxOutput {
            audio: hz_to_s16(&self.hz),
            events: Vec::new(),
        };

        // Channel and discriminator samples stay aligned; carry partial blocks over.
        self.pending.extend_from_slice(&self.chan);
        self.pending_hz.extend_from_slice(&self.hz);
        let n_blocks = self.pending.len() / BLOCK;
        let pending = std::mem::take(&mut self.pending);
        let pending_hz = std::mem::take(&mut self.pending_hz);
        for i in 0..n_blocks {
            let r = i * BLOCK..(i + 1) * BLOCK;
            self.block(&pending[r.clone()], &pending_hz[r], &mut out.events);
        }
        self.pending = pending[n_blocks * BLOCK..].to_vec();
        self.pending_hz = pending_hz[n_blocks * BLOCK..].to_vec();
        self.stats.stream_s = self.blocks as f64 * BLOCK_S;
        out
    }

    fn block(&mut self, block: &[C32], hz: &[f32], events: &mut Vec<RxEvent>) {
        self.blocks += 1;
        let p = power_dbfs(block);
        self.stats.power_dbfs = p;
        let edge = self.carrier.push(p);
        self.stats.floor_dbfs = self.carrier.floor_db();
        match edge {
            Some(CarrierEdge::Start { start_block }) => {
                self.cfo = (0.0, 0);
                events.push(RxEvent::CarrierStart {
                    t_s: start_block as f64 * BLOCK_S,
                    rssi_dbfs: p,
                });
            }
            Some(CarrierEdge::End {
                start_block,
                end_block,
                peak_db,
                mean_db,
                floor_db,
            }) => {
                if let Some(m) = self.morse.flush() {
                    events.push(self.cw_event(&m));
                }
                let cfo = (self.cfo.1 > 0).then(|| (self.cfo.0 / self.cfo.1 as f64) as f32);
                events.push(RxEvent::CarrierEnd {
                    t_start_s: start_block as f64 * BLOCK_S,
                    t_end_s: (end_block + 1) as f64 * BLOCK_S,
                    peak_dbfs: peak_db,
                    mean_dbfs: mean_db,
                    floor_dbfs: floor_db,
                    cfo_hz: cfo,
                });
            }
            None => {}
        }
        self.stats.carrier = self.carrier.active();
        if self.stats.carrier && !hz.is_empty() {
            // Only blocks with signal: hang-time noise would pull the mean toward 0.
            if self.carrier.above() {
                self.cfo.0 += hz.iter().map(|&h| f64::from(h)).sum::<f64>();
                self.cfo.1 += hz.len() as u64;
                self.stats.cfo_hz = Some((self.cfo.0 / self.cfo.1 as f64) as f32);
            }
            if let Some(det) = &self.tone {
                // Decimate 48 kHz -> 8 kHz by averaging six samples.
                let x: Vec<f32> = hz
                    .as_chunks::<6>()
                    .0
                    .iter()
                    .map(|c| c.iter().sum::<f32>() / 6.0)
                    .collect();
                debug_assert_eq!(x.len(), TONE_BLOCK);
                let tb = det.block(&x);
                if let Some(m) = self.morse.push(tb) {
                    events.push(self.cw_event(&m));
                }
            }
        } else if !self.stats.carrier {
            self.stats.cfo_hz = None;
            if let Some(m) = self.morse.gap(1) {
                events.push(self.cw_event(&m));
            }
        }
    }

    /// A plausible message becomes `CwId`, anything else `CwRejected`.
    /// The Morse decoder sees exactly one push or gap per receiver block, so its
    /// block numbers are receiver blocks.
    fn cw_event(&self, m: &CwMessage) -> RxEvent {
        let auto = self.tone.as_ref().is_some_and(ToneDetector::auto_pitch);
        let t_s = m.start_block as f64 * BLOCK_S;
        match m.check(auto) {
            Ok(()) => RxEvent::CwId {
                t_s,
                dur_s: m.dur_s,
                text: m.text.clone(),
                wpm: m.wpm,
                pitch_hz: m.pitch_hz,
            },
            Err(r) => RxEvent::CwRejected {
                t_s,
                text: m.text.clone(),
                wpm: m.wpm,
                pitch_hz: m.pitch_hz,
                reason: r.as_str(),
            },
        }
    }
}

/// Several channels on one IQ stream: one conversion and one clip count per
/// chunk, then one [`Receiver`] per channel, all on the caller's thread.
#[derive(Debug)]
pub struct MultiReceiver {
    receivers: Vec<Receiver>,
    iq: Vec<C32>,
    samples: u64,
    clipped: u64,
}

impl MultiReceiver {
    #[must_use]
    pub fn new(cfgs: &[ReceiverConfig]) -> Self {
        Self {
            receivers: cfgs.iter().map(Receiver::new).collect(),
            iq: Vec::new(),
            samples: 0,
            clipped: 0,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.receivers.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.receivers.is_empty()
    }

    /// One output per channel, in config order.
    pub fn process(&mut self, format: IqFormat, bytes: &[u8]) -> Vec<RxOutput> {
        self.clipped += format.count_clipped(bytes) as u64;
        self.iq.clear();
        format.to_iq(bytes, &mut self.iq);
        self.samples += self.iq.len() as u64;
        let iq = &self.iq;
        self.receivers
            .iter_mut()
            .map(|r| r.process_iq(iq))
            .collect()
    }

    /// Channel `i`'s stats; `samples` and `clipped` are the stream's (shared by all).
    #[must_use]
    pub fn stats(&self, i: usize) -> RxStats {
        RxStats {
            samples: self.samples,
            clipped: self.clipped,
            ..self.receivers[i].stats()
        }
    }

    /// Every channel's stats, in config order.
    #[must_use]
    pub fn all_stats(&self) -> Vec<RxStats> {
        (0..self.receivers.len()).map(|i| self.stats(i)).collect()
    }

    /// Multiply-accumulates per input sample over all channels.
    #[must_use]
    pub fn macs_per_input_sample(&self) -> f64 {
        self.receivers
            .iter()
            .map(Receiver::macs_per_input_sample)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cw::keying;
    use rand::{Rng, SeedableRng, rngs::SmallRng};

    const RATE: u32 = 240_000;
    const OFFSET: f64 = 50_000.0;

    /// Synthesize cu8 IQ: `lead` s of noise, then an FM carrier at `OFFSET + cfo`
    /// keyed with CW `text` (800 Hz tone, 1.5 kHz deviation), then `tail` s of noise.
    fn synth(text: &str, cfo: f64, lead: f64, tail: f64) -> Vec<u8> {
        let mut rng = SmallRng::seed_from_u64(7);
        let keys = keying(text, 6); // 10 ms blocks -> 60 ms dot = 20 wpm
        let pre = 0.3; // carrier up before and after the ID
        let carrier_s = pre + keys.len() as f64 * 0.01 + pre;
        let total = lead + carrier_s + tail;
        let n = (total * f64::from(RATE)) as usize;
        let mut phase = 0.0f64;
        let mut tone_phase = 0.0f64;
        let mut out = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f64 / f64::from(RATE);
            let mut x = (0.0, 0.0);
            if t >= lead && t < lead + carrier_s {
                let ct = t - lead - pre;
                let key = ct >= 0.0 && keys.get((ct / 0.01) as usize).copied().unwrap_or(false);
                tone_phase += std::f64::consts::TAU * 800.0 / f64::from(RATE);
                let dev = if key { 1_500.0 * tone_phase.sin() } else { 0.0 };
                phase += std::f64::consts::TAU * (OFFSET + cfo + dev) / f64::from(RATE);
                x = (0.5 * phase.cos(), 0.5 * phase.sin());
            }
            let ni: f64 = rng.random_range(-0.02..0.02);
            let nq: f64 = rng.random_range(-0.02..0.02);
            for v in [x.0 + ni, x.1 + nq] {
                out.push((v * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8);
            }
        }
        out
    }

    fn cfg() -> ReceiverConfig {
        ReceiverConfig {
            sample_rate: RATE,
            offset_hz: OFFSET,
            bandwidth_hz: 12_500,
            squelch_db: 10.0,
            hang_ms: 300,
            cw: true,
            cw_pitch_hz: None,
        }
    }

    #[test]
    fn carrier_cw_id_and_cfo_end_to_end() {
        let iq = synth("NZ0P", 250.0, 1.0, 1.0);
        let mut rx = Receiver::new(&cfg());
        let mut events = Vec::new();
        let mut audio = 0;
        for chunk in iq.chunks(16_384) {
            let o = rx.process(IqFormat::Cu8, chunk);
            audio += o.audio.len();
            events.extend(o.events);
        }
        assert!(
            (audio as i64 - (iq.len() / 2 / 5) as i64).abs() <= 1,
            "audio samples {audio}"
        );
        let starts: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, RxEvent::CarrierStart { .. }))
            .collect();
        assert_eq!(starts.len(), 1, "{events:?}");
        let RxEvent::CarrierStart { t_s, .. } = starts[0] else {
            unreachable!()
        };
        assert!((t_s - 1.0).abs() < 0.03, "start {t_s}");

        let cw: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                RxEvent::CwId {
                    text,
                    wpm,
                    pitch_hz,
                    t_s,
                    ..
                } => Some((text.clone(), *wpm, *pitch_hz, *t_s)),
                _ => None,
            })
            .collect();
        assert_eq!(cw.len(), 1, "{events:?}");
        assert_eq!(cw[0].0, "NZ0P");
        assert!((cw[0].1 - 20.0).abs() < 2.0, "wpm {}", cw[0].1);
        assert!((cw[0].2 - 800.0).abs() <= 50.0, "pitch {}", cw[0].2);
        assert!((cw[0].3 - 1.3).abs() < 0.05, "cw start {}", cw[0].3);

        let end = events.iter().find_map(|e| match e {
            RxEvent::CarrierEnd {
                t_start_s,
                t_end_s,
                cfo_hz,
                peak_dbfs,
                floor_dbfs,
                ..
            } => Some((*t_start_s, *t_end_s, *cfo_hz, *peak_dbfs, *floor_dbfs)),
            _ => None,
        });
        let (s, e, cfo, peak, floor) = end.expect("carrier end");
        let dur = e - s;
        let expect = 0.6 + keying("NZ0P", 6).len() as f64 * 0.01;
        assert!((dur - expect).abs() < 0.05, "dur {dur} vs {expect}");
        let cfo = cfo.expect("cfo");
        assert!((cfo - 250.0).abs() < 5.0, "cfo {cfo}");
        assert!(peak - floor > 20.0, "snr {}", peak - floor);
        assert_eq!(rx.stats().clipped, 0);
        assert!(!rx.stats().carrier);
    }

    #[test]
    fn plain_carrier_has_no_cw() {
        let iq = synth("", -400.0, 1.0, 1.0);
        let mut rx = Receiver::new(&cfg());
        let events: Vec<_> = iq
            .chunks(10_000)
            .flat_map(|c| rx.process(IqFormat::Cu8, c).events)
            .collect();
        assert!(
            events.iter().all(|e| !matches!(e, RxEvent::CwId { .. })),
            "{events:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RxEvent::CarrierEnd { .. }))
                .count(),
            1
        );
    }

    /// Real RF from the DMR (438.650) and YSF (438.750) hotspots decoded voice
    /// traffic as CW "E E" at 120 wpm with the pitch at a band edge. Continuous
    /// 4FSK at 4800 Bd must never produce a CW ID, and a real ID after it still must.
    #[test]
    fn fsk4_digital_voice_is_not_cw() {
        use crate::synth::{Burst, Fsk4, Synth};
        for (mode, fsk) in [("dmr", Fsk4::DMR), ("ysf", Fsk4::YSF)] {
            for pitch in [None, Some(800.0)] {
                let s = Synth {
                    sample_rate: RATE,
                    offset_hz: OFFSET,
                    total_s: 16.0,
                    noise: 0.02,
                    seed: 3,
                    bursts: vec![
                        Burst {
                            start_s: 0.5,
                            dur_s: 9.0,
                            cw: None,
                            cfo_hz: -167.0,
                            amplitude: 0.4,
                            fsk4: Some(fsk),
                        },
                        Burst {
                            start_s: 11.0,
                            dur_s: 0.0,
                            cw: Some("NZ0P".into()),
                            cfo_hz: -167.0,
                            amplitude: 0.4,
                            fsk4: None,
                        },
                    ],
                };
                let mut rx = Receiver::new(&ReceiverConfig {
                    cw_pitch_hz: pitch,
                    ..cfg()
                });
                let mut events = Vec::new();
                s.render(|b| events.extend(rx.process(IqFormat::Cu8, b).events));
                let ends: Vec<f64> = events
                    .iter()
                    .filter_map(|e| match e {
                        RxEvent::CarrierEnd { t_end_s, .. } => Some(*t_end_s),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ends.len(), 2, "{mode} {pitch:?}: {events:?}");
                let cw: Vec<_> = events
                    .iter()
                    .filter_map(|e| match e {
                        RxEvent::CwId { t_s, text, .. } => Some((*t_s, text.clone())),
                        _ => None,
                    })
                    .collect();
                assert_eq!(cw.len(), 1, "{mode} {pitch:?}: {cw:?}");
                assert_eq!(cw[0].1, "NZ0P");
                assert!(
                    cw[0].0 > ends[0],
                    "{mode} {pitch:?}: CW during the 4FSK burst"
                );
            }
        }
    }

    /// Decoder audio from real-RF-like input: the noise between carriers must
    /// never reach DSD-neo's clip (s16 rail) or hot (-1 dBFS) level, and a DMR
    /// burst must pass unlimited.
    #[test]
    fn decoder_audio_never_clips_and_4fsk_is_not_limited() {
        use crate::fm::{AUDIO_FULL_SCALE_HZ, AUDIO_LIMIT_HZ};
        use crate::synth::{Burst, Fsk4, Synth};
        let s = Synth {
            sample_rate: RATE,
            offset_hz: OFFSET,
            total_s: 6.0,
            noise: 0.02,
            seed: 11,
            bursts: vec![Burst {
                start_s: 2.0,
                dur_s: 2.0,
                cw: None,
                cfo_hz: -240.0,
                amplitude: 0.4,
                fsk4: Some(Fsk4::DMR),
            }],
        };
        let mut rx = Receiver::new(&cfg());
        let mut audio: Vec<i16> = Vec::new();
        s.render(|b| audio.extend(rx.process(IqFormat::Cu8, b).audio));
        let limit = (AUDIO_LIMIT_HZ / AUDIO_FULL_SCALE_HZ * 32_767.0) as u16;
        let hot = (10f32.powf(-1.0 / 20.0) * 32_768.0) as u16;
        assert!(limit < hot);
        let at = |t: f64| (t * f64::from(CHANNEL_RATE)) as usize;
        let noise = audio[..at(1.9)].iter().chain(&audio[at(4.1)..]);
        let limited = noise.clone().filter(|s| s.unsigned_abs() >= limit).count();
        // Noise does reach the limit (so this test sees the case), but never past it.
        assert!(limited > 1_000, "{limited}");
        assert!(noise.clone().all(|s| s.unsigned_abs() <= limit));
        let burst = &audio[at(2.1)..at(3.9)];
        let peak = burst.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(
            u32::from(peak) < u32::from(limit) * 3 / 4,
            "4FSK peak {peak}"
        );
        assert!(peak > 6_000, "4FSK peak {peak}");
    }

    #[test]
    fn noise_only_is_quiet() {
        let iq = synth("", 0.0, 3.0, 0.0);
        // Carrier section is 0.6 s; cut it off.
        let iq = &iq[..(3.0 * f64::from(RATE)) as usize * 2];
        let mut rx = Receiver::new(&cfg());
        let events: Vec<_> = iq
            .chunks(8_192)
            .flat_map(|c| rx.process(IqFormat::Cu8, c).events)
            .collect();
        assert!(events.is_empty(), "{events:?}");
        assert!(rx.stats().floor_dbfs.is_some());
    }

    mod multi {
        use super::super::*;
        use crate::synth::{Burst, Fsk4, MultiSynth, SynthChannel};

        const RATE: u32 = 480_000;
        /// Five channels on a 25 kHz raster, all on one side of DC (as on the test bed).
        const OFFSETS: [f64; 5] = [50_000.0, 75_000.0, 100_000.0, 125_000.0, 150_000.0];

        fn rx_cfg(offset_hz: f64) -> ReceiverConfig {
            ReceiverConfig {
                sample_rate: RATE,
                offset_hz,
                bandwidth_hz: 12_500,
                squelch_db: 10.0,
                hang_ms: 400,
                cw: true,
                cw_pitch_hz: None,
            }
        }

        fn burst(start_s: f64, dur_s: f64, cw: Option<&str>, cfo_hz: f64, amplitude: f64) -> Burst {
            Burst {
                start_s,
                dur_s,
                cw: cw.map(str::to_string),
                cfo_hz,
                amplitude,
                fsk4: None,
            }
        }

        fn run(m: &MultiSynth, offsets: &[f64]) -> (MultiReceiver, Vec<Vec<RxEvent>>) {
            let cfgs: Vec<_> = offsets.iter().map(|&o| rx_cfg(o)).collect();
            let mut rx = MultiReceiver::new(&cfgs);
            let mut events = vec![Vec::new(); offsets.len()];
            m.render(|b| {
                for (ev, o) in events.iter_mut().zip(rx.process(IqFormat::Cu8, b)) {
                    ev.extend(o.events);
                }
            });
            (rx, events)
        }

        /// Five channels, overlapping on air, each with its own CW ID or carrier
        /// and CFO: every channel reports exactly its own transmission.
        #[test]
        fn five_channels_each_see_only_their_own() {
            // (CW text, CFO, start): IDs on 0, 2, 4; plain carriers on 1 and 3.
            let plan: [(Option<&str>, f64, f64); 5] = [
                (Some("NZ0P"), -190.0, 1.0),
                (None, -95.0, 1.6),
                (Some("N0CALL"), 60.0, 2.2),
                (None, 150.0, 2.8),
                (Some("W1AW"), 230.0, 3.4),
            ];
            let m = MultiSynth {
                sample_rate: RATE,
                total_s: 12.0,
                noise: 0.02,
                seed: 5,
                channels: OFFSETS
                    .iter()
                    .zip(&plan)
                    .map(|(&offset_hz, &(cw, cfo, start))| SynthChannel {
                        offset_hz,
                        bursts: vec![burst(start, 4.0, cw, cfo, 0.15)],
                    })
                    .collect(),
            };
            let (rx, events) = run(&m, &OFFSETS);
            for (i, ((ev, &(cw, cfo, start)), o)) in
                events.iter().zip(&plan).zip(OFFSETS).enumerate()
            {
                let ends: Vec<(f64, f32)> = ev
                    .iter()
                    .filter_map(|e| match e {
                        RxEvent::CarrierEnd {
                            t_start_s, cfo_hz, ..
                        } => Some((*t_start_s, cfo_hz.unwrap_or(f32::NAN))),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ends.len(), 1, "channel {i} ({o} Hz): {ev:?}");
                assert!(
                    (ends[0].0 - start).abs() < 0.05,
                    "channel {i}: start {}",
                    ends[0].0
                );
                assert!(
                    (f64::from(ends[0].1) - cfo).abs() < 15.0,
                    "channel {i}: CFO {} vs {cfo}",
                    ends[0].1
                );
                let ids: Vec<&str> = ev
                    .iter()
                    .filter_map(|e| match e {
                        RxEvent::CwId { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, cw.into_iter().collect::<Vec<_>>(), "channel {i}");
            }
            // Clipping and samples are per stream: every channel reports the same.
            let st = rx.all_stats();
            assert!(
                st.iter()
                    .all(|s| s.samples == 12 * u64::from(RATE) && s.clipped == st[0].clipped)
            );
            assert_eq!(rx.len(), 5);
        }

        /// docs/multichannel.md section 9: a silent channel 25 kHz from a strong
        /// active one (DMR-like 4FSK, the widest signal on the bed) stays below
        /// -30 dB relative to it, raises no carrier, and its floor barely moves.
        #[test]
        fn adjacent_channel_crosstalk_stays_below_30_db() {
            let mut active = burst(1.0, 6.0, None, 120.0, 0.6);
            active.fsk4 = Some(Fsk4::DMR);
            let m = MultiSynth {
                sample_rate: RATE,
                total_s: 8.0,
                noise: 0.01,
                seed: 9,
                channels: vec![SynthChannel {
                    offset_hz: OFFSETS[1],
                    bursts: vec![active],
                }],
            };
            let offs = [OFFSETS[0], OFFSETS[1], OFFSETS[2]];
            let cfgs: Vec<_> = offs.iter().map(|&o| rx_cfg(o)).collect();
            let mut rx = MultiReceiver::new(&cfgs);
            let mut events = vec![Vec::new(); 3];
            let mut idle_floor = [None; 3];
            let mut during: Vec<[f32; 3]> = Vec::new();
            let mut t = 0.0;
            m.render(|b| {
                for (ev, o) in events.iter_mut().zip(rx.process(IqFormat::Cu8, b)) {
                    ev.extend(o.events);
                }
                t += (b.len() / 2) as f64 / f64::from(RATE);
                let st = rx.all_stats();
                if (0.8..0.95).contains(&t) {
                    for (f, s) in idle_floor.iter_mut().zip(&st) {
                        *f = s.floor_dbfs;
                    }
                }
                if (2.0..6.5).contains(&t) {
                    during.push([st[0].power_dbfs, st[1].power_dbfs, st[2].power_dbfs]);
                }
            });
            assert!(during.len() > 10, "{}", during.len());
            let mean = |k: usize| during.iter().map(|p| p[k]).sum::<f32>() / during.len() as f32;
            let (p_lo, p_on, p_hi) = (mean(0), mean(1), mean(2));
            for (name, p) in [("below", p_lo), ("above", p_hi)] {
                assert!(
                    p - p_on < -30.0,
                    "neighbour {name}: {:.1} dB relative",
                    p - p_on
                );
            }
            assert_eq!(
                events[1]
                    .iter()
                    .filter(|e| matches!(e, RxEvent::CarrierEnd { .. }))
                    .count(),
                1
            );
            for k in [0, 2] {
                assert!(events[k].is_empty(), "silent channel {k}: {:?}", events[k]);
                let rise = rx.stats(k).floor_dbfs.unwrap() - idle_floor[k].unwrap();
                assert!(rise.abs() < 3.0, "channel {k} floor moved {rise:.1} dB");
            }
        }

        /// A one-channel `MultiReceiver` is exactly today's Receiver.
        #[test]
        fn one_channel_multi_equals_receiver() {
            let m = MultiSynth {
                sample_rate: RATE,
                total_s: 6.0,
                noise: 0.02,
                seed: 3,
                channels: vec![SynthChannel {
                    offset_hz: -60_000.0,
                    bursts: vec![burst(1.0, 0.0, Some("NZ0P"), 180.0, 1.1)],
                }],
            };
            let mut single = Receiver::new(&rx_cfg(-60_000.0));
            let mut multi = MultiReceiver::new(&[rx_cfg(-60_000.0)]);
            let (mut a, mut b) = (RxOutput::default(), RxOutput::default());
            m.render(|c| {
                let o = single.process(IqFormat::Cu8, c);
                a.audio.extend(o.audio);
                a.events.extend(o.events);
                let mut o = multi.process(IqFormat::Cu8, c);
                let o = o.remove(0);
                b.audio.extend(o.audio);
                b.events.extend(o.events);
            });
            assert_eq!(a, b);
            assert!(a.events.iter().any(|e| matches!(e, RxEvent::CwId { .. })));
            assert_eq!(single.stats(), multi.stats(0));
            assert!(multi.stats(0).clipped > 0, "overdriven burst should clip");
        }

        /// Throughput at 2.4 MS/s for 1 and 5 channels (the test bed plan), in
        /// MAC/s and share of one core. Not a pass/fail test:
        /// `cargo test --release -p rfwatch-dsp -- --ignored --nocapture bench`.
        #[test]
        #[ignore = "timing; run in release with --ignored --nocapture"]
        fn bench_fanout_2400k() {
            const FAST: u32 = 2_400_000;
            let secs = 10.0;
            let offs = [100_000.0, 150_000.0, 200_000.0, 250_000.0, 300_000.0];
            let m = MultiSynth {
                sample_rate: FAST,
                total_s: secs,
                noise: 0.02,
                seed: 1,
                channels: offs
                    .iter()
                    .enumerate()
                    .map(|(i, &o)| {
                        SynthChannel::hotspot(o, secs, 4.0, "NZ0P", 100.0, 0.5 + 0.3 * i as f64)
                    })
                    .collect(),
            };
            let mut bytes = Vec::new();
            m.render(|b| bytes.extend_from_slice(b));
            for n in [1usize, 2, 3, 5] {
                let cfgs: Vec<_> = offs[..n]
                    .iter()
                    .map(|&o| ReceiverConfig {
                        sample_rate: FAST,
                        ..rx_cfg(o)
                    })
                    .collect();
                let mut best = f64::INFINITY;
                let mut macs = 0.0;
                for _ in 0..3 {
                    let mut rx = MultiReceiver::new(&cfgs);
                    macs = rx.macs_per_input_sample();
                    let t = std::time::Instant::now();
                    for c in bytes.chunks(262_144) {
                        std::hint::black_box(rx.process(IqFormat::Cu8, c));
                    }
                    best = best.min(t.elapsed().as_secs_f64());
                }
                let samples = secs * f64::from(FAST);
                println!(
                    "bench: {n} channel(s) at 2.4 MS/s: {:.1} M MAC/s needed ({:.1} M MAC/s per channel), {:.3} s per {secs} s of IQ = {:.1} % of one core, {:.0} M MAC/s achieved",
                    macs * f64::from(FAST) / 1e6,
                    macs * f64::from(FAST) / 1e6 / n as f64,
                    best,
                    100.0 * best / secs,
                    macs * samples / best / 1e6
                );
            }
        }
    }
}
