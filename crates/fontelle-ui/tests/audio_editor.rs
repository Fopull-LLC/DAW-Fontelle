//! The audio clip editor (TDD §15.1).
//!
//! Reported from using the window:
//!
//! > *"double clicking on an audio clip should open a menu that lets me make
//! > changes to that audio like basic changes that would be widely general
//! > useful across all audio editing so for example changing the boost or the
//! > cutoff or resonance of the sound or even changing a fade in or fade out or
//! > stuff like that. just need all the features we would expect or need for a
//! > full audio suite."*
//!
//! Its shape is **rows of a name and a control**, under headings that say what
//! each group is for: a slider for anything continuous, a switch for anything
//! that is on or off, a drop-down for anything that is one of a list. Across
//! the top is the clip's own waveform, so what you are changing is in front of
//! you while you change it.
//!
//! It was one gesture for all eighteen — a click that stepped forward and a
//! Ctrl+click that stepped back — and that is what *"the pitch changing should
//! be a knob but instead its a button i click to iteratively go through a list
//! of pre made values"* was about. A control is now dragged; stepping by one
//! survives as the arrow-key nudge, not the wheel — the wheel only scrolls, so
//! looking around a panel never edits a value.
//!
//! Everything here is pure: the panel is geometry, the properties are
//! `AudioClipData`, and *"what does a click on this row do"* is a function from
//! one of those to another. So the whole editor is checkable without a window.

use fontelle_types::{
    AssetKind, AssetRef, AudioClipData, ClipLoopMode, ClipStretch, FadeCurve, FilterShape,
};
use fontelle_ui::canvas::{
    AUDIO_ROWS, AudioField, MAX_CLIP_PITCH, MIN_CLIP_PITCH, audio_editor_hit, audio_editor_layout,
    audio_row_label, audio_row_value, audio_rows, nudge_audio_row, nudge_route,
};
use fontelle_ui::layout::Rect;
use fontelle_ui::theme::Theme;

fn metrics() -> fontelle_ui::theme::Metrics {
    Theme::dark_default().metrics
}

fn body() -> Rect {
    Rect::new(0.0, 0.0, 460.0, 620.0)
}

fn a_clip() -> AudioClipData {
    AudioClipData::whole(
        AssetRef {
            id: fontelle_types::AssetId::default(),
            path: "take.wav".into(),
            content_hash: 0,
            size: 0,
            kind: AssetKind::Sample,
        },
        48_000,
        48_000,
    )
}

/// A clip with one filter block, and that block's id.
fn filtered() -> (AudioClipData, u32) {
    let mut clip = a_clip();
    let id = clip.add_filter().unwrap();
    // Wide open, so a knob test starts from the neutral the old single
    // filter started from.
    clip.filter_block_mut(id).unwrap().filter.cutoff_hz = fontelle_types::MAX_FILTER_HZ;
    (clip, id)
}

fn block(clip: &AudioClipData, id: u32) -> fontelle_types::FilterConfig {
    clip.filter_block(id).unwrap().filter
}

/// Steps `field` `n` times in `direction`.
fn stepped(mut clip: AudioClipData, field: AudioField, direction: i32, n: usize) -> AudioClipData {
    for _ in 0..n {
        nudge_audio_row(&mut clip, field, direction, 48_000);
    }
    clip
}

// -------------------------------------------------------------- the rows ---

#[test]
fn every_row_says_what_it_is_and_what_it_is_at() {
    // The same rule the settings tab and the tool dialogs follow: a row with no
    // name cannot be identified, and a row with no value cannot be read. A
    // heading is the exception — it is all name; and so are a filter block's
    // header and the + New filter button, which are things to press.
    let (clip, _) = filtered();
    for row in audio_rows(&clip) {
        assert!(!audio_row_label(row).is_empty(), "{row:?} has no name");
        if matches!(
            row,
            AudioField::Heading(_) | AudioField::FilterBlock(_) | AudioField::AddFilter
        ) {
            continue;
        }
        assert!(
            !audio_row_value(&clip, row).is_empty(),
            "{row:?} does not say what it is at"
        );
    }
}

#[test]
fn everything_that_was_asked_for_is_on_it() {
    // *"the boost or the cutoff or resonance of the sound or even changing a
    // fade in or fade out"*, by name.
    let (clip, id) = filtered();
    for wanted in [
        AudioField::Gain,
        AudioField::Cutoff(id),
        AudioField::Resonance(id),
        AudioField::FadeIn,
        AudioField::FadeOut,
    ] {
        assert!(
            audio_rows(&clip).contains(&wanted),
            "{wanted:?} is not on the editor"
        );
    }
}

#[test]
fn a_heading_is_a_row_a_click_does_nothing_to() {
    let clip = a_clip();
    for row in AUDIO_ROWS {
        if matches!(row, AudioField::Heading(_)) {
            assert_eq!(stepped(clip.clone(), row, 1, 3), clip);
        }
    }
}

// ------------------------------------------------------------- stepping ---

#[test]
fn the_boost_steps_in_decibels_and_stops_at_both_ends() {
    // A number stops and a choice wraps — the rule the rest of the window
    // follows. A gain that wrapped from +24 to -60 on one extra click is a
    // control nobody can trust to a held press.
    let clip = a_clip();
    let up = stepped(clip.clone(), AudioField::Gain, 1, 3);
    assert!(up.gain_db > 0.0);
    let down = stepped(clip.clone(), AudioField::Gain, -1, 3);
    assert!(down.gain_db < 0.0);

    let top = stepped(clip.clone(), AudioField::Gain, 1, 500);
    assert_eq!(top.gain_db, fontelle_types::MAX_CLIP_GAIN_DB);
    let bottom = stepped(clip, AudioField::Gain, -1, 5000);
    assert_eq!(bottom.gain_db, fontelle_types::MIN_CLIP_GAIN_DB);
}

