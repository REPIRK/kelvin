//! Fan steering that the EC does not offer itself.
//!
//! **Auto+**: the fans run N% faster than the EC's Auto would at the same temperature. The Auto curve is not
//! readable, so it is learned: while the fans are in Auto, each telemetry tick records each fan's RPM against
//! the hotter of CPU/GPU, one table per power mode (Quiet's Auto is not Turbo's). In Auto+ the fans run in the
//! EC's custom mode and the duty is steered until the measured RPM is the learned RPM × (1 + N%). Steering by
//! RPM means no fan's duty-to-RPM curve has to be known. Where nothing is learned yet for this power mode and
//! temperature, Auto+ runs the EC's own Auto and learns from it: the fan curve plus N points ran the fans near
//! Max in Turbo at 75 °C, far above what the EC does there.
//!
//! **Smoothing**: the temperature that drives Auto+ and the curve rises at once and falls slowly, so a short
//! spike does not make the fans surge and drop.
//!
//! **Guard**: in Fixed and Curve, 95 °C held for 10 s sends the fans to Max until 85 °C. Auto+ never runs
//! below the EC's Auto, and the HX CPUs sit at 95 °C in Turbo by design, so there the guard only made the fans
//! jump between Max and Auto.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::acer::FanHw;
use crate::settings::{FanKind, data_dir};

const MIN_TEMP: i32 = 25;
const MAX_TEMP: i32 = 105;
const BUCKETS: usize = (MAX_TEMP - MIN_TEMP + 1) as usize;
const LEARN_RATE: f32 = 0.15;
/// Seconds after entering Auto before learning: the fans are still coming down from a boost.
const SETTLE_SECS: f32 = 20.0;
/// Below this an Auto fan counts as stopped, and Auto+ stops it too.
const STOPPED_RPM: f32 = 300.0;
/// °C per second the smoothed temperature may fall.
const FALL_PER_SEC: f32 = 0.25;
const GUARD_ON_SECS: f32 = 10.0;
const GUARD_OFF_SECS: f32 = 10.0;

type Table = [Vec<Option<f32>>; 2];

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    /// Power mode → [cpu, gpu] RPM per °C from 25 to 105.
    tables: HashMap<String, [Vec<Option<u32>>; 2]>,
}

pub struct Fans {
    tables: HashMap<u8, Table>,
    dirty: bool,
    settle_secs: f32,
    duty: [f32; 2],
    rpm_per_duty: [f32; 2],
    smoothed: Option<f32>,
    hot_secs: f32,
    cool_secs: f32,
    pub guard: bool,
    /// The fan test found that the fans do not follow duty writes: Auto+ hands over to Auto.
    pub ignored: bool,
}

