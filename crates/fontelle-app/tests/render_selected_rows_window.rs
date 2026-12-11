//! The row menu of a multi-selection offers to render every selected row.
//!
//! Ty, 2026-12-11: *"right clicking a track while multi selecting a new option
//! [should] appear instead of just rendering one track to audio like right
//! now ... we should add a new option like render selected tracks to audio."*
//! What a render does is `render_lanes.rs`; this is the menu's half.

mod common;

use std::time::{Duration, Instant};

use fontelle_types::PPQN;
use fontelle_ui::canvas::RENDER_SELECTED_ROWS;
use winit::event::MouseButton;

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width * 0.3, r.y + r.height / 2.0)
}

fn names(w: &fontelle_ui::Windowless) -> Vec<String> {
    w.document().lanes().into_iter().map(|l| l.name).collect()
}

fn a_window(name: &str) -> (fontelle_ui::Windowless, std::path::PathBuf) {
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
