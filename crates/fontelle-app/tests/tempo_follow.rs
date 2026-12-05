//! A whole song changes tempo and everything in it stays on the beat.
//!
//! Ty, 2026-12-04: *"one of your verification tests must be a full project,
//! with audio clips and midi clips, change the tempo and make sure
//! everything lines up right to fit the new tempo similar to how fl just
//! automatically restretches everything to be how you would expect ensure
//! this is covered and the program just does what the user is wanting /
//! expecting"*; and board report #60: *"when changing your tempo … with
//! automation it will just completely mess your song up … audio clips they
//! do not change their stretching in real time to reflect the tempo"*.
//!
//! The song: sixteen bars at 120, notes on every beat, and a click track —
//! a recording with a click on every beat at 120 — dropped three times, once
//! in each stretch mode. Then the tempo moves, by the box and by a tempo
//! lane, and every click of every take is rendered and found on the beat it
//! was on, at the new tempo; and every note starts on its beat. A take at
//! its own speed (Off, what a drop is) follows too: it is at its own speed
//! *at the tempo it came in at*, and a song slowed down slows it with the
//! song, its pitch kept.

mod common;

use std::path::{Path, PathBuf};

use fontelle_types::{ClipStretch, PPQN, Tick};
use fontelle_ui::canvas::{ArrangeEdit, RollEdit};
use fontelle_ui::document::{
    ClipKind, DocumentHost, ExportOptions, ExportRange, ExportTail, StudioHost,
};

const SR: u32 = 48_000;
/// Where the takes are dropped: bar 3.
const TAKE_AT: Tick = 8 * PPQN;
/// Sixteen beats of clicks at 120: eight seconds.
const BEATS: i64 = 16;
/// How far a click may land from its beat. The grains of a stretched take
/// are 22 ms apart; a click smeared by one is still well inside a 64th note.
const TOLERANCE_MS: f64 = 12.0;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fontelle-tempo-follow-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A 16-bit mono WAV with a 5 ms, 2 kHz click on every beat at 120.
fn write_click_track(path: &Path) {
    let frames = (SR as i64 * BEATS / 2) as usize;
    let mut samples = vec![0.0f32; frames];
    for beat in 0..BEATS {
        let at = (beat * SR as i64 / 2) as usize;
        for i in 0..(SR as usize / 200) {
            let t = i as f32 / SR as f32;
            samples[at + i] = (t * 2_000.0 * std::f32::consts::TAU).sin() * 0.8;
        }
    }
    std::fs::write(path, fontelle_assets::fixtures::build_wav(SR, 1, &samples)).unwrap();
}

fn note(start: Tick) -> fontelle_model::Note {
    fontelle_model::Note {
        start,
        length: PPQN / 8,
        key: 72,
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
    }
}

struct Song {
    session: fontelle_app::Session,
    dir: PathBuf,
    /// The three takes, Off, Stretch and Resample, and the row each is on.
    takes: Vec<(ClipStretch, fontelle_types::ClipId, usize)>,
}

/// Sixteen bars at 120, notes on every beat of the takes' bars, and the
/// click track dropped three times at bar 3, one row each, one take in each
/// stretch mode.
fn a_song(name: &str) -> Song {
    let dir = scratch(name);
    let bundle = dir.join("Song.fontelle");
    let project = common::a_clip_project(16);
    fontelle_app::save_project(&project, &bundle).unwrap();
    let mut session = common::a_session_in(project, Some(bundle));
    for beat in 0..BEATS {
        session.edit(RollEdit::Add {
            note: note(TAKE_AT + beat * PPQN),
        });
    }
    session.end_gesture();

    let wav = dir.join("clicks.wav");
    write_click_track(&wav);
    let at = session.sample_of_song_tick(TAKE_AT);
    let mut takes = Vec::new();
    for mode in [
        ClipStretch::Off,
        ClipStretch::Stretch,
        ClipStretch::Resample,
    ] {
        let row = session.lanes().len();
        session
            .drop_file_on(&wav, at, Some(row))
            .expect("the take drops");
        let clip = session
            .clips()
            .into_iter()
            .filter(|c| c.kind == ClipKind::Audio)
            .find(|c| !takes.iter().any(|(_, id, _)| *id == c.id))
            .expect("the new take");
        assert_eq!(clip.start, TAKE_AT, "dropped on bar 3");
        if mode != ClipStretch::Off {
            let mut data = session.audio_clip(clip.id).unwrap();
            data.stretch = mode;
            session.set_audio_clip(clip.id, data);
            session.end_gesture();
        }
        takes.push((mode, clip.id, clip.lane));
    }
    Song {
        session,
        dir,
        takes,
    }
}

