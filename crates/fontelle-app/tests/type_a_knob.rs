//! Typing a knob's value (board report #58, Ty, 2026-12-03: *"when right
//! clicking a knob we have copy and paste value but we should have a option
//! to type in the value manually too"*). Flopsynth's knobs could already be
//! typed into; now every effect's and instrument's can, in the knob's own
//! units, the way its read-out says them.

mod common;

use fontelle_types::EffectKind;
use fontelle_ui::document::StudioHost;

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

#[test]
fn a_compressors_threshold_takes_a_typed_number_in_db() {
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.add_insert(0, EffectKind::Compressor);
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    let (width, height) = w.effect_window_size(0, 0);
    w.open_effect_window(0, 0, (width as f32, height as f32));
    let knob = w
        .effect_knob("Threshold")
        .expect("the threshold knob is drawn");
    let (x, y) = centre(knob);
    w.right_click_effect_window(x, y);
    let row = w
        .menu_rows()
        .into_iter()
        .find(|(_, label)| label == "Type value\u{2026}")
        .expect("the knob's menu offers typing")
        .0;
    let (x, y) = centre(row);
    w.click_effect_window(x, y);
    assert!(w.prompt_field().is_some(), "a field to type into opened");
    w.type_into_prompt("\u{8}\u{8}\u{8}\u{8}\u{8}\u{8}\u{8}\u{8}\u{8}\u{8}-20 dB\n");
    let view = w
        .document()
        .insert_view(0, 0)
        .expect("the compressor's knobs");
    let threshold = view
        .groups
        .iter()
        .flat_map(|g| g.params.iter())
        .find(|p| p.label == "Threshold")
        .expect("a threshold");
    assert_eq!(threshold.display, "-20.0 dB", "typed -20 dB");
}
