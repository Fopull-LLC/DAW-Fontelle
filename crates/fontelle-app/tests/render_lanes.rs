//! Bouncing **several selected rows** to audio at once.
//!
//! Ty, 2026-12-11, after testing 0.37.0-beta.1: *"being able to multi select
//! tracks which we can already do, but right clicking a track while multi
//! selecting a new option soups appear instead of just rendering one track to
//! audio like right now which is all it allows, we should add a new option
//! like render selected tracks to audio."*
//!
//! Read as: every selected row gets what *Render to audio* gives one row — its
//! own take, on its own `<name> (rendered)` row directly under it. One row's
//! render is `render_lane.rs`; this is that, for a set.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use fontelle_app::Session;
use fontelle_types::PPQN;
use fontelle_ui::document::{ClipKind, JobPoll, StudioHost};

use common::SR;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "fontelle-render-rows-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&path).ok();
    std::fs::create_dir_all(&path).expect("creatable");
    path
}

/// A clip on rows 1 and 3 (indices 0 and 2); row 2 is empty.
fn a_project_with_clips_on_rows_one_and_three() -> fontelle_model::Project {
    use fontelle_model::{AddClip, Arena, Clip, ClipSource, Command, NoteData};
    let mut project = common::a_project_with_a_clip(4, 120.0, SR);
    let channel = project
        .channels
        .keys()
        .next()
        .expect("a blank project has a channel");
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
    .expect("a third row takes a clip");
    project
}

fn a_saved_session(dir: &std::path::Path) -> Session {
    common::a_session_in(
        a_project_with_clips_on_rows_one_and_three(),
        Some(dir.join("Song")),
    )
}

fn names(session: &Session) -> Vec<String> {
    session.lanes().into_iter().map(|l| l.name).collect()
}

fn takes(session: &Session) -> Vec<fontelle_ui::document::ClipInfo> {
    session
        .clips()
        .into_iter()
        .filter(|c| c.kind == ClipKind::Audio)
        .collect()
}