impl Song {
    /// Where beat `beat` of the takes is, in samples, on the song as it now
    /// plays — the box and any tempo lane.
    fn beat(&self, beat: i64) -> i64 {
        self.session.sample_of_song_tick(TAKE_AT + beat * PPQN)
    }

    /// The whole song rendered with only row `lane` sounding, as mono.
    fn render_alone(&mut self, lane: usize) -> Vec<f32> {
        self.session.toggle_lane_solo(lane);
        let said = fontelle_app::Session::export_wav_with(
            &mut self.session,
            ExportOptions {
                range: ExportRange::WholeSong,
                tail: ExportTail::Cut,
            },
        )
        .expect("exports");
        self.session.toggle_lane_solo(lane);
        let path = said
            .strip_prefix("exported ")
            .map(|rest| rest.split(" \u{2014} ").next().unwrap_or(rest).trim())
            .expect("the status line names the file")
            .to_string();
        let left = left_channel(Path::new(&path));
        std::fs::remove_file(&path).ok();
        left
    }

    /// Every click of every take, rendered, is on its beat: none missing,
    /// none extra, none more than [`TOLERANCE_MS`] off. And every note
    /// starts on its beat.
    fn assert_on_the_beat(&mut self, what: &str) {
        let beats: Vec<i64> = (0..BEATS).map(|b| self.beat(b)).collect();
        for (mode, _, lane) in self.takes.clone() {
            let audio = self.render_alone(lane);
            let clicks = onsets(&audio);
            assert_eq!(
                clicks.len(),
                beats.len(),
                "{what}: the {mode:?} take has {} clicks, not {}: {clicks:?} against {beats:?}",
                clicks.len(),
                beats.len()
            );
            for (i, (click, beat)) in clicks.iter().zip(&beats).enumerate() {
                let off_ms = (*click - *beat) as f64 * 1000.0 / f64::from(SR);
                assert!(
                    off_ms.abs() <= TOLERANCE_MS,
                    "{what}: the {mode:?} take's click {i} is {off_ms:.1} ms off its beat \
                     ({click} against {beat})"
                );
            }
        }
        // The notes: each one's start, compiled, is its beat.
        let timeline = fontelle_sequencer::compile(
            self.session.project(),
            &fontelle_app::channel_nodes(self.session.project()),
            &std::collections::HashMap::new(),
        );
        let mut starts: Vec<i64> = timeline
            .events
            .iter()
            .filter(|e| matches!(e.payload, fontelle_types::EventPayload::NoteOn { .. }))
            .map(|e| e.sample)
            .collect();
        starts.sort();
        starts.dedup();
        assert_eq!(starts, beats, "{what}: the notes are on their beats");
    }
}

impl Drop for Song {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// The left channel of a 16-bit stereo WAV, -1..1.
fn left_channel(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).expect("the render is there");
    let at = bytes
        .windows(4)
        .position(|w| w == b"data")
        .expect("a data chunk")
        + 8;
    bytes[at..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|f| f32::from(i16::from_le_bytes([f[0], f[1]])) / 32_768.0)
        .collect()
}

/// Where each click begins: the first sample over a threshold after at
/// least 100 ms under it.
fn onsets(audio: &[f32]) -> Vec<i64> {
    let threshold = 0.1;
    let quiet = SR as usize / 10;
    let mut out = Vec::new();
    let mut under = quiet;
    for (i, s) in audio.iter().enumerate() {
        if s.abs() > threshold {
            if under >= quiet {
                out.push(i as i64);
            }
            under = 0;
        } else {
            under += 1;
        }
    }
    out
}

#[test]
fn at_the_tempo_it_was_made_at_everything_is_on_the_beat() {
    // The baseline: if this fails, the rig is wrong, not the follow.
    let mut song = a_song("steady");
    song.assert_on_the_beat("at 120");
}

#[test]
fn slowing_the_song_down_in_the_box_keeps_every_take_and_note_on_the_beat() {
    let mut song = a_song("slower");
    song.session.set_tempo(90.0);
    song.session.end_gesture();
    song.assert_on_the_beat("at 90");
}

