//! An automation point's right-click menu shows its value as a number and
//! copies, pastes and takes a typed one.
//!
//! > *"can you add the ability to right click on automation points and copy
//! > their value, paste their value, or see their current value as a decimal
//! > number, like how fl studio lets you do giving you more control over
//! > automation edits."* (Ty, 2026-12-05)

mod common;

use fontelle_app::Session;
use fontelle_types::{ClipId, ParamTarget, PointId};
use fontelle_ui::document::{ClipKind, CurvePoint, DocumentHost, StudioHost};

fn studio() -> fontelle_ui::Windowless {
    let mut session: Session = common::a_session_for(fontelle_app::blank_project(8, 120.0, 48_000));
    let master = session.mixer_strips().len() - 1;
    session.set_track_gain_db(master, -12.0);
    session.end_gesture();
    let address =
        ParamTarget::TrackGain(session.mixer_track_id(master).expect("a master")).address();
    session.create_automation(&address, "Master \u{2014} gain", 0);
    session.end_gesture();
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    w.tick();
    w
}

/// The lane's clip and its points.
fn lane(w: &fontelle_ui::Windowless) -> (ClipId, Vec<CurvePoint>) {
    let clip = w
        .document()
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Automation)
        .expect("an automation clip");
    (clip.id, clip.curve)
}

fn first(w: &fontelle_ui::Windowless) -> (ClipId, PointId, f64) {
    let (clip, curve) = lane(w);
    (clip, curve[0].id, curve[0].value)
}

fn row(w: &fontelle_ui::Windowless, label: &str) -> Option<(String, bool)> {
    let entries = w.menu_entries();
    entries.into_iter().find(|(l, _)| l.starts_with(label))
}

#[test]
fn the_menu_says_the_points_value_as_a_decimal() {
    let mut w = studio();
    let (clip, id, value) = first(&w);
    w.open_point_menu(clip, id);
    let (label, enabled) = row(&w, "Value").expect("a value row");
    assert_eq!(label, format!("Value {value:.3}"));
    assert!(!enabled, "a read-out, not a button");
    assert!(row(&w, "Type value").is_some_and(|(_, on)| on));
    assert!(row(&w, "Copy value").is_some_and(|(_, on)| on));
    assert!(
        row(&w, "Paste value").is_some_and(|(_, on)| !on),
        "greyed until something is copied"
    );
    assert!(row(&w, "Linear").is_some(), "the shapes are still there");
    assert!(row(&w, "Delete point").is_some());
}

#[test]
fn copy_value_puts_the_points_value_on_the_knob_clipboard() {
    let mut w = studio();
    let (clip, id, value) = first(&w);
    w.open_point_menu(clip, id);
    w.choose_menu_row("Copy value");
    let copied = w.knob_clipboard().expect("something copied");
    assert!(
        (f64::from(copied) - value).abs() < 1e-6,
        "{copied} vs {value}"
    );
}

#[test]
fn paste_value_sets_that_point_only_and_is_one_undo() {
    let mut w = studio();
    let (clip, id, _) = first(&w);
    let before = lane(&w).1;
    // As a knob's *Copy value* leaves it: the two share one clipboard.
    w.set_knob_clipboard(Some(0.25));
    w.open_point_menu(clip, id);
    assert!(row(&w, "Paste value").is_some_and(|(_, on)| on));
    w.choose_menu_row("Paste value");
    let after = lane(&w).1;
    assert!((after[0].value - 0.25).abs() < 1e-6, "{}", after[0].value);
    assert_eq!(after[0].tick, before[0].tick, "it does not move in time");
    assert!(
        (after[1].value - before[1].value).abs() < 1e-9,
        "the other point is left alone"
    );
    DocumentHost::undo(w.document_mut());
    let back = lane(&w).1;
    assert!((back[0].value - before[0].value).abs() < 1e-9);
}

#[test]
fn type_value_opens_seeded_with_the_value_and_takes_a_number() {
    let mut w = studio();
    let (clip, id, value) = first(&w);
    w.open_point_menu(clip, id);
    w.choose_menu_row("Type value");
    assert_eq!(
        w.prompt_field().as_deref(),
        Some(format!("{value:.3}").as_str())
    );
    w.answer_prompt("0.5");
    assert!((lane(&w).1[0].value - 0.5).abs() < 1e-6);
}

#[test]
fn a_typed_value_past_the_ends_is_held_to_them_and_nonsense_changes_nothing() {
    let mut w = studio();
    let (clip, id, _) = first(&w);
    w.open_point_menu(clip, id);
    w.choose_menu_row("Type value");
    w.answer_prompt("1.7");
    assert!((lane(&w).1[0].value - 1.0).abs() < 1e-9);

    w.open_point_menu(clip, id);
    w.choose_menu_row("Type value");
    w.answer_prompt("loud");
    assert!((lane(&w).1[0].value - 1.0).abs() < 1e-9, "unchanged");
}
