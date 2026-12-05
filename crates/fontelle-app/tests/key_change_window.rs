//! Key changes in the studio (board report #59, Ty, 2026-12-03: *"we
//! should make a marker system for key changes similar to the time signature
//! changing markers"*).
//!
//! Made the way a signature change is: the marker where it should start,
//! the roll's scale box, *add a key change here*, and the box then sets that
//! change. Each is a flag on the arrangement's ruler — chosen with a click,
//! moved with a drag. And with nothing chosen, the scale box sets the key
//! **where the open clip is**: a clip after a change shades, fits and is
//! fitted against that change's key, not the song's first one.

mod common;

use fontelle_model::Command;
use fontelle_types::{KeyChange, KeyScale, PPQN};
use fontelle_ui::canvas::RollControl;
use fontelle_ui::document::{DocumentHost, StudioHost};

/// A transport that is there, so the marker answers.
struct Still(fontelle_ui::transport::TransportView);

impl fontelle_ui::transport::TransportHost for Still {
    fn view(&mut self) -> fontelle_ui::transport::TransportView {
        self.0
    }
    fn play(&mut self) {}
    fn stop(&mut self) {}
    fn seek(&mut self, sample: i64) {
        self.0.position_sample = sample;
    }
    fn set_looping(&mut self, _on: bool) {}
}

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn choose(w: &mut fontelle_ui::Windowless, words: &str) {
    let row = w
        .menu_rows()
        .into_iter()
        .find(|(_, label)| label.contains(words))
        .unwrap_or_else(|| panic!("no {words:?} in {:?}", w.menu_rows()));
    let (x, y) = (row.0.x + 10.0, row.0.y + row.0.height / 2.0);
    w.click_studio(x, y);
}

fn c_major() -> KeyScale {
    KeyScale::new(0, "major")
}

fn d_minor() -> KeyScale {
    KeyScale::new(2, "minor")
}

fn studio_in_c() -> fontelle_ui::Windowless {
    let mut project = common::a_clip_project(16);
    fontelle_model::SetKey::new(Some(c_major()))
        .apply(&mut project)
        .unwrap();
    fontelle_ui::Windowless::new(
        Box::new(common::a_session_for(project)),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    )
    .with_host(Box::new(Still(fontelle_ui::transport::TransportView {
        available: true,
        length_samples: 48_000 * 60,
        sample_rate: 48_000.0,
        ..Default::default()
    })))
}

fn open_scale_menu(w: &mut fontelle_ui::Windowless) {
    let (x, y) = centre(w.roll_chip(RollControl::Scale).expect("the scale box"));
    w.click_studio(x, y);
}

#[test]
fn a_change_is_added_at_the_marker_and_set_from_the_scale_box() {
    let mut w = studio_in_c();
    let (ruler, grid, view) = w.timeline_ruler_and_view();
    // The marker into bar 5.
    let tick = 4 * 4 * PPQN + 100;
    let x = fontelle_ui::canvas::timeline_tick_to_x(&view, grid, tick);
    w.click_studio(x, ruler.y + ruler.height / 2.0);

    open_scale_menu(&mut w);
    choose(&mut w, "Add a key change at bar 5");
    assert_eq!(w.key_selected(), Some(4));
    assert_eq!(
        w.document().key_changes(),
        vec![KeyChange::new(4, Some(c_major()))],
        "it starts as the key that was there"
    );
    w.frame(0.0);
    assert!(
        w.key_flags().iter().any(|(bar, _)| *bar == 4),
        "a flag on the ruler: {:?}",
        w.key_flags()
    );

    // The box now sets the change, and leaves the song's own key alone.
    open_scale_menu(&mut w);
    choose(&mut w, "Dorian");
    assert_eq!(
        w.document().key_changes(),
        vec![KeyChange::new(4, Some(KeyScale::new(0, "dorian")))]
    );
    assert_eq!(w.document().song_key(), Some(c_major()));

    DocumentHost::undo(w.document_mut());
    assert_eq!(
        w.document().key_changes(),
        vec![KeyChange::new(4, Some(c_major()))]
    );
}

#[test]
fn a_chosen_change_is_taken_away_from_the_scale_box() {
    let mut w = studio_in_c();
    w.document_mut().put_key_change(4, Some(d_minor()));
    w.frame(0.0);
    let (_, flag) = w
        .key_flags()
        .into_iter()
        .find(|(bar, _)| *bar == 4)
        .expect("the change's flag");
    let (fx, fy) = centre(flag);
    w.click_studio(fx, fy);
    assert_eq!(w.key_selected(), Some(4), "a click chooses it");

    open_scale_menu(&mut w);
    choose(&mut w, "Remove the key change at bar 5");
    assert!(w.document().key_changes().is_empty());
    assert_eq!(w.key_selected(), None);
}

