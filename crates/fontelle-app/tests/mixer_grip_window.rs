//! A mixer strip carried along the row by its grip, and let go where it
//! should stand.
//!
//! > *"can you make it also so you can drag and reorder mixer tracks by a
//! > drag grab point ?"* (Ty, 2026-12-05)

mod common;

use fontelle_ui::document::{DocumentHost, StudioHost};
use winit::event::MouseButton;

fn studio() -> fontelle_ui::Windowless {
    let mut session = common::a_session_for(fontelle_app::blank_project(8, 120.0, 48_000));
    while session.mixer_strips().len() < 4 {
        session.add_mixer_track();
    }
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.show_mixer();
    w
}

#[test]
fn a_strip_carried_by_its_grip_onto_another_takes_its_place_as_one_undo() {
    let mut w = studio();
    let before = w.mixer_names();
    assert!(before.len() >= 4, "{before:?}");
    let grip = w.mixer_grip(0).expect("strip 0's grip");
    let target = w.mixer_grip(2).expect("strip 2 is on screen");
    let (x, y) = (grip.x + grip.width / 2.0, grip.y + grip.height / 2.0);
    w.press_studio(MouseButton::Left, x, y);
    for step in 1..=10 {
        let tx = x + (target.x + target.width / 2.0 + 20.0 - x) * step as f32 / 10.0;
        w.move_studio(tx, y);
    }
    w.release_studio(MouseButton::Left);
    let after = w.mixer_names();
    assert_eq!(after[2], before[0], "{after:?}");
    assert_eq!(after[0], before[1]);
    assert_eq!(after.last(), before.last(), "the master stays put");

    DocumentHost::undo(w.document_mut());
    w.tick();
    assert_eq!(w.mixer_names(), before);
}
