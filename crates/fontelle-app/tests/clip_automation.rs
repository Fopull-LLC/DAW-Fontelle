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
