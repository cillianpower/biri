use std::time::Duration;

use insta::assert_snapshot;
use niri_config::Config;
use smithay::backend::input::{InputEvent, InputTime, KeyState};
use smithay::backend::renderer::element::Element as _;
use smithay::desktop::layer_map_for_output;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};
use smithay::utils::{Rectangle, Scale};
use smithay::wayland::compositor::{with_states, SurfaceAttributes};
use wayland_client::protocol::wl_surface::WlSurface;

use super::*;
use crate::niri::RedrawState;
use crate::render_helpers::xray::XrayPos;
use crate::render_helpers::{RenderCtx, RenderTarget};
use crate::tests::client::{ClientId, LayerConfigureProps, LayerMargin};
use crate::tests::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};

#[test]
fn simple_top_anchor() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Top, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 50)),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 50");
}

#[test]
fn margin_overflow() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Top, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top | Anchor::Bottom),
        margin: Some(LayerMargin {
            top: i32::MAX,
            right: i32::MAX,
            bottom: i32::MAX,
            left: i32::MAX,
        }),
        exclusive_zone: Some(i32::MAX),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 0 × 0");

    // Add a second one for good measure.
    let layer = f.client(id).create_layer(None, Layer::Top, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top | Anchor::Bottom),
        margin: Some(LayerMargin {
            top: i32::MAX,
            right: i32::MAX,
            bottom: i32::MAX,
            left: i32::MAX,
        }),
        exclusive_zone: Some(i32::MAX),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 0 × 0");
}

#[test]
fn unmap_through_null_buffer() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Top, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 50)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 50");

    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // No new configure since nothing changed.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Unmap by attaching a null buffer. This moves the surface back to pre-initial-commit stage.
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // Configures must be empty because we haven't done an initial commit yet.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Do the initial commit again.
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 100)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // This is the new initial configure.
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 100");

    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"");
}

#[test]
fn multiple_commits_before_mapping() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Top, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 50)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 50");

    // Change something that won't cause a configure.
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 50)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // No new configure since the size hasn't changed.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Change something that will cause a configure.
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 100)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // Configure with new size.
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 100");

    // Map.
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // No new configure since nothing changed.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Unmap by attaching a null buffer. This moves the surface back to pre-initial-commit stage.
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // Configures must be empty because we haven't done an initial commit yet.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Same configure props as before, but since we unmapped, we should get a new initial
    // configure (that will happen to match the previous configure we had got while mapped).
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 100)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 100");

    // Change something that won't cause a configure.
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 100)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // No new configure since the size hasn't changed.
    assert_snapshot!(layer.format_recent_configures(), @"");

    // Change something that will cause a configure.
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
        size: Some((0, 50)),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    let layer = f.client(id).layer(&surface);
    // Configure with new size.
    assert_snapshot!(layer.format_recent_configures(), @"size: 1920 × 50");
}

#[test]
fn keyboard_interactivity_none_then_on_demand() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Overlay, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((100, 100)),
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    // Start with None; switch to OnDemand immediately after mapping.
    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();

    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();

    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"");
}

#[test]
fn keyboard_interactivity_on_demand_to_none_then_on_demand() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Overlay, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((100, 100)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"
    enter: []
    modifiers: depressed=0, latched=0, locked=0, group=0
    ");

    // Set to None and back to OnDemand within one compositor event loop iteration.
    let layer = f.client(id).layer(&surface);
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"leave");
}

#[test]
fn keyboard_interactivity_exclusive_to_on_demand() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let layer = f.client(id).create_layer(None, Layer::Overlay, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((100, 100)),
        kb_interactivity: Some(KeyboardInteractivity::Exclusive),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"
    enter: []
    modifiers: depressed=0, latched=0, locked=0, group=0
    ");

    let layer = f.client(id).layer(&surface);
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"leave");
}

