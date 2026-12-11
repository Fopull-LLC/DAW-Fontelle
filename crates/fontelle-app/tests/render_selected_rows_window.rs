//! The row menu of a multi-selection offers to render every selected row.
//!
//! Ty, 2026-12-11: *"right clicking a track while multi selecting a new option
//! [should] appear instead of just rendering one track to audio like right
//! now ... we should add a new option like render selected tracks to audio."*
//! What a render does is `render_lanes.rs`; this is the menu's half.

mod common;

use std::time::{Duration, Instant};

use fontelle_types::PPQN;
use fontelle_ui::canvas::{RENDER_EACH_ROW, RENDER_MIXED_ROWS, RENDER_SELECTED_ROWS};
use winit::event::MouseButton;

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width * 0.3, r.y + r.height / 2.0)
}

fn names(w: &fontelle_ui::Windowless) -> Vec<String> {
    w.document().lanes().into_iter().map(|l| l.name).collect()
}

fn a_window(name: &str) -> (fontelle_ui::Windowless, std::path::PathBuf) {
    a_window_with(name, None)
}

fn a_window_with(
    name: &str,
    time_selection: Option<(fontelle_types::Tick, fontelle_types::Tick)>,
) -> (fontelle_ui::Windowless, std::path::PathBuf) {
    use fontelle_model::{AddClip, Arena, Clip, ClipSource, Command, NoteData};
    let dir = std::env::temp_dir().join(format!(
        "fontelle-render-rows-window-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let mut project = common::a_project_with_a_clip(4, 120.0, common::SR);
    let channel = project.channels.keys().next().unwrap();
    let lane = project.lane_ids()[2];
    AddClip::new(Clip {
        name: None,
        lane,
        start: 0,
        length: PPQN * 16,
        source: ClipSource::Notes(NoteData {
            channel,
            notes: Arena::default(),
            vocal: None,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    })
    .apply(&mut project)
    .unwrap();
    project.loop_range = time_selection;
    let w = fontelle_ui::Windowless::new(
        Box::new(common::a_session_in(project, Some(dir.join("Song")))),
        fontelle_ui::theme::Theme::dark_default(),
        (1600, 1000),
    );
    (w, dir)
}

fn right_click_row(w: &mut fontelle_ui::Windowless, row: usize) -> Vec<String> {
    let (x, y) = centre(w.lane_header(row));
    w.press_studio(MouseButton::Right, x, y);
    w.release_studio(MouseButton::Right);
    w.menu_rows().into_iter().map(|(_, label)| label).collect()
}

/// Shift-selects rows 1 to 3, right-clicks the third and presses *Render
/// selected lanes to audio*: what the choice that opens offers.
fn the_choice(w: &mut fontelle_ui::Windowless) -> Vec<String> {
    let (x, y) = centre(w.lane_header(0));
    w.click_studio(x, y);
    w.hold(true, false);
    let (x, y) = centre(w.lane_header(2));
    w.click_studio(x, y);
    w.hold(false, false);
    right_click_row(w, 2);
    let (rect, _) = w
        .menu_rows()
        .into_iter()
        .find(|(_, label)| label == RENDER_SELECTED_ROWS)
        .expect("the menu offers to render the selection");
    w.click_studio(rect.x + 10.0, rect.y + rect.height / 2.0);
    w.menu_rows().into_iter().map(|(_, label)| label).collect()
}

/// Clicks the `nth` (from 0) row of the open menu labelled `label`.
fn pick(w: &mut fontelle_ui::Windowless, label: &str, nth: usize) {
    let (rect, _) = w
        .menu_rows()
        .into_iter()
        .filter(|(_, l)| l == label)
        .nth(nth)
        .unwrap_or_else(|| panic!("no {label:?} #{nth} in {:?}", w.menu_rows()));
    w.click_studio(rect.x + 10.0, rect.y + rect.height / 2.0);
}

/// Ticks until the render has made `rows` rows and nothing is running.
fn until_rows(w: &mut fontelle_ui::Windowless, rows: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(240);
    while names(w).len() < rows || w.status().contains('\u{2026}') {
        assert!(Instant::now() < deadline, "the render never finished");
        std::thread::sleep(Duration::from_millis(5));
        w.tick();
    }
    names(w)
}

#[test]
fn one_row_alone_is_not_offered_a_render_of_a_selection() {
    let (mut w, dir) = a_window("alone");
    let labels = right_click_row(&mut w, 0);
    assert!(labels.iter().any(|l| l == "Render to audio"), "{labels:?}");
    assert!(
        !labels.iter().any(|l| l == RENDER_SELECTED_ROWS),
        "{labels:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_selection_of_rows_renders_each_onto_its_own_row() {
    let (mut w, dir) = a_window("chosen");
    let before = names(&w);
    let (x, y) = centre(w.lane_header(0));
    w.click_studio(x, y);
    w.hold(true, false);
    let (x, y) = centre(w.lane_header(2));
    w.click_studio(x, y);
    w.hold(false, false);
    assert_eq!(w.lane_set(), &[0, 1, 2]);

    right_click_row(&mut w, 2);
    let rows = w.menu_rows();
    let labels: Vec<&String> = rows.iter().map(|(_, l)| l).collect();
    // Still there: one row's render, and every row after it where it was.
    assert!(labels.iter().any(|l| *l == "Render to audio"), "{labels:?}");
    assert!(labels.iter().any(|l| l.contains("Delete")), "{labels:?}");
    let (rect, _) = rows
        .iter()
        .find(|(_, label)| label == RENDER_SELECTED_ROWS)
        .cloned()
        .expect("the menu offers to render the selection");
    w.click_studio(rect.x + 10.0, rect.y + rect.height / 2.0);
    pick(&mut w, RENDER_EACH_ROW, 0);

    let deadline = Instant::now() + Duration::from_secs(240);
    while names(&w).len() < before.len() + 2 || w.status().contains('\u{2026}') {
        assert!(Instant::now() < deadline, "the renders never finished");
        std::thread::sleep(Duration::from_millis(5));
        w.tick();
    }
    let after = names(&w);
    assert_eq!(after[1], "Lane 1 (rendered)", "{after:?}");
    assert_eq!(after[4], "Lane 3 (rendered)", "{after:?}");
    assert_eq!(after.len(), before.len() + 2, "Lane 2 is empty: {after:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_other_rows_of_the_menu_still_do_what_they_did_with_a_selection() {
    // The new row sits after Render to audio; Rename and the rest move down
    // one, and must still be what is clicked.
    let (mut w, dir) = a_window("shift");
    let before = names(&w);
    let (x, y) = centre(w.lane_header(1));
    w.click_studio(x, y);
    w.hold(true, false);
    let (x, y) = centre(w.lane_header(3));
    w.click_studio(x, y);
    w.hold(false, false);
    right_click_row(&mut w, 3);
    let delete = w
        .menu_rows()
        .into_iter()
        .find(|(_, label)| label.contains("Delete"))
        .expect("delete is on the menu");
    w.click_studio(delete.0.x + 10.0, delete.0.y + delete.0.height / 2.0);
    let after = names(&w);
    assert_eq!(after.len(), before.len() - 3, "{after:?}");
    std::fs::remove_dir_all(&dir).ok();
}

// Ty, 2026-12-11: *"does it still let you chose by time selection or whole
// tracks when rendering to audio with multi select rendering multiple tracks
// to one like it does when you want to do a single one?"* The selection asks
// how: each lane onto its own, or all mixed onto one, and with a time
// selection, for either, that stretch or the whole tracks.

#[test]
fn without_a_time_selection_it_asks_each_or_mixed_and_nothing_else() {
    let (mut w, dir) = a_window("each-or-mixed");
    let labels = the_choice(&mut w);
    assert!(labels.iter().any(|l| l == RENDER_EACH_ROW), "{labels:?}");
    assert!(labels.iter().any(|l| l == RENDER_MIXED_ROWS), "{labels:?}");
    assert!(
        !labels.iter().any(|l| l == "Time selection"),
        "no selection to offer: {labels:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mixed_from_the_menu_makes_one_row_under_the_lowest_selected() {
    let (mut w, dir) = a_window("mixed");
    let before = names(&w);
    the_choice(&mut w);
    pick(&mut w, RENDER_MIXED_ROWS, 0);
    let after = until_rows(&mut w, before.len() + 1);
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    assert_eq!(after[3], "Lane 1 + 2 more (rendered)", "{after:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn with_a_time_selection_each_way_offers_the_stretch_or_the_whole_tracks() {
    let span = (PPQN * 4, PPQN * 8);
    let (mut w, dir) = a_window_with("both", Some(span));
    let labels = the_choice(&mut w);
    let at = |label: &str| labels.iter().position(|l| l == label);
    let each = at(RENDER_EACH_ROW).expect("each is offered");
    let mixed = at(RENDER_MIXED_ROWS).expect("mixed is offered");
    assert!(each < mixed, "{labels:?}");
    assert_eq!(
        labels.iter().filter(|l| *l == "Time selection").count(),
        2,
        "{labels:?}"
    );
    assert_eq!(
        labels.iter().filter(|l| *l == "Whole tracks").count(),
        2,
        "{labels:?}"
    );

    // Mixed, the time selection: the second *Time selection*.
    let before = names(&w);
    pick(&mut w, "Time selection", 1);
    let after = until_rows(&mut w, before.len() + 1);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "one take, not one each: {after:?}"
    );
    let takes: Vec<_> = w
        .document()
        .clips()
        .into_iter()
        .filter(|c| c.kind == fontelle_ui::document::ClipKind::Audio)
        .collect();
    assert_eq!(takes.len(), 1);
    assert_eq!(takes[0].start, span.0, "the take is not the selection");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn with_a_time_selection_each_the_whole_tracks_still_renders_every_row() {
    let (mut w, dir) = a_window_with("each-whole", Some((PPQN * 4, PPQN * 8)));
    let before = names(&w);
    the_choice(&mut w);
    pick(&mut w, "Whole tracks", 0);
    let after = until_rows(&mut w, before.len() + 2);
    assert_eq!(after[1], "Lane 1 (rendered)", "{after:?}");
    assert_eq!(after[4], "Lane 3 (rendered)", "{after:?}");
    let starts: Vec<_> = w
        .document()
        .clips()
        .into_iter()
        .filter(|c| c.kind == fontelle_ui::document::ClipKind::Audio)
        .map(|c| c.start)
        .collect();
    assert_eq!(starts, vec![0, 0], "whole tracks start at the song's start");
    std::fs::remove_dir_all(&dir).ok();
}
