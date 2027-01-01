use super::*;

/// Docks and bars are told of every window that is there, and of none that is gone.
#[test]
fn a_closed_window_is_no_longer_listed() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();

    let surfaces: Vec<_> = (0..3)
        .map(|_| {
            let window = f.client(id).create_window();
            let surface = window.surface.clone();
            window.commit();
            f.roundtrip(id);
            let window = f.client(id).window(&surface);
            window.attach_new_buffer();
            window.set_size(100, 100);
            window.ack_last_and_commit();
            f.double_roundtrip(id);
            surface
        })
        .collect();
    assert_eq!(f.niri().foreign_toplevel_state.window_count(), 3);

    let window = f.client(id).window(&surfaces[1]);
    window.attach_null();
    window.commit();
    f.double_roundtrip(id);
    assert_eq!(f.niri().foreign_toplevel_state.window_count(), 2);

    // Nothing changes as it's looked at again and again.
    f.double_roundtrip(id);
    assert_eq!(f.niri().foreign_toplevel_state.window_count(), 2);
}
