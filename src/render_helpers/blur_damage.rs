//! Region and padding maths for updating only the damaged part of a blur.
//!
//! A dual Kawase blur is a chain of passes between textures of different sizes, each pixel of which
//! reads a small neighbourhood of the previous texture. Given the pixels that changed in one
//! texture, [`propagate()`] finds the pixels of the next one that read any of them; everything else
//! still holds what it would be redrawn to, as long as every texture is kept between frames.

use std::cmp::max;

use smithay::utils::{Rectangle, Size};

use crate::render_helpers::blur::BlurOptions;

/// Tile size that damage is rounded out to, in pixels of the texture in question.
///
/// This bounds the number of rects and removes overlap between them, at the cost of processing a
/// few more pixels than necessary.
const TILE: i32 = 16;

/// Slack for rounding in texture coordinate interpolation and filtering, in source texels.
const EPSILON: f64 = 1. / 64.;

/// Sizes of the blur textures, from the full-sized source down.
pub fn level_sizes<Kind>(size: Size<i32, Kind>, passes: usize) -> Vec<Size<i32, Kind>> {
    let halve = |size: &Size<i32, Kind>| Some(Size::new(max(1, size.w / 2), max(1, size.h / 2)));
    std::iter::successors(Some(size), halve)
        .take(passes + 1)
        .collect()
}

/// How far from its center a pixel samples when downsampling, in source texels.
pub fn down_reach(src: i32, dst: i32, offset: f64) -> f64 {
    // half_pixel * offset in blur_down.frag; half_pixel is half of the destination pixel.
    0.5 * offset.abs() * f64::from(src) / f64::from(dst)
}

/// How far from its center a pixel samples when upsampling, in source texels.
pub fn up_reach(offset: f64) -> f64 {
    // half_pixel * offset * 2 in blur_up.frag; half_pixel is half of the source pixel.
    offset.abs()
}

/// Range of `dst` pixels that read any of the `start..end` texels when drawing from a texture `src`
/// texels long, sampling up to `reach` source texels away with linear filtering.
fn propagate_axis(start: i32, end: i32, src: i32, dst: i32, reach: f64) -> (i32, i32) {
    let ratio = f64::from(dst) / f64::from(src);
    // Linear filtering reads a texel from up to one texel away from its center.
    let reach = reach + 0.5 + EPSILON;
    let lo = (f64::from(start) - reach) * ratio;
    let hi = (f64::from(end) + reach) * ratio;
    // Pixels whose center is strictly between lo and hi. Samples past the edge clamp to the edge
    // texel, which is closer to the pixel, so they are included too.
    let first = (lo - 0.5).floor() as i32 + 1;
    let last = (hi - 0.5).ceil() as i32;
    (first.clamp(0, dst), last.clamp(0, dst))
}

/// Area of the `dst`-sized texture that depends on `rect` in the `src`-sized texture.
pub fn propagate<Kind>(
    rect: Rectangle<i32, Kind>,
    src: Size<i32, Kind>,
    dst: Size<i32, Kind>,
    reach: impl Fn(i32, i32) -> f64,
) -> Rectangle<i32, Kind> {
    let (l, t) = (rect.loc.x, rect.loc.y);
    let (r, b) = (l + rect.size.w, t + rect.size.h);
    let (l, r) = propagate_axis(l, r, src.w, dst.w, reach(src.w, dst.w));
    let (t, b) = propagate_axis(t, b, src.h, dst.h, reach(src.h, dst.h));
    Rectangle::from_extremities((l, t), (r, b))
}

/// Sampling margin of the whole blur: how far away, in source pixels, a changed pixel can affect
/// the result. An upper bound that is the same for every position.
pub fn margin<Kind>(size: Size<i32, Kind>, options: Option<BlurOptions>) -> i32 {
    let Some(options) = options else {
        return 0;
    };

    let sizes = level_sizes(size, options.passes());
    let axis = |len: fn(&Size<i32, Kind>) -> i32| {
        let full = f64::from(len(&size));
        // Growth of one pass in destination pixels, plus half a pixel for rounding to whole ones,
        // converted to source pixels.
        let grow = |src: i32, dst: i32, reach: f64| {
            let (src, dst) = (f64::from(src), f64::from(dst));
            ((reach + 0.5 + EPSILON) * dst / src + 0.5) * full / dst
        };
        let passes = sizes.windows(2).map(|pair| {
            let (large, small) = (len(&pair[0]), len(&pair[1]));
            let down = grow(large, small, down_reach(large, small, options.offset));
            let up = grow(small, large, up_reach(options.offset));
            down + up
        });
        passes.sum::<f64>().ceil() as i32
    };
    max(axis(|size| size.w), axis(|size| size.h))
}

