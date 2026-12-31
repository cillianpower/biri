//! The picture behind blurred windows, on a real renderer.

use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::native::EGLSurfacelessDisplay;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, ExportMem, ImportMem, Offscreen, Renderer, Texture};
use smithay::utils::{Rectangle, Scale, Size, Transform};

use crate::render_helpers::blur::{Blur, BlurOptions};
use crate::render_helpers::effect_buffer::EffectBuffer;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::shaders;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};

const OPTIONS: BlurOptions = BlurOptions {
    passes: 3,
    offset: 2.,
};

fn renderer() -> GlesRenderer {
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
        let full = full.render(&mut renderer, &sharp, OPTIONS).unwrap();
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
