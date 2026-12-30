//! Pointer motion for touchpads with a custom acceleration curve (`accel-points`).
//!
//! libinput's custom profile takes the finger's speed from a single report. Some touchpads (Apple's
//! MTP ones) scan on a clock of their own, so evenly spaced reports hold two or three scans' worth
//! of movement, and a steady finger reads as one that keeps changing speed. This applies the same
//! curve to a speed taken over a few reports, and spreads each movement over two.

use std::collections::VecDeque;

use niri_config::input::AccelPoints;
use smithay::utils::{Logical, Point};

/// Reports the speed is taken over.
const SPEED_REPORTS: usize = 3;
/// A longer gap than this starts a new movement.
const NEW_MOVEMENT_US: u64 = 50_000;

#[derive(Debug, Default)]
pub struct TouchpadMotion {
    last_time: Option<u64>,
    /// Distance in device units and interval in milliseconds of the latest reports.
    reports: VecDeque<(f64, f64)>,
    /// The half of the last movement that is still to be applied.
    pending: (f64, f64),
}

impl TouchpadMotion {
    /// Turns a movement in device units into one in logical pixels.
    pub fn push(
        &mut self,
        curve: &AccelPoints,
        (dx, dy): (f64, f64),
        time_us: u64,
    ) -> Point<f64, Logical> {
        let interval = self
            .last_time
            .map(|last| time_us.saturating_sub(last))
            .filter(|interval| (1..=NEW_MOVEMENT_US).contains(interval));
        self.last_time = Some(time_us);
        let factor = if let Some(interval) = interval {
            if self.reports.len() == SPEED_REPORTS {
                self.reports.pop_front();
            }
            self.reports
                .push_back((dx.hypot(dy), interval as f64 / 1000.));

            let (distance, time) = self
                .reports
                .iter()
                .fold((0., 0.), |acc, r| (acc.0 + r.0, acc.1 + r.1));
            accel_factor(curve, distance / time)
        } else {
            // There is no speed yet. Start with the curve's lowest gain, as macOS does, so the
            // shift of a landing finger isn't taken for a flick.
            self.reports.clear();
            self.pending = (0., 0.);
            accel_factor(curve, curve.step.0)
        };

        let half = (dx / 2., dy / 2.);
        let x = half.0 + self.pending.0;
        let y = half.1 + self.pending.1;
        self.pending = half;
        Point::from((x * factor, y * factor))
    }
}

/// Output speed over input speed, interpolated and extrapolated as libinput does.
fn accel_factor(curve: &AccelPoints, speed: f64) -> f64 {
    let step = curve.step.0;
    let points = &curve.points;
    if speed <= 0. || step <= 0. || points.len() < 2 {
        return 0.;
    }
    let i = ((speed / step) as usize).min(points.len() - 2);
    let (y0, y1) = (points[i].0, points[i + 1].0);
    (y0 + (y1 - y0) * (speed / step - i as f64)) / speed
}

#[cfg(test)]
mod tests {
    use niri_config::FloatOrInt;

    use super::*;

    fn curve() -> AccelPoints {
        AccelPoints {
            step: FloatOrInt(1.),
            points: [0., 0.04, 0.1, 0.2, 0.3, 0.4, 0.5].map(FloatOrInt).to_vec(),
        }
    }

    fn run(deltas: &[f64]) -> Vec<f64> {
        let mut motion = TouchpadMotion::default();
        (deltas.iter().enumerate())
            .map(|(i, dx)| {
                motion
                    .push(&curve(), (*dx, 0.), 1_000_000 + i as u64 * 8_000)
                    .x
            })
            .collect()
    }

    #[test]
    fn steady_movement_follows_the_curve() {
        // 16 units in 8 ms is 2 units/ms, which the curve maps to 0.1 px/ms.
        let out = run(&[16.; 10]);
        assert!((out[9] - 0.8).abs() < 1e-9, "{out:?}");
    }

    #[test]
    fn uneven_scans_come_out_more_even() {
        let input: Vec<f64> = (0..40).map(|i| [12., 18., 18.][i % 3]).collect();
        let out = &run(&input)[6..];
        let max = out.iter().copied().fold(f64::MIN, f64::max);
        let min = out.iter().copied().fold(f64::MAX, f64::min);
        // The input varies by half; through the curve alone it would vary by more.
        assert!(max / min < 1.25, "{out:?}");
    }

    #[test]
    fn a_new_movement_does_not_carry_the_last_one() {
        let mut motion = TouchpadMotion::default();
        motion.push(&curve(), (100., 0.), 1_000_000);
        let out = motion.push(&curve(), (0., 10.), 2_000_000);
        assert_eq!(out.x, 0.);
        // Half the movement, at the curve's lowest gain.
        assert!((out.y - 5. * 0.04).abs() < 1e-9, "{out:?}");
    }
}