#[test]
fn the_cutoff_steps_by_ear_rather_than_by_hertz() {
    // Equal steps in Hz are useless: a hundred hertz is a third of the way up
    // the bass and inaudible at the top. So it steps by a ratio, which is what
    // a filter knob does.
    let (clip, id) = filtered();
    let mut low = clip.clone();
    low.filter_block_mut(id).unwrap().filter.cutoff_hz = 200.0;
    let mut high = clip;
    high.filter_block_mut(id).unwrap().filter.cutoff_hz = 8000.0;

    let low_step = block(&stepped(low.clone(), AudioField::Cutoff(id), 1, 1), id).cutoff_hz
        - block(&low, id).cutoff_hz;
    let high_step = block(&stepped(high.clone(), AudioField::Cutoff(id), 1, 1), id).cutoff_hz
        - block(&high, id).cutoff_hz;
    assert!(
        high_step > low_step * 4.0,
        "the step is nearly constant: {low_step} at 200 Hz, {high_step} at 8 kHz"
    );
}

#[test]
fn the_cutoff_never_leaves_what_the_filter_can_do() {
    let (clip, id) = filtered();
    let top = stepped(clip.clone(), AudioField::Cutoff(id), 1, 500);
    assert!(block(&top, id).cutoff_hz <= fontelle_types::MAX_FILTER_HZ);
    let bottom = stepped(clip, AudioField::Cutoff(id), -1, 500);
    assert!(block(&bottom, id).cutoff_hz >= fontelle_types::MIN_FILTER_HZ);
}

#[test]
fn the_resonance_runs_from_none_to_all_of_it_and_no_further() {
    let (clip, id) = filtered();
    assert_eq!(block(&clip, id).resonance, 0.0);
    let up = stepped(clip.clone(), AudioField::Resonance(id), 1, 500);
    assert_eq!(block(&up, id).resonance, 1.0);
    let down = stepped(clip, AudioField::Resonance(id), -1, 500);
    assert_eq!(block(&down, id).resonance, 0.0);
}

#[test]
fn a_choice_wraps_where_a_number_stops() {
    // Six filter shapes are a set with no ends; stopping at one would mean
    // knowing to go back through the others to reach it.
    let (clip, id) = filtered();
    let mut seen = Vec::new();
    let mut walking = clip.clone();
    for _ in 0..FilterShape::ALL.len() {
        walking = stepped(walking, AudioField::FilterShape(id), 1, 1);
        seen.push(block(&walking, id).shape);
    }
    assert_eq!(
        seen.last(),
        Some(&block(&clip, id).shape),
        "it did not come round"
    );

    let mut curves = Vec::new();
    let mut walking = clip.clone();
    for _ in 0..FadeCurve::ALL.len() {
        walking = stepped(walking, AudioField::FadeInCurve, 1, 1);
        curves.push(walking.fade_in.curve);
    }
    assert_eq!(curves.last(), Some(&clip.fade_in.curve));

    for _ in 0..ClipLoopMode::ALL.len() {
        walking = stepped(walking, AudioField::Loop, 1, 1);
    }
    assert_eq!(walking.loop_mode, clip.loop_mode);
}

#[test]
fn the_switches_are_switches() {
    let clip = a_clip();
    assert!(stepped(clip.clone(), AudioField::Reverse, 1, 1).reverse);
    assert!(!stepped(clip.clone(), AudioField::Reverse, 1, 2).reverse);
    assert!(stepped(clip.clone(), AudioField::Normalize, -1, 1).normalize);
}

#[test]
fn a_fade_is_stepped_in_time_and_can_never_be_longer_than_the_clip() {
    // A fade longer than what it fades is a clip that never reaches full
    // level, which is a thing to be able to ask for by mistake and not a thing
    // to be stuck with.
    let clip = a_clip();
    assert_eq!(clip.fade_in.frames, 0);
    let some = stepped(clip.clone(), AudioField::FadeIn, 1, 2);
    assert!(some.fade_in.frames > 0);
    let all = stepped(clip.clone(), AudioField::FadeIn, 1, 500);
    assert!(
        all.fade_in.frames <= clip.source_frames(),
        "a {}-frame fade over a {}-frame clip",
        all.fade_in.frames,
        clip.source_frames()
    );
    let none = stepped(clip, AudioField::FadeOut, -1, 500);
    assert_eq!(none.fade_out.frames, 0, "a fade cannot be negative");
}

#[test]
fn the_speed_and_the_pitch_stay_inside_what_the_player_will_read() {
    let clip = a_clip();
    let fast = stepped(clip.clone(), AudioField::Speed, 1, 500);
    assert!(fast.speed <= fontelle_types::MAX_CLIP_SPEED);
    assert!(fast.time_rate().is_finite() && fast.read_rate().is_finite());
    let slow = stepped(clip.clone(), AudioField::Speed, -1, 500);
    assert!(slow.speed >= fontelle_types::MIN_CLIP_SPEED);

    let up = stepped(clip.clone(), AudioField::Pitch, 1, 500);
    assert!(up.pitch_semitones <= 48.0);
    let down = stepped(clip, AudioField::Pitch, -1, 500);
    assert!(down.pitch_semitones >= -48.0);
}

#[test]
fn nothing_a_click_can_do_makes_a_clip_the_player_would_choke_on() {
    // The blanket claim, swept over every row both ways. Everything here
    // reaches the audio thread.
    let (mut clip, _) = filtered();
    for row in audio_rows(&clip) {
        for direction in [1, -1] {
            clip = stepped(clip, row, direction, 40);
            assert!(
                clip.gain().is_finite(),
                "{row:?} made the gain {}",
                clip.gain()
            );
            assert!(clip.time_rate().is_finite() && clip.time_rate() > 0.0);
            assert!(clip.read_rate().is_finite() && clip.read_rate() > 0.0);
            assert!(clip.source_frames() >= 0);
            assert!(clip.fade_gain(0.0).is_finite());
            assert!((0.0..=1.0).contains(&clip.fade_gain(10.0)));
        }
    }
}

// ----------------------------------------------------------- the layout ---