impl Fans {
    pub fn load() -> Self {
        let mut tables = HashMap::new();
        if let Some(stored) = std::fs::read_to_string(data_dir().join("fan_learning.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Stored>(&s).ok())
        {
            for (k, [a, b]) in stored.tables {
                if let Ok(mode) = k.parse::<u8>() {
                    let conv = |v: Vec<Option<u32>>| {
                        let mut t: Vec<Option<f32>> =
                            v.into_iter().map(|x| x.map(|x| x as f32)).collect();
                        t.resize(BUCKETS, None);
                        t
                    };
                    tables.insert(mode, [conv(a), conv(b)]);
                }
            }
        }
        Self {
            tables,
            dirty: false,
            settle_secs: SETTLE_SECS,
            duty: [-1.0; 2],
            rpm_per_duty: [55.0; 2],
            smoothed: None,
            hot_secs: 0.0,
            cool_secs: 0.0,
            guard: false,
            ignored: false,
        }
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let stored = Stored {
            tables: self
                .tables
                .iter()
                .map(|(m, [a, b])| {
                    let conv =
                        |t: &Vec<Option<f32>>| t.iter().map(|x| x.map(|x| x as u32)).collect();
                    (m.to_string(), [conv(a), conv(b)])
                })
                .collect(),
        };
        if let Ok(json) = serde_json::to_string(&stored)
            && crate::settings::atomic_write(&data_dir().join("fan_learning.json"), json).is_ok()
        {
            self.dirty = false;
        }
    }

    /// The GPU may be asleep. A missing CPU sensor cannot establish that the system cooled down.
    pub fn observe_sensors(&mut self, [cpu, gpu]: [u32; 2], guarded: bool, dt_secs: f32) -> f32 {
        if cpu == 0 && gpu < 95 {
            self.hot_secs = 0.0;
            self.cool_secs = 0.0;
            return self.smoothed.unwrap_or_default();
        }
        self.observe(cpu.max(gpu), guarded, dt_secs)
    }

    pub fn target(&self, mode: FanKind, cpu: u32, learning: bool) -> FanHw {
        match mode {
            _ if self.guard => FanHw::Max,
            FanKind::Max => FanHw::Max,
            FanKind::Auto => FanHw::Auto,
            _ if cpu == 0 => FanHw::Auto,
            FanKind::AutoPlus if self.ignored || learning => FanHw::Auto,
            _ => FanHw::Custom,
        }
    }

    /// Feeds one telemetry sample into the smoothed temperature and the guard. Returns the smoothed value.
    fn observe(&mut self, temp: u32, guarded: bool, dt_secs: f32) -> f32 {
        let dt = dt_secs.clamp(0.1, 10.0);
        let t = temp as f32;
        let s = match self.smoothed {
            Some(prev) if t < prev => (prev - FALL_PER_SEC * dt).max(t),
            _ => t,
        };
        self.smoothed = Some(s);

        if !guarded {
            self.guard = false;
            self.hot_secs = 0.0;
            self.cool_secs = 0.0;
        } else if temp >= 95 {
            self.hot_secs += dt;
            self.cool_secs = 0.0;
            if self.hot_secs >= GUARD_ON_SECS {
                self.guard = true;
            }
        } else if self.guard && temp <= 85 {
            self.cool_secs += dt;
            self.hot_secs = 0.0;
            if self.cool_secs >= GUARD_OFF_SECS {
                self.guard = false;
                self.reset_duty();
            }
        } else {
            self.hot_secs = 0.0;
            self.cool_secs = 0.0;
        }
        s
    }

    pub fn enter_auto(&mut self) {
        self.settle_secs = SETTLE_SECS;
    }

    pub fn reset_duty(&mut self) {
        self.duty = [-1.0; 2];
    }

    fn table(&mut self, power: u8) -> &mut Table {
        self.tables
            .entry(power)
            .or_insert_with(|| [vec![None; BUCKETS], vec![None; BUCKETS]])
    }

    pub fn learn(&mut self, power: u8, temp: u32, rpm: [u32; 2], dt_secs: f32) {
        if temp == 0 {
            return;
        }
        if self.settle_secs > 0.0 {
            self.settle_secs = (self.settle_secs - dt_secs.clamp(0.1, 10.0)).max(0.0);
            return;
        }
        let i = bucket(temp as f32);
        let t = self.table(power);
        for f in 0..2 {
            let r = rpm[f] as f32;
            t[f][i] = Some(match t[f][i] {
                Some(v) => v + (r - v) * LEARN_RATE,
                None => r,
            });
        }
        self.dirty = true;
    }

    /// True when Auto+ has learned data near this temperature for this power mode.
    pub fn knows(&mut self, power: u8, temp: f32) -> bool {
        lookup(&self.table(power)[0], temp).is_some()
    }

    /// Auto+ duty (0-100) for CPU and GPU fans this tick.
    pub fn boost_step(
        &mut self,
        power: u8,
        temp: f32,
        rpm: [u32; 2],
        boost: u8,
        fallback: [u8; 2],
    ) -> [u8; 2] {
        let autos = {
            let t = self.table(power);
            [lookup(&t[0], temp), lookup(&t[1], temp)]
        };
        let mut out = [0u8; 2];
        for f in 0..2 {
            out[f] = self.steer(f, autos[f], rpm[f] as f32, temp, boost, fallback[f]);
        }
        out
    }

    fn steer(
        &mut self,
        f: usize,
        auto: Option<f32>,
        rpm: f32,
        temp: f32,
        boost: u8,
        fallback: u8,
    ) -> u8 {
        let Some(auto) = auto else {
            let open = (fallback as f32 + boost as f32).min(100.0);
            self.duty[f] = open;
            return open as u8;
        };
        if auto < STOPPED_RPM {
            self.duty[f] = 0.0;
            return 0;
        }
        let target = auto * (1.0 + boost as f32 / 100.0);
        if self.duty[f] <= 0.0 {
            self.duty[f] = (target / self.rpm_per_duty[f]).clamp(10.0, 100.0);
        } else {
            let error = target - rpm;
            // About 1% duty per 150 RPM of error per tick, limited so a bad reading cannot swing the fan.
            // Up twice as fast as down (or faster above 85 °C): the firmware holds its own minimum when
            // hot, which winds the duty down while the fan spins above target, and from there it must
            // catch up quickly on a sudden load.
            let max_step = if temp >= 85.0 && error > 300.0 {
                10.0
            } else {
                6.0
            };
            self.duty[f] =
                (self.duty[f] + (error / 150.0).clamp(-3.0, max_step)).clamp(10.0, 100.0);
            if rpm > STOPPED_RPM && error.abs() < 200.0 {
                self.rpm_per_duty[f] += (rpm / self.duty[f] - self.rpm_per_duty[f]) * 0.1;
            }
        }
        self.duty[f].round() as u8
    }
}

fn bucket(temp: f32) -> usize {
    (temp.round() as i32).clamp(MIN_TEMP, MAX_TEMP) as usize - MIN_TEMP as usize
}

/// The bucket's value, else a line between the nearest known buckets on each side, else the nearest one
/// within 8 °C.
fn lookup(t: &[Option<f32>], temp: f32) -> Option<f32> {
    let i = bucket(temp);
    if let Some(v) = t[i] {
        return Some(v);
    }
    let lo = (0..i).rev().find(|&j| t[j].is_some());
    let hi = (i + 1..t.len()).find(|&j| t[j].is_some());
    match (lo, hi) {
        (Some(l), Some(h)) => {
            let (a, b) = (t[l].unwrap(), t[h].unwrap());
            Some(a + (i - l) as f32 / (h - l) as f32 * (b - a))
        }
        (Some(l), None) if i - l <= 8 => t[l],
        (None, Some(h)) if h - i <= 8 => t[h],
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_fans() -> Fans {
        Fans {
            tables: HashMap::new(),
            dirty: false,
            settle_secs: 0.0,
            duty: [-1.0; 2],
            rpm_per_duty: [55.0; 2],
            smoothed: None,
            hot_secs: 0.0,
            cool_secs: 0.0,
            guard: false,
            ignored: false,
        }
    }

    #[test]
    fn missing_cpu_returns_steered_modes_to_firmware_even_with_a_live_gpu() {
        let mut f = fresh_fans();
        for mode in [FanKind::Fixed, FanKind::Curve, FanKind::AutoPlus] {
            assert_eq!(f.target(mode, 0, false), FanHw::Auto);
            assert_eq!(f.target(mode, 70, false), FanHw::Custom);
        }
        assert_eq!(f.target(FanKind::Max, 0, false), FanHw::Max);
        assert_eq!(f.target(FanKind::AutoPlus, 70, true), FanHw::Auto);
        f.ignored = true;
        assert_eq!(f.target(FanKind::AutoPlus, 70, false), FanHw::Auto);
    }

    #[test]
    fn no_cpu_reading_cannot_release_guard_or_count_as_cooling() {
        let mut f = fresh_fans();
        f.observe_sensors([96, 0], true, 10.0);
        f.observe_sensors([80, 0], true, 6.0);
        f.observe_sensors([0, 45], true, 10.0);
        assert_eq!(f.target(FanKind::Fixed, 0, false), FanHw::Max);
        f.observe_sensors([80, 0], true, 6.0);
        assert!(f.guard);
        f.observe_sensors([80, 0], true, 4.0);
        assert!(!f.guard);
    }

    #[test]
    fn guard_uses_real_seconds_and_resets_cool_streak() {
        let mut f = fresh_fans();
        // 3s ticks: 4 ticks = 12s >= 10s triggers guard.
        for _ in 0..3 {
            f.observe(96, true, 3.0);
            assert!(!f.guard);
        }
        f.observe(96, true, 3.0);
        assert!(f.guard);

        // Two cool ticks (6s), then a brief jump to 88°C must reset cool_secs!
        f.observe(84, true, 3.0);
        f.observe(84, true, 3.0);
        assert!(f.guard);
        f.observe(88, true, 3.0);
        assert!(f.guard);
        // Now 2 more cool ticks (6s) is NOT enough; needs full 10s again.
        f.observe(84, true, 3.0);
        f.observe(84, true, 3.0);
        assert!(f.guard);
        f.observe(84, true, 4.0);
        assert!(!f.guard);
    }

    #[test]
    fn smoothing_falls_by_elapsed_time() {
        let mut f = fresh_fans();
        assert_eq!(f.observe(80, false, 2.0), 80.0);
        assert_eq!(f.observe(60, false, 4.0), 79.0); // 4s * 0.25°C/s = 1.0°C
    }
}
