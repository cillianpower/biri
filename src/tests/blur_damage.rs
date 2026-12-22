//! Compares partial blur updates against blurring everything anew, on a real GL renderer.

use std::sync::Arc;

use niri_config::CornerRadius;
use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen, Texture as _};
use smithay::render_elements;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::render_helpers::background_effect::{
    BackgroundEffect, BackgroundEffectElement, RenderParams,
};
use crate::render_helpers::blur::PIXELS;
use crate::render_helpers::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render_helpers::xray::XrayPos;
use crate::render_helpers::{render_to_vec, resources, shaders, RenderCtx, RenderTarget};
use crate::utils::region::TransformedRegion;

render_elements! {
    TestElement<=GlesRenderer>;
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    Effect=BackgroundEffectElement,
    Solid=SolidColorRenderElement,
}

/// Scale from the logical coordinates in the tests to pixels.
///
/// The output itself has a scale of 1, as pictures drawn at a fractional output scale get resampled
/// slightly differently depending on the damage, blur or not. The blur sees the same fractional
/// geometry either way.
const SCALE: f64 = 1.5;

type LogicalRect = Rectangle<i32, Logical>;

fn rect(x: i32, y: i32, w: i32, h: i32) -> LogicalRect {
    Rectangle::new(Point::new(x, y), Size::new(w, h))
}

/// A picture drawn at one buffer pixel per output pixel.
struct Picture {
    buffer: MemoryRenderBuffer,
    size: Size<i32, Buffer>,
    /// In logical coordinates.
    loc: Point<i32, Logical>,
}

impl Picture {
    fn new(area: LogicalRect) -> Self {
        let size: Size<i32, Physical> = area.size.to_f64().to_physical_precise_round(SCALE);
        let size = Size::new(size.w, size.h);
        let buffer = MemoryRenderBuffer::new(Fourcc::Abgr8888, size, 1, Transform::Normal, None);
        let mut rv = Self {
            buffer,
            size,
            loc: area.loc,
        };
        rv.scribble(Rectangle::from_size(size), 0);
        rv
    }

    /// Replaces a part with coarse high-contrast noise and damages it.
    fn scribble(&mut self, area: Rectangle<i32, Buffer>, seed: u8) {
        let Some(area) = area.intersection(Rectangle::from_size(self.size)) else {
            return;
        };
        let width = self.size.w;
        let draw = |data: &mut [u8]| {
            for y in area.loc.y..area.loc.y + area.size.h {
                for x in area.loc.x..area.loc.x + area.size.w {
                    let i = ((y * width + x) * 4) as usize;
                    let cell = ((x / 7 * 31) ^ (y / 5 * 57)) as u8;
                    let value = cell.wrapping_mul(97).wrapping_add(seed);
                    let color = [value, value.rotate_left(3), !value, 255];
                    data[i..i + 4].copy_from_slice(&color);
                }
            }
            Ok::<_, ()>(vec![area])
        };
        self.buffer.render().draw(draw).unwrap();
    }

    fn render(&self, renderer: &mut GlesRenderer) -> TestElement {
        let loc: Point<i32, Physical> = self.loc.to_f64().to_physical_precise_round(SCALE);
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            loc.to_f64(),
            &self.buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        )
        .unwrap()
        .into()
    }
}

struct Effect {
    effect: BackgroundEffect,
    geometry: LogicalRect,
    region: Option<Arc<Vec<LogicalRect>>>,
}

impl Effect {
    fn new(geometry: LogicalRect, region: Option<Vec<LogicalRect>>) -> Self {
        let mut effect = BackgroundEffect::new();
        effect.update_config(niri_config::Blur::default());
        let options = niri_config::BackgroundEffect {
            blur: Some(true),
            xray: Some(false),
            ..Default::default()
        };
        effect.update_render_elements(CornerRadius::default(), options, region.is_some());
        Self {
            effect,
            geometry,
            region: region.map(Arc::new),
        }
    }

    fn set_region(&mut self, region: Vec<LogicalRect>) {
        self.region = Some(Arc::new(region));
        // As the surface commit handler does.
        self.effect.damage();
    }
}

struct Scene {
    /// Bottom to top: background, window, effects, overlay.
    background: Picture,
    window: Picture,
    effects: Vec<Effect>,
    overlay: Option<(SolidColorBuffer, Point<f64, Logical>)>,
    transform: Transform,
}