#[test]
fn the_editor_shows_the_clip_it_is_editing() {
    // A list of numbers with nothing to look at is a list of numbers. The
    // waveform across the top is what makes a fade something you can aim.
    let l = audio_editor_layout(body(), &metrics(), &AUDIO_ROWS, 0.0);
    assert!(!l.waveform.is_empty());
    assert!(
        l.waveform.y < l.rows[0].1.y,
        "the waveform is under the rows"
    );
    for (field, rect) in &l.rows {
        assert!(
            !rect.intersects(&l.waveform),
            "{field:?} is over the waveform"
        );
    }
}

#[test]
fn a_click_on_a_row_finds_that_row() {
    let l = audio_editor_layout(body(), &metrics(), &AUDIO_ROWS, 0.0);
    for (field, rect) in &l.rows {
        if rect.is_empty() {
            continue;
        }
        let (x, y) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        assert_eq!(audio_editor_hit(&l, x, y), Some(*field));
    }
    assert_eq!(audio_editor_hit(&l, -10.0, -10.0), None);
}

#[test]
fn nothing_in_the_editor_is_drawn_outside_it_or_over_anything_else() {
    let l = audio_editor_layout(body(), &metrics(), &AUDIO_ROWS, 0.0);
    for (field, rect) in &l.rows {
        if rect.is_empty() {
            continue;
        }
        assert_eq!(
            rect.intersection(&body()),
            *rect,
            "{field:?} escapes the panel"
        );
    }
    for (i, (a_field, a)) in l.rows.iter().enumerate() {
        for (b_field, b) in l.rows.iter().skip(i + 1) {
            if a.is_empty() || b.is_empty() {
                continue;
            }
            assert!(!a.intersects(b), "{a_field:?} is over {b_field:?}");
        }
    }
}

#[test]
fn a_panel_too_short_for_every_row_still_shows_what_it_can() {
    let short = Rect::new(0.0, 0.0, 400.0, 90.0);
    let l = audio_editor_layout(short, &metrics(), &AUDIO_ROWS, 0.0);
    assert_eq!(l.rows.len(), AUDIO_ROWS.len(), "the list changed length");
    for (field, rect) in &l.rows {
        assert!(
            rect.width >= 0.0 && rect.height >= 0.0,
            "{field:?} is {rect:?}"
        );
        assert_eq!(rect.intersection(&short), *rect, "{field:?} escapes");
    }
}

// ------------------------------------------------------- opening it ---
//
// *"double clicking on an audio clip should open a menu."* Double, and the
// window had no notion of one — every other panel here opens on a single click,
// because a clip you clicked is a clip you meant. An audio clip is different
// and the difference is the report: clicking one is how you *move* it, and a
// window that appeared every time you nudged a take along the bar would be in
// the way of the thing you were doing.
//
// So it is a pure decision about two clicks and where they were, decided here
// rather than inside an event loop where nothing could test it.

use fontelle_ui::pointer::{DOUBLE_CLICK_SLOP, DOUBLE_CLICK_WINDOW, DoubleClick};
use std::time::{Duration, Instant};

#[test]
fn two_quick_clicks_in_one_place_are_a_double_click() {
    let mut clicks = DoubleClick::default();
    let now = Instant::now();
    assert!(!clicks.press(100.0, 100.0, now), "one click is not two");
    assert!(clicks.press(100.0, 100.0, now + Duration::from_millis(120)));
}

#[test]
fn a_third_click_does_not_make_a_second_double() {
    // Otherwise a triple-click opens two windows, and a held-down mash opens
    // one per click.
    let mut clicks = DoubleClick::default();
    let now = Instant::now();
    clicks.press(10.0, 10.0, now);
    assert!(clicks.press(10.0, 10.0, now + Duration::from_millis(80)));
    assert!(
        !clicks.press(10.0, 10.0, now + Duration::from_millis(160)),
        "the third click counted as a second double"
    );
}

#[test]
fn two_clicks_far_apart_in_time_are_two_clicks() {
    let mut clicks = DoubleClick::default();
    let now = Instant::now();
    clicks.press(10.0, 10.0, now);
    assert!(!clicks.press(
        10.0,
        10.0,
        now + DOUBLE_CLICK_WINDOW + Duration::from_millis(1)
    ));
}

#[test]
fn two_clicks_far_apart_on_screen_are_two_clicks() {
    // Clicking one clip and then another is two clips opened, not one editor.
    let mut clicks = DoubleClick::default();
    let now = Instant::now();
    clicks.press(10.0, 10.0, now);
    assert!(!clicks.press(
        10.0 + DOUBLE_CLICK_SLOP + 1.0,
        10.0,
        now + Duration::from_millis(50)
    ));
}

#[test]
fn a_hand_that_wobbles_between_two_clicks_still_double_clicked() {
    let mut clicks = DoubleClick::default();
    let now = Instant::now();
    clicks.press(10.0, 10.0, now);
    assert!(clicks.press(11.0, 11.0, now + Duration::from_millis(50)));
}

// ------------------------------------------- the two rows that were owed ---
//
// > *"soundclips dont have options right now for selecting their mixer track
// > and stretch mode."*

#[test]
fn a_clip_says_which_mixer_track_it_plays_through_and_can_be_pointed_at_another() {
    // The routing is on the clip already — `AudioClipData::mixer_track`, which
    // is what a take is given so that recording through a strip means
    // something. It had no row.
    assert!(
        AUDIO_ROWS.contains(&AudioField::Route),
        "there is nowhere to choose a clip's mixer track"
    );

    // Master, then every track somebody made: the same list, in the same
    // order, that the rack's route chip and the mixer's output row read.
    let tracks = a_few_tracks();
    let mut clip = a_clip();
    assert_eq!(clip.mixer_track, None, "a fresh clip goes to the master");

    nudge_route(&mut clip, 1, &tracks);
    assert_eq!(clip.mixer_track, tracks[1]);
    nudge_route(&mut clip, 1, &tracks);
    assert_eq!(clip.mixer_track, tracks[2]);
    // A choice wraps, the same rule every other choice on this panel follows.
    nudge_route(&mut clip, 1, &tracks);
    assert_eq!(clip.mixer_track, None, "the list did not come round");
    nudge_route(&mut clip, -1, &tracks);
    assert_eq!(clip.mixer_track, tracks[2], "and it did not go back");
}

