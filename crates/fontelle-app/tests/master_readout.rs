//! The Master's window, from the session to the screen (Ty, 2026-11-12:
//! *"loudness readout on master would be good"*; 2026-11-13: *"the master
//! plugin needs a better visual design ... some more interesting and
//! immersive buttons and maybe some indicators and monitors"*).
//!
//! The session says what the tap reads, what the insert aims at and what it
//! has measured; the window lays a deck over the knobs, opens big enough for
//! all of it, and its Measure button measures the song.

mod common;

use fontelle_types::{EffectKind, InstrumentKind, PPQN};
use fontelle_ui::canvas::RollEdit;
use fontelle_ui::document::{DocumentHost, StudioHost};

fn a_session_with(kind: EffectKind) -> fontelle_app::Session {
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.add_insert(0, kind);
    session
}

fn window(session: fontelle_app::Session) -> fontelle_ui::Windowless {
    fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    )
}

#[test]
fn a_master_insert_has_a_meter_and_says_what_it_aims_at() {
    let mut session = a_session_with(EffectKind::Master);
    let meter = session
        .master_insert_meter(0, 0)
        .expect("a Master has a meter");
    assert_eq!(meter.target_lufs, Some(-14.0));
    assert_eq!(meter.ceiling_db, -1.0);
    assert!(meter.short_term_lufs <= -60.0, "nothing has played");
    assert!(
        !meter.measured && meter.song_lufs.is_none(),
        "nothing measured"
    );
    assert!(!meter.measuring);

    // Leveling off: there is nothing it aims at.
    session.set_insert_param(0, 0, "auto_level", 0.0);
    assert_eq!(session.master_insert_meter(0, 0).unwrap().target_lufs, None);
}

#[test]
fn any_other_insert_has_none() {
    let session = a_session_with(EffectKind::Width);
    assert!(session.master_insert_meter(0, 0).is_none());
    assert!(
        session.master_insert_meter(0, 5).is_none(),
        "nor an empty slot"
    );
}

#[test]
fn the_window_opens_big_enough_for_the_deck_and_every_knob_and_shapes_every_word() {
    let mut w = window(a_session_with(EffectKind::Master));
    let (width, height) = w.effect_window_size(0, 0);
    w.open_effect_window(0, 0, (width as f32, height as f32));
    let deck = w.master_deck().expect("a Master's window has its deck");
    assert_eq!(deck.cards.len(), 6, "a card per stage of the chain");
    let first = w.effect_first_heading().expect("the knobs are drawn");
    assert!(
        deck.status.bottom() <= first.y,
        "the deck is over the knobs"
    );
    let last = w.effect_last_cell().expect("a knob");
    assert!(
        last.bottom() <= height as f32,
        "the last knob at {last:?} in a window {height} tall"
    );
    let meter = w.master_meter().unwrap();
    let (small, regular, big) = fontelle_ui::canvas::master_strings(&meter);
    for text in &small {
        assert!(w.shaped_small(text), "{text} is not shaped");
    }
    for text in &regular {
        assert!(w.shaped(text), "{text} is not shaped");
    }
    assert!(w.shaped_big(&big), "{big} is not shaped big");
}

#[test]
fn the_measure_button_lights_under_the_pointer_and_measures_the_song() {
    let mut session = common::a_session_for(common::a_clip_project(4));
    session.set_channel_kind(0, InstrumentKind::Flopsynth);
    for beat in 0..16 {
        session.edit(RollEdit::Add {
            note: fontelle_model::Note {
                start: beat * PPQN,
                length: PPQN,
                key: 60,
                velocity: 100,
                pan: 0,
                fine_pitch: 0,
                release: 0,
                mod_x: 0,
                mod_y: 0,
                slide: false,
                path: Vec::new(),
                channel: None,
                lyric: String::new(),
                voice: None,
                muted: false,
            },
        });
    }
    session.add_insert(0, EffectKind::Master);
    let mut w = window(session);
    let (width, height) = w.effect_window_size(0, 0);
    w.open_effect_window(0, 0, (width as f32, height as f32));
    let button = w.master_deck().unwrap().measure;
    let (x, y) = (
        button.x + button.width / 2.0,
        button.y + button.height / 2.0,
    );
    assert!(!w.measure_lit());
    w.move_effect_window(x, y);
    assert!(w.measure_lit(), "the button lights before it is pressed");

    w.click_effect_window(x, y);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let measured = |w: &fontelle_ui::Windowless| {
        w.document()
            .master_insert_meter(0, 0)
            .and_then(|m| m.song_lufs)
    };
    while measured(&w).is_none() && std::time::Instant::now() < until {
        w.idle(std::time::Duration::from_millis(20));
    }
    let song = measured(&w).expect("pressing Measure measured the song");
    assert!((-50.0..-3.0).contains(&song), "{song}");
    let meter = w.document().master_insert_meter(0, 0).unwrap();
    assert!(meter.measured && !meter.measuring);
}
