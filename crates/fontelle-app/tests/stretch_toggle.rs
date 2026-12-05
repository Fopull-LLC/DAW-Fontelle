//! What the host makes of the arrangement's Stretch switch.
//!
//! `fontelle-ui/tests/stretch_toggle.rs` is the gesture: a drag on an audio
//! clip's edge says, once, which mode the clip is to be in. This is the other
//! half — that `ArrangeEdit::SetStretch` lands on the clip's own
//! `ClipStretch`, leaves a note clip alone, and that the block is told how
//! long its file really is so it can draw the file ending where it ends.

mod common;

use std::path::{Path, PathBuf};

use fontelle_app::{RealiseOptions, SampleLibrary, Session};
use fontelle_assets::fixtures::build_wav;
use fontelle_engine::{graph_channel, timeline_channel};
use fontelle_types::{ClipStretch, CompiledTimeline, PPQN};
use fontelle_ui::canvas::ArrangeEdit;
use fontelle_ui::document::{ClipKind, DocumentHost, StudioHost};

use common::SR;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "fontelle-stretch-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&path).ok();
    std::fs::create_dir_all(&path).expect("creatable");
    path
}

fn a_session(dir: &Path) -> Session {
    let project = common::a_project_with_a_clip(8, 120.0, SR);
    let clip = Session::first_clip(&project).expect("a blank project has one clip");
    let channel_nodes = fontelle_app::channel_nodes(&project);
    let (publisher, _timeline) = timeline_channel(CompiledTimeline::empty());
    let library = SampleLibrary::new();
    let options = RealiseOptions {
        sample_rate: SR,
        block_size: fontelle_engine::BLOCK_SIZE,
        quality: fontelle_app::PLAYBACK_QUALITY,
    };
    let realised =
        fontelle_app::realise(&project, &library, options).expect("an empty project must realise");
    let (graphs, _source) = graph_channel(realised.graph);
    Session::new(
        project,
        library,
        channel_nodes,
        publisher,
        options,
        clip,
        None,
    )
    .with_graphs(graphs, realised.track_controls)
    .with_param_nodes(realised.param_nodes)
    .with_settings_path(dir.join("settings.json"))
}

/// A session with one audio clip of exactly half a second — one beat at
/// 120 — on the arrangement, and that clip's id.
fn with_a_take(dir: &Path) -> (Session, fontelle_types::ClipId) {
    let samples: Vec<f32> = (0..24_000)
        .map(|i| (i as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.8)
        .collect();
    let path = dir.join("take.wav");
    std::fs::write(&path, build_wav(48_000, 1, &samples)).expect("writable");
    let mut session = a_session(dir);
    session.drop_file(&path).expect("the take imports");
    let id = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .expect("the take is on the arrangement")
        .id;
    (session, id)
}

#[test]
fn set_stretch_lands_on_the_clips_own_mode_and_the_block_says_so() {
    let dir = scratch("mode");
    let (mut session, clip) = with_a_take(&dir);
    assert_eq!(session.audio_clip(clip).unwrap().stretch, ClipStretch::Off);
    assert!(
        !session
            .clips()
            .into_iter()
            .find(|c| c.id == clip)
            .unwrap()
            .audio
            .stretched
    );

    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    assert_eq!(
        session.audio_clip(clip).unwrap().stretch,
        ClipStretch::Resample
    );
    assert!(
        session
            .clips()
            .into_iter()
            .find(|c| c.id == clip)
            .unwrap()
            .audio
            .stretched
    );

    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Off,
    });
    assert_eq!(session.audio_clip(clip).unwrap().stretch, ClipStretch::Off);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_note_clip_in_the_list_is_left_alone_rather_than_refused() {
    let dir = scratch("notes");
    let (mut session, clip) = with_a_take(&dir);
    let part = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Notes)
        .expect("the blank project's clip")
        .id;
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![part, clip],
        stretch: ClipStretch::Resample,
    });
    assert_eq!(
        session.audio_clip(clip).unwrap().stretch,
        ClipStretch::Resample
    );
    assert!(session.audio_clip(part).is_none(), "still a note clip");
    assert_eq!(
        session
            .clips()
            .into_iter()
            .find(|c| c.id == part)
            .unwrap()
            .kind,
        ClipKind::Notes
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_block_is_told_how_long_the_file_is_and_the_length_does_not_move_it() {
    // Half a second at 120 is one beat: the block a drop makes is exactly
    // that long, and so is the file inside it. Dragged out to two beats, the
    // block is longer and the file is not — which is what lets the block draw
    // the file ending in its middle rather than smeared across it.
    let dir = scratch("natural");
    let (mut session, clip) = with_a_take(&dir);
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.length, PPQN);
    assert_eq!(info.audio.natural_length, PPQN);

    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: PPQN,
    });
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.length, PPQN * 2);
    assert_eq!(
        info.audio.natural_length, PPQN,
        "the file did not get longer"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_files_length_keeps_its_beats_when_the_song_changes_tempo() {
    // Half a second at 120 is one beat, and a take at its own speed follows
    // the song's tempo (Ty, 2026-12-04: *"similar to how fl just
    // automatically restretches everything"*): at 60 it is still one beat,
    // played at half speed at its own pitch.
    let dir = scratch("tempo");
    let (mut session, clip) = with_a_take(&dir);
    session.set_tempo(60.0);
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.audio.natural_length, PPQN);
    std::fs::remove_dir_all(&dir).ok();
}