#[test]
fn a_clip_pointed_at_a_track_that_is_no_longer_there_still_steps() {
    // A project whose bus was deleted since. The row must not be a dead end.
    let tracks = a_few_tracks();
    let mut clip = a_clip();
    clip.mixer_track = Some(an_absent_track());
    nudge_route(&mut clip, 1, &tracks);
    assert!(
        tracks.contains(&clip.mixer_track),
        "it stepped to something that is not in the list"
    );
}

#[test]
fn a_clip_says_whether_it_follows_the_tempo() {
    assert!(
        AUDIO_ROWS.contains(&AudioField::Stretch),
        "there is nowhere to choose a clip's stretch mode"
    );
    let clip = a_clip();
    assert_eq!(
        clip.stretch,
        ClipStretch::Off,
        "off is the only safe default"
    );
    assert_eq!(audio_row_value(&clip, AudioField::Stretch), "Off");

    // Off, Stretch, Resample, and Ignore tempo — a take that plays at its
    // recorded speed and pitch whatever the song's tempo does (Ty,
    // 2026-12-04: *"a setting in addition to off stretch and resample called
    // off + ignore tempo or something along those lines that cleanly
    // communicates what the setting does"*).
    let mut clip = a_clip();
    for (mode, says) in [
        (ClipStretch::Stretch, "Stretch"),
        (ClipStretch::Resample, "Resample"),
        (ClipStretch::IgnoreTempo, "Ignore tempo"),
    ] {
        clip = stepped(clip, AudioField::Stretch, 1, 1);
        assert_eq!(clip.stretch, mode);
        assert_eq!(audio_row_value(&clip, AudioField::Stretch), says);
    }
    // And it wraps, like every other choice here.
    let back = stepped(clip, AudioField::Stretch, 1, 1);
    assert_eq!(back.stretch, ClipStretch::Off);
}

#[test]
fn the_two_new_rows_are_under_headings_that_say_what_they_are_for() {
    // A panel of twenty rows is only readable because it is grouped, and a row
    // that lands in the wrong group is one nobody finds — the Tools panel
    // shipped exactly that mistake once.
    let heading_before = |wanted: AudioField| {
        AUDIO_ROWS
            .iter()
            .take_while(|f| **f != wanted)
            .filter_map(|f| match f {
                AudioField::Heading(title) => Some(*title),
                _ => None,
            })
            .last()
    };
    assert_eq!(heading_before(AudioField::Route), Some("Track"));
    assert_eq!(
        heading_before(AudioField::Stretch),
        Some("Time"),
        "the stretch mode belongs with pitch and speed"
    );
}

/// The master and two tracks, in the order the mixer lays them out — which is
/// the order every route list in this window is in.
fn a_few_tracks() -> Vec<Option<fontelle_types::MixerTrackId>> {
    let mut map: slotmap::SlotMap<fontelle_types::MixerTrackId, ()> = slotmap::SlotMap::with_key();
    vec![None, Some(map.insert(())), Some(map.insert(()))]
}

fn an_absent_track() -> fontelle_types::MixerTrackId {
    let mut map: slotmap::SlotMap<fontelle_types::MixerTrackId, ()> = slotmap::SlotMap::with_key();
    map.insert(())
}

// ------------------------------------------------------- the controls (§15.1) ---
//
// > *"right now a lot of options that could be knobs or sliders or dropdowns
// > for some reason are instead shown as buttons you click to toggle through a
// > list of options in order iteratively. this is really annoying ... for
// > example, this is happening in the audio clip editing panel right now the
// > pitch changing should be a knob but instead its a button i click to
// > iteratively go through a list of pre made values."*
//
// So every row now says what kind of control it is, and the three kinds are
// the three shapes a value can have: continuous, on/off, one of a list.

use fontelle_ui::canvas::{
    AudioControl, audio_row_choices, audio_row_chosen, audio_row_control, audio_row_control_rect,
    audio_row_fraction, audio_row_is_on, audio_row_neutral, audio_slider_at, audio_slider_x_of,
    choose_audio_row, set_audio_row_fraction, toggle_audio_row,
};

#[test]
fn every_row_has_a_control_and_a_heading_has_none() {
    let (clip, _) = filtered();
    for field in audio_rows(&clip) {
        let control = audio_row_control(field);
        match field {
            AudioField::Heading(_) => assert_eq!(control, AudioControl::None, "{field:?}"),
            _ => assert_ne!(control, AudioControl::None, "{field:?} has nothing to set"),
        }
    }
}

#[test]
fn the_compact_continuous_values_are_knobs_and_the_fades_are_sliders() {
    // FL-style: the tone and level params are rotary knobs with a label under
    // each; the fades keep a slider because a fade wants long, readable travel.
    // Both are continuous — a knob and a slider are the same value read two
    // ways, so `audio_row_fraction` answers for either.
    let (clip, id) = filtered();
    for field in [
        AudioField::Gain,
        AudioField::Pan,
        AudioField::Pitch,
        AudioField::Speed,
        AudioField::Cutoff(id),
        AudioField::Resonance(id),
        AudioField::Drive(id),
        AudioField::FilterGain(id),
    ] {
        assert_eq!(audio_row_control(field), AudioControl::Knob, "{field:?}");
        assert!(
            audio_row_fraction(&clip, field).is_some(),
            "{field:?} is a knob with nowhere to sit"
        );
    }
    for field in [AudioField::FadeIn, AudioField::FadeOut] {
        assert_eq!(audio_row_control(field), AudioControl::Slider, "{field:?}");
        assert!(audio_row_fraction(&a_clip(), field).is_some());
    }
}

