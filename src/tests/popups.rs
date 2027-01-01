use std::time::Duration;

use niri_config::Config;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Element as _;
use smithay::desktop::PopupManager;
use smithay::utils::{Scale, Transform};

use super::*;
use crate::layout::LayoutElement as _;
use crate::render_helpers::xray::XrayPos;
use crate::render_helpers::{popup_open, render_to_vec, RenderCtx, RenderTarget};

/// What a popup does to the picture behind it comes in along with the popup.
#[test]
fn egl_the_blur_behind_a_popup_opens_with_it() {
    let config = r#"
        animations {
            popup-open {
                duration-ms 1000
                curve "linear"
            }
        }
        window-rule {
            popups {
                background-effect {
                    blur true
                    noise 0
                    saturation 1
                    brightness 0.5
                }
            }
        }
    "#;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    let max = u32::MAX;
    let white = window
        .spbm
        .create_u32_rgba_buffer(max, max, max, max, &window.qh, ());
    window.surface.attach(Some(&white), 0, 0);
    window.set_size(400, 400);
    window.ack_last_and_commit();
    let parent = window.xdg_surface.clone();
    f.double_roundtrip(id);
    f.niri_complete_animations();

    // All that is seen of it is its effect: white at half the brightness.
    let popup = f.client(id).create_popup(&parent, (100, 100), (200, 200));
    let surface = popup.surface.clone();
    popup.commit();
    f.double_roundtrip(id);
    let popup = f.client(id).popup(&surface);
    popup.attach_new_buffer();
    popup.set_size(200, 200);
    popup.ack_last_and_commit();
    f.double_roundtrip(id);

    let mut renderer = effect_buffer::renderer();
    let start = f.niri().clock.now_unadjusted();
    let mut look = |after: u64| {
        let niri = f.niri();
        let time = start + Duration::from_millis(after);
        niri.clock.set_unadjusted(time);
        let mapped = niri.layout.windows().next().unwrap().1;
        let mut elements = Vec::new();
        for popups in [true, false] {
            let ctx = RenderCtx {
                renderer: &mut renderer,
                target: RenderTarget::Output,
                xray: None,
                shader_time: 0.,
            };
            let (loc, scale) = ((0., 0.).into(), Scale::from(1.));
            let push = &mut |elem| elements.push(elem);
            if popups {
                mapped.render_popups(ctx, loc, scale, 1., XrayPos::default(), push);
            } else {
                mapped.render_normal(ctx, loc, scale, 1., push);
            }
        }
        let mut popups = PopupManager::popups_for_surface(mapped.toplevel().wl_surface());
        let (popup, _) = popups.next().unwrap();
        let (alpha, _) = popup_open::render_params(popup.wl_surface());

        // The popup, its effect, and the window.
        assert_eq!(elements.len(), 3);
        let alphas = [elements[0].alpha(), elements[1].alpha()];
        let pixels = render_to_vec(
            &mut renderer,
            (400, 400).into(),
            Scale::from(1.),
            Transform::Normal,
            Fourcc::Abgr8888,
            elements.iter().rev(),
        )
        .unwrap();
        (alpha, alphas, pixels[(200 * 400 + 200) * 4])
    };

    for after in [0, 250, 500, 1000] {
        let (alpha, alphas, pixel) = look(after);
        assert_eq!(alphas, [alpha; 2], "after {after} ms: {pixel} of 255");
        let expected = 255. * (1. - 0.5 * alpha);
        assert!(
            (f32::from(pixel) - expected).abs() <= 2.,
            "after {after} ms: {pixel} instead of {expected} at alpha {alpha}"
        );
    }
}