/// *Ignore tempo* is the old Off: the take is half a second whatever the
/// song does, so at 60 it is half a beat.
#[test]
fn a_take_that_ignores_the_tempo_keeps_its_seconds() {
    let dir = scratch("ignore");
    let (mut session, clip) = with_a_take(&dir);
    let mut data = session.audio_clip(clip).unwrap();
    data.stretch = ClipStretch::IgnoreTempo;
    session.set_audio_clip(clip, data);
    session.end_gesture();
    session.set_tempo(60.0);
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.audio.natural_length, PPQN / 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_mode_and_the_size_come_back_in_the_order_they_went() {
    // The mode arrives as the first step of a drag and the resize steps
    // follow it. The two are two commands, so they are two entries — the
    // same shape a Shift-loop leaves — and undo walks them back in order:
    // the size first, then the mode.
    let dir = scratch("undo");
    let (mut session, clip) = with_a_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    for _ in 0..4 {
        session.arrange(ArrangeEdit::Resize {
            ids: vec![clip],
            tick_delta: PPQN / 4,
        });
    }
    session.end_gesture();
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.length, PPQN * 2);

    session.undo();
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.length, PPQN, "the whole drag's growth, in one step");
    assert_eq!(
        session.audio_clip(clip).unwrap().stretch,
        ClipStretch::Resample
    );

    session.undo();
    assert_eq!(session.audio_clip(clip).unwrap().stretch, ClipStretch::Off);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_clip_played_faster_runs_out_sooner_and_the_block_is_told_so() {
    // Speed is *how fast the file is read* — so a clip at double speed is
    // over in half the ticks. The block draws the file ending where it ends,
    // so it has to be told the shorter length or the waveform outlasts the
    // sound by an octave's worth of block.
    let dir = scratch("speed");
    let (mut session, clip) = with_a_take(&dir);
    assert_eq!(
        session
            .clips()
            .into_iter()
            .find(|c| c.id == clip)
            .unwrap()
            .audio
            .natural_length,
        PPQN
    );

    let mut data = session.audio_clip(clip).unwrap();
    data.speed = 2.0;
    session.set_audio_clip(clip, data);
    assert_eq!(
        session
            .clips()
            .into_iter()
            .find(|c| c.id == clip)
            .unwrap()
            .audio
            .natural_length,
        PPQN / 2,
        "twice the speed, half the time"
    );

    // Pitch is the other knob and moves nothing here: *"changing pitch is
    // stretching the audio even when stretch is off"* was the report, and
    // an octave down is now an octave down for the same length of time.
    let mut data = session.audio_clip(clip).unwrap();
    data.speed = 1.0;
    data.pitch_semitones = -12.0;
    session.set_audio_clip(clip, data);
    assert_eq!(
        session
            .clips()
            .into_iter()
            .find(|c| c.id == clip)
            .unwrap()
            .audio
            .natural_length,
        PPQN,
        "an octave down takes the same time"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------- turning the switch off, and on ---

fn info_of(session: &mut Session, clip: fontelle_types::ClipId) -> fontelle_ui::document::ClipInfo {
    session.clips().into_iter().find(|c| c.id == clip).unwrap()
}

#[test]
fn turning_stretch_off_on_a_stretched_clip_keeps_the_speed_it_was_playing_at() {
    // Reported from using the window: *"when shortening an audio clip that
    // was stretched faster and then trying to elongate it again to get the
    // part back you cut out its stretching the clip back to how it was
    // before before letting you extend the length of the ending."*
    //
    // A stretched clip dragged to half its length plays twice as fast. With
    // the switch off, the next edge drag is a *cut* — and a cut of the clip
    // you were hearing, not of the file at its own rate. So the moment the
    // clip stops following its block, the rate it was following it at is
    // written onto the clip as its own speed and pitch, and the block is a
    // window onto the sound exactly as it was.
    let dir = scratch("freeze");
    let (mut session, clip) = with_a_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: -(PPQN / 2),
    });
    assert_eq!(info_of(&mut session, clip).length, PPQN / 2);

    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Off,
    });
    let data = session.audio_clip(clip).unwrap();
    assert_eq!(data.stretch, ClipStretch::Off);
    assert!(
        (data.speed - 2.0).abs() < 0.01,
        "the speed it was playing at, {}",
        data.speed
    );
    assert!(
        (data.pitch_semitones - 12.0).abs() < 0.1,
        "and the pitch that speed gave it, {}",
        data.pitch_semitones
    );
    assert!(
        !data.shifts_pitch(),
        "a frozen stretch is a plain read, not a shifted one"
    );
    // The file now takes exactly the block it was filling.
    let info = info_of(&mut session, clip);
    assert_eq!(info.audio.natural_length, PPQN / 2);
    assert!(!info.audio.stretched);

    // Dragging the edge back out is a window opening: the file's length does
    // not move, the block does, and the part past the file's end is silence
    // — which is what "get the part back you cut out" asks for once the cut
    // has been made on the sound as it was.
    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: PPQN / 4,
    });
    let info = info_of(&mut session, clip);
    assert_eq!(info.length, PPQN * 3 / 4);
    assert_eq!(info.audio.natural_length, PPQN / 2);
    assert!((session.audio_clip(clip).unwrap().speed - 2.0).abs() < 0.01);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn turning_stretch_on_lets_the_file_fill_its_block_again() {
    // The other direction has nothing to keep: following the block *is* the
    // request, so the offsets a frozen stretch left behind are cleared, or a
    // clip frozen at double speed would fill its block at double speed.
    let dir = scratch("thaw");
    let (mut session, clip) = with_a_take(&dir);
    let mut data = session.audio_clip(clip).unwrap();
    data.speed = 2.0;
    data.pitch_semitones = 12.0;
    session.set_audio_clip(clip, data);

    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    let data = session.audio_clip(clip).unwrap();
    assert_eq!(data.stretch, ClipStretch::Resample);
    assert!((data.speed - 1.0).abs() < 1e-6, "{}", data.speed);
    assert!(
        data.pitch_semitones.abs() < 1e-6,
        "{}",
        data.pitch_semitones
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_editors_stretch_field_freezes_the_speed_the_way_the_switch_does() {
    // The audio clip editor has the same mode chooser, and it goes through
    // `set_audio_clip` rather than the arrangement's edit. Same rule, or the
    // two ways of turning stretch off would leave two different sounds.
    let dir = scratch("freeze-editor");
    let (mut session, clip) = with_a_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: -(PPQN / 2),
    });
    let mut data = session.audio_clip(clip).unwrap();
    data.stretch = ClipStretch::Off;
    session.set_audio_clip(clip, data);
    let data = session.audio_clip(clip).unwrap();
    assert!((data.speed - 2.0).abs() < 0.01, "{}", data.speed);
    assert_eq!(info_of(&mut session, clip).audio.natural_length, PPQN / 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_stretched_loop_frozen_keeps_the_rate_of_one_pass() {
    // A looped stretched clip fills each *pass* with the file, so the rate
    // to keep is the pass's and not the whole block's.
    let dir = scratch("freeze-loop");
    let (mut session, clip) = with_a_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    session.arrange(ArrangeEdit::SetLoop {
        ids: vec![clip],
        loop_length: Some(PPQN / 2),
    });
    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: PPQN,
    });
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Off,
    });
    let data = session.audio_clip(clip).unwrap();
    assert!((data.speed - 2.0).abs() < 0.01, "{}", data.speed);
    std::fs::remove_dir_all(&dir).ok();
}