pub fn expand<Kind>(mut rect: Rectangle<i32, Kind>, by: i32) -> Rectangle<i32, Kind> {
    rect.loc.x -= by;
    rect.loc.y -= by;
    rect.size.w += by.saturating_mul(2);
    rect.size.h += by.saturating_mul(2);
    rect
}

/// Intersects every rect of `a` with every rect of `b`.
pub fn intersect<Kind>(
    a: &[Rectangle<i32, Kind>],
    b: &[Rectangle<i32, Kind>],
) -> Vec<Rectangle<i32, Kind>> {
    a.iter()
        .flat_map(|a| b.iter().filter_map(|b| a.intersection(*b)))
        .collect()
}

fn tiles_across(len: i32) -> usize {
    len.max(0).unsigned_abs().div_ceil(TILE.unsigned_abs()) as usize
}

/// Covers `rects` with few non-overlapping rects made of whole tiles, clipped to `size`.
pub fn cover<Kind>(
    rects: impl IntoIterator<Item = Rectangle<i32, Kind>>,
    size: Size<i32, Kind>,
) -> Vec<Rectangle<i32, Kind>> {
    let bounds = Rectangle::from_size(size);
    let columns = tiles_across(size.w);
    let rows = tiles_across(size.h);
    let mut tiles = vec![false; columns * rows];
    for rect in rects {
        let Some(rect) = rect.intersection(bounds).filter(|rect| !rect.is_empty()) else {
            continue;
        };
        let x1 = (rect.loc.x / TILE) as usize;
        let x2 = tiles_across(rect.loc.x + rect.size.w);
        let y1 = (rect.loc.y / TILE) as usize;
        let y2 = tiles_across(rect.loc.y + rect.size.h);
        for y in y1..y2 {
            tiles[y * columns + x1..y * columns + x2].fill(true);
        }
    }

    // Take each run of tiles in a row, and extend it down for as long as the same run repeats.
    let mut output = Vec::new();
    for y in 0..rows {
        let mut x = 0;
        while x < columns {
            if !tiles[y * columns + x] {
                x += 1;
                continue;
            }
            let run = tiles[y * columns + x..(y + 1) * columns]
                .iter()
                .take_while(|tile| **tile)
                .count();
            let mut bottom = y;
            while bottom < rows {
                let row = &mut tiles[bottom * columns..(bottom + 1) * columns];
                let same = row[x..x + run].iter().all(|tile| *tile)
                    && (x == 0 || !row[x - 1])
                    && row.get(x + run) != Some(&true);
                if !same {
                    break;
                }
                row[x..x + run].fill(false);
                bottom += 1;
            }
            let rect = Rectangle::from_extremities(
                (x as i32 * TILE, y as i32 * TILE),
                ((x + run) as i32 * TILE, bottom as i32 * TILE),
            );
            output.extend(rect.intersection(bounds));
            x += run;
        }
    }
    output
}

