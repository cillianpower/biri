//! The picture behind blurred windows, on a real renderer.

use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{
    Bind, Color32F, ExportMem, Frame, ImportMem, Offscreen, Renderer, Texture,
};
use smithay::utils::{Rectangle, Scale, Size, Transform};

use crate::render_helpers::background_effect::RenderParams;
use crate::render_helpers::blur::{Blur, BlurOptions};
use crate::render_helpers::effect_buffer::EffectBuffer;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::shaders;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};
use crate::render_helpers::xray::{Xray, XrayPos};
use crate::render_helpers::{RenderCtx, RenderTarget};

const OPTIONS: BlurOptions = BlurOptions {
    passes: 3,
    offset: 2.,
};

pub fn renderer() -> GlesRenderer {
    let mut renderer = unsafe {
        let display = EGLDisplay::new(EGLSurfacelessDisplay).unwrap();
        GlesRenderer::new(EGLContext::new(&display).unwrap()).unwrap()
    };
    crate::render_helpers::resources::init(&mut renderer);
    shaders::init(&mut renderer);
    renderer
}

/// One picture over all of it, as a wallpaper is: edges and thin lines, or plain white.
fn fill(renderer: &mut GlesRenderer, buffer: &mut EffectBuffer, w: i32, h: i32, white: bool) {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let within = |x0: i32, y0: i32, cw: i32, ch: i32| {
                (x0..x0 + cw).contains(&x) && (y0..y0 + ch).contains(&y)
            };
            pixels.extend_from_slice(match () {
                _ if white => &[255, 255, 255, 255],
                _ if within(w / 8, h / 4, w / 4, h / 3) => &[255, 230, 50, 255],
                _ if within(w / 2, 0, 1, h) => &[255, 255, 255, 255],
                _ if within(0, h * 3 / 4, w, 3) => &[50, 255, 100, 255],
                _ if within(w * 5 / 8, h / 8, w / 3, h / 2) => &[75, 50, 255, 255],
                _ => &[13, 26, 26, 255],
            });
        }
    }
    let texture = renderer
        .import_memory(&pixels, Fourcc::Abgr8888, (w, h).into(), false)
        .unwrap();
    let texture = TextureBuffer::from_texture(renderer, texture, 1., Transform::Normal, vec![]);
    let elem = TextureRenderElement::from_texture_buffer(
        texture,
        (0., 0.),
        1.,
        None,
        None,
        Kind::Unspecified,
    );
    buffer
        .elements()
        .push(PrimaryGpuTextureRenderElement(elem).into());
}

fn read(renderer: &mut GlesRenderer, texture: &GlesTexture) -> Vec<u8> {
    let mut texture = texture.clone();
    let size = texture.size();
    let fb = renderer.bind(&mut texture).unwrap();
    let mapping = renderer
        .copy_framebuffer(&fb, Rectangle::from_size(size), Fourcc::Abgr8888)
        .unwrap();
    drop(fb);
    renderer.map_texture(&mapping).unwrap().to_vec()
}

fn render(renderer: &mut GlesRenderer, buffer: &mut EffectBuffer, blur: bool) -> GlesTexture {
    assert!(buffer.prepare(renderer, blur));
    let mut target: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, (8, 8).into())
        .unwrap();
    let mut fb = renderer.bind(&mut target).unwrap();
    let mut frame = renderer
        .render(&mut fb, (8, 8).into(), Transform::Normal)
        .unwrap();
    buffer.render(&mut frame, blur).unwrap()
}

fn buffer(renderer: &mut GlesRenderer, w: i32, h: i32) -> EffectBuffer {
    let mut buffer = EffectBuffer::new();
    buffer.update_size(Size::from((w, h)), Scale::from(1.));
    buffer.update_blur_options(OPTIONS);
    fill(renderer, &mut buffer, w, h, false);
    buffer
}

/// A wallpaper that stands still, with a small square somewhere on it.
fn fill_with_square(
    buffer: &mut EffectBuffer,
    pictures: &[TextureBuffer<GlesTexture>; 2],
    at: (f64, f64),
) {
    let elem = |picture: usize, loc: (f64, f64)| {
        let picture = pictures[picture].clone();
        let kind = Kind::Unspecified;
        let elem = TextureRenderElement::from_texture_buffer(picture, loc, 1., None, None, kind);
        PrimaryGpuTextureRenderElement(elem).into()
    };
    let elements = buffer.elements();
    elements.push(elem(1, at));
    elements.push(elem(0, (0., 0.)));
}

