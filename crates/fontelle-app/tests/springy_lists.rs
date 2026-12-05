//! The lists and menus scroll like the pages do (Ty, 2026-11-13: *"im still
//! not noticing springy scrolling in any menus it looks like for example in
//! the soundfonts menu when scrolling it scrolls in like rigit steps and then
//! doesnt spring when you go over"*).
//!
//! The settings pages had `SpringScroll` since 2026-11-06; the browser's two
//! lists, the rack and the menus stepped a whole row a notch — a touchpad's
//! fraction of a notch rounded to nothing — and stopped dead at either end.
//! Now each glides by the point, follows a touchpad's fingers exactly, gives
//! past an end and springs back.

mod common;

use fontelle_ui::canvas::BrowserMode;
use fontelle_ui::document::{LibraryKind, StudioHost};
use fontelle_ui::layout::Rect;

fn centre(r: Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

/// A studio with the Presets tab showing Flopsynth's long bank.
fn presets_studio() -> (fontelle_ui::Windowless, usize) {
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.set_browser_mode(BrowserMode::Presets);
    let device = session
        .library_files()
        .iter()
        .position(|e| e.name == "Flopsynth")
        .expect("Flopsynth has presets");
    session.open_file(device).unwrap();
    let first = session
        .library_presets()
        .iter()
        .position(|e| e.kind != LibraryKind::Group)
        .unwrap_or(0);
    assert!(session.library_presets().len() > 60, "a long list");
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 720),
    );
    w.show_browser_mode(BrowserMode::Presets);
    let _ = first;
    (w, 0)
}

fn row0(w: &fontelle_ui::Windowless) -> Rect {
    w.browser_preset_row(0).expect("the first row is drawn")
}

#[test]
fn a_notch_at_the_top_of_a_list_gives_and_springs_back() {
    let (mut w, _) = presets_studio();
    let top = row0(&w).y;
    let (x, y) = centre(w.browser_preset_list());
    w.wheel_at(x, y, 1.0); // up, past the top
    w.animate(0.05);
    let gave = row0(&w).y;
    assert!(
        gave > top + 2.0,
        "the list gave past its top: {top} -> {gave}"
    );
    w.animate(1.5);
    assert!(
        (row0(&w).y - top).abs() < 0.5,
        "and sprang back: {} vs {top}",
        row0(&w).y
    );
}

#[test]
fn a_notch_glides_through_the_points_between_rows() {
    let (mut w, _) = presets_studio();
    let row = row0(&w).height;
    let top = row0(&w).y;
    let (x, y) = centre(w.browser_preset_list());
    w.wheel_at(x, y, -1.0);
    w.animate(0.03);
    // Part of the way: somewhere between two rows, not on one.
    let moved = top - w.browser_preset_row(0).map_or(top - 1000.0, |r| r.y);
    let steps = moved / row;
    assert!(
        moved > 0.5 && (steps - steps.round()).abs() > 0.05,
        "a glide is between rows mid-way: moved {moved} with rows of {row}"
    );
    w.animate(1.5);
    let target = w.browser_preset_scroll();
    assert!(target >= 1, "the notch moved the list: {target}");
}

#[test]
fn a_touchpad_moves_a_list_under_the_fingers_and_stretches_past_its_end() {
    let (mut w, _) = presets_studio();
    let top = row0(&w).y;
    let (x, y) = centre(w.browser_preset_list());
    // Fingers up 10 points: the list goes 10 points down its length, the
    // first row half out of sight rather than a whole row gone.
    w.touchpad_at(x, y, 0.0, -10.0);
    w.animate(0.01);
    let after = row0(&w).y;
    assert!(
        (after - (top - 10.0)).abs() < 1.0,
        "the list follows the fingers exactly: row 0 at {after}, wanted {}",
        top - 10.0
    );
    // Back down, and 80 points past the top: it stretches, but less.
    w.touchpad_at(x, y, 0.0, 10.0);
    w.touchpad_at(x, y, 0.0, 80.0);
    w.animate(0.01);
    let stretched = row0(&w).y - top;
    assert!(
        stretched > 5.0 && stretched < 80.0,
        "past the top it is a rubber band: {stretched}"
    );
    w.touchpad_lift();
    w.animate(2.0);
    assert!(
        (row0(&w).y - top).abs() < 0.5,
        "and lets go back to the top"
    );
}

#[test]
fn the_rack_gives_at_its_top_too() {
    let mut project = common::a_clip_project(4);
    for n in 0..40 {
        let mut add = fontelle_model::AddChannel::new(format!("Extra {n}"), None);
        fontelle_model::Command::apply(&mut add, &mut project).expect("adds");
    }
    let mut w = fontelle_ui::Windowless::new(
        Box::new(common::a_session_for(project)),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 720),
    );
    let top = w.rack_row(0).expect("drawn").y;
    let (x, y) = centre(w.rack_list());
    w.wheel_at(x, y, 1.0);
    w.animate(0.05);
    assert!(w.rack_row(0).unwrap().y > top + 2.0, "the rack gave");
    w.animate(1.5);
    assert!(
        (w.rack_row(0).unwrap().y - top).abs() < 0.5,
        "and came back"
    );
}

#[test]
fn a_long_menu_slides_rows_in_at_its_edge_and_gives_at_its_top() {
    let mut w = fontelle_ui::Windowless::new(
        Box::new(common::a_session_for(common::a_clip_project(4))),
        fontelle_ui::theme::Theme::dark_default(),
        // Too narrow for the menu's rows to go into columns: it scrolls.
        (320, 260),
    );
    w.open_effect_menu(0);
    let first = |w: &fontelle_ui::Windowless| {
        w.menu_rows()
            .into_iter()
            .find(|(r, _)| !r.is_empty())
            .map(|(r, label)| (r.y, label))
            .expect("a row is drawn")
    };
    let (top, label) = first(&w);
    let frame = w.menu_frame().expect("the menu is open");
    let (x, y) = centre(frame);
    // A touchpad's few points move the rows a few points: no row-sized step.
    w.touchpad_at(x, y, 0.0, -7.0);
    w.animate(0.01);
    let rows = w.menu_rows();
    let same = rows.iter().find(|(_, l)| *l == label).unwrap().0;
    assert!(
        (same.y - (top - 7.0)).abs() < 1.0,
        "the first row slid up 7 points, partly out of sight: {} vs {}",
        same.y,
        top - 7.0
    );
    w.touchpad_lift();
    w.animate(2.0);
    // A notch up at the top: it gives, then settles back.
    w.wheel_at(x, y, 3.0);
    w.animate(0.05);
    let (gave, _) = first(&w);
    assert!(
        gave > top + 2.0,
        "the menu gave past its top: {top} -> {gave}"
    );
    w.animate(1.5);
    assert!((first(&w).0 - top).abs() < 0.5, "and sprang back");
}

#[test]
fn a_menu_that_fits_does_not_give() {
    let mut w = fontelle_ui::Windowless::new(
        Box::new(common::a_session_for(common::a_clip_project(4))),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 900),
    );
    w.open_effect_menu(0);
    let first = |w: &fontelle_ui::Windowless| {
        w.menu_rows()
            .into_iter()
            .find(|(r, _)| !r.is_empty())
            .map(|(r, _)| r.y)
            .unwrap()
    };
    let top = first(&w);
    let (x, y) = centre(w.menu_frame().unwrap());
    w.wheel_at(x, y, 3.0);
    w.animate(0.05);
    assert_eq!(first(&w), top, "nothing to scroll, nothing to give");
}
