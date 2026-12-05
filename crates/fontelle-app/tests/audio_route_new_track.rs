//! An audio clip's mixer track can be a new one (board report #56, Ty,
//! 2026-12-03: *"when editing an audio clips details and selecting its mixer
//! track theres no option to set it to a new track, lke how the instrument
//! track picker lets you do."*).

mod common;

use fontelle_assets::fixtures::build_wav;
use fontelle_ui::canvas::AudioField;
use fontelle_ui::document::{ClipKind, StudioHost};

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

#[test]
fn the_route_list_ends_in_a_new_track_and_choosing_it_makes_one_and_routes_there() {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-audio-route-new-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let samples: Vec<f32> = (0..24_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
    let path = dir.join("take.wav");
    std::fs::write(&path, build_wav(48_000, 1, &samples)).unwrap();
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.drop_file(&path).expect("the take imports");
    let clip = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .expect("an audio clip")
        .id;
    let tracks_before = session.mixer_strips().len();

    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_audio_editor(clip, (420.0, 760.0));
    let (x, y) = centre(w.audio_row(AudioField::Route).expect("the route row"));
    w.click_audio_window(x, y);
    let rows = w.menu_rows();
    let (last, label) = rows.last().cloned().expect("a list of tracks");
    assert_eq!(
        label,
        fontelle_ui::canvas::NEW_TRACK,
        "the list ends in a new track"
    );
    let (x, y) = centre(last);
    w.click_audio_window(x, y);

    let strips = w.document().mixer_strips();
    assert_eq!(strips.len(), tracks_before + 1, "a track was made");
    let routed = w.document().audio_clip(clip).unwrap().mixer_track;
    assert!(
        routed.is_some(),
        "the clip plays through it, not the master"
    );
    std::fs::remove_dir_all(&dir).ok();
}