impl Scene {
    fn new(size: Size<i32, Logical>, effects: Vec<Effect>) -> Self {
        Self {
            background: Picture::new(Rectangle::from_size(size)),
            window: Picture::new(rect(200, 150, 160, 120)),
            effects,
            overlay: None,
            transform: Transform::Normal,
        }
    }

    fn mode(&self) -> Size<i32, Physical> {
        let size = Size::new(self.background.size.w, self.background.size.h);
        self.transform.transform_size(size)
    }

    fn elements(&mut self, renderer: &mut GlesRenderer) -> Vec<TestElement> {
        let mut elements = Vec::new();
        if let Some((buffer, loc)) = &self.overlay {
            let elem = SolidColorRenderElement::from_buffer(buffer, *loc, 1., Kind::Unspecified);
            elements.push(elem.into());
        }
        for effect in self.effects.iter_mut().rev() {
            let geometry = effect.geometry.to_f64().upscale(SCALE);
            let ctx = RenderCtx {
                renderer: &mut *renderer,
                target: RenderTarget::Output,
                xray: None,
                shader_time: 0.,
            };
            let params = RenderParams {
                geometry,
                subregion: effect.region.clone().map(|rects| TransformedRegion {
                    rects,
                    scale: Scale::from(SCALE),
                    offset: geometry.loc,
                }),
                clip: None,
                scale: 1.,
            };
            let pos = XrayPos {
                pos_in_backdrop: Point::default(),
                zoom: 1.,
            };
            effect
                .effect
                .render(ctx, None, params, pos, None, &mut |elem| {
                    elements.push(elem.into())
                });
        }
        elements.push(self.window.render(renderer));
        elements.push(self.background.render(renderer));
        elements
    }
}

fn make_renderer() -> GlesRenderer {
    let mut renderer = unsafe {
        let display = EGLDisplay::new(EGLSurfacelessDisplay).unwrap();
        GlesRenderer::new(EGLContext::new(&display).unwrap()).unwrap()
    };
    resources::init(&mut renderer);
    shaders::init(&mut renderer);
    renderer
}

/// A swapchain drawn to through a damage tracker, like a real output.
struct Swapchain {
    tracker: OutputDamageTracker,
    /// Textures and the frame number that each was last drawn on.
    buffers: Vec<(GlesTexture, Option<usize>)>,
    frame: usize,
}

impl Swapchain {
    fn new(renderer: &mut GlesRenderer, scene: &Scene, buffers: usize) -> Self {
        let mode = scene.mode();
        let size = Size::new(mode.w, mode.h);
        let mut create = || renderer.create_buffer(Fourcc::Abgr8888, size).unwrap();
        Self {
            tracker: OutputDamageTracker::new(mode, 1., scene.transform),
            buffers: (0..buffers).map(|_| (create(), None)).collect(),
            frame: 0,
        }
    }

    /// Draws the next frame into the given buffer.
    fn draw(&mut self, renderer: &mut GlesRenderer, scene: &mut Scene, buffer: usize) {
        let (texture, last) = &mut self.buffers[buffer];
        let age = last.map_or(0, |last| self.frame - last);
        let elements = scene.elements(renderer);
        let mut target = renderer.bind(texture).unwrap();
        let result = self
            .tracker
            .render_output(renderer, &mut target, age, &elements, Color32F::TRANSPARENT)
            .unwrap();
        // The tracker doesn't count frames without damage.
        if result.damage.is_some() {
            *last = Some(self.frame);
            self.frame += 1;
        }
    }

    fn read(&mut self, renderer: &mut GlesRenderer, buffer: usize) -> Vec<u8> {
        let texture = &mut self.buffers[buffer].0;
        let size = texture.size();
        let target = renderer.bind(texture).unwrap();
        let mapping = renderer
            .copy_framebuffer(&target, Rectangle::from_size(size), Fourcc::Abgr8888)
            .unwrap();
        drop(target);
        renderer.map_texture(&mapping).unwrap().to_vec()
    }
}

#[derive(Debug, Default)]
struct Outcome {
    /// Largest difference in any channel of any pixel in any frame.
    max_diff: u8,
    /// Pixels drawn by all blur passes, partially and for the reference.
    partial: i64,
    full: i64,
}