#[test]
fn a_list_of_values_is_a_drop_down_and_an_on_off_is_a_switch() {
    for field in [
        AudioField::Route,
        AudioField::Stretch,
        AudioField::Loop,
        AudioField::FadeInCurve,
        AudioField::FadeOutCurve,
        AudioField::FilterShape(0),
    ] {
        assert_eq!(audio_row_control(field), AudioControl::Choice, "{field:?}");
    }
    for field in [AudioField::Normalize, AudioField::Reverse] {
        assert_eq!(audio_row_control(field), AudioControl::Switch, "{field:?}");
    }
}

#[test]
fn a_drop_down_lists_what_the_row_can_be_and_says_which_it_is_on() {
    let (mut clip, id) = filtered();
    for field in [
        AudioField::Stretch,
        AudioField::Loop,
        AudioField::FadeInCurve,
        AudioField::FadeOutCurve,
        AudioField::FilterShape(id),
    ] {
        let choices = audio_row_choices(field);
        assert!(choices.len() >= 2, "{field:?} listed {choices:?}");
        let at = audio_row_chosen(&clip, field).expect("a row is always on one of its entries");
        assert_eq!(
            choices[at],
            audio_row_value(&clip, field),
            "the ticked entry and the read-out disagree on {field:?}"
        );
        // Straight to the last one, in a single press, which is the whole
        // point: six filter shapes used to be five clicks away.
        let last = choices.len() - 1;
        choose_audio_row(&mut clip, field, last);
        assert_eq!(audio_row_chosen(&clip, field), Some(last), "{field:?}");
        assert_eq!(audio_row_value(&clip, field), choices[last]);
    }
}

#[test]
fn the_route_row_leaves_its_list_to_the_window() {
    // Which mixer tracks exist is the document's, and this crate may not see
    // one — so the route row is a drop-down whose entries come from outside.
    assert_eq!(audio_row_control(AudioField::Route), AudioControl::Choice);
    assert!(audio_row_choices(AudioField::Route).is_empty());
}

#[test]
fn choosing_a_row_out_of_range_leaves_it_alone() {
    let (mut clip, id) = filtered();
    let before = block(&clip, id).shape;
    choose_audio_row(&mut clip, AudioField::FilterShape(id), 99);
    assert_eq!(block(&clip, id).shape, before);
}

#[test]
fn a_switch_flips_and_says_which_way_it_is() {
    let mut clip = a_clip();
    for field in [AudioField::Normalize, AudioField::Reverse] {
        assert!(!audio_row_is_on(&clip, field), "{field:?} starts off");
        toggle_audio_row(&mut clip, field);
        assert!(audio_row_is_on(&clip, field), "{field:?}");
        toggle_audio_row(&mut clip, field);
        assert!(!audio_row_is_on(&clip, field), "{field:?}");
    }
}

#[test]
fn a_slider_reads_back_what_it_was_set_to() {
    // The round trip, which is what makes the handle land under the pointer.
    let (_, id) = filtered();
    for field in [
        AudioField::Gain,
        AudioField::Pan,
        AudioField::Speed,
        AudioField::FadeIn,
        AudioField::Cutoff(id),
        AudioField::Resonance(id),
        AudioField::Drive(id),
        AudioField::FilterGain(id),
    ] {
        for t in [0.0f32, 0.13, 0.37, 0.62, 0.88, 1.0] {
            let (mut clip, _) = filtered();
            set_audio_row_fraction(&mut clip, field, t);
            let back = audio_row_fraction(&clip, field).unwrap();
            assert!(
                (back - t).abs() < 0.03,
                "{field:?} was set to {t} and reads back {back}"
            );
        }
    }
}

#[test]
fn the_pitch_slider_covers_the_whole_range_and_lands_on_semitones() {
    // *"the pitch changing should be a knob"* — four octaves each way, reached
    // by dragging rather than by ninety-six clicks, and detented so that the
    // note you are aiming for is the one you get.
    let mut clip = a_clip();
    set_audio_row_fraction(&mut clip, AudioField::Pitch, 0.0);
    assert_eq!(clip.pitch_semitones, MIN_CLIP_PITCH);
    set_audio_row_fraction(&mut clip, AudioField::Pitch, 1.0);
    assert_eq!(clip.pitch_semitones, MAX_CLIP_PITCH);
    set_audio_row_fraction(&mut clip, AudioField::Pitch, 0.5);
    assert_eq!(
        clip.pitch_semitones, 0.0,
        "the middle of the track is unison"
    );

    for t in [0.1f32, 0.25, 0.4, 0.63, 0.9] {
        set_audio_row_fraction(&mut clip, AudioField::Pitch, t);
        assert_eq!(
            clip.pitch_semitones,
            clip.pitch_semitones.round(),
            "{t} gave {} semitones, which is not a note",
            clip.pitch_semitones
        );
    }
}

#[test]
fn the_sliders_that_are_ratios_run_logarithmically() {
    // Ten per cent of half speed and ten per cent of double speed are the same
    // musical distance and different numbers, so the track is spaced the way
    // stepping already was — not linearly.
    let mut clip = a_clip();
    set_audio_row_fraction(&mut clip, AudioField::Speed, 0.5);
    let middle = clip.speed;
    assert!(
        middle < 1.5,
        "the middle of a linear speed track would be {middle:.2}\u{d7}"
    );
    let id = clip.add_filter().unwrap();
    set_audio_row_fraction(&mut clip, AudioField::Cutoff(id), 0.5);
    assert!(
        block(&clip, id).cutoff_hz < 4000.0,
        "the middle of the cutoff track is a musical middle, got {} Hz",
        block(&clip, id).cutoff_hz
    );
}

#[test]
fn the_useful_values_have_detents_because_a_hand_cannot_land_on_them() {
    let mut clip = a_clip();
    // Unity gain, dead centre, normal speed: each reachable from a fraction
    // that is merely near it.
    let unity = audio_row_neutral(AudioField::Gain).unwrap();
    set_audio_row_fraction(&mut clip, AudioField::Gain, unity + 0.004);
    assert_eq!(clip.gain_db, 0.0);
    let centre = audio_row_neutral(AudioField::Pan).unwrap();
    set_audio_row_fraction(&mut clip, AudioField::Pan, centre + 0.01);
    assert_eq!(clip.pan, 0.0);
    let normal = audio_row_neutral(AudioField::Speed).unwrap();
    set_audio_row_fraction(&mut clip, AudioField::Speed, normal - 0.004);
    assert_eq!(clip.speed, 1.0);
}

