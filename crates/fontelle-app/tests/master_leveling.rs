//! The Master's leveler, from the session: one gain for the whole song (Ty,
//! 2026-11-13: *"the master shouldnt be raising quiet intros and stuff it
//! needs to work how people would expect and want it to like raise the
//! average of the song until the average loudness is right"*).
//!
//! An export measures the song first and renders it at the one gain that
//! puts its average on the target; measuring on its own saves that measure
//! in every Master so playing starts at the right gain.

mod common;

use std::path::{Path, PathBuf};

use fontelle_app::Session;
use fontelle_types::{EffectConfig, EffectKind, InstrumentKind, PPQN};
use fontelle_ui::canvas::RollEdit;
use fontelle_ui::document::{DocumentHost, StudioHost};

const SR: f32 = 48_000.0;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "fontelle-leveling-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&path).ok();
    std::fs::create_dir_all(&path).expect("the scratch folder must be creatable");
    path
}

/// Eight bars at 120: four of one soft note a bar, four of loud chords a
/// beat — a quiet intro and a loud body — through a Master on strip 0.
fn a_song_with_a_quiet_intro(bundle: Option<&Path>) -> Session {
    let project = common::a_project_with_a_clip(8, 120.0, SR as u32);
    if let Some(bundle) = bundle {
        fontelle_app::save_project(&project, bundle).expect("the project must save");
    }
    let mut session = common::a_session_in(project, bundle.map(Path::to_path_buf));
    session.set_channel_kind(0, InstrumentKind::Flopsynth);
    let mut note = |start: i64, length: i64, key: u8, velocity: u8| {
        session.edit(RollEdit::Add {
            note: fontelle_model::Note {
                start,
                length,
                key,
                velocity,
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
    };
    for bar in 0..4 {
        note(bar * 4 * PPQN, 4 * PPQN, 60, 18);
    }
    for beat in 16..32 {
        for key in [48, 55, 60, 64, 67] {
            note(beat * PPQN, PPQN, key, 127);
        }
    }
    session.add_insert(0, EffectKind::Master);
    session
}

/// The same song with no Master on it yet.
fn the_song_bare() -> Session {
    let mut session = a_song_with_a_quiet_intro(None);
    session.remove_insert(0, 0);
    session
}

fn master(session: &Session) -> fontelle_types::MasterConfig {
    match session.insert_config(0, 0) {
        Some(EffectConfig::Master(config)) => config,
        other => panic!("strip 0's first insert is not a Master: {other:?}"),
    }
}

/// A 16-bit stereo WAV's samples, as the export writes them.
fn read_wav(path: &Path) -> (Vec<f32>, Vec<f32>) {
    let bytes = std::fs::read(path).expect("the export is there");
    let data = &bytes[44..];
    let (mut l, mut r) = (Vec::new(), Vec::new());
    for frame in data.as_chunks::<4>().0 {
        l.push(f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32_767.0);
        r.push(f32::from(i16::from_le_bytes([frame[2], frame[3]])) / 32_767.0);
    }
    (l, r)
}

/// BS.1770's K-weighting at 48 kHz, written out here — a meter cannot vouch
/// for itself.
fn k_weighted(x: &[f32]) -> Vec<f64> {
    let biquad = |x: &[f64], b: [f64; 3], a: [f64; 3]| {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        x.iter()
            .map(|&x0| {
                let y0 = b[0] * x0 + b[1] * x1 + b[2] * x2 - a[1] * y1 - a[2] * y2;
                x2 = x1;
                x1 = x0;
                y2 = y1;
                y1 = y0;
                y0
            })
            .collect::<Vec<f64>>()
    };
    let x: Vec<f64> = x.iter().map(|&v| f64::from(v)).collect();
    let shelf = biquad(
        &x,
        [1.53512485958697, -2.69169618940638, 1.19839281085285],
        [1.0, -1.69065929318241, 0.73248077421585],
    );
    biquad(
        &shelf,
        [1.0, -2.0, 1.0],
        [1.0, -1.99004745483398, 0.99007225036621],
    )
}

fn loud(power: f64) -> f32 {
    (-0.691 + 10.0 * power.max(1e-20).log10()) as f32
}

/// Ungated loudness of a stretch.
fn lufs(l: &[f32], r: &[f32]) -> f32 {
    let p = |x: &[f32]| {
        let k = k_weighted(x);
        k.iter().map(|v| v * v).sum::<f64>() / k.len().max(1) as f64
    };
    loud(p(l) + p(r))
}

/// BS.1770-4 integrated loudness, gated.
fn integrated(l: &[f32], r: &[f32]) -> f32 {
    let (kl, kr) = (k_weighted(l), k_weighted(r));
    let hop = (0.1 * SR) as usize;
    let mut powers = Vec::new();
    let mut start = 0;
    while start + 4 * hop <= kl.len() {
        let p = |k: &[f64]| k[start..start + 4 * hop].iter().map(|v| v * v).sum::<f64>();
        powers.push((p(&kl) + p(&kr)) / (4 * hop) as f64);
        start += hop;
    }
    let mean = |ps: &[f64]| ps.iter().sum::<f64>() / ps.len().max(1) as f64;
    let above: Vec<f64> = powers
        .iter()
        .copied()
        .filter(|p| loud(*p) > -70.0)
        .collect();
    let gate = loud(mean(&above)) - 10.0;
    let kept: Vec<f64> = above.iter().copied().filter(|p| loud(*p) > gate).collect();
    loud(mean(&kept))
}

/// The intro's loudness less the body's, from inside each (a second in
/// from either edge).
fn gap(l: &[f32], r: &[f32]) -> f32 {
    let second = SR as usize;
    let split = 8 * second; // four bars at 120
    let body_end = (16 * second).min(l.len());
    lufs(&l[second..split - second], &r[second..split - second])
        - lufs(
            &l[split + second..body_end - second],
            &r[split + second..body_end - second],
        )
}

fn exported(session: &mut Session, bundle: &Path, name: &str) -> (Vec<f32>, Vec<f32>) {
    session.export_wav().expect("a saved project must export");
    read_wav(&bundle.join("renders").join(name))
}

#[test]
fn an_export_lands_the_songs_average_on_target_and_leaves_the_intro_quiet() {
    let dir = scratch("export");
    let bundle = dir.join("Song.fontelle");
    let mut session = a_song_with_a_quiet_intro(Some(&bundle));

    // As mixed: the Master with its leveler off.
    session.set_insert_param(0, 0, "auto_level", 0.0);
    let (l, r) = exported(&mut session, &bundle, "Song.wav");
    let mixed_gap = gap(&l, &r);
    assert!(
        mixed_gap < -10.0,
        "the intro is quiet as written: {mixed_gap}"
    );

    session.set_insert_param(0, 0, "auto_level", 1.0);
    let (l, r) = exported(&mut session, &bundle, "Song 2.wav");
    let average = integrated(&l, &r);
    assert!(
        (average - -14.0).abs() < 1.0,
        "the song's average came out at {average:.1} LUFS, aimed at -14"
    );
    let levelled_gap = gap(&l, &r);
    assert!(
        (levelled_gap - mixed_gap).abs() < 1.5,
        "the intro sat {mixed_gap:.1} dB under the body and now sits {levelled_gap:.1}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_export_saves_its_measure_so_playing_starts_at_the_right_gain() {
    let dir = scratch("saves");
    let bundle = dir.join("Song.fontelle");
    let mut session = a_song_with_a_quiet_intro(Some(&bundle));
    assert_eq!(master(&session).song, None, "nothing measured yet");
    session.export_wav().unwrap();
    let song = master(&session).song.expect("the export measured the song");
    assert!(
        (-40.0..-5.0).contains(&song.lufs),
        "a measure of a real song: {song:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn measuring_the_song_needs_no_saved_project_and_undoes_in_one_step() {
    let mut session = a_song_with_a_quiet_intro(None);
    let said = session.measure_song().expect("a song with sound measures");
    let song = master(&session).song.expect("measured");
    assert!(said.contains("LUFS"), "it says what it measured: {said}");
    assert!((-40.0..-5.0).contains(&song.lufs), "{song:?}");

    session.undo();
    assert_eq!(
        master(&session).song,
        None,
        "one undo takes the measure back"
    );
}

#[test]
fn measuring_a_song_with_no_master_or_no_sound_says_so() {
    let mut session = common::a_session_for(common::a_clip_project(2));
    let said = session.measure_song();
    assert!(said.is_err(), "nothing to measure for: {said:?}");

    session.add_insert(0, EffectKind::Master);
    let said = session.measure_song();
    assert!(
        said.is_err(),
        "a silent song has no loudness to measure: {said:?}"
    );
    assert_eq!(master(&session).song, None);
}

#[test]
fn adding_a_master_from_the_window_measures_the_song_by_itself() {
    // So the first play is at the gain the whole song wants, not one that
    // climbs through the intro.
    let mut w = fontelle_ui::Windowless::new(
        Box::new(the_song_bare()),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_effect_menu(0);
    w.type_into_prompt("master");
    w.type_into_prompt("\n");
    let measured = |w: &fontelle_ui::Windowless| {
        w.document()
            .master_insert_meter(0, 0)
            .and_then(|meter| meter.song_lufs)
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while measured(&w).is_none() && std::time::Instant::now() < until {
        w.idle(std::time::Duration::from_millis(20));
    }
    assert!(measured(&w).is_some(), "the song was measured for it");
}
