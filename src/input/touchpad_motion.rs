//! macOS's pointer acceleration for touchpads (`tracking-speed`).
//!
//! The curve is the one described by Apple's IOHIDFamily: a polynomial, then its tangent, then a
//! square root, with the parameters Macs report for their trackpads. It works on the finger's speed
//! in millimeters, so every touchpad that reports its size feels the same.
//!
//! The speed is taken over a few reports and each movement is spread over two. Apple's MTP
//! trackpads scan on a clock of their own, so evenly spaced reports hold two or three scans' worth
//! of movement, and a steady finger would read as one that keeps changing speed.

use std::collections::VecDeque;

use smithay::utils::{Logical, Point};

/// Reports the speed is taken over.
const SPEED_REPORTS: usize = 3;
/// A longer gap than this starts a new movement.
const NEW_MOVEMENT_US: u64 = 50_000;

/// The speed the device's flat profile is set to; libinput scales movement by one more than it.
pub const FLAT_SPEED: f64 = -0.1;
/// What libinput's flat touchpad profile makes of a millimeter: 1000 dpi, slowed by a constant
/// (filter-touchpad-flat.c).
const UNITS_PER_MM: f64 = (1. + FLAT_SPEED) * 0.2968 * 1000. / 25.4;

/// Pointer events per second the curve is worked out for, about what a MacBook's trackpad sends.
const EVENT_RATE: f64 = 125.;
/// Apple's fixed `FRAME_RATE` and cursor scale.
const FRAME_RATE: f64 = 67.;
const CURSOR_SCALE: f64 = 96.;
/// The speed whose gain the first report of a movement gets, in millimeters per second.
const SLOWEST: f64 = 3.;

/// `HIDAccelCurves` of a MacBook's trackpad: tracking speed, linear, parabolic and cubic gain, and
/// the speeds where the tangent and the square root take over.
#[rustfmt::skip]
const CURVES: [[f64; 6]; 10] = [
    [0.,     1.,      0.,      0.,      7.4,     21.],
    [0.125,  0.99001, 0.5,     0.08,    7.3,     20.],
    [0.5,    0.98,    0.66,    0.10001, 7.2,     19.],
    [0.6875, 0.96001, 0.83,    0.12,    7.10001, 18.],
    [0.875,  0.94,    1.,      0.14999, 7.,      17.],
    [1.,     0.92,    1.15,    0.17999, 7.,      16.],
    [1.5,    0.89,    1.3,     0.21001, 7.,      15.],
    [2.,     0.86,    1.45,    0.24001, 7.,      14.],
    [2.5,    0.83,    1.66,    0.28,    7.,      13.],
    [3.,     1.,      1.88,    0.36,    7.,      12.],
];

#[derive(Debug, Default)]
pub struct TouchpadMotion {
    last_time: Option<u64>,
    /// Distance in millimeters and interval in seconds of the latest reports.
    reports: VecDeque<(f64, f64)>,
    /// The half of the last movement that is still to be applied, in millimeters.
    pending: (f64, f64),
}

impl TouchpadMotion {
    /// Turns a movement from libinput's flat profile into one in logical pixels.
    pub fn push(
        &mut self,
        tracking_speed: f64,
        (dx, dy): (f64, f64),
        time_us: u64,
    ) -> Point<f64, Logical> {
        let (dx, dy) = (dx / UNITS_PER_MM, dy / UNITS_PER_MM);

        let interval = self
            .last_time
            .map(|last| time_us.saturating_sub(last))
            .filter(|interval| (1..=NEW_MOVEMENT_US).contains(interval));
        self.last_time = Some(time_us);

        let speed = if let Some(interval) = interval {
            if self.reports.len() == SPEED_REPORTS {
                self.reports.pop_front();
            }
            self.reports
                .push_back((dx.hypot(dy), interval as f64 / 1_000_000.));

            let (distance, time) = self
                .reports
                .iter()
                .fold((0., 0.), |acc, r| (acc.0 + r.0, acc.1 + r.1));
            distance / time
        } else {
            // There is no speed yet. Start slow, as macOS does, so the shift of a landing finger
            // isn't taken for a flick.
            self.reports.clear();
            self.pending = (0., 0.);
            SLOWEST
        };
        let gain = gain(tracking_speed, speed);

        let half = (dx / 2., dy / 2.);
        let x = half.0 + self.pending.0;
        let y = half.1 + self.pending.1;
        self.pending = half;
        Point::from((x * gain, y * gain))
    }
}