#[test]
fn a_sliders_fill_grows_from_the_value_that_does_nothing() {
    // A cut and a boost have to look like opposite things, not like the same
    // thing by different amounts.
    let gain = audio_row_neutral(AudioField::Gain).unwrap();
    assert!(
        gain > 0.1 && gain < 0.9,
        "0 dB is not at an end, got {gain}"
    );
    assert_eq!(audio_row_neutral(AudioField::Pan), Some(0.5));
    assert_eq!(audio_row_neutral(AudioField::Pitch), Some(0.5));
    // Wide open does nothing, and that is the top of the track.
    assert_eq!(audio_row_neutral(AudioField::Cutoff(0)), Some(1.0));
    // A filter's gain is a cut or a boost, from the middle.
    assert_eq!(audio_row_neutral(AudioField::FilterGain(0)), Some(0.5));
    // And these start at nothing, so they grow from the left.
    for field in [
        AudioField::FadeIn,
        AudioField::Resonance(0),
        AudioField::Drive(0),
    ] {
        assert_eq!(audio_row_neutral(field), Some(0.0), "{field:?}");
    }
    assert_eq!(
        audio_row_neutral(AudioField::Loop),
        None,
        "a choice has no fill"
    );
}

#[test]
fn a_fade_slider_spends_its_travel_where_the_useful_lengths_are() {
    // The useful fades span three orders of magnitude — a five-millisecond
    // click-remover and a four-second swell — so a linear track would spend
    // nine tenths of itself on lengths nobody asks for.
    let mut clip = a_clip();
    set_audio_row_fraction(&mut clip, AudioField::FadeIn, 0.5);
    let quarter = clip.source_frames() / 4;
    assert!(
        (clip.fade_in.frames - quarter).abs() <= 1,
        "half the track is a quarter of the clip, got {} of {}",
        clip.fade_in.frames,
        clip.source_frames()
    );
    // Never longer than what it fades.
    set_audio_row_fraction(&mut clip, AudioField::FadeIn, 1.0);
    assert_eq!(clip.fade_in.frames, clip.source_frames());
}

#[test]
fn knobs_in_a_group_are_laid_out_side_by_side_as_a_grid() {
    use fontelle_ui::canvas::audio_knob_rect;
    let l = audio_editor_layout(body(), &metrics(), &AUDIO_ROWS, 0.0);
    let cell = |want: AudioField| {
        l.rows
            .iter()
            .find(|(field, _)| *field == want)
            .map(|(_, r)| *r)
            .unwrap()
    };
    // Gain and Pan are both knobs and adjacent in the Level group: same row,
    // Pan to the right of Gain.
    let gain = cell(AudioField::Gain);
    let pan = cell(AudioField::Pan);
    assert!(!gain.is_empty() && !pan.is_empty());
    assert!(
        (gain.y - pan.y).abs() < 0.01,
        "boost and pan should share a grid row"
    );
    assert!(pan.x >= gain.right() - 0.01, "pan sits after boost");
    // The knob itself is a real, roughly-square area inside its cell.
    let knob = audio_knob_rect(gain, &metrics());
    assert!(!knob.is_empty());
    assert_eq!(knob.intersection(&gain), knob, "the knob stays in its cell");
    assert!(
        (knob.width - knob.height).abs() < knob.width * 0.5 + 1.0,
        "a knob is roughly square, not a bar"
    );
}

#[test]
fn a_track_sits_in_the_right_hand_half_of_its_row_and_maps_both_ways() {
    // A slider row — the fades are the sliders now; the boost et al. are knobs.
    let layout = audio_editor_layout(body(), &metrics(), &AUDIO_ROWS, 0.0);
    let (_, row) = layout
        .rows
        .iter()
        .find(|(field, _)| *field == AudioField::FadeIn)
        .expect("the fade-in row");
    let track = audio_row_control_rect(*row, &metrics());
    assert!(!track.is_empty());
    assert!(
        track.x > row.x + row.width / 3.0,
        "the name needs its column"
    );
    assert!(track.right() <= row.right() + 0.01);
    assert!(track.y >= row.y - 0.01 && track.bottom() <= row.bottom() + 0.01);

    // A press lands where it looks like it lands, and the far ends are the
    // ends of the range rather than somewhere past them.
    for t in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let x = audio_slider_x_of(*row, &metrics(), t);
        assert!(
            (audio_slider_at(*row, &metrics(), x) - t).abs() < 0.01,
            "at {t}"
        );
    }
    assert_eq!(audio_slider_at(*row, &metrics(), row.x - 500.0), 0.0);
    assert_eq!(audio_slider_at(*row, &metrics(), row.right() + 500.0), 1.0);
}

#[test]
fn stepping_by_one_is_the_arrow_key_nudge_not_the_wheel() {
    // Stepping is the fine, deliberate way at a value — an arrow key moves it by
    // exactly one of whatever it is measured in. The wheel does not step
    // anything any more; it only scrolls, so looking around never edits.
    let mut clip = a_clip();
    nudge_audio_row(&mut clip, AudioField::Pitch, 1, 48_000);
    assert_eq!(clip.pitch_semitones, 1.0);
    nudge_audio_row(&mut clip, AudioField::Pitch, -1, 48_000);
    assert_eq!(clip.pitch_semitones, 0.0);
}

// ------------------------------------------------- several clips at once ---
//
// *"selecting multiple clips and then doing edits like changing the track,
// changing the volume, pan, etc. all need to apply to every selected clip in
// the selection not just the one you double clicked to open its audio menu"*
// (2026-10-18). The panel shows one clip; what changed on it is carried to
// every other selected clip **as that one change**, never as the whole list
// of numbers — the others keep their own files, trims and everything else.