/// Runs `step` before each frame, and compares each frame against one with new textures, which has
/// no earlier state to go by and blurs everything.
fn compare(
    renderer: &mut GlesRenderer,
    scene: &mut Scene,
    frames: usize,
    mut step: impl FnMut(&mut Scene, usize),
) -> Outcome {
    let mut swapchain = Swapchain::new(renderer, scene, 3);
    // Get past the first full draws.
    for buffer in 0..3 {
        scene
            .background
            .scribble(Rectangle::from_size(Size::new(1, 1)), buffer as u8);
        swapchain.draw(renderer, scene, buffer);
    }

    let mut outcome = Outcome::default();
    let mut rng = fastrand::Rng::with_seed(frames as u64);
    for frame in 0..frames {
        step(scene, frame);

        // Mostly in order, sometimes not, for varied buffer ages.
        let buffer = if rng.u8(0..4) == 0 {
            rng.usize(0..3)
        } else {
            frame % 3
        };
        PIXELS.set(0);
        swapchain.draw(renderer, scene, buffer);
        outcome.partial += PIXELS.take();
        let actual = swapchain.read(renderer, buffer);

        let elements = scene.elements(renderer);
        let mode = scene.mode();
        let expected = render_to_vec(
            renderer,
            mode,
            Scale::from(1.),
            scene.transform,
            Fourcc::Abgr8888,
            elements.iter().rev(),
        )
        .unwrap();
        outcome.full += PIXELS.take();

        assert_eq!(actual.len(), expected.len());
        let diff = std::iter::zip(&actual, &expected).map(|(a, b)| a.abs_diff(*b));
        let max_diff = diff.max().unwrap();
        outcome.max_diff = outcome.max_diff.max(max_diff);
    }
    outcome
}

/// A bar over the top and rounded inner corners, on a surface covering the output.
fn bar(size: Size<i32, Logical>) -> Vec<LogicalRect> {
    let mut region = vec![rect(0, 0, size.w, 30)];
    for i in 0..8 {
        region.push(rect(0, 30 + i, 8 - i, 1));
        region.push(rect(size.w - 8 + i, 30 + i, 8 - i, 1));
    }
    region
}

/// A connected frame around the output.
fn frame(size: Size<i32, Logical>) -> Vec<LogicalRect> {
    let mut region = bar(size);
    region.push(rect(0, 38, 6, size.h - 44));
    region.push(rect(size.w - 6, 38, 6, size.h - 44));
    region.push(rect(0, size.h - 6, size.w, 6));
    region
}

fn screen_size() -> Size<i32, Logical> {
    Size::new(600, 400)
}

fn report(name: &str, outcome: &Outcome) {
    let percent = 100. * outcome.partial as f64 / outcome.full as f64;
    println!(
        "{name}: max diff {}, blur pixels {percent:.1}% of full",
        outcome.max_diff
    );
}