/// What is said to have changed is all that did, as far as the blur carries it, and not much more.
#[test]
fn egl_a_part_that_changes_is_all_that_is_damaged() {
    let mut renderer = renderer();
    let (w, h) = (640, 480);
    let mut picture = |w: i32, h: i32, pixel: &dyn Fn(i32, i32) -> [u8; 4]| {
        let pixels: Vec<u8> = (0..w * h).flat_map(|i| pixel(i % w, i / w)).collect();
        let size = (w, h).into();
        let texture = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, size, false)
            .unwrap();
        TextureBuffer::from_texture(&renderer, texture, 1., Transform::Normal, vec![])
    };
    let pictures = [
        picture(w, h, &|x, y| [x as u8, y as u8, (x ^ y) as u8, 255]),
        picture(24, 16, &|_, _| [255, 255, 255, 255]),
    ];

    for options in [(1, 2.), (2, 1.), (3, 2.), (3, 4.5), (4, 3.)] {
        let (passes, offset) = options;
        for blur in [false, true] {
            let mut buffer = EffectBuffer::new();
            buffer.update_size(Size::from((w, h)), Scale::from(1.));
            buffer.update_blur_options(BlurOptions { passes, offset });

            fill_with_square(&mut buffer, &pictures, (300., 200.));
            let texture = render(&mut renderer, &mut buffer, blur);
            let before = read(&mut renderer, &texture);
            drop(texture);
            let commit = buffer.commit(blur);
            // Nothing is known of before the first, and nothing has changed since.
            assert!(buffer.damage_since(blur, None).is_none());
            assert_eq!(buffer.damage_since(blur, Some(commit)).unwrap(), []);

            fill_with_square(&mut buffer, &pictures, (311., 207.));
            let texture = render(&mut renderer, &mut buffer, blur);
            let after = read(&mut renderer, &texture);
            let size = texture.size();
            let damage = buffer.damage_since(blur, Some(commit)).unwrap();

            // It is the same as one that is made from nothing.
            let mut other = EffectBuffer::new();
            other.update_size(Size::from((w, h)), Scale::from(1.));
            other.update_blur_options(BlurOptions { passes, offset });
            fill_with_square(&mut other, &pictures, (311., 207.));
            let texture = render(&mut renderer, &mut other, blur);
            assert!(
                after == read(&mut renderer, &texture),
                "{options:?}, blur: {blur}"
            );

            let scale = f64::from(w) / f64::from(size.w);
            let mut changed = 0;
            for (i, (a, b)) in before.chunks(4).zip(after.chunks(4)).enumerate() {
                if a == b {
                    continue;
                }
                changed += 1;
                let (x, y) = (i as i32 % size.w, i as i32 / size.w);
                let pixel = Rectangle::new((x, y).into(), (1, 1).into()).to_f64();
                let pixel = pixel.upscale(scale);
                assert!(
                    damage.iter().any(|rect| rect.contains_rect(pixel)),
                    "{options:?}, blur: {blur}, {x}, {y} of {size:?}"
                );
            }
            assert!(changed > 0);
            let area: f64 = damage.iter().map(|rect| rect.size.w * rect.size.h).sum();
            if !blur {
                assert!(area < 3000., "{area}");
            } else if passes < 4 {
                assert!(area < f64::from(w * h), "{options:?}: {area}");
            }
        }
    }
}