mod several {
    use super::*;
    use fontelle_ui::canvas::copy_audio_field;

    fn take(name: &str, frames: i64, rate: u32) -> AudioClipData {
        AudioClipData::whole(
            AssetRef {
                id: fontelle_types::AssetId::default(),
                path: std::path::PathBuf::from(format!("/sounds/{name}")),
                kind: AssetKind::Sample,
                content_hash: 0,
                size: 0,
            },
            frames,
            rate,
        )
    }

    #[test]
    fn a_level_is_carried_as_its_value_and_nothing_else_moves() {
        let mut open = take("a.wav", 48_000, 48_000);
        let mut other = take("b.wav", 96_000, 44_100);
        other.source_start = 1_000;
        other.pan = 0.25;
        let before = other.clone();
        open.gain_db = -7.5;
        copy_audio_field(AudioField::Gain, &open, &mut other);
        assert_eq!(other.gain_db, -7.5);
        let mut expected = before;
        expected.gain_db = -7.5;
        assert_eq!(other, expected, "only the gain moved");
    }

    #[test]
    fn every_value_row_is_carried() {
        let mut open = take("a.wav", 48_000, 48_000);
        open.pan = -0.4;
        open.pitch_semitones = 3.0;
        open.speed = 1.5;
        let id = open.add_filter().unwrap();
        let filter = &mut open.filter_block_mut(id).unwrap().filter;
        filter.cutoff_hz = 900.0;
        filter.resonance = 0.3;
        filter.drive = 0.6;
        filter.shape = FilterShape::ALL[1];
        open.stretch = ClipStretch::ALL[1];
        open.loop_mode = ClipLoopMode::ALL[1];
        open.fade_in.curve = FadeCurve::ALL[1];
        open.fade_out.curve = FadeCurve::ALL[2];
        open.mixer_track = a_few_tracks()[1];
        let mut other = take("b.wav", 48_000, 48_000);
        for field in audio_rows(&open) {
            copy_audio_field(field, &open, &mut other);
        }
        assert_eq!(other.pan, open.pan);
        assert_eq!(other.pitch_semitones, open.pitch_semitones);
        assert_eq!(other.speed, open.speed);
        assert_eq!(other.filters, open.filters, "the filter stack too");
        assert_eq!(other.stretch, open.stretch);
        assert_eq!(other.loop_mode, open.loop_mode);
        assert_eq!(other.fade_in.curve, open.fade_in.curve);
        assert_eq!(other.fade_out.curve, open.fade_out.curve);
        assert_eq!(other.mixer_track, open.mixer_track, "the track row too");
        assert_eq!(other.asset.path, std::path::PathBuf::from("/sounds/b.wav"));
    }

    #[test]
    fn a_switch_is_carried_as_on_or_off_rather_than_flipped() {
        // A mixed selection flipped would stay mixed; what you see on the
        // panel is what every clip ends up with.
        let mut open = take("a.wav", 48_000, 48_000);
        open.reverse = true;
        let mut already = take("b.wav", 48_000, 48_000);
        already.reverse = true;
        let mut not = take("c.wav", 48_000, 48_000);
        copy_audio_field(AudioField::Reverse, &open, &mut already);
        copy_audio_field(AudioField::Reverse, &open, &mut not);
        assert!(already.reverse && not.reverse);
        open.normalize = true;
        copy_audio_field(AudioField::Normalize, &open, &mut not);
        assert!(not.normalize);
    }

    #[test]
    fn a_fade_is_the_same_time_long_on_each_clip_and_never_longer_than_it() {
        let mut open = take("a.wav", 96_000, 48_000);
        open.fade_in.frames = 24_000; // half a second
        let mut slower = take("b.wav", 88_200, 44_100);
        copy_audio_field(AudioField::FadeIn, &open, &mut slower);
        assert_eq!(
            slower.fade_in.frames, 22_050,
            "half a second at its own rate"
        );
        let mut short = take("c.wav", 4_800, 48_000);
        open.fade_out.frames = 48_000;
        copy_audio_field(AudioField::FadeOut, &open, &mut short);
        assert_eq!(short.fade_out.frames, short.source_frames());
    }
}

/// *Analyze Musically*, in the window's header beside the clip's name: the
/// clip is already open there, and the arrangement's right-click is the one
/// other way to it.
#[test]
fn the_header_offers_analyze_musically() {
    let header = fontelle_ui::layout::Rect::new(0.0, 0.0, 420.0, 28.0);
    let button = fontelle_ui::canvas::audio_analyze_button(header);
    assert!(!button.is_empty());
    assert!(button.intersection(&header) == button, "outside the header");
    assert!(
        button.x > header.x + header.width / 2.0,
        "not at the right end"
    );
    // Too narrow a window keeps the name and drops the button.
    let narrow = fontelle_ui::layout::Rect::new(0.0, 0.0, 120.0, 28.0);
    assert!(fontelle_ui::canvas::audio_analyze_button(narrow).is_empty());
}

// ------------------------------------------------- the filter stack (#63) ---
//
// Ty, 2026-12-05: *"shows the filter section empty at the start, with a +
// new filter button. clicking it adds a filter with the options in a modular
// filter block in that section and the + new filter button goes below that
// now … you should be able to reorder the filters too."*

use fontelle_ui::canvas::filter_block_parts;

#[test]
fn a_clip_without_filters_shows_the_section_empty_with_its_button() {
    let rows = audio_rows(&a_clip());
    let at = rows
        .iter()
        .position(|r| *r == AudioField::Heading("Filters"))
        .expect("a Filters section");
    assert_eq!(rows[at + 1..], [AudioField::AddFilter], "{rows:?}");
    assert_eq!(rows, AUDIO_ROWS.to_vec(), "the plain clip's rows");
    assert_eq!(audio_row_label(AudioField::AddFilter), "+ New filter");
    assert_eq!(
        audio_row_control(AudioField::AddFilter),
        AudioControl::Button
    );
}