/// Total area of non-overlapping rects.
#[cfg(test)]
pub fn area<Kind>(rects: &[Rectangle<i32, Kind>]) -> i64 {
    rects
        .iter()
        .map(|rect| i64::from(rect.size.w) * i64::from(rect.size.h))
        .sum()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use smithay::utils::{Buffer, Point};

    use super::*;

    type Rect = Rectangle<i32, Buffer>;

    fn rect((x, y, w, h): (i32, i32, i32, i32)) -> Rect {
        Rectangle::new(Point::new(x, y), Size::new(w, h))
    }

    #[test]
    fn no_blur_needs_no_margin() {
        assert_eq!(margin(Size::<i32, Buffer>::new(100, 100), None), 0);
    }

    #[test]
    fn default_margin() {
        let options = BlurOptions {
            passes: 3,
            offset: 3.,
        };
        assert_eq!(
            margin(Size::<i32, Buffer>::new(3840, 2560), Some(options)),
            85
        );
    }

    #[test]
    fn halving_without_offset() {
        let (src, dst) = (Size::<i32, Buffer>::new(64, 64), Size::new(32, 32));
        // Destination pixel 5 covers texels 10 and 11, and samples right between them.
        let out = propagate(rect((10, 10, 2, 2)), src, dst, |_, _| 0.);
        assert_eq!(out, rect((5, 5, 1, 1)));
        let out = propagate(rect((11, 11, 2, 2)), src, dst, |_, _| 0.);
        assert_eq!(out, rect((5, 5, 2, 2)));
    }

    #[test]
    fn cover_merges_and_clips() {
        let size = Size::new(100, 50);
        let covered = cover([rect((3, 3, 20, 20)), rect((10, 10, 5, 30))], size);
        assert_eq!(covered, [rect((0, 0, 32, 32)), rect((0, 32, 16, 16))]);
        assert_eq!(
            cover([rect((90, 45, 50, 50))], size),
            [rect((80, 32, 20, 18))]
        );
        assert!(cover([rect((200, 0, 5, 5)), rect((5, 5, 0, 5))], size).is_empty());
    }

    prop_compose! {
        fn arb_rect(w: i32, h: i32)(
            x in 0..w, y in 0..h,
        )(
            rw in 1..=w - x, rh in 1..=h - y, x in Just(x), y in Just(y),
        ) -> Rect {
            rect((x, y, rw, rh))
        }
    }

    proptest! {
        /// Checks propagation against the texels that the shaders' extreme samples really read.
        #[test]
        fn propagate_includes_every_reader(
            src in 1..90i32, start in 0..90i32, len in 1..20i32, offset in 0f64..8., up: bool,
        ) {
            prop_assume!(start < src);
            let end = (start + len).min(src);
            let dst = if up { src * 2 + 1 } else { max(1, src / 2) };
            let reach = if up { up_reach(offset) } else { down_reach(src, dst, offset) };
            let (first, last) = propagate_axis(start, end, src, dst, reach);
            for x in 0..dst {
                let center = (f64::from(x) + 0.5) * f64::from(src) / f64::from(dst);
                let reads = [-1., -0.5, 0., 0.5, 1.].iter().any(|k| {
                    let texel = (center + k * reach - 0.5).floor() as i32;
                    [texel, texel + 1].iter().any(|t| (start..end).contains(&(*t).clamp(0, src - 1)))
                });
                prop_assert!(!reads || (first..last).contains(&x), "{x} not in {first}..{last}");
            }
        }

        #[test]
        fn margin_bounds_the_chain(
            (size, damage) in (1..700i32, 1..700i32)
                .prop_flat_map(|(w, h)| (Just(Size::new(w, h)), arb_rect(w, h))),
            passes in 1..6u8,
            offset in 0f64..8.,
        ) {
            let options = BlurOptions { passes, offset };
            let sizes = level_sizes(size, options.passes());
            let mut out = damage;
            for pair in sizes.windows(2) {
                out = propagate(out, pair[0], pair[1], |s, d| down_reach(s, d, offset));
            }
            for pair in sizes.windows(2).rev() {
                out = propagate(out, pair[1], pair[0], |_, _| up_reach(offset));
            }
            let bound = expand(damage, margin(size, Some(options)));
            prop_assert!(bound.contains_rect(out), "{out:?} not in {bound:?}");
        }

        #[test]
        fn cover_is_exact_on_tiles(rects in prop::collection::vec(arb_rect(200, 120), 0..8)) {
            let size = Size::new(200, 120);
            let covered = cover(rects.iter().copied(), size);
            let hits = |rects: &[Rect], p: Point<i32, Buffer>| {
                rects.iter().filter(|rect| rect.contains(p)).count()
            };
            for y in 0..size.h {
                for x in 0..size.w {
                    let tile = Rectangle::new(
                        Point::new(x / TILE * TILE, y / TILE * TILE),
                        Size::new(TILE, TILE),
                    );
                    let wanted = rects.iter().any(|rect| rect.overlaps(tile));
                    prop_assert_eq!(hits(&covered, Point::new(x, y)), usize::from(wanted));
                }
            }
        }
    }
}