#[test]
fn focus_on_type_in_overview() {
    let config = r#"
    input {
        keyboard {
            xkb {
                layout "us,ru"
                options "grp:lalt_toggle"
            }
        }
    }

    layer-rule {
        focus-on-type-in-overview true
    }
    "#;
    let config = Config::parse_mem(config).unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    // Open the overview.
    f.niri().layout.toggle_overview();

    // Spawn a None->OnDemand layer surface (no automatic keyboard focus).
    let layer = f.client(id).create_layer(None, Layer::Overlay, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((100, 100)),
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();

    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();

    f.double_roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"");

    let event = |f: &mut Fixture, key: &str, down: bool| {
        let state = f.niri_state();

        let keyboard = state.niri.seat.get_keyboard().unwrap();
        let code = keyboard.with_xkb_state(state, |xkb| {
            let xkb = xkb.xkb().lock().unwrap();
            let keymap = unsafe { xkb.keymap() };
            keymap.key_by_name(key).expect("unknown key")
        });

        let key_state = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };

        state.process_input_event(InputEvent::<TestInputBackend>::Keyboard {
            event: TestKeyboardKeyEvent {
                time: InputTime::from_micros(0),
                code,
                state: key_state,
                count: 1, // niri doesn't use this
            },
        });
    };

    // Hardcoded overview binds don't put focus on the layer surface.
    event(&mut f, "LEFT", true);
    event(&mut f, "LEFT", false);
    f.roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"");

    // Other non-typing keys don't put focus on the layer surface.
    event(&mut f, "BKSP", true);
    event(&mut f, "BKSP", false);
    f.roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"");

    // Typing keys do.
    event(&mut f, "LatQ", true);
    event(&mut f, "LatQ", false);
    f.roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"
    enter: []
    modifiers: depressed=0, latched=0, locked=0, group=0
    key pressed: 16
    key released: 16
    ");

    // Drop keyboard focus.
    let layer = f.client(id).layer(&surface);
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);
    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"leave");

    // Hit Shift first. By itself, it shouldn't focus the surface, but the letter should,
    // with correct modifiers.
    event(&mut f, "LFSH", true);
    event(&mut f, "LatQ", true);
    event(&mut f, "LatQ", false);
    event(&mut f, "LFSH", false);
    f.roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"
    enter: [42]
    modifiers: depressed=1, latched=0, locked=0, group=0
    key pressed: 16
    key released: 16
    key released: 42
    modifiers: depressed=0, latched=0, locked=0, group=0
    ");

    // Drop keyboard focus.
    let layer = f.client(id).layer(&surface);
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    layer.set_configure_props(LayerConfigureProps {
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    layer.commit();
    f.double_roundtrip(id);
    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"leave");

    // Switch layout and try with a non-ASCII typing character.
    event(&mut f, "LALT", true);
    event(&mut f, "LALT", false);
    event(&mut f, "LatQ", true);
    event(&mut f, "LatQ", false);
    f.roundtrip(id);

    assert_snapshot!(f.client(id).state.format_recent_keyboard_events(&surface), @"
    enter: []
    modifiers: depressed=0, latched=0, locked=0, group=1
    key pressed: 16
    key released: 16
    ");
}

#[test]
fn workspace_backdrop_comes_with_its_workspace() {
    let config = r##"
layout { background-color "transparent"; }
animations { off; }
workspace "a"
workspace "b"
layer-rule {
    match namespace="^wallpaper"
    place-within-backdrop true
}
"##;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    f.add_output(1, (1920, 1080));

    let ids: Vec<u64> = f
        .niri()
        .layout
        .workspaces()
        .map(|(_, _, ws)| ws.id().get())
        .collect();
    let (shared, own) = (ids[0], ids[1]);

    let id = f.add_client();
    for namespace in ["wallpaper".to_owned(), format!("wallpaper#workspace={own}")] {
        let layer = f
            .client(id)
            .create_layer(None, Layer::Background, &namespace);
        let surface = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top | Anchor::Bottom),
            exclusive_zone: Some(-1),
            ..Default::default()
        });
        layer.commit();
        f.roundtrip(id);

        let layer = f.client(id).layer(&surface);
        layer.attach_new_buffer();
        layer.set_size(1920, 1080);
        layer.ack_last_and_commit();
        f.double_roundtrip(id);
    }

    let now = |f: &mut Fixture| {
        f.niri().advance_animations();
        f.niri().update_render_elements(None);
        let output = f.niri_output(1);
        let xray = &f.niri().output_state[&output].xray;
        assert!(xray.buffers.own_background.is_empty());
        assert!(xray.buffers.own_backdrop.contains_key(&own));
        let pictures = &xray.pictures;
        (
            pictures.over_shared(),
            [pictures.within(shared), pictures.within(own)],
        )
    };

    f.niri().layout.switch_workspace(0, false);
    assert_eq!(now(&mut f), (vec![], [0., 0.]));

    // It follows the fingers.
    let output = f.niri_output(1);
    let layout = &mut f.niri().layout;
    layout.workspace_switch_gesture_begin(&output, true);
    layout.workspace_switch_gesture_update(100., Duration::ZERO, true);
    let (over, within) = now(&mut f);
    assert_eq!(within, [0., 0.]);
    assert_eq!(over.len(), 1);
    assert_eq!(over[0].0, own);
    assert!(0. < over[0].1 && over[0].1 < 1., "{over:?}");
    f.niri().layout.workspace_switch_gesture_end(Some(true));

    f.niri().layout.switch_workspace(1, false);
    assert_eq!(now(&mut f), (vec![(own, 1.)], [0., 0.]));

    // In the overview, the other one shows what isn't behind it.
    f.niri().layout.toggle_overview();
    assert_eq!(now(&mut f), (vec![(own, 1.)], [1., 0.]));
    f.niri().layout.switch_workspace(0, false);
    assert_eq!(now(&mut f), (vec![], [0., 1.]));
}

