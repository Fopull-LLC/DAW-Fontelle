//! An audio clip's own knobs can be automated (board report #54, Ty,
//! 2026-12-03: *"right now you cant automate stats on audio clips and stuff
//! like a clips pan or volume etc. which is a very important thing to do in
//! daws. need to make it so nearly every knob possible is automatable"*).
//!
//! Right-click the clip's Boost (its gain) or Pan knob and the menu offers *Automate*,
//! as every other knob's does; the lane lands on the arrangement, aimed at
//! that clip.

mod common;

use fontelle_assets::fixtures::build_wav;
use fontelle_ui::canvas::AudioField;
use fontelle_ui::document::{ClipKind, StudioHost};

fn centre(r: fontelle_ui::layout::Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

fn studio_with_a_take(name: &str) -> (fontelle_ui::Windowless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-clip-automation-{name}-{}-{:?}",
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
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_audio_editor(clip, (420.0, 760.0));
    (w, dir)
}

fn lanes(w: &fontelle_ui::Windowless) -> Vec<String> {
    w.document()
        .clips()
        .into_iter()
        .filter(|c| c.kind == ClipKind::Automation)
        .map(|c| c.name)
        .collect()
}

#[test]
fn the_gain_and_pan_knobs_offer_automate_and_each_makes_a_lane() {
    let (mut w, dir) = studio_with_a_take("menu");
    assert!(lanes(&w).is_empty());
    for (field, word) in [(AudioField::Gain, "Boost"), (AudioField::Pan, "Pan")] {
        let (x, y) = centre(w.audio_row(field).expect("the knob"));
        w.right_click_audio_window(x, y);
        let row = w
            .menu_rows()
            .into_iter()
            .find(|(_, label)| label.starts_with("Automate"))
            .unwrap_or_else(|| panic!("no Automate in {:?}", w.menu_rows()));
        let (x, y) = centre(row.0);
        w.click_audio_window(x, y);
        assert!(
            lanes(&w).iter().any(|name| name.contains(word)),
            "a {word} lane: {:?}",
            lanes(&w)
        );
    }
    assert_eq!(lanes(&w).len(), 2);
    std::fs::remove_dir_all(&dir).ok();
}

/// The value rows are still there, after it.
#[test]
fn copy_and_paste_value_are_still_offered() {
    let (mut w, dir) = studio_with_a_take("values");
    let (x, y) = centre(w.audio_row(AudioField::Gain).unwrap());
    w.right_click_audio_window(x, y);
    let labels: Vec<String> = w.menu_rows().into_iter().map(|(_, l)| l).collect();
    assert!(labels.iter().any(|l| l == "Copy value"), "{labels:?}");
    assert!(labels.iter().any(|l| l == "Paste value"), "{labels:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A take whose Boost a lane sweeps from the bottom of its knob to the top
/// over the rig's four bars, in the clip window.
fn a_take_under_a_gain_ramp(name: &str) -> (fontelle_ui::Windowless, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-clip-automation-{name}-{}-{:?}",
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
    let lane = session.project().clips.get(clip).unwrap().lane;
    let bar = 4 * fontelle_types::PPQN;
    let mut points = fontelle_model::Arena::default();
    for (tick, value) in [(0, 0.0), (4 * bar, 1.0)] {
        points.insert(fontelle_model::AutomationPoint {
            tick,
            value,
            curve: fontelle_model::CurveShape::Linear,
            tension: 0.0,
        });
    }
    let add = fontelle_model::AddClip::new(fontelle_model::Clip {
        name: None,
        lane,
        start: 0,
        length: 4 * bar,
        source: fontelle_model::ClipSource::Automation(fontelle_model::AutomationData {
            target: fontelle_types::ParamTarget::ClipGain(clip).address(),
            points,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    });
    use fontelle_model::Command;
    session
        .apply_foreign(add.to_edit())
        .expect("the lane goes in");
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_audio_editor(clip, (420.0, 760.0));
    (w, dir)
}

fn at_bar(w: &mut fontelle_ui::Windowless, bar: f64) {
    let seconds_per_bar = 4.0 * 60.0 / common::BPM;
    w.set_playhead((bar * seconds_per_bar * f64::from(common::SR)) as i64);
    w.idle(std::time::Duration::from_millis(30));
}

/// The rest of #54: the clip window's Boost turns with its lane as the song
/// plays, as #61 made every other knob do.
#[test]
fn the_clip_windows_boost_turns_with_its_lane() {
    let (mut w, dir) = a_take_under_a_gain_ramp("follows");
    at_bar(&mut w, 1.0);
    let early = w.audio_row_value(AudioField::Gain).expect("the knob");
    at_bar(&mut w, 3.0);
    let late = w.audio_row_value(AudioField::Gain).expect("the knob");
    assert!((early - 0.25).abs() < 0.03, "a quarter of the way: {early}");
    assert!((late - 0.75).abs() < 0.03, "three quarters: {late}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Showing the lane is not an edit: turning another knob afterwards writes
/// the clip's own Boost back as it was, not the lane's value at the playhead.
#[test]
fn turning_another_knob_does_not_keep_the_lanes_value_as_the_clips_own() {
    let (mut w, dir) = a_take_under_a_gain_ramp("no-write");
    let clip = w
        .document()
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .unwrap()
        .id;
    let before = w.document().audio_clip(clip).unwrap().gain_db;
    at_bar(&mut w, 3.0);
    let (x, y) = centre(w.audio_row(AudioField::Pan).expect("the pan knob"));
    w.drag_audio_window((x, y), (x, y - 40.0));
    let after = w.document().audio_clip(clip).unwrap();
    assert_ne!(after.pan, 0.0, "the drag turned the pan");
    assert_eq!(
        after.gain_db, before,
        "the lane's value was written as the knob's"
    );
    std::fs::remove_dir_all(&dir).ok();
}