/// Other options reach all of the picture, also when something has just changed that nobody needed yet.
#[test]
fn egl_other_options_blur_all_of_it_again() {
    let mut renderer = renderer();
    let (w, h) = (640, 480);
    let picture = |renderer: &mut GlesRenderer, w: i32, h: i32, on: &dyn Fn(i32) -> bool| {
        let pixels: Vec<u8> = (0..w * h)
            .flat_map(|i| if on(i) { [255; 4] } else { [0, 0, 0, 255] })
            .collect();
        let texture = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, (w, h).into(), false)
            .unwrap();
        TextureBuffer::from_texture(renderer, texture, 1., Transform::Normal, vec![])
    };
    let pictures = [
        picture(&mut renderer, w, h, &|i| (i % w / 16 + i / w / 16) % 2 == 0),
        picture(&mut renderer, 8, 8, &|_| true),
    ];

    for (before, after) in [((3, 1.), (3, 4.)), ((4, 2.), (3, 2.)), ((3, 2.), (4, 2.))] {
        let options = |(passes, offset)| BlurOptions { passes, offset };
        let mut buffer = EffectBuffer::new();
        buffer.update_size(Size::from((w, h)), Scale::from(1.));
        buffer.update_blur_options(options(before));
        fill_with_square(&mut buffer, &pictures, (20., 20.));
        drop(render(&mut renderer, &mut buffer, true));
        // No window is where this changes, so it is filled and not blurred.
        fill_with_square(&mut buffer, &pictures, (24., 20.));
        assert!(buffer.prepare(&mut renderer, true));

        buffer.update_blur_options(options(after));
        fill_with_square(&mut buffer, &pictures, (24., 20.));
        let texture = render(&mut renderer, &mut buffer, true);
        let kept = read(&mut renderer, &texture);
        drop(texture);

        let mut fresh = EffectBuffer::new();
        fresh.update_size(Size::from((w, h)), Scale::from(1.));
        fresh.update_blur_options(options(after));
        fill_with_square(&mut fresh, &pictures, (24., 20.));
        let texture = render(&mut renderer, &mut fresh, true);
        let fresh = read(&mut renderer, &texture);
        let wrong = kept.iter().zip(&fresh).filter(|(a, b)| a.abs_diff(**b) > 1);
        assert_eq!(wrong.count(), 0, "{before:?} to {after:?}");
    }
}

/// In the overview, all that changed behind a window is drawn anew, to the last row: there an element's size is rounded
/// once more, so what changed can end up a pixel further on.
#[test]
fn egl_zoomed_out_no_row_is_left_behind() {
    let mut renderer = renderer();
    let (w, h) = (200, 200);
    let mut picture = |w: i32, h: i32, pixel: [u8; 4]| {
        let pixels = pixel.repeat((w * h) as usize);
        let size = (w, h).into();
        let texture = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, size, false)
            .unwrap();
        TextureBuffer::from_texture(&renderer, texture, 1., Transform::Normal, vec![])
    };
    let pictures = [picture(w, h, [0, 0, 0, 255]), picture(40, 5, [255; 4])];

    let xray = || {
        let mut xray = Xray::new();
        xray.backdrop_color = Color32F::BLACK;
        for buffer in xray.buffers.iter() {
            let mut buffer = buffer.borrow_mut();
            buffer.update_size(Size::from((w, h)), Scale::from(1.));
            buffer.update_blur_options(OPTIONS);
        }
        xray
    };
    let elements = |renderer: &mut GlesRenderer, xray: &Xray, height: f64, square_at: f64| {
        for buffer in xray.buffers.for_target(RenderTarget::Output) {
            fill_with_square(&mut buffer.borrow_mut(), &pictures, (5., square_at));
        }
        let ctx = RenderCtx {
            renderer,
            target: RenderTarget::Output,
            xray: None,
            shader_time: 0.,
        };
        let params = RenderParams {
            geometry: Rectangle::from_size((100., height).into()),
            subregion: None,
            clip: None,
            scale: 1.,
        };
        let pos = XrayPos {
            pos_in_backdrop: (0., 0.).into(),
            zoom: 0.5,
        };
        let mut out = vec![];
        let mut push =
            |elem| out.push(RescaleRenderElement::from_element(elem, (0, 0).into(), 0.5));
        xray.render(ctx, params, pos, false, 0., 1., 1., 1., None, &mut push);
        out
    };

    for height in 176..190 {
        let mut screen = |squares: &[f64]| {
            let xray = xray();
            let mut tracker = OutputDamageTracker::new((w, h), 1., Transform::Normal);
            let size = (w, h).into();
            let mut target: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size).unwrap();
            for (age, square) in squares.iter().enumerate() {
                let elements = elements(&mut renderer, &xray, f64::from(height), *square);
                let mut fb = renderer.bind(&mut target).unwrap();
                tracker
                    .render_output(&mut renderer, &mut fb, age, &elements, Color32F::BLACK)
                    .unwrap();
            }
            read(&mut renderer, &target)
        };
        for square in 76..84 {
            let kept = screen(&[f64::from(square), 20.]);
            let fresh = screen(&[20.]);
            let wrong = kept.iter().zip(&fresh).position(|(a, b)| a != b);
            let row = wrong.map(|i| i as i32 / 4 / w);
            assert_eq!(row, None, "height {height}, square at {square}");
        }
    }
}

