//! Windows that open and close with a shader of the config's, on a real renderer.

use std::cell::OnceCell;
use std::time::Duration;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element as _, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{
    Bind as _, Color32F, ExportMem as _, Frame as _, ImportMem as _, Offscreen, Renderer as _,
};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use super::effect_buffer::renderer;
use crate::animation::{Animation, Clock};
use crate::layout::closing_window::ClosingWindow;
use crate::layout::opening_window::OpenAnimation;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::snapshot::RenderSnapshot;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};
use crate::render_helpers::texture_pool::{self, PooledTexture};
use crate::render_helpers::{shaders, RenderCtx, RenderTarget};
use crate::utils::transaction::TransactionBlocker;

const SCALE: f64 = 1.5;
const SCREEN: (i32, i32) = (360, 300);
// Its shadow is 9 logical pixels wide all around, and the shaders leave it out.
const WINDOW: (f64, f64) = (120., 90.);
const SHADOW: f64 = 8.;

const SHADER: &str = r"
    vec4 picture(vec3 coords_geo, float p) {
        vec2 c = (coords_geo.xy - vec2(0.5)) / mix(0.9, 1.0, p) + vec2(0.5);
        if (c.x < 0.0 || c.x > 1.0 || c.y < 0.0 || c.y > 1.0) return vec4(0.0);
        vec3 tex = niri_geo_to_tex * vec3(c, 1.0);
        return texture2D(niri_tex, tex.st) * p;
    }
    vec4 open_color(vec3 coords_geo, vec3 size_geo) { return picture(coords_geo, niri_clamped_progress); }
    vec4 close_color(vec3 coords_geo, vec3 size_geo) { return picture(coords_geo, 1.0 - niri_clamped_progress); }
";

/// A window with edges in it and something all around it, relative to its geometry.
fn window(renderer: &mut GlesRenderer) -> PrimaryGpuTextureRenderElement {
    let px = |v: f64| (v * SCALE) as i32;
    let (w, h) = (px(WINDOW.0 + 2. * SHADOW), px(WINDOW.1 + 2. * SHADOW));
    let inside = |x: i32, at: f64, size: f64| (px(at)..px(at + size)).contains(&x);
    let mut pixels = vec![];
    for y in 0..h {
        for x in 0..w {
            pixels.extend_from_slice(match () {
                _ if !(inside(x, SHADOW, WINDOW.0) && inside(y, SHADOW, WINDOW.1)) => {
                    &[0, 0, 0, 90]
                }
                _ if (x / 20 + y / 20) % 2 == 0 => &[200, 120, 40, 255],
                _ => &[20, 40, 60, 128],
            });
        }
    }
    let texture = renderer
        .import_memory(&pixels, Fourcc::Abgr8888, (w, h).into(), false)
        .unwrap();
    let buffer = TextureBuffer::from_texture(renderer, texture, SCALE, Transform::Normal, vec![]);
    let at = Point::from((-SHADOW, -SHADOW));
    let kind = Kind::Unspecified;
    PrimaryGpuTextureRenderElement(TextureRenderElement::from_texture_buffer(
        buffer, at, 1., None, None, kind,
    ))
}

fn halfway() -> (Clock, Animation) {
    let clock = Clock::with_time(Duration::ZERO);
    let config = niri_config::Animation {
        off: false,
        kind: niri_config::animations::Kind::Easing(niri_config::animations::EasingParams {
            duration_ms: 100,
            curve: niri_config::animations::Curve::Linear,
        }),
    };
    let anim = Animation::new(clock.clone(), 0., 1., 0., config);
    let mut clock = clock;
    clock.set_unadjusted(Duration::from_millis(40));
    (clock, anim)
}

fn draw(
    renderer: &mut GlesRenderer,
    element: &impl RenderElement<GlesRenderer>,
) -> (Vec<u8>, Rectangle<i32, Physical>) {
    let size = SCREEN.into();
    let mut target: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size).unwrap();
    let mut tracker = OutputDamageTracker::new(SCREEN, SCALE, Transform::Normal);
    let mut fb = renderer.bind(&mut target).unwrap();
    let ground = Color32F::new(0.1, 0.3, 0.2, 1.);
    tracker
        .render_output(renderer, &mut fb, 0, &[element], ground)
        .unwrap();
    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size(size), Fourcc::Abgr8888)
        .unwrap();
    let pixels = renderer.map_texture(&mapping).unwrap().to_vec();
    (pixels, element.geometry(Scale::from(SCALE)))
}