// ------------------------------------------------- pitch, and the picture ---

/// A session holding a take whose front half is loud and whose back half is
/// silence, so *where the sound stops* can be read off the picture.
///
/// Half a second again, so the block is one beat at 120 and the arithmetic
/// above still applies.
fn with_a_half_loud_take(dir: &Path) -> (Session, fontelle_types::ClipId) {
    let samples: Vec<f32> = (0..24_000)
        .map(|i| {
            if i < 12_000 {
                (i as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.8
            } else {
                0.0
            }
        })
        .collect();
    let path = dir.join("half.wav");
    std::fs::write(&path, build_wav(48_000, 1, &samples)).expect("writable");
    let mut session = a_session(dir);
    session.drop_file(&path).expect("the take imports");
    let id = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .expect("the take is on the arrangement")
        .id;
    (session, id)
}

/// How far along the picture the sound stops, 0..1 — the last bucket with
/// anything in it, over the number of buckets.
fn sound_ends_at(session: &mut Session, clip: fontelle_types::ClipId) -> f32 {
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    let peaks = &info.audio.peaks;
    assert!(!peaks.is_empty(), "the block has no waveform in it");
    let last = peaks
        .iter()
        .rposition(|(lo, hi)| hi - lo > 0.05)
        .expect("a take that is loud somewhere");
    (last + 1) as f32 / peaks.len() as f32
}

#[test]
fn repitching_an_unstretched_clip_repitches_the_picture_rather_than_stretching_it() {
    // Reported from using the window: *"when stretch is off on an audio clip,
    // when i change the pitch it still is visually stretching the clip in the
    // arrangement ... but it shouldnt because it shouldnt stretch just
    // repitch in that scenario."*
    //
    // Pitch with stretch off moves what is heard and nothing about time
    // (see `a_clip_played_faster_runs_out_sooner_and_the_block_is_told_so`),
    // so the block keeps its length and the picture inside it is still the
    // **whole file**. It was once the file scaled by the rate a second time:
    // the buckets were addressed in file frames and handed to
    // `source_position`, which multiplies by the rate — so an octave up drew
    // the first half of the file over the whole strip and smeared its last
    // bucket across the rest.
    let dir = scratch("repitch");
    let (mut session, clip) = with_a_half_loud_take(&dir);
    let at_rest = sound_ends_at(&mut session, clip);
    assert!(
        (at_rest - 0.5).abs() < 0.05,
        "the file is loud for its front half, so the picture should be too — got {at_rest}"
    );

    let mut data = session.audio_clip(clip).unwrap();
    assert_eq!(data.stretch, ClipStretch::Off);
    data.pitch_semitones = 12.0;
    session.set_audio_clip(clip, data);

    let pitched = sound_ends_at(&mut session, clip);
    assert!(
        (pitched - at_rest).abs() < 0.05,
        "an octave up is the same file in the same room — the sound still \
         stops half way along the picture, not at {pitched}"
    );

    // And the file takes the same length of block it did: with stretch off,
    // pitch moves what is heard and nothing about time.
    let info = session.clips().into_iter().find(|c| c.id == clip).unwrap();
    assert_eq!(info.audio.natural_length, PPQN);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_stretched_clip_draws_its_pitch_because_the_block_is_the_constant() {
    // The other mode, and the reason this is not one rule for both: with
    // `Resample` the block's length is fixed and the file is read to fill it,
    // so pitch *is* an offset from that — an octave up gets through the file
    // in half the block and the picture has to say so.
    let dir = scratch("repitch-stretched");
    let (mut session, clip) = with_a_half_loud_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Resample,
    });
    let at_rest = sound_ends_at(&mut session, clip);
    assert!((at_rest - 0.5).abs() < 0.05, "got {at_rest}");

    let mut data = session.audio_clip(clip).unwrap();
    data.pitch_semitones = 12.0;
    session.set_audio_clip(clip, data);
    let pitched = sound_ends_at(&mut session, clip);
    assert!(
        (pitched - 0.25).abs() < 0.05,
        "an octave up over a fixed block is through the file in half of it, \
         so the sound stops a quarter of the way along — got {pitched}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn turning_a_pitch_keeping_stretch_off_keeps_its_speed_and_its_pitch() {
    // Board report #60. A clip in `Stretch` squeezed to half its block plays
    // twice as fast at its own pitch; frozen, that is a speed of two and a
    // pitch of nothing — the same sound, now a window onto it.
    let dir = scratch("freeze-stretch");
    let (mut session, clip) = with_a_take(&dir);
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Stretch,
    });
    assert_eq!(
        session.audio_clip(clip).unwrap().stretch,
        ClipStretch::Stretch
    );
    session.arrange(ArrangeEdit::Resize {
        ids: vec![clip],
        tick_delta: -(PPQN / 2),
    });
    session.arrange(ArrangeEdit::SetStretch {
        ids: vec![clip],
        stretch: ClipStretch::Off,
    });
    let data = session.audio_clip(clip).unwrap();
    assert!((data.speed - 2.0).abs() < 0.01, "speed {}", data.speed);
    assert!(
        data.pitch_semitones.abs() < 0.01,
        "the pitch was never moved: {}",
        data.pitch_semitones
    );
    std::fs::remove_dir_all(&dir).ok();
}