#[test]
fn speeding_the_song_up_in_the_box_keeps_every_take_and_note_on_the_beat() {
    let mut song = a_song("faster");
    song.session.set_tempo(150.0);
    song.session.end_gesture();
    song.assert_on_the_beat("at 150");
}

/// The tempo moving under the takes as they play — a lane slowing the song
/// across them — is followed beat by beat, not averaged over the take.
#[test]
fn a_tempo_lane_slowing_the_song_under_the_takes_keeps_them_on_the_beat() {
    let mut song = a_song("lane");
    let tempo = fontelle_types::ParamTarget::Tempo.address();
    song.session.create_automation(&tempo, "Tempo", 0);
    let lane = song
        .session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Automation)
        .expect("the tempo lane");
    // Its last point down: a steady slowing across the song.
    song.session.arrange(ArrangeEdit::MovePoints {
        clip: lane.id,
        ids: vec![lane.curve[lane.curve.len() - 1].id],
        tick_delta: 0,
        value_delta: -0.15,
    });
    song.session.end_gesture();
    let flat = fontelle_model::TempoMap::new(120.0, f64::from(SR));
    assert!(
        (song.beat(BEATS - 1) - flat.tick_to_sample(TAKE_AT + (BEATS - 1) * PPQN)).abs()
            > SR as i64 / 4,
        "the lane moved the last beat by less than a quarter second: not testing"
    );
    song.assert_on_the_beat("under a slowing lane");
}

/// A take at its own speed that is slowed with the song keeps its pitch:
/// it is time that moves, not the recording's key.
#[test]
fn a_take_at_its_own_speed_slowed_with_the_song_keeps_its_pitch() {
    let mut song = a_song("pitch");
    song.session.set_tempo(90.0);
    song.session.end_gesture();
    let (_, _, lane) = song.takes[0];
    let audio = song.render_alone(lane);
    let first = onsets(&audio)[0] as usize;
    let click = &audio[first..first + SR as usize / 200];
    let at = |hz: f32| {
        let (mut re, mut im) = (0.0f32, 0.0f32);
        for (i, s) in click.iter().enumerate() {
            let p = i as f32 * hz * std::f32::consts::TAU / SR as f32;
            re += s * p.cos();
            im += s * p.sin();
        }
        re.hypot(im)
    };
    assert!(
        at(2_000.0) > at(1_500.0) * 2.0,
        "the click is still 2 kHz, not the 1.5 kHz a slowed tape would give: {} against {}",
        at(2_000.0),
        at(1_500.0)
    );
}

/// What the arrangement draws agrees with what plays: the take's waveform
/// still ends where its block does after the song is slowed.
#[test]
fn the_takes_drawn_length_still_fills_its_block_after_the_tempo_changes() {
    let mut song = a_song("drawn");
    let (_, off, _) = song.takes[0];
    let before = song
        .session
        .clips()
        .into_iter()
        .find(|c| c.id == off)
        .unwrap();
    song.session.set_tempo(90.0);
    song.session.end_gesture();
    let after = song
        .session
        .clips()
        .into_iter()
        .find(|c| c.id == off)
        .unwrap();
    assert_eq!(after.length, before.length, "the block keeps its bars");
    assert_eq!(
        after.audio.natural_length, after.length,
        "the file is drawn ending where the block does"
    );
    let data = song.session.audio_clip(off).unwrap();
    assert_eq!(
        data.source_end, data.file_frames,
        "the whole take is still in it — nothing trimmed away by the slower tempo"
    );
}

// ------------------------------------------------------------ looped takes ---
//
// Ty, 2026-12-04: *"make the fix that would make looped clips be able to
// cleanly also be able to adapt to tempo changes on the fly mid clip for
// example if there's a tempo automation, looped clips should handle that
// fine how the user would expect it to."* A loop's pass is a length in
// **beats** — one bar — not in seconds: under a lane that slows the song,
// every pass is a little longer than the one before, and pass five still
// starts on its bar.

