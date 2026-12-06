//! An editor window's surface and layout follow the window's real size,
//! however the size arrived.
//!
//! > *"it wasn't just soundfonts it was literally every built in window
//! > appearing squished by default and needing to be resized to force it to
//! > update and then it fixed itself"* (Ty, 2026-12-06)
//!
//! On Wayland a size the program asks for is applied at once and handed
//! back, with no `Resized` after it (winit 0.30's `request_inner_size`), so
//! the surface stayed at the old size and the picture was stretched over the
//! new one until a resize by hand. The window's own size is now checked
//! against the surface before every frame, through these.

use fontelle_ui::layout::{editor_frame, editor_frame_stale, editor_window_layout};
use fontelle_ui::theme::Theme;

#[test]
fn the_frame_is_the_windows_pixels_and_the_layout_its_points() {
    let m = Theme::dark_default().metrics;
    // 980×600 points at 125 %.
    let frame = editor_frame((1225, 750), 1.25, &m);
    assert_eq!(frame.surface, (1225, 750));
    assert_eq!(frame.panel, editor_window_layout(980.0, 600.0, &m));
}

#[test]
fn a_window_of_no_size_still_has_a_surface() {
    let m = Theme::dark_default().metrics;
    assert_eq!(editor_frame((0, 0), 1.0, &m).surface, (1, 1));
}

#[test]
fn a_surface_that_is_not_the_windows_size_is_stale() {
    assert!(editor_frame_stale((620, 760), (980, 498)));
    assert!(!editor_frame_stale((980, 498), (980, 498)));
    // A window the compositor has not given a size yet is not a reason to
    // throw the surface away.
    assert!(!editor_frame_stale((980, 498), (0, 0)));
}