#[test]
fn egl_partial_blur_matches_full_blur() {
    let mut renderer = make_renderer();
    let screen = Rectangle::from_size(screen_size());
    let buffer_rect = |x, y, w, h| Rectangle::new(Point::new(x, y), Size::new(w, h));

    let mut run = |name: &str, effects: Vec<Effect>, step: &mut dyn FnMut(&mut Scene, usize)| {
        let mut scene = Scene::new(screen_size(), effects);
        let outcome = compare(&mut renderer, &mut scene, 30, step);
        report(name, &outcome);
        assert_eq!(outcome.max_diff, 0, "{name}");
        outcome
    };

    let outcome = run(
        "small damage under the region",
        vec![Effect::new(screen, Some(bar(screen_size())))],
        &mut |scene, i| {
            let area = buffer_rect(20 + i as i32 * 25, 10, 13, 9);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );
    assert!(outcome.partial * 4 < outcome.full);

    // The bar ends at 45 physical pixels, its corners at 57.
    let outcome = run(
        "damage just outside the region",
        vec![Effect::new(screen, Some(bar(screen_size())))],
        &mut |scene, i| {
            let area = buffer_rect(20 + i as i32 * 25, 60 + i as i32 * 3, 13, 9);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );
    assert!(outcome.partial * 4 < outcome.full);

    let outcome = run(
        "damage out of reach",
        vec![Effect::new(screen, Some(bar(screen_size())))],
        &mut |scene, i| {
            let area = buffer_rect(20 + i as i32 * 25, 300, 13, 9);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );
    assert_eq!(outcome.partial, 0);

    let outcome = run(
        "thin full-screen frame",
        vec![Effect::new(screen, Some(frame(screen_size())))],
        &mut |scene, i| {
            // Around the output, crossing the edges.
            let (x, y) = [(-5, 7), (430, -4), (890, 200), (300, 580), (450, 300)][i % 5];
            let area = buffer_rect(x, y + i as i32, 40, 30);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );
    assert!(outcome.partial * 4 < outcome.full);

    run(
        "moving and resizing region",
        vec![Effect::new(screen, Some(bar(screen_size())))],
        &mut |scene, i| {
            let i = i as i32;
            if i % 3 != 2 {
                let region = vec![rect(i * 9, i * 7, 100 + i * 5, 40 + i % 4 * 10)];
                scene.effects[0].set_region(region);
            }
            let area = buffer_rect(i * 14, i * 11 + 50, 50, 30);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );

    run(
        "moving and resizing element",
        vec![Effect::new(rect(10, 10, 100, 50), None)],
        &mut |scene, i| {
            let i = i as i32;
            if i % 3 != 2 {
                // Ends up partly off-screen.
                let size = 100 + i % 5 * 7;
                scene.effects[0].geometry = rect(i * 18 - 40, i * 11 - 20, size, size / 2);
            }
            let area = buffer_rect(i * 27 - 60, i * 16 - 30, 50, 30);
            scene.background.scribble(area, (i as u8).wrapping_mul(40));
        },
    );
}

#[test]
fn egl_partial_blur_matches_full_blur_random() {
    let mut renderer = make_renderer();
    let screen = Rectangle::from_size(screen_size());

    let mut total = Outcome::default();
    for seed in 0..6 {
        let mut rng = fastrand::Rng::with_seed(seed);
        // A frame, and a menu that blurs over both the window and the frame's own blur.
        let effects = vec![
            Effect::new(screen, Some(frame(screen_size()))),
            Effect::new(rect(150, 10, 151, 133), None),
        ];
        let mut scene = Scene::new(screen_size(), effects);
        scene.transform =
            [Transform::Normal, Transform::_90, Transform::Flipped180][seed as usize % 3];

        let outcome = compare(&mut renderer, &mut scene, 40, |scene, _| {
            for _ in 0..rng.usize(1..3) {
                let (w, h) = (rng.i32(1..60), rng.i32(1..60));
                let area = |size: Size<i32, Buffer>, rng: &mut fastrand::Rng| {
                    let loc = Point::new(rng.i32(0..size.w), rng.i32(0..size.h));
                    Rectangle::new(loc, Size::new(w, h))
                };
                match rng.u8(0..12) {
                    0..4 => {
                        let area = area(scene.background.size, &mut rng);
                        scene.background.scribble(area, rng.u8(..));
                    }
                    4..8 => {
                        let area = area(scene.window.size, &mut rng);
                        scene.window.scribble(area, rng.u8(..));
                    }
                    8 => scene.window.loc = Point::new(rng.i32(-50..500), rng.i32(-50..350)),
                    9 => {
                        // Something opaque that hides parts of the blur.
                        let size = Size::new(f64::from(w * 6), f64::from(h * 6));
                        let loc = Point::new(rng.i32(0..750), rng.i32(0..450)).to_f64();
                        let buffer = SolidColorBuffer::new(size, [0.2, 0.4, 0.6, 1.]);
                        scene.overlay = rng.bool().then_some((buffer, loc));
                    }
                    10 => {
                        let mut region = frame(screen_size());
                        region.push(rect(rng.i32(20..500), 60, w, h));
                        scene.effects[0].set_region(region);
                    }
                    _ => {
                        let loc = Point::new(rng.i32(0..440), rng.i32(0..260));
                        scene.effects[1].geometry.loc = loc;
                    }
                }
            }
        });
        assert_eq!(outcome.max_diff, 0, "seed {seed}");
        total.partial += outcome.partial;
        total.full += outcome.full;
    }
    report("random", &total);
}