/// The same song, but each take is one bar of the click track (four clicks)
/// looped out to four bars — sixteen clicks again, one on every beat.
fn a_looping_song(name: &str) -> Song {
    let mut song = a_song(name);
    let bar = 4 * PPQN;
    for (mode, id, _) in song.takes.clone() {
        // Shaped as Off, where a resize trims rather than stretches; the
        // mode goes back on once the loop is drawn.
        let mut data = song.session.audio_clip(id).unwrap();
        data.stretch = ClipStretch::Off;
        song.session.set_audio_clip(id, data);
        let length = song.session.project().clips[id].length;
        song.session.arrange(ArrangeEdit::Resize {
            ids: vec![id],
            tick_delta: bar - length,
        });
        song.session.arrange(ArrangeEdit::SetLoop {
            ids: vec![id],
            loop_length: Some(bar),
        });
        song.session.arrange(ArrangeEdit::Resize {
            ids: vec![id],
            tick_delta: bar * 3,
        });
        let mut data = song.session.audio_clip(id).unwrap();
        data.stretch = mode;
        song.session.set_audio_clip(id, data);
        song.session.end_gesture();
        let clip = &song.session.project().clips[id];
        assert_eq!(
            (clip.length, clip.loop_length),
            (4 * bar, Some(bar)),
            "{mode:?}: one bar looped to four"
        );
    }
    song
}

/// A lane slowing the song steadily from the first bar to the last.
fn slow_with_a_lane(song: &mut Song) {
    let tempo = fontelle_types::ParamTarget::Tempo.address();
    song.session.create_automation(&tempo, "Tempo", 0);
    let lane = song
        .session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Automation)
        .expect("the tempo lane");
    song.session.arrange(ArrangeEdit::MovePoints {
        clip: lane.id,
        ids: vec![lane.curve[lane.curve.len() - 1].id],
        tick_delta: 0,
        value_delta: -0.15,
    });
    song.session.end_gesture();
}

#[test]
fn looped_takes_are_on_the_beat_at_the_tempo_they_were_made_at() {
    let mut song = a_looping_song("loop-steady");
    song.assert_on_the_beat("looped, at 120");
}

#[test]
fn looped_takes_follow_the_box_tempo() {
    let mut song = a_looping_song("loop-slower");
    song.session.set_tempo(90.0);
    song.session.end_gesture();
    song.assert_on_the_beat("looped, at 90");
}

/// The case the constant-rate loop got wrong: the tempo moving *inside* the
/// loop, pass by pass.
#[test]
fn looped_takes_follow_a_tempo_lane_pass_by_pass() {
    let mut song = a_looping_song("loop-lane");
    slow_with_a_lane(&mut song);
    song.assert_on_the_beat("looped, under a slowing lane");
}

/// A cut through a looped take part-way into a pass — the right half starts
/// mid-cycle — still keeps every click on its beat under the lane.
#[test]
fn a_cut_looped_take_follows_a_tempo_lane() {
    let mut song = a_looping_song("loop-cut");
    let at = TAKE_AT + 4 * PPQN + PPQN * 3 / 2;
    let cuts = song.takes.iter().map(|(_, id, _)| (*id, at)).collect();
    song.session.arrange(ArrangeEdit::Split { cuts });
    song.session.end_gesture();
    slow_with_a_lane(&mut song);
    song.assert_on_the_beat("a cut loop, under a slowing lane");
}

// ------------------------------------------------------------ ignore tempo ---
//
// The one take that does **not** follow: a one-shot, a riser, dialogue. Its
// front stays on its bar — it is placed in the song like everything else —
// and from there it plays at its recorded speed and pitch.

#[test]
fn a_take_set_to_ignore_tempo_plays_at_its_recorded_speed_from_its_bar() {
    let mut song = a_song("ignore");
    let (_, id, lane) = song.takes[0];
    let mut data = song.session.audio_clip(id).unwrap();
    data.stretch = ClipStretch::IgnoreTempo;
    song.session.set_audio_clip(id, data);
    song.session.end_gesture();
    song.session.set_tempo(90.0);
    song.session.end_gesture();
    let clicks = onsets(&song.render_alone(lane));
    let half_second = i64::from(SR) / 2;
    let tolerance = i64::from(SR) / 1000;
    let on_beat = (TOLERANCE_MS * f64::from(SR) / 1000.0) as i64;
    assert!(
        (clicks[0] - song.beat(0)).abs() <= on_beat,
        "it starts on its bar: {} against {}",
        clicks[0],
        song.beat(0)
    );
    assert!(clicks.len() >= 8, "{clicks:?}");
    for (i, click) in clicks.iter().enumerate() {
        let expected = clicks[0] + i as i64 * half_second;
        assert!(
            (click - expected).abs() <= tolerance,
            "click {i} is at {click}, not {expected}: half a second apart, as recorded"
        );
    }
}