/// As a signature change is: dragged along the ruler to the nearest bar
/// line, one undo.
#[test]
fn a_change_is_dragged_to_another_bar() {
    let mut w = studio_in_c();
    w.document_mut().put_key_change(4, Some(d_minor()));
    w.frame(0.0);
    let (_, flag) = w
        .key_flags()
        .into_iter()
        .find(|(bar, _)| *bar == 4)
        .unwrap();
    let (ruler, grid, view) = w.timeline_ruler_and_view();
    let target = w.meter().tick_of_bar(6) + 40;
    let to_x = fontelle_ui::canvas::timeline_tick_to_x(&view, grid, target);
    let (fx, fy) = centre(flag);
    w.press_studio(winit::event::MouseButton::Left, fx, fy);
    w.move_studio((fx + to_x) / 2.0, ruler.y + ruler.height / 2.0);
    w.move_studio(to_x, ruler.y + ruler.height / 2.0);
    w.release_studio(winit::event::MouseButton::Left);
    assert_eq!(
        w.document().key_changes(),
        vec![KeyChange::new(6, Some(d_minor()))]
    );
    assert_eq!(w.key_selected(), Some(6), "still the one chosen");
    DocumentHost::undo(w.document_mut());
    assert_eq!(
        w.document().key_changes(),
        vec![KeyChange::new(4, Some(d_minor()))]
    );
}

/// The roll's key is the key where its clip is: a clip after a change is in
/// that change's key, and choosing a scale with it open sets the change —
/// not the song's first key, which the clip is nowhere near.
#[test]
fn the_scale_box_sets_the_key_where_the_open_clip_is() {
    let mut project = common::a_clip_project(16);
    fontelle_model::SetKey::new(Some(c_major()))
        .apply(&mut project)
        .unwrap();
    fontelle_model::SetKeyChange::put(4, Some(d_minor()))
        .apply(&mut project)
        .unwrap();
    // A second clip, at bar 9.
    let first = project.clips.keys().next().unwrap();
    let mut late = project.clips[first].clone();
    late.start = 8 * 4 * PPQN;
    late.length = 4 * PPQN;
    let mut add = fontelle_model::AddClip::new(late);
    add.apply(&mut project).unwrap();
    let late = add.id().expect("added");

    let mut session = common::a_session_for(project);
    assert_eq!(session.song_key(), Some(c_major()), "the first clip, bar 1");
    session.open_clip(late);
    assert_eq!(session.song_key(), Some(d_minor()), "the clip at bar 9");

    session.set_song_key(Some(KeyScale::new(4, "major")), Vec::new(), Vec::new());
    assert_eq!(
        session.key_changes(),
        vec![KeyChange::new(4, Some(KeyScale::new(4, "major")))]
    );
    assert_eq!(session.project().key, Some(c_major()), "bar 1 untouched");
    session.undo();
    assert_eq!(session.song_key(), Some(d_minor()));
}

/// One flag is chosen at a time: adding a signature change from its box
/// lets go of a key change chosen before, so each box edits one thing.
#[test]
fn adding_a_signature_change_lets_go_of_the_chosen_key_change() {
    let mut w = studio_in_c();
    w.document_mut().put_key_change(4, Some(d_minor()));
    w.frame(0.0);
    // The marker into bar 5, then the key change's flag chosen.
    let (ruler, grid, view) = w.timeline_ruler_and_view();
    let x = fontelle_ui::canvas::timeline_tick_to_x(&view, grid, 4 * 4 * PPQN + 100);
    w.click_studio(x, ruler.y + ruler.height / 2.0);
    let (_, flag) = w
        .key_flags()
        .into_iter()
        .find(|(bar, _)| *bar == 4)
        .unwrap();
    let (fx, fy) = centre(flag);
    w.click_studio(fx, fy);
    assert_eq!(w.key_selected(), Some(4));
    let (bx, by) = centre(w.signature_box());
    w.click_studio(bx, by);
    choose(&mut w, "Add a signature change at bar 5");
    assert_eq!(w.meter_selected(), Some(4));
    assert_eq!(w.key_selected(), None);
}