fn same(a: &[u8], b: &[u8]) {
    let worst = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 1, "off by {worst}");
    let ground = &a[..4];
    assert!(a.chunks(4).any(|pixel| pixel != ground), "nothing is there");
}

fn closing(
    renderer: &mut GlesRenderer,
    pos: Point<f64, Logical>,
    within_window: bool,
) -> (ClosingWindow, Clock) {
    let blocked_out = vec![window(renderer)];
    let (closing, clock) = try_closing(renderer, pos, within_window, blocked_out);
    (closing.unwrap(), clock)
}

fn try_closing(
    renderer: &mut GlesRenderer,
    pos: Point<f64, Logical>,
    within_window: bool,
    blocked_out: Vec<PrimaryGpuTextureRenderElement>,
) -> (anyhow::Result<ClosingWindow>, Clock) {
    let (clock, anim) = halfway();
    let snapshot = RenderSnapshot {
        contents: vec![window(renderer)],
        contents_with_blocked_out_bg: None,
        blocked_out_contents: blocked_out,
        block_out_from: None,
        size: Size::from(WINDOW),
        texture: OnceCell::new(),
        texture_with_blocked_out_bg: OnceCell::new(),
        blocked_out_texture: OnceCell::new(),
    };
    let closing = ClosingWindow::new(
        renderer,
        snapshot,
        Scale::from(SCALE),
        Size::from(WINDOW),
        pos,
        TransactionBlocker::completed(),
        anim,
        within_window,
    );
    (closing, clock)
}

fn ctx(renderer: &mut GlesRenderer) -> RenderCtx<'_, GlesRenderer> {
    RenderCtx {
        renderer,
        target: RenderTarget::Output,
        xray: None,
        shader_time: 0.,
    }
}

/// A shader that stays within the window looks the same when it is drawn over the window alone.
#[test]
fn egl_a_closing_window_is_drawn_over_itself_alone() {
    let mut renderer = renderer();
    shaders::set_custom_close_program(&mut renderer, Some(SHADER));
    let scale = Scale::from(SCALE);
    // In the middle of the view, over its left edge, and over the one at the bottom and right.
    let view = Rectangle::new(Point::from((300., 0.)), Size::from((240., 200.)));
    for at in [(340., 50.), (250., 20.), (500., 160.)] {
        let pos = Point::from(at);
        let mut drawn = [false, true].map(|within| {
            let (closing, _clock) = closing(&mut renderer, pos, within);
            let element = closing.render(ctx(&mut renderer), view, scale).unwrap();
            draw(&mut renderer, &element)
        });
        let [(all, all_area), (window, area)] = &mut drawn;
        same(all, window);
        assert_eq!(all_area.size, SCREEN.into());
        let most = Size::<_, Logical>::from(WINDOW).to_physical_precise_round(scale);
        assert!(area.size.w <= most.w && area.size.h <= most.h, "{area:?}");
        assert!(Rectangle::from_size(SCREEN.into()).contains_rect(*area));
    }

    // Out of view there is nothing to draw.
    let (closing, _clock) = closing(&mut renderer, Point::from((900., 50.)), true);
    assert!(closing.render(ctx(&mut renderer), view, scale).is_none());
}

#[test]
fn egl_an_opening_window_is_drawn_over_itself_alone() {
    let mut renderer = renderer();
    shaders::set_custom_open_program(&mut renderer, Some(SHADER));
    let scale = Scale::from(SCALE);
    let drawn = [false, true].map(|within| {
        let (_clock, anim) = halfway();
        let open = OpenAnimation::new(anim, within);
        let elements = [window(&mut renderer)];
        let size = Size::from(WINDOW);
        let at = Point::from((60., 40.));
        let (element, data) = open
            .render(&mut renderer, &elements, size, at, scale, 1.)
            .unwrap();
        assert_eq!(&data.id, element.id());
        draw(&mut renderer, &element)
    });
    let [(all, _), (window, area)] = &drawn;
    same(all, window);
    let whole = Rectangle::new(Point::from((90, 60)), Size::from((180, 135)));
    assert_eq!(*area, whole);
}

