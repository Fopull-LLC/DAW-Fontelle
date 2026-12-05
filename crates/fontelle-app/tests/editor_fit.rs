//! Every window opens big enough to show everything in it.
//!
//! Ty, 2026-12-04: *"when you open a popup window like for example double
//! clicking an audio clip or opening a built in effect, the window that
//! opens is not sized correctly usually it's too small to actually fit all
//! the content … with audio clips you don't see the filter section at all
//! ppl might not even realize it's there … plugins like disgusting beat or
//! flopsynth can also just open up way too small or squished. i want you to
//! ensure that the popup windows are always correctly sized"*.
//!
//! Two faults. The audio clip's window opened at a fixed 400×560 that its
//! own rows ran past. And the effect and instrument windows are **one
//! window each**, pointed at whatever is opened next: the size was decided
//! once, when the window was made, so a Reverb's window pointed at
//! DisgustingBeat stayed a Reverb's size. The size is now decided by what
//! the window shows, every time that changes.

mod common;

use fontelle_assets::fixtures::build_wav;
use fontelle_types::EffectKind;
use fontelle_ui::document::{ClipKind, StudioHost};
use fontelle_ui::layout::EditorKind;

fn studio(session: fontelle_app::Session) -> fontelle_ui::Windowless {
    fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    )
}

fn as_points((w, h): (u32, u32)) -> (f32, f32) {
    (w as f32, h as f32)
}

#[test]
fn the_audio_clip_window_opens_showing_every_row_down_to_the_filter() {
    let dir = std::env::temp_dir().join(format!("fontelle-editor-fit-{}", std::process::id()));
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
    let mut w = studio(session);
    w.open_audio_editor(clip, (400.0, 560.0));
    let size = w.editor_open_size(EditorKind::AudioClip);
    w.open_audio_editor(clip, as_points(size));
    let cut = w.editor_overflow(EditorKind::AudioClip);
    assert!(
        cut.is_empty(),
        "at {size:?} the audio clip window cuts off {cut:?}"
    );
    // And no taller than a laptop's screen leaves room for.
    assert!(size.1 <= 900, "{size:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Every built-in effect drawn as a grid of knobs, Master's deck among them.
#[test]
fn every_knob_grid_effect_opens_showing_every_knob() {
    let kinds = [
        EffectKind::Utility,
        EffectKind::Filter,
        EffectKind::Compressor,
        EffectKind::Limiter,
        EffectKind::Gate,
        EffectKind::Distortion,
        EffectKind::Bitcrush,
        EffectKind::Soften,
        EffectKind::Chorus,
        EffectKind::Delay,
        EffectKind::Reverb,
        EffectKind::Phaser,
        EffectKind::Flanger,
        EffectKind::Fold,
        EffectKind::Shifter,
        EffectKind::Hyper,
        EffectKind::Multiband,
        EffectKind::Width,
        EffectKind::Master,
    ];
    let mut session = common::a_session_for(common::a_clip_project(4));
    for kind in kinds {
        session.add_insert(0, kind);
    }
    let mut w = studio(session);
    let mut wrong = Vec::new();
    for (slot, kind) in kinds.iter().enumerate() {
        let size = w.effect_window_size(0, slot);
        w.open_effect_window(0, slot, as_points(size));
        let cut = w.editor_overflow(EditorKind::Effect);
        if !cut.is_empty() {
            wrong.push(format!("{kind:?} at {size:?} cuts off {cut:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// One window serves every insert: pointed from a Reverb to DisgustingBeat
/// it is DisgustingBeat's size, and may not be dragged smaller than that;
/// and back to the Reverb, the Reverb's.
#[test]
fn the_effect_window_takes_the_size_of_whatever_it_is_pointed_at() {
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.add_insert(0, EffectKind::Reverb);
    session.add_insert(0, EffectKind::DisgustingBeat);
    session.add_insert(0, EffectKind::Notepad);
    let mut w = studio(session);
    let reverb = w.effect_window_size(0, 0);
    w.open_effect_window(0, 0, as_points(reverb));
    let beat = w.effect_window_size(0, 1);
    assert_eq!(beat, fontelle_ui::layout::DISGUSTING_BEAT_SIZE);
    assert_eq!(
        w.editor_minimum_size(EditorKind::Effect),
        fontelle_ui::layout::DISGUSTING_BEAT_SIZE,
        "nothing on it shrinks, so its design size is its least"
    );
    let pad = w.effect_window_size(0, 2);
    assert_eq!(pad, fontelle_ui::layout::NOTEPAD_SIZE);
    assert_eq!(w.effect_window_size(0, 0), reverb);
}

/// Flopsynth's window is its design size at its scale, however the window
/// was opened.
#[test]
fn a_flopsynth_channel_opens_its_window_at_flopsynths_size() {
    let session = common::a_session_for(common::a_clip_project(4));
    let mut w = studio(session);
    w.open_instrument_panel((620.0, 760.0));
    if !w.flopsynth_showing() {
        panic!("the project's first channel is not a Flopsynth: not testing");
    }
    let size = w.editor_open_size(EditorKind::Instrument);
    assert_eq!(size, fontelle_ui::layout::flopsynth_window_size(1.0));
    assert_eq!(w.editor_minimum_size(EditorKind::Instrument), size);
}