#[test]
fn each_selected_row_gets_its_own_rendered_row_directly_under_it() {
    let dir = scratch("each");
    let mut session = a_saved_session(&dir);
    let rows = session.lanes().len();

    session.render_lanes(&[0, 2], None).expect("renders");

    let after = names(&session);
    assert_eq!(after.len(), rows + 2, "{after:?}");
    assert_eq!(after[0], "Lane 1");
    assert_eq!(after[1], "Lane 1 (rendered)", "{after:?}");
    assert_eq!(after[2], "Lane 2");
    assert_eq!(after[3], "Lane 3");
    assert_eq!(after[4], "Lane 3 (rendered)", "{after:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn every_take_is_an_audio_clip_on_its_own_rendered_row() {
    let dir = scratch("takes");
    let mut session = a_saved_session(&dir);
    session.render_lanes(&[0, 2], None).expect("renders");
    let mut on: Vec<usize> = takes(&session).iter().map(|c| c.lane).collect();
    on.sort_unstable();
    assert_eq!(on, vec![1, 4], "takes landed on rows {on:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_empty_row_in_the_selection_is_skipped_and_said_rather_than_stopping_the_rest() {
    // Selecting a range with a gap in it is ordinary; one empty row must not
    // cost the others their render.
    let dir = scratch("gap");
    let mut session = a_saved_session(&dir);
    let said = session.render_lanes(&[0, 1, 2], None).expect("renders");
    assert_eq!(takes(&session).len(), 2, "{:?}", names(&session));
    assert!(
        said.contains("Lane 2"),
        "the skipped row is not named: {said:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_selection_with_nothing_on_any_row_says_so() {
    let dir = scratch("nothing");
    let mut session = a_saved_session(&dir);
    let error = session
        .render_lanes(&[1, 3], None)
        .expect_err("must refuse");
    assert!(error.contains("nothing"), "got {error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_time_selection_is_the_stretch_for_every_row() {
    let dir = scratch("span");
    let mut session = a_saved_session(&dir);
    session
        .render_lanes(&[0, 2], Some((PPQN * 4, PPQN * 8)))
        .expect("renders");
    let made = takes(&session);
    assert_eq!(made.len(), 2);
    for clip in made {
        assert_eq!(clip.start, PPQN * 4, "a take landed at the wrong bar");
        assert!(
            clip.length < PPQN * 8,
            "one bar asked for, got {}",
            clip.length
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn through_the_window_the_rows_render_one_after_another_and_finish_once() {
    let dir = scratch("window");
    let mut session = a_saved_session(&dir);
    let rows = session.lanes().len();

    StudioHost::render_lanes(&mut session, &[0, 2], None).expect("it starts");
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut finished = 0;
    let said = loop {
        match StudioHost::poll_job(&mut session) {
            JobPoll::Idle => panic!("the job vanished without finishing"),
            JobPoll::Running(progress) => {
                assert!(!progress.label.is_empty(), "a bar with no words");
            }
            JobPoll::Finished(result) => {
                finished += 1;
                break result.expect("the renders succeed");
            }
        }
        assert!(Instant::now() < deadline, "the job never finished");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(finished, 1);
    assert!(said.contains('2'), "the count is not said: {said:?}");
    assert_eq!(StudioHost::poll_job(&mut session), JobPoll::Idle);
    let after = names(&session);
    assert_eq!(after.len(), rows + 2, "{after:?}");
    assert_eq!(after[1], "Lane 1 (rendered)");
    assert_eq!(after[4], "Lane 3 (rendered)");
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------ mixed onto one lane (2026-12-11)
//
// Ty, 2026-12-11: *"does it still let you chose by time selection or whole
// tracks when rendering to audio with multi select rendering multiple tracks
// to one like it does when you want to do a single one?"* The other way to
// render a selection: every selected row played together into one take, on
// one new row under the lowest of them.

#[test]
fn mixed_the_rows_become_one_take_on_one_row_under_the_lowest() {
    let dir = scratch("mixed");
    let mut session = a_saved_session(&dir);
    let rows = session.lanes().len();

    session.render_lanes_mixed(&[0, 2], None).expect("renders");

    let after = names(&session);
    assert_eq!(after.len(), rows + 1, "{after:?}");
    assert_eq!(after[2], "Lane 3");
    assert_eq!(after[3], "Lane 1 + Lane 3 (rendered)", "{after:?}");
    let made = takes(&session);
    assert_eq!(made.len(), 1, "{after:?}");
    assert_eq!(made[0].lane, 3);
    assert_eq!(made[0].start, 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mixed_with_a_time_selection_the_take_is_that_stretch() {
    let dir = scratch("mixed-span");
    let mut session = a_saved_session(&dir);
    session
        .render_lanes_mixed(&[0, 2], Some((PPQN * 4, PPQN * 8)))
        .expect("renders");
    let made = takes(&session);
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].start, PPQN * 4, "the take landed at the wrong bar");
    assert!(made[0].length < PPQN * 8, "got {}", made[0].length);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mixed_an_empty_row_in_the_selection_costs_nothing_and_three_rows_are_named_short() {
    let dir = scratch("mixed-gap");
    let mut session = a_saved_session(&dir);
    session
        .render_lanes_mixed(&[0, 1, 2], None)
        .expect("renders");
    assert_eq!(takes(&session).len(), 1);
    assert_eq!(names(&session)[3], "Lane 1 + 2 more (rendered)");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mixed_with_nothing_on_any_row_says_so() {
    let dir = scratch("mixed-nothing");
    let mut session = a_saved_session(&dir);
    let error = session
        .render_lanes_mixed(&[1, 3], None)
        .expect_err("must refuse");
    assert!(error.contains("nothing"), "got {error:?}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mixed_through_the_window_it_is_one_job_that_finishes_once() {
    let dir = scratch("mixed-window");
    let mut session = a_saved_session(&dir);
    let rows = session.lanes().len();
    StudioHost::render_lanes_mixed(&mut session, &[0, 2], None).expect("it starts");
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut finished = 0;
    loop {
        match StudioHost::poll_job(&mut session) {
            JobPoll::Idle => panic!("the job vanished without finishing"),
            JobPoll::Running(_) => {}
            JobPoll::Finished(result) => {
                finished += 1;
                result.expect("the render succeeds");
                break;
            }
        }
        assert!(Instant::now() < deadline, "the job never finished");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(finished, 1);
    assert_eq!(StudioHost::poll_job(&mut session), JobPoll::Idle);
    let after = names(&session);
    assert_eq!(after.len(), rows + 1, "{after:?}");
    assert_eq!(after[3], "Lane 1 + Lane 3 (rendered)");
    std::fs::remove_dir_all(&dir).ok();
}