/// What has never been filled shows nothing, and not what was in that memory before.
#[test]
fn egl_a_buffer_that_was_never_filled_is_empty() {
    let mut renderer = renderer();
    for blur in [false, true] {
        for _ in 0..8 {
            let mut used = buffer(&mut renderer, 256, 256);
            fill(&mut renderer, &mut used, 256, 256, true);
            render(&mut renderer, &mut used, blur);
        }
        let mut buffer = EffectBuffer::new();
        buffer.update_size(Size::from((256, 256)), Scale::from(1.));
        buffer.update_blur_options(OPTIONS);
        let texture = render(&mut renderer, &mut buffer, blur);
        assert!(read(&mut renderer, &texture).iter().all(|v| *v == 0));
        // The two versions change each by themselves, so they can't be one element.
        assert_ne!(buffer.id(true), buffer.id(false));
    }
}

/// Blurring from half the size is only a shortcut: it has to look as the blur at the full size does.
#[test]
fn egl_blur_from_half_size_looks_like_full_size() {
    // At a size that doesn't halve evenly all the way, the steps of either are uneven, and the
    // full-size one is itself up to 5 off a true gaussian.
    for (w, h, most, most_mean) in [(640, 400, 3., 0.3), (641, 403, 9., 0.8)] {
        let mut renderer = renderer();
        let mut buffer = buffer(&mut renderer, w, h);

        let sharp = render(&mut renderer, &mut buffer, false);
        assert_eq!(sharp.size(), Size::from((w, h)));
        let mut full = Blur::new(&mut renderer).unwrap();
        full.prepare_textures(|f, s| renderer.create_buffer(f, s), &sharp, OPTIONS)
            .unwrap();
        let full = full.render(&mut renderer, &sharp, OPTIONS, None).unwrap();
        let full = read(&mut renderer, &full);

        let half = render(&mut renderer, &mut buffer, true);
        let size = half.size();
        assert_eq!(size, Size::from(((w + 1) / 2, (h + 1) / 2)));
        let half = read(&mut renderer, &half);

        // Where the middle of a pixel of the small one is in the big one.
        let (mut worst, mut sum) = (0., 0.);
        for y in 0..size.h {
            for x in 0..size.w {
                let fx = (f64::from(x) + 0.5) * f64::from(w) / f64::from(size.w) - 0.5;
                let fy = (f64::from(y) + 0.5) * f64::from(h) / f64::from(size.h) - 0.5;
                let (x0, y0) = (fx.floor() as i32, fy.floor() as i32);
                for c in 0..3 {
                    let at = |x: i32, y: i32| {
                        let (x, y) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
                        f64::from(full[((y * w + x) * 4 + c) as usize])
                    };
                    let row = |y: i32| at(x0, y) + (at(x0 + 1, y) - at(x0, y)) * fx.fract();
                    let full = row(y0) + (row(y0 + 1) - row(y0)) * fy.fract();
                    let half = f64::from(half[((y * size.w + x) * 4 + c) as usize]);
                    worst = f64::max(worst, (full - half).abs());
                    sum += (full - half).abs();
                }
            }
        }
        let mean = sum / f64::from(size.w * size.h * 3);
        println!("{w}x{h}: worst {worst:.2} mean {mean:.3} of 255");
        assert!(worst <= most, "{w}x{h}: a pixel is {worst} of 255 off");
        assert!(mean <= most_mean, "{w}x{h}: {mean} of 255 off on average");
    }
}