/// Logical pixels for a millimeter of finger moving at `speed` millimeters per second.
fn gain(tracking_speed: f64, speed: f64) -> f64 {
    let tracking_speed = tracking_speed.clamp(0., 3.);
    let i = CURVES
        .iter()
        .rposition(|c| c[0] <= tracking_speed)
        .unwrap_or(0)
        .min(CURVES.len() - 2);
    let (low, high) = (&CURVES[i], &CURVES[i + 1]);
    let t = (tracking_speed - low[0]) / (high[0] - low[0]);
    let at = |n: usize| low[n] + (high[n] - low[n]) * t;
    let (linear, parabolic, cubic, tangent, root) = (at(1), at(2), at(3), at(4), at(5));

    let polynomial = |x: f64| linear * x + (parabolic * x).powi(2) + (cubic * x).powi(3);
    let slope = linear + 2. * parabolic.powi(2) * tangent + 3. * cubic.powi(3) * tangent.powi(2);
    let line = |x: f64| polynomial(tangent) + slope * (x - tangent);

    let speed = speed.max(0.001);
    let x = speed / 25.4 * FRAME_RATE / EVENT_RATE;
    let y = if x <= tangent {
        polynomial(x)
    } else if x <= root {
        line(x)
    } else {
        // Continues the line at its value and slope.
        let y = line(root);
        (y * y + 2. * y * slope * (x - root)).sqrt()
    };
    y * CURSOR_SCALE * EVENT_RATE / FRAME_RATE / speed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Movements in millimeters, 8 ms apart.
    fn run(tracking_speed: f64, movements: &[f64]) -> Vec<f64> {
        let mut motion = TouchpadMotion::default();
        (movements.iter().enumerate())
            .map(|(i, mm)| {
                let time = 1_000_000 + i as u64 * 8_000;
                motion.push(tracking_speed, (mm * UNITS_PER_MM, 0.), time).x
            })
            .collect()
    }

    #[test]
    fn gain_matches_apples_formula() {
        for (tracking_speed, speed, expected) in [
            (0.6875, 3., 3.79),
            (0.6875, 100., 9.15),
            (0.6875, 600., 30.85),
            (0.875, 100., 11.59),
            (0.875, 400., 35.36),
            (1., 200., 24.97),
        ] {
            let gain = gain(tracking_speed, speed);
            assert!(
                (gain - expected).abs() < 0.02,
                "{tracking_speed} {speed}: {gain}"
            );
        }
    }

    #[test]
    fn a_millimeter_is_a_millimeter() {
        // Recorded on a MacBook Pro, whose trackpad has 98 units a millimeter: what the flat
        // profile at FLAT_SPEED made of a movement, and the movement in those units.
        for (delta, units) in [(5.47, 51.), (5.90, 55.), (6.65, 62.), (5.58, 52.)] {
            let mm: f64 = delta / UNITS_PER_MM;
            assert!((mm - units / 98.).abs() < 0.001, "{mm}");
        }
    }

    #[test]
    fn gain_is_smooth_and_grows_with_tracking_speed() {
        for step in 0..=48 {
            let tracking_speed = step as f64 / 16.;
            let mut last = 0.;
            for speed in 1..1500 {
                let speed = speed as f64;
                let pixels = gain(tracking_speed, speed) * speed;
                assert!(pixels > last, "{tracking_speed} {speed}");
                // The line is the steepest part: 217 at tracking speed 3.
                assert!(pixels - last < 220., "{tracking_speed} {speed}");
                last = pixels;
            }
        }
        for pair in [0.125, 0.5, 0.6875, 0.875, 1., 1.5, 2., 2.5, 3.].windows(2) {
            assert!(gain(pair[0], 100.) < gain(pair[1], 100.));
        }
    }

    #[test]
    fn steady_movement_follows_the_curve() {
        // 0.8 mm in 8 ms is 100 mm/s.
        let out = run(0.875, &[0.8; 10]);
        assert!((out[9] - 0.8 * gain(0.875, 100.)).abs() < 1e-9, "{out:?}");
    }

    #[test]
    fn uneven_scans_come_out_more_even() {
        let input: Vec<f64> = (0..40).map(|i| [0.64, 0.96, 0.96][i % 3]).collect();
        let out = &run(0.875, &input)[6..];
        let max = out.iter().copied().fold(f64::MIN, f64::max);
        let min = out.iter().copied().fold(f64::MAX, f64::min);
        // The input varies by half; through the curve alone it would vary by more.
        assert!(max / min < 1.25, "{out:?}");
    }

    #[test]
    fn a_new_movement_starts_slow_and_carries_nothing() {
        let mut motion = TouchpadMotion::default();
        motion.push(0.875, (100., 0.), 1_000_000);
        let out = motion.push(0.875, (0., UNITS_PER_MM), 2_000_000);
        assert_eq!(out.x, 0.);
        assert!((out.y - gain(0.875, SLOWEST) / 2.).abs() < 1e-9, "{out:?}");
    }
}