#[test]
fn each_block_is_its_header_its_shape_and_its_knobs_with_the_button_under_the_last() {
    let mut clip = a_clip();
    let a = clip.add_filter().unwrap();
    let b = clip.add_filter().unwrap();
    let rows = audio_rows(&clip);
    let at = rows
        .iter()
        .position(|r| *r == AudioField::Heading("Filters"))
        .unwrap();
    let block = |id| {
        vec![
            AudioField::FilterBlock(id),
            AudioField::FilterShape(id),
            AudioField::Cutoff(id),
            AudioField::Resonance(id),
            AudioField::Drive(id),
            AudioField::FilterGain(id),
        ]
    };
    let mut expected = block(a);
    expected.extend(block(b));
    expected.push(AudioField::AddFilter);
    assert_eq!(rows[at + 1..], expected[..]);
    assert_eq!(audio_row_label(AudioField::FilterBlock(a)), "Filter 1");
    assert_eq!(
        audio_row_control(AudioField::FilterBlock(a)),
        AudioControl::Block
    );
    // After a reorder the names follow the order, not the ids.
    clip.move_filter(b, 0);
    let rows = audio_rows(&clip);
    assert_eq!(rows[at + 1], AudioField::FilterBlock(b));
}

#[test]
fn a_full_stack_has_no_button() {
    let mut clip = a_clip();
    while clip.add_filter().is_some() {}
    assert!(!audio_rows(&clip).contains(&AudioField::AddFilter));
}

#[test]
fn a_blocks_header_has_a_grip_a_bypass_and_a_remove_that_do_not_overlap() {
    let row = Rect::new(10.0, 100.0, 380.0, 24.0);
    let parts = filter_block_parts(row, &metrics());
    for (name, r) in [
        ("grip", parts.grip),
        ("bypass", parts.bypass),
        ("remove", parts.remove),
    ] {
        assert!(!r.is_empty(), "{name}");
        assert_eq!(r.intersection(&row), r, "{name} escapes the header");
    }
    assert!(parts.grip.right() <= parts.bypass.x);
    assert!(parts.bypass.right() <= parts.remove.x);
    assert!(parts.grip.x < row.x + 30.0, "the grip is at the front");
    assert!(
        parts.remove.right() > row.right() - 30.0,
        "remove is at the end"
    );
}

#[test]
fn a_blocks_knobs_change_that_block_and_no_other() {
    let mut clip = a_clip();
    let a = clip.add_filter().unwrap();
    let b = clip.add_filter().unwrap();
    let before = block(&clip, b);
    set_audio_row_fraction(&mut clip, AudioField::Resonance(a), 0.7);
    assert!((block(&clip, a).resonance - 0.7).abs() < 0.03);
    assert_eq!(block(&clip, b), before, "the other block is untouched");
    assert_eq!(audio_row_value(&clip, AudioField::FilterGain(a)), "+0.0 dB");
}

/// A row aimed at a block that is gone — the stack changed under an open
/// menu — does nothing and reads as nothing, rather than panicking.
#[test]
fn a_row_for_a_block_that_is_gone_does_nothing() {
    let mut clip = a_clip();
    let before = clip.clone();
    set_audio_row_fraction(&mut clip, AudioField::Cutoff(42), 0.2);
    nudge_audio_row(&mut clip, AudioField::Drive(42), 1, 48_000);
    choose_audio_row(&mut clip, AudioField::FilterShape(42), 1);
    assert_eq!(clip, before);
    assert_eq!(audio_row_fraction(&clip, AudioField::Cutoff(42)), None);
}

#[test]
fn a_tall_stack_scrolls_and_the_button_comes_into_view() {
    let mut clip = a_clip();
    for _ in 0..fontelle_types::MAX_CLIP_FILTERS - 1 {
        clip.add_filter();
    }
    let rows = audio_rows(&clip);
    let short = Rect::new(0.0, 0.0, 400.0, 500.0);
    let top = audio_editor_layout(short, &metrics(), &rows, 0.0);
    let button = |l: &fontelle_ui::canvas::AudioEditorLayout| {
        l.rows
            .iter()
            .find(|(f, _)| *f == AudioField::AddFilter)
            .map(|(_, r)| *r)
            .unwrap()
    };
    assert!(button(&top).is_empty(), "past the bottom at the top");
    assert!(top.scroll_max > 0.0);
    let bottom = audio_editor_layout(short, &metrics(), &rows, top.scroll_max);
    let b = button(&bottom);
    assert!(!b.is_empty(), "in view scrolled to the end");
    assert_eq!(b.intersection(&short), b);
    // The waveform stays put while the rows move under it.
    assert_eq!(bottom.waveform, top.waveform);
    for (field, rect) in &bottom.rows {
        assert!(
            rect.is_empty() || !rect.intersects(&bottom.waveform),
            "{field:?} scrolled over the waveform"
        );
    }
}

/// A row half scrolled under the waveform is hidden, not squashed: a knob
/// cell cut to a sliver drew a knob a few pixels across.
#[test]
fn a_row_part_way_out_of_view_is_hidden_rather_than_squashed() {
    let mut clip = a_clip();
    for _ in 0..4 {
        clip.add_filter();
    }
    let rows = audio_rows(&clip);
    let short = Rect::new(0.0, 0.0, 400.0, 500.0);
    let whole = audio_editor_layout(
        Rect::new(0.0, 0.0, 400.0, 100_000.0),
        &metrics(),
        &rows,
        0.0,
    );
    for scroll in [7.0, 31.0, 55.0, 100.0] {
        let l = audio_editor_layout(short, &metrics(), &rows, scroll);
        for ((field, seen), (_, full)) in l.rows.iter().zip(&whole.rows) {
            if seen.is_empty() {
                continue;
            }
            assert!(
                (seen.height - full.height).abs() < 0.01,
                "{field:?} squashed to {} of {} at scroll {scroll}",
                seen.height,
                full.height
            );
        }
    }
}
