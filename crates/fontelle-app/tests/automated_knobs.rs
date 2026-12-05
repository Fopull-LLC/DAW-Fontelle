//! A knob under automation moves as the song plays (board report #61, Ty,
//! 2026-12-03: *"when automation happens the knob its affecting isnt shown
//! being changed in realtime"*). The knob shows what the lane says at the
//! playhead — the value the audio thread is hearing — rather than the
//! value it was left at.

mod common;

use fontelle_model::{AddClip, AutomationData, AutomationPoint, Clip, ClipSource, Command};
use fontelle_types::{EffectKind, PPQN, ParamTarget};
use fontelle_ui::document::StudioHost;

const BAR: i64 = 4 * PPQN;

/// A compressor on strip 0 whose threshold the song sweeps from the bottom
/// of its knob to the top over four bars.
fn a_swept_compressor() -> (fontelle_app::Session, fontelle_types::ParamAddress) {
    let mut project = common::a_clip_project(4);
    // Strip 0: the first track in the mixer's order, the master last.
    let track = project
        .mixer
        .ordered_tracks()
        .first()
        .copied()
        .or(project.mixer.master)
        .expect("a track");
    fontelle_model::AddInsert::new(track, EffectKind::Compressor)
        .apply(&mut project)
        .expect("the compressor goes on");
    let address = ParamTarget::Insert {
        track,
        slot: 0,
        param: "threshold".to_string(),
    }
    .address();
    let mut points = fontelle_model::Arena::default();
    for (tick, value) in [(0, 0.0), (4 * BAR, 1.0)] {
        points.insert(AutomationPoint {
            tick,
            value,
            curve: fontelle_model::CurveShape::Linear,
            tension: 0.0,
        });
    }
    let clip = Clip {
        name: None,
        lane: fontelle_types::LaneId::default(),
        start: 0,
        length: 4 * BAR,
        source: ClipSource::Automation(AutomationData {
            target: address.clone(),
            points,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    };
    let mut add = AddClip::on_new_row(clip, "Threshold".to_string(), [0xb4, 0xa2, 0xe8, 0xff]);
    add.apply(&mut project).expect("the lane goes in");
    (common::a_session_for(project), address)
}

#[test]
fn an_automated_knob_reads_what_the_lane_says_at_the_playhead() {
    let (session, address) = a_swept_compressor();
    let (value, display) = session
        .automated_param(&address, 2 * BAR)
        .expect("the threshold is automated");
    assert!((value - 0.5).abs() < 0.02, "halfway up its knob: {value}");
    assert!(
        display.ends_with("dB"),
        "in the knob's own words: {display}"
    );
    let (early, _) = session.automated_param(&address, 0).unwrap();
    assert!(early < 0.02);
    // A knob nothing automates is the knob's own.
    let ratio = ParamTarget::Insert {
        track: session.mixer_track_id(0).unwrap(),
        slot: 0,
        param: "ratio".to_string(),
    }
    .address();
    assert!(session.automated_param(&ratio, 2 * BAR).is_none());
}

#[test]
fn the_effect_window_turns_its_knob_as_the_playhead_moves() {
    let (session, _) = a_swept_compressor();
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    let (width, height) = w.effect_window_size(0, 0);
    w.open_effect_window(0, 0, (width as f32, height as f32));
    let at = |w: &mut fontelle_ui::Windowless, bar: i64| {
        // At the rig's tempo a bar is two seconds.
        let seconds_per_bar = 4.0 * 60.0 / common::BPM;
        w.set_playhead((bar as f64 * seconds_per_bar * f64::from(common::SR)) as i64);
        w.idle(std::time::Duration::from_millis(30));
        w.effect_param_value("Threshold")
            .expect("the knob is drawn")
    };
    let early = at(&mut w, 1);
    let late = at(&mut w, 3);
    assert!((early - 0.25).abs() < 0.03, "a quarter of the way: {early}");
    assert!((late - 0.75).abs() < 0.03, "three quarters: {late}");
}

#[test]
fn a_mixer_fader_follows_its_lane_too() {
    let mut project = common::a_clip_project(4);
    let track = project
        .mixer
        .ordered_tracks()
        .first()
        .copied()
        .or(project.mixer.master)
        .unwrap();
    let address = ParamTarget::TrackGain(track).address();
    let mut points = fontelle_model::Arena::default();
    for (tick, value) in [(0, 0.0), (4 * BAR, 1.0)] {
        points.insert(AutomationPoint {
            tick,
            value,
            curve: fontelle_model::CurveShape::Linear,
            tension: 0.0,
        });
    }
    let clip = Clip {
        name: None,
        lane: fontelle_types::LaneId::default(),
        start: 0,
        length: 4 * BAR,
        source: ClipSource::Automation(AutomationData {
            target: address,
            points,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    };
    AddClip::on_new_row(clip, "Level".to_string(), [0xb4, 0xa2, 0xe8, 0xff])
        .apply(&mut project)
        .unwrap();
    let mut w = fontelle_ui::Windowless::new(
        Box::new(common::a_session_for(project)),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    let seconds_per_bar = 4.0 * 60.0 / common::BPM;
    let level = |w: &mut fontelle_ui::Windowless, bar: f64| {
        w.set_playhead((bar * seconds_per_bar * f64::from(common::SR)) as i64);
        w.idle(std::time::Duration::from_millis(30));
        w.mixer_strip_gain_db(0).expect("strip 0")
    };
    let early = level(&mut w, 0.5);
    let late = level(&mut w, 3.5);
    assert!(
        late > early + 10.0,
        "the fader rose with its lane: {early} -> {late}"
    );
}