/// Another element in each frame would damage all of it and everything that is made of what is
/// under it.
#[test]
fn egl_an_opening_or_closing_window_stays_the_same_element() {
    let mut renderer = renderer();
    shaders::set_custom_close_program(&mut renderer, Some(SHADER));
    shaders::set_custom_open_program(&mut renderer, Some(SHADER));
    let scale = Scale::from(SCALE);

    let (closing, _clock) = closing(&mut renderer, Point::from((10., 10.)), false);
    let view = Rectangle::from_size(Size::from((240., 200.)));
    let mut frame = || {
        let element = closing.render(ctx(&mut renderer), view, scale).unwrap();
        (element.id().clone(), element.current_commit())
    };
    let (one, next) = (frame(), frame());
    assert_eq!(one.0, next.0);
    assert_ne!(one.1, next.1);

    let (_clock, anim) = halfway();
    let open = OpenAnimation::new(anim, false);
    let elements = [window(&mut renderer)];
    let mut frame = || {
        let (size, at) = (Size::from(WINDOW), Point::from((0., 0.)));
        let (element, _) = open
            .render(&mut renderer, &elements, size, at, scale, 1.)
            .unwrap();
        (element.id().clone(), element.current_commit())
    };
    let (one, next) = (frame(), frame());
    assert_eq!(one.0, next.0);
    assert_ne!(one.1, next.1);
}

/// Nobody ever asks for the picture that hides the window when no rule says so.
#[test]
fn egl_closing_needs_no_blocked_out_picture_without_a_rule() {
    let mut renderer = renderer();
    let (closing, _clock) = try_closing(&mut renderer, Point::default(), false, vec![]);
    closing.unwrap();
}

/// A texture is taken again once nobody uses it, and not before.
#[test]
fn egl_textures_wait_for_their_next_use() {
    let mut renderer = renderer();
    texture_pool::clear();
    let mut make = |w, h| PooledTexture::new(&mut renderer, Size::from((w, h))).unwrap();

    let first = make(400, 300);
    let id = first.tex_id();
    let used: GlesTexture = GlesTexture::clone(&first);
    drop(first);
    assert_eq!(texture_pool::waiting(), 1);
    // Something still draws it.
    let second = make(400, 300);
    assert_ne!(second.tex_id(), id);
    drop(used);
    // Another size is another texture.
    let third = make(401, 300);
    assert_ne!(third.tex_id(), id);
    let fourth = make(400, 300);
    assert_eq!(fourth.tex_id(), id);
    assert_eq!(texture_pool::waiting(), 0);

    // Small ones aren't worth it, and they never take more than 128 MiB.
    drop(make(20, 20));
    assert_eq!(texture_pool::waiting(), 0);
    let big: Vec<_> = (0..6).map(|i| make(3840, 2160 + i)).collect();
    drop(big);
    assert_eq!(texture_pool::waiting(), 4);
    texture_pool::clear();
}

/// What was in a texture before doesn't show in what is drawn to it next.
#[test]
fn egl_nothing_is_left_of_the_window_before() {
    let mut renderer = renderer();
    let scale = Scale::from(SCALE);
    shaders::set_custom_close_program(&mut renderer, Some(SHADER));
    let view = Rectangle::from_size(Size::from((240., 200.)));
    let mut dirty = false;
    let mut closed = || {
        texture_pool::clear();
        if dirty {
            // As large as the closing window's, and all red.
            let size = window(&mut renderer).geometry(scale).size;
            let size = size.to_logical(1).to_buffer(1, Transform::Normal);
            let mut texture = PooledTexture::new(&mut renderer, size).unwrap();
            let mut target = renderer.bind(&mut *texture).unwrap();
            let size = Size::from((size.w, size.h));
            let mut frame = renderer
                .render(&mut target, size, Transform::Normal)
                .unwrap();
            let red = Color32F::new(1., 0., 0., 1.);
            frame.clear(red, &[Rectangle::from_size(size)]).unwrap();
            let _ = frame.finish().unwrap();
            drop(target);
            drop(texture);
            assert_eq!(texture_pool::waiting(), 1);
        }
        let (closing, _clock) = closing(&mut renderer, Point::from((60., 40.)), true);
        assert_eq!(texture_pool::waiting(), 0);
        dirty = true;
        let element = closing.render(ctx(&mut renderer), view, scale).unwrap();
        draw(&mut renderer, &element).0
    };
    let (clean, reused) = (closed(), closed());
    same(&clean, &reused);
}