/// Nothing is drawn of a surface that a rule makes invisible: one is there for the clicks it takes.
#[test]
fn egl_an_invisible_surface_is_not_drawn() {
    let config = r#"
        layer-rule {
            match namespace="^clicks$"
            opacity 0.0
        }
    "#;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    for namespace in ["clicks", "picture"] {
        let layer = f
            .client(id)
            .create_layer(None, Layer::Background, namespace);
        let surface = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top | Anchor::Bottom),
            ..Default::default()
        });
        layer.commit();
        f.roundtrip(id);
        let layer = f.client(id).layer(&surface);
        layer.attach_new_buffer();
        layer.set_size(1920, 1080);
        layer.ack_last_and_commit();
        f.double_roundtrip(id);
    }

    let mut renderer = crate::tests::effect_buffer::renderer();
    for (layer, mapped) in &f.niri().mapped_layer_surfaces {
        let ctx = RenderCtx {
            renderer: &mut renderer,
            target: RenderTarget::Output,
            xray: None,
            shader_time: 0.,
        };
        let mut drawn = 0;
        let loc = (0., 0.).into();
        mapped.render_normal(ctx, None, loc, XrayPos::default(), 1., &mut |_| drawn += 1);
        assert_eq!(drawn > 0, layer.namespace() == "picture", "{drawn}");
    }
}

/// A surface is drawn where it is, also one that is asked for a picture of another scale.
#[test]
fn egl_a_soft_surface_is_where_any_other_is() {
    let config = r#"output "headless-1" { scale 2.0; }"#;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    for namespace in ["picture", "picture#soft"] {
        map_layer(
            &mut f,
            id,
            namespace,
            Anchor::Left | Anchor::Top,
            (300, 200),
        );
    }

    let mut renderer = crate::tests::effect_buffer::renderer();
    for (layer, mapped) in &f.niri().mapped_layer_surfaces {
        let ctx = RenderCtx {
            renderer: &mut renderer,
            target: RenderTarget::Output,
            xray: None,
            shader_time: 0.,
        };
        let mut drawn = vec![];
        let loc = (200., 100.).into();
        mapped.render_normal(ctx, None, loc, XrayPos::default(), 1., &mut |elem| {
            drawn.push(elem.geometry(Scale::from(2.)))
        });
        let place = Rectangle::new((400, 200).into(), (600, 400).into());
        assert_eq!(drawn, [place], "{}", layer.namespace());
    }
}

/// The client of a surface that isn't drawn still hears when it may draw the next picture: it has to for another size.
#[test]
fn an_invisible_surface_gets_its_frame_callbacks() {
    let config = r#"
        layer-rule {
            match namespace="^clicks$"
            opacity 0.0
        }
    "#;
    let mut f = Fixture::with_config(Config::parse_mem(config).unwrap());
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let all = Anchor::Left | Anchor::Right | Anchor::Top | Anchor::Bottom;
    let surface = map_layer(&mut f, id, "clicks", all, (1920, 1080));
    let output = f.niri_output(1);
    let server = layer_map_for_output(&output)
        .layers()
        .next()
        .unwrap()
        .wl_surface()
        .clone();
    let waiting = || {
        with_states(&server, |states| {
            let mut state = states.cached_state.get::<SurfaceAttributes>();
            state.current().frame_callbacks.len()
        })
    };

    // Between two refreshes: a virtual output, as this is, would redraw and answer at once.
    let state = f.niri().output_state.get_mut(&output).unwrap();
    state.redraw_state = RedrawState::WaitingForVBlank {
        redraw_needed: false,
    };
    let layer = f.client(id).layer(&surface);
    layer.surface.frame(&layer.qh, Default::default());
    layer.commit();
    f.roundtrip(id);
    assert_eq!(waiting(), 1);

    // As a screen does, once per refresh.
    let state = f.niri().output_state.get_mut(&output).unwrap();
    state.frame_callback_sequence += 1;
    f.niri().send_frame_callbacks(&output, true);
    assert_eq!(waiting(), 0);
}

fn map_layer(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    anchor: Anchor,
    (w, h): (u16, u16),
) -> WlSurface {
    let layer = f
        .client(id)
        .create_layer(None, Layer::Background, namespace);
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(anchor),
        size: Some((u32::from(w), u32::from(h))),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(w, h);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}
