//! Compare both fans at 20% and 100% duty, with 12 seconds to settle at each speed.

use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_secs(12);

pub(super) enum FanTest {
    Pending,
    Low(Instant),
    High(Instant, [u32; 2]),
}

#[derive(Debug, PartialEq)]
pub(super) enum TestStep {
    Wait,
    Running(String),
    Stopped(&'static str),
    Complete { low: [u32; 2], follows: bool },
}

impl FanTest {
    pub(super) fn step(
        &mut self,
        sampled_at: Option<Instant>,
        [cpu, gpu]: [u32; 2],
        rpm: [u32; 2],
        guard: bool,
        set_duty: impl FnOnce(u8) -> bool,
    ) -> TestStep {
        let Some(now) = sampled_at else {
            return TestStep::Wait;
        };
        // The GPU can sleep. A missing CPU reading leaves no reliable basis for a low-duty test.
        if cpu == 0 {
            return TestStep::Stopped("CPU temperature unavailable");
        }
        if guard || cpu.max(gpu) >= 95 {
            return TestStep::Stopped("wait for the laptop to cool down");
        }
        match *self {
            Self::Pending => {
                if !set_duty(20) {
                    return TestStep::Stopped("could not set 20% fan speed");
                }
                *self = Self::Low(now);
                TestStep::Running("Testing: 20%…".into())
            }
            Self::Low(start) if now.duration_since(start) >= SETTLE => {
                if !set_duty(100) {
                    return TestStep::Stopped("could not set 100% fan speed");
                }
                *self = Self::High(now, rpm);
                TestStep::Running(format!(
                    "Testing: at 20% {} / {} rpm, now 100%…",
                    rpm[0], rpm[1]
                ))
            }
            Self::High(start, low) if now.duration_since(start) >= SETTLE => {
                let follows =
                    (0..2).all(|f| rpm[f] > low[f] + 800 && rpm[f] as f32 > low[f] as f32 * 1.3);
                TestStep::Complete { low, follows }
            }
            _ => TestStep::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_write(_: u8) -> bool {
        panic!("unexpected fan command")
    }

    #[test]
    fn unsafe_samples_stop_every_phase_before_writing_or_drawing_conclusions() {
        let now = Instant::now();
        for (temps, guard) in [
            ([0, 45], false),
            ([95, 50], false),
            ([55, 95], false),
            ([87, 70], true),
        ] {
            for mut test in [
                FanTest::Pending,
                FanTest::Low(now),
                FanTest::High(now, [900; 2]),
            ] {
                let step = test.step(Some(now + SETTLE), temps, [3500; 2], guard, no_write);
                assert!(matches!(step, TestStep::Stopped(_)));
            }
        }
    }

    #[test]
    fn only_fresh_samples_after_twelve_seconds_advance_each_phase() {
        let start = Instant::now();
        let mut test = FanTest::Pending;
        let temps = [64, 0]; // Sleeping GPU.
        let low = [1200, 1500];
        let high = [3200, 4100];
        let at = |seconds| Some(start + Duration::from_secs(seconds));
        assert_eq!(test.step(None, temps, low, false, no_write), TestStep::Wait);
        assert!(matches!(
            test.step(at(0), temps, low, false, |d| d == 20),
            TestStep::Running(_)
        ));
        for tick in 1..12 {
            assert_eq!(
                test.step(at(tick), temps, low, false, no_write),
                TestStep::Wait
            );
        }
        assert!(matches!(
            test.step(at(12), temps, low, false, |d| d == 100),
            TestStep::Running(_)
        ));
        assert_eq!(
            test.step(None, temps, high, false, no_write),
            TestStep::Wait
        );
        assert_eq!(
            test.step(at(23), temps, high, false, no_write),
            TestStep::Wait
        );
        assert_eq!(
            test.step(at(24), temps, high, false, no_write),
            TestStep::Complete { low, follows: true }
        );
    }

    #[test]
    fn failed_commands_are_inconclusive() {
        let start = Instant::now();
        for mut test in [FanTest::Pending, FanTest::Low(start)] {
            let step = test.step(Some(start + SETTLE), [60, 40], [900; 2], false, |_| false);
            assert!(matches!(step, TestStep::Stopped(_)));
        }
    }
}
