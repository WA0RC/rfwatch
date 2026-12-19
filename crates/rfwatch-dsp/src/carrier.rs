//! Noise floor tracking and carrier (squelch) detection on per-block channel power.

/// Tracks the channel's noise floor in dB: follows drops quickly, rises slowly,
/// and is frozen while a carrier is present.
#[derive(Debug, Clone)]
pub struct NoiseFloor {
    floor: Option<f32>,
    /// dB per block the floor may rise.
    rise_db: f32,
    /// Smoothing toward a lower value (0..1, 1 = jump).
    fall: f32,
}

impl NoiseFloor {
    #[must_use]
    pub fn new(block_s: f32) -> Self {
        // Rise ~3 dB per minute; settle on drops in a fraction of a second.
        Self {
            floor: None,
            rise_db: 3.0 * block_s / 60.0,
            fall: 0.2,
        }
    }

    #[must_use]
    pub fn get(&self) -> Option<f32> {
        self.floor
    }

    pub fn update(&mut self, power_db: f32) {
        self.floor = Some(match self.floor {
            None => power_db,
            Some(f) if power_db < f => f + (power_db - f) * self.fall,
            Some(f) => (f + self.rise_db).min(power_db),
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CarrierEdge {
    /// A carrier rose above the threshold at block `start_block`.
    Start { start_block: u64 },
    /// The carrier ended; `end_block` is the last block above the release threshold.
    End {
        start_block: u64,
        end_block: u64,
        peak_db: f32,
        mean_db: f32,
        floor_db: f32,
    },
}

/// Hysteresis squelch with hang time, in blocks.
#[derive(Debug, Clone)]
pub struct CarrierDetector {
    open_db: f32,
    close_db: f32,
    hang_blocks: u64,
    /// Blocks a carrier must last to be reported (filters impulse noise).
    min_blocks: u64,
    floor: NoiseFloor,
    block: u64,
    state: Option<Active>,
    warmup_blocks: u64,
    above: bool,
}

#[derive(Debug, Clone)]
struct Active {
    start: u64,
    last_above: u64,
    peak: f32,
    sum: f64,
    n: u64,
    announced: bool,
    floor: f32,
}

impl CarrierDetector {
    #[must_use]
    pub fn new(squelch_db: f32, hang_ms: u32, block_s: f32) -> Self {
        let to_blocks = |ms: f32| ((ms / 1000.0) / block_s).ceil().max(1.0) as u64;
        Self {
            open_db: squelch_db,
            close_db: (squelch_db - 3.0).max(1.5),
            hang_blocks: to_blocks(hang_ms as f32),
            min_blocks: to_blocks(30.0),
            floor: NoiseFloor::new(block_s),
            block: 0,
            state: None,
            warmup_blocks: to_blocks(500.0),
            above: false,
        }
    }

    #[must_use]
    pub fn floor_db(&self) -> Option<f32> {
        self.floor.get()
    }

    /// Whether the last block was above the release threshold (signal, not hang-time noise).
    #[must_use]
    pub fn above(&self) -> bool {
        self.above
    }

    #[must_use]
    pub fn active(&self) -> bool {
        self.state.as_ref().is_some_and(|a| a.announced)
    }

    /// Feed one block's power; returns an edge when the carrier state changes.
    pub fn push(&mut self, power_db: f32) -> Option<CarrierEdge> {
        let b = self.block;
        self.block += 1;
        if b < self.warmup_blocks || self.floor.get().is_none() {
            self.floor.update(power_db);
            return None;
        }
        let floor = self.floor.get().unwrap_or(power_db);
        let above_open = power_db >= floor + self.open_db;
        let above_close = power_db >= floor + self.close_db;
        self.above = above_close;

        match &mut self.state {
            None => {
                if above_open {
                    self.state = Some(Active {
                        start: b,
                        last_above: b,
                        peak: power_db,
                        sum: f64::from(power_db),
                        n: 1,
                        announced: false,
                        floor,
                    });
                } else {
                    self.floor.update(power_db);
                }
                None
            }
            Some(a) => {
                if above_close {
                    a.last_above = b;
                    a.peak = a.peak.max(power_db);
                    a.sum += f64::from(power_db);
                    a.n += 1;
                    if !a.announced && b - a.start + 1 >= self.min_blocks {
                        a.announced = true;
                        return Some(CarrierEdge::Start {
                            start_block: a.start,
                        });
                    }
                    None
                } else if b - a.last_above >= self.hang_blocks {
                    let a = self.state.take()?;
                    if a.announced {
                        Some(CarrierEdge::End {
                            start_block: a.start,
                            end_block: a.last_above,
                            peak_db: a.peak,
                            mean_db: (a.sum / a.n as f64) as f32,
                            floor_db: a.floor,
                        })
                    } else {
                        None // too short: impulse
                    }
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: f32 = 0.01;

    fn run(d: &mut CarrierDetector, db: f32, n: usize) -> Vec<CarrierEdge> {
        (0..n).filter_map(|_| d.push(db)).collect()
    }

    #[test]
    fn detects_carrier_with_hang() {
        let mut d = CarrierDetector::new(10.0, 400, BLOCK);
        assert_eq!(run(&mut d, -60.0, 200), Vec::<CarrierEdge>::new());
        let e = run(&mut d, -30.0, 100);
        assert_eq!(e, vec![CarrierEdge::Start { start_block: 200 }]);
        assert!(d.active());
        // Short dropout inside the hang time doesn't end it.
        assert_eq!(run(&mut d, -60.0, 20), Vec::<CarrierEdge>::new());
        assert_eq!(run(&mut d, -30.0, 50), Vec::<CarrierEdge>::new());
        let e = run(&mut d, -60.0, 100);
        let [
            CarrierEdge::End {
                start_block,
                end_block,
                peak_db,
                floor_db,
                ..
            },
        ] = e.as_slice()
        else {
            panic!("{e:?}")
        };
        assert_eq!((*start_block, *end_block), (200, 369));
        assert!((*peak_db + 30.0).abs() < 0.01);
        assert!((*floor_db + 60.0).abs() < 0.5);
        assert!(!d.active());
    }

    #[test]
    fn ignores_impulses() {
        let mut d = CarrierDetector::new(10.0, 100, BLOCK);
        run(&mut d, -60.0, 100);
        assert_eq!(run(&mut d, -20.0, 2), Vec::<CarrierEdge>::new());
        assert_eq!(run(&mut d, -60.0, 50), Vec::<CarrierEdge>::new());
    }

    #[test]
    fn floor_follows_slow_changes_but_not_carriers() {
        let mut d = CarrierDetector::new(10.0, 100, BLOCK);
        run(&mut d, -60.0, 100);
        run(&mut d, -30.0, 3000); // 30 s carrier: floor frozen
        assert!((d.floor_db().unwrap() + 60.0).abs() < 0.5);
        run(&mut d, -55.0, 100); // closes, floor learns again (rises slowly)
        let f = d.floor_db().unwrap();
        assert!(f > -60.0 && f < -59.0, "{f}");
    }
}