/// Drawn at the full size, the picture ends at its edges: the left one has nothing of the right one.
#[test]
fn egl_the_edges_do_not_wrap_around() {
    let mut renderer = renderer();
    let (w, h) = (256, 192);
    for turned in [false, true] {
        let pixels: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let far = if turned {
                    i / w >= h / 2
                } else {
                    i % w >= w / 2
                };
                [if far { 255 } else { 0 }; 3].into_iter().chain([255])
            })
            .collect();
        let texture = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, (w, h).into(), false)
            .unwrap();
        let picture =
            TextureBuffer::from_texture(&renderer, texture, 1., Transform::Normal, vec![]);
        let kind = Kind::Unspecified;
        let elem =
            TextureRenderElement::from_texture_buffer(picture, (0., 0.), 1., None, None, kind);

        let mut buffer = EffectBuffer::new();
        buffer.update_size(Size::from((w, h)), Scale::from(1.));
        buffer.update_blur_options(OPTIONS);
        buffer
            .elements()
            .push(PrimaryGpuTextureRenderElement(elem).into());
        assert!(buffer.prepare(&mut renderer, true));

        let mut target: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (w, h).into())
            .unwrap();
        let mut fb = renderer.bind(&mut target).unwrap();
        let mut frame = renderer
            .render(&mut fb, (w, h).into(), Transform::Normal)
            .unwrap();
        let texture = buffer.render(&mut frame, true).unwrap();
        let all = Rectangle::from_size((w, h).into());
        let src = Rectangle::from_size(texture.size()).to_f64();
        frame
            .render_texture_from_to(
                &texture,
                src,
                all,
                &[all],
                &[],
                Transform::Normal,
                1.,
                None,
                &[],
            )
            .unwrap();
        let _ = frame.finish().unwrap();
        drop(fb);

        let pixels = read(&mut renderer, &target);
        let value = |x: i32, y: i32| i32::from(pixels[((y * w + x) * 4) as usize]);
        let (first, last) = if turned {
            (value(w / 2, 0), value(w / 2, h - 1))
        } else {
            (value(0, h / 2), value(w - 1, h / 2))
        };
        assert!(first <= 1 && last >= 254, "{turned}: {first}, {last}");
    }
}

/// A version is let go of when only the other one is asked for, not when nobody looks for a while:
/// it would have to be made again in the first frame of a workspace switch.
#[test]
fn egl_a_buffer_out_of_sight_is_kept() {
    let mut renderer = renderer();
    let mut buffer = buffer(&mut renderer, 64, 48);
    render(&mut renderer, &mut buffer, true);
    render(&mut renderer, &mut buffer, false);
    let before = [true, false].map(|blur| buffer.commit(blur));
    for _ in 0..1000 {
        fill(&mut renderer, &mut buffer, 64, 48, false);
    }
    render(&mut renderer, &mut buffer, true);
    render(&mut renderer, &mut buffer, false);
    // One that is made again can't say what changed.
    assert!(buffer.damage_since(true, Some(before[0])).is_some());
    assert!(buffer.damage_since(false, Some(before[1])).is_some());

    let before = buffer.commit(false);
    for _ in 0..200 {
        fill(&mut renderer, &mut buffer, 64, 48, false);
        render(&mut renderer, &mut buffer, true);
    }
    render(&mut renderer, &mut buffer, false);
    assert!(buffer.damage_since(false, Some(before)).is_none());
}

/// Nothing in it is known without drawing it, also after the frame, when the elements are gone.
#[test]
fn egl_a_buffer_knows_when_it_is_empty() {
    let mut renderer = renderer();
    let mut buffer = EffectBuffer::new();
    assert!(buffer.is_empty());
    fill(&mut renderer, &mut buffer, 64, 48, false);
    assert!(!buffer.is_empty());
    buffer.clear_elements();
    buffer.clear_elements();
    assert!(!buffer.is_empty());
    buffer.elements();
    assert!(buffer.is_empty());
    buffer.clear_elements();
    assert!(buffer.is_empty());
}

/// One buffer serves elements that blur it and elements that don't, in one frame and in any order.
#[test]
fn egl_blurred_and_sharp_users_share_a_buffer() {
    let mut renderer = renderer();
    let mut buffer = buffer(&mut renderer, 64, 48);
    let brightest = |pixels: Vec<u8>| pixels.chunks(4).map(|p| p[1]).max().unwrap();

    for blur_first in [true, false] {
        for blur in [blur_first, !blur_first] {
            let texture = render(&mut renderer, &mut buffer, blur);
            assert!(
                brightest(read(&mut renderer, &texture)) > 60,
                "blur: {blur}"
            );
        }

        // Nothing new: nothing to draw.
        let before = [buffer.commit(true), buffer.commit(false)];
        render(&mut renderer, &mut buffer, true);
        render(&mut renderer, &mut buffer, false);
        assert_eq!(before, [buffer.commit(true), buffer.commit(false)]);

        fill(&mut renderer, &mut buffer, 64, 48, true);
    }

    // Cleared after the frame, and not filled for the next: the picture stays.
    render(&mut renderer, &mut buffer, true);
    buffer.clear_elements();
    let texture = render(&mut renderer, &mut buffer, true);
    assert!(read(&mut renderer, &texture).iter().all(|v| *v > 250));
}
