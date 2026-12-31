//! The pointer lights the borders of the windows near it.
//!
//! At rest nothing is drawn. As the pointer comes near, the borders within its reach show, brightest
//! where they are closest: where a window ends and can be grabbed is visible before a click.

use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::tile::FocusTransition;
use crate::animation::Clock;

/// Where the pointer is and how present its light is.
#[derive(Debug, Default)]
pub struct PointerLight {
    /// Kept as the light fades, so that it goes out where it was.
    at: Option<(Output, Point<f64, Logical>)>,
    presence: FocusTransition,
}

/// The light as seen from a workspace or a tile, in its coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerSpot {
    pub pos: Point<f64, Logical>,
    pub radius: f64,
    /// From 0 to 1 as the light comes and goes.
    pub presence: f64,
}

impl PointerLight {
    /// Moves the light along with the pointer, or puts it out when there is no pointer to follow.
    pub fn follow(
        &mut self,
        at: Option<(Output, Point<f64, Logical>)>,
        clock: &Clock,
        config: niri_config::Animation,
    ) {
        self.presence.set_target(at.is_some(), clock, config);
        if at.is_some() {
            self.at = at;
        }
    }

    pub fn advance(&mut self) {
        self.presence.advance();
    }

    pub fn is_animating_on(&self, output: Option<&Output>) -> bool {
        self.presence.is_ongoing()
            && self
                .at
                .as_ref()
                .is_some_and(|(at, _)| output.is_none_or(|output| at == output))
    }

    pub fn spot_on(&self, output: &Output, radius: f64) -> Option<PointerSpot> {
        let presence = self.presence.value();
        let (at, pos) = self.at.as_ref()?;
        (at == output && presence > 0.).then_some(PointerSpot {
            pos: *pos,
            radius,
            presence,
        })
    }
}

impl PointerSpot {
    /// The same light from inside something drawn at `loc` and scaled by `zoom`.
    pub fn within(self, loc: Point<f64, Logical>, zoom: f64) -> Self {
        Self {
            pos: (self.pos - loc).downscale(zoom),
            radius: self.radius / zoom,
            ..self
        }
    }

    /// Whether the light reaches the outline of this rectangle.
    pub fn reaches_outline(&self, rect: Rectangle<f64, Logical>) -> bool {
        let far = rect.loc + rect.size;
        let inside = [
            self.pos.x - rect.loc.x,
            self.pos.y - rect.loc.y,
            far.x - self.pos.x,
            far.y - self.pos.y,
        ]
        .into_iter()
        .fold(f64::INFINITY, f64::min);

        if inside >= 0. {
            inside < self.radius
        } else {
            self.reaches(rect.loc, rect.size)
        }
    }

    /// Whether the light reaches any of this rectangle.
    pub fn reaches(&self, loc: Point<f64, Logical>, size: Size<f64, Logical>) -> bool {
        let dx = (loc.x - self.pos.x)
            .max(self.pos.x - loc.x - size.w)
            .max(0.);
        let dy = (loc.y - self.pos.y)
            .max(self.pos.y - loc.y - size.h)
            .max(0.);
        dx.hypot(dy) < self.radius
    }
}

/// Whether the pointer is over space that bars have reserved, or within `radius` of it.
///
/// `zone` is what they have left of the output.
pub fn is_near_reserved(
    pos: Point<f64, Logical>,
    output_size: Size<f64, Logical>,
    zone: Rectangle<f64, Logical>,
    radius: f64,
) -> bool {
    let far = zone.loc + zone.size;
    let sides = [
        (zone.loc.x, pos.x - zone.loc.x),
        (zone.loc.y, pos.y - zone.loc.y),
        (output_size.w - far.x, far.x - pos.x),
        (output_size.h - far.y, far.y - pos.y),
    ];
    // Negative past the edge, over the bar itself.
    sides
        .into_iter()
        .any(|(reserved, distance)| reserved > 0. && distance < radius)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_near_only_the_sides_that_have_a_bar() {
        let output = Size::from((1000., 800.));
        let zone = Rectangle::new(Point::from((0., 32.)), Size::from((1000., 768.)));
        let near = |x, y| is_near_reserved(Point::from((x, y)), output, zone, 64.);

        assert!(near(500., 10.));
        assert!(near(500., 95.));
        assert!(!near(500., 96.));
        // The other edges of the output have nothing on them.
        assert!(!near(0., 400.));
        assert!(!near(999., 799.));

        let zone = Rectangle::from_size(output);
        assert!(!is_near_reserved(Point::from((0., 0.)), output, zone, 64.));
    }

    fn spot(x: f64, y: f64) -> PointerSpot {
        PointerSpot {
            pos: Point::from((x, y)),
            radius: 180.,
            presence: 1.,
        }
    }

    #[test]
    fn reaches_an_outline_from_either_side() {
        let window = Rectangle::new(Point::from((100., 100.)), Size::from((1000., 800.)));

        // In the middle of a large window its edges are out of reach.
        assert!(!spot(600., 500.).reaches_outline(window));
        // Close to an edge, inside and outside.
        assert!(spot(279., 500.).reaches_outline(window));
        assert!(!spot(280., 500.).reaches_outline(window));
        assert!(spot(92., 500.).reaches_outline(window));
        assert!(!spot(-80., 500.).reaches_outline(window));
        // By a corner the distance is round.
        assert!(!spot(-40., -40.).reaches_outline(window));
        assert!(spot(-20., -20.).reaches_outline(window));
    }

    #[test]
    fn keeps_its_size_on_screen_in_the_overview() {
        let spot = spot(500., 300.).within(Point::from((300., 100.)), 0.5);
        assert_eq!(spot.pos, Point::from((400., 400.)));
        assert_eq!(spot.radius, 360.);
    }
}
