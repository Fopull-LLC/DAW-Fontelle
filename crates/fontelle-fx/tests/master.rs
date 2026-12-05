//! Master, the mastering chain in one insert (Ty, 2026-11-12: *"songs made
//! in fontelle feel quieter on average. make sure theres a plugin
//! specifically for mastering that goes through different tools you might
//! want when you master including things like leveling out audio cutting
//! things that are inaudible to people, optimizing for multiple speaker
//! types, etc."*). One test per claim, each measured.

mod common;

use common::*;
use fontelle_fx::Master;
use fontelle_types::{MasterCheck, MasterConfig, MasterPreset};

/// Runs `config` over a stereo pair in blocks of 256, as the engine does.
fn through(config: &MasterConfig, left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let mut master = Master::new();
    master.prepare(SR, config);
    let (mut l, mut r) = (left.to_vec(), right.to_vec());
    for start in (0..l.len()).step_by(256) {
        let end = (start + 256).min(l.len());
        let (a, b) = (&mut l[start..end], &mut r[start..end]);
        let mut channels: Vec<&mut [f32]> = vec![a, b];
        master.process(&mut channels, config);
    }
    (l, r)
}

/// ITU-R BS.1770's K-weighting at 48 kHz, written out here rather than
/// borrowed from the effect — a meter cannot vouch for itself.
fn k_weighted(x: &[f32]) -> Vec<f32> {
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
    .into_iter()
    .map(|v| v as f32)
    .collect()
}

/// The loudness of a stereo stretch, in LUFS (ungated — the test signals
/// have no silence in them).
fn lufs(l: &[f32], r: &[f32]) -> f32 {
    let power = |x: &[f32]| {
        let k = k_weighted(x);
        k.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>() / k.len() as f64
    };
    (-0.691 + 10.0 * (power(l) + power(r)).log10()) as f32
}

/// A small mix: a bass, a mid and a top, as a song is.
fn a_mix(seconds: f32, level: f32) -> Vec<f32> {
    let n = (seconds * SR) as usize;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR;
            level
                * (0.6 * (std::f32::consts::TAU * 82.0 * t).sin()
                    + 0.3 * (std::f32::consts::TAU * 440.0 * t).sin()
                    + 0.15 * (std::f32::consts::TAU * 3_100.0 * t).sin())
        })
        .collect()
}

fn db(v: f32) -> f32 {
    20.0 * v.max(1e-9).log10()
}

#[test]
fn a_quiet_mix_comes_out_at_the_target_loudness() {
    let mix = a_mix(14.0, 0.05);
    let before = lufs(&mix[..48_000], &mix[..48_000]);
    assert!(before < -24.0, "the input is quiet: {before}");
    for target in [-14.0, -9.0] {
        let config = MasterConfig {
            target_lufs: target,
            ..MasterConfig::new()
        };
        let (l, r) = through(&config, &mix, &mix);
        let tail = l.len() - (4.0 * SR) as usize;
        let after = lufs(&l[tail..], &r[tail..]);
        assert!(
            (after - target).abs() < 1.5,
            "aimed at {target}, came out at {after}"
        );
    }
}

#[test]
fn a_loud_mix_is_brought_down_to_the_target_too() {
    let mix = a_mix(14.0, 0.7);
    let (l, r) = through(&MasterConfig::new(), &mix, &mix);
    let tail = l.len() - (4.0 * SR) as usize;
    let after = lufs(&l[tail..], &r[tail..]);
    assert!(
        (after - MasterConfig::new().target_lufs).abs() < 1.5,
        "{after}"
    );
}

#[test]
fn nothing_gets_past_the_ceiling() {
    let mix = a_mix(6.0, 0.9);
    for ceiling in [-1.0, -0.3, -3.0] {
        let config = MasterConfig {
            ceiling_db: ceiling,
            target_lufs: -6.0,
            ..MasterConfig::new()
        };
        let (l, r) = through(&config, &mix, &mix);
        let worst = db(peak(&l).max(peak(&r)));
        assert!(
            worst <= ceiling + 0.1,
            "ceiling {ceiling}, peaked at {worst}"
        );
    }
}

#[test]
fn leveling_off_leaves_the_loudness_alone() {
    let mix = a_mix(6.0, 0.1);
    let config = MasterConfig {
        auto_level: false,
        ..MasterConfig::new()
    };
    let (l, r) = through(&config, &mix, &mix);
    let tail = l.len() - (2.0 * SR) as usize;
    let moved = lufs(&l[tail..], &r[tail..]) - lufs(&mix[tail..], &mix[tail..]);
    assert!(moved.abs() < 1.0, "{moved}");
}

#[test]
fn what_nobody_can_hear_is_cut() {
    // The clean-up alone: no glue, no leveling.
    let clean = MasterConfig {
        auto_level: false,
        glue: 0.0,
        ..MasterConfig::new()
    };
    // 12 Hz rumble: under the low cut, gone.
    let rumble = sine(12.0, 96_000);
    let (l, _) = through(&clean, &rumble, &rumble);
    let cut = db(rms(&l[48_000..])) - db(rms(&rumble[48_000..]));
    assert!(cut < -12.0, "12 Hz only {cut} dB down");
    // A 100 Hz bass is left where it was.
    let bass = sine(100.0, 96_000);
    let (l, _) = through(&clean, &bass, &bass);
    let kept = db(rms(&l[48_000..])) - db(rms(&bass[48_000..]));
    assert!(kept.abs() < 1.0, "100 Hz moved {kept} dB");
}

#[test]
fn the_bass_is_kept_in_the_middle_for_every_speaker() {
    // A 60 Hz bass in one side only: with the bass kept mono it lands in
    // both sides alike, so a club's mono sub and a phone both get it.
    let bass = sine(60.0, 96_000);
    let silent = vec![0.0; 96_000];
    let config = MasterConfig {
        auto_level: false,
        mono_below_hz: 150.0,
        ..MasterConfig::new()
    };
    let (l, r) = through(&config, &bass, &silent);
    let side: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a - b) * 0.5).collect();
    let mid: Vec<f32> = l.iter().zip(&r).map(|(a, b)| (a + b) * 0.5).collect();
    assert!(
        db(rms(&side[48_000..])) < db(rms(&mid[48_000..])) - 15.0,
        "the bass is still in one side"
    );
}

#[test]
fn small_speakers_hear_the_bass_as_its_harmonics() {
    // A 50 Hz sine: a phone cannot play it. "Small speakers" adds its
    // harmonics, where a phone can.
    let bass = sine(50.0, 96_000);
    // The harmonics a phone can play, measured where they are: 150 to
    // 400 Hz, each by a single-bin DFT over the settled second.
    let band = |x: &[f32]| {
        let tail = &x[48_000..];
        let power: f32 = [150.0f32, 200.0, 250.0, 300.0, 350.0, 400.0]
            .iter()
            .map(|hz| {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (n, v) in tail.iter().enumerate() {
                    let w = std::f64::consts::TAU * f64::from(*hz) * n as f64 / f64::from(SR);
                    re += f64::from(*v) * w.cos();
                    im += f64::from(*v) * w.sin();
                }
                ((re * re + im * im) / (tail.len() as f64).powi(2)) as f32
            })
            .sum();
        power.sqrt()
    };
    let plain = MasterConfig {
        auto_level: false,
        glue: 0.0,
        small_speakers: 0.0,
        ..MasterConfig::new()
    };
    let helped = MasterConfig {
        small_speakers: 80.0,
        ..plain
    };
    let (l0, _) = through(&plain, &bass, &bass);
    let (l1, _) = through(&helped, &bass, &bass);
    assert!(
        db(band(&l1)) > db(band(&l0)) + 20.0,
        "{} vs {}",
        db(band(&l1)),
        db(band(&l0))
    );
}

#[test]
fn checking_on_a_phone_is_mono_and_has_no_bass() {
    let bass = sine(60.0, 96_000);
    let top = sine(1_500.0, 96_000);
    let silent = vec![0.0; 96_000];
    let config = MasterConfig {
        auto_level: false,
        check: MasterCheck::Phone,
        ..MasterConfig::new()
    };
    let (l, r) = through(&config, &top, &silent);
    let apart = l
        .iter()
        .zip(&r)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(apart < 1e-4, "a phone is one speaker");
    let (lb, _) = through(&config, &bass, &bass);
    assert!(db(rms(&lb[48_000..])) < db(rms(&bass[48_000..])) - 18.0);
    // And Off is not a check at all.
    assert_eq!(MasterConfig::new().check, MasterCheck::Off);
}

#[test]
fn every_preset_lands_inside_its_ceiling_and_near_its_target() {
    let mix = a_mix(12.0, 0.08);
    for preset in MasterPreset::ALL {
        let config = MasterConfig::from_preset(preset);
        assert_eq!(config.check, MasterCheck::Off, "{preset:?} ships checking");
        let (l, r) = through(&config, &mix, &mix);
        let worst = db(peak(&l).max(peak(&r)));
        assert!(
            worst <= config.ceiling_db + 0.1,
            "{preset:?} peaked at {worst}"
        );
        if config.auto_level {
            let tail = l.len() - (4.0 * SR) as usize;
            let after = lufs(&l[tail..], &r[tail..]);
            assert!(
                (after - config.target_lufs).abs() < 2.0,
                "{preset:?}: aimed at {}, came out at {after}",
                config.target_lufs
            );
        }
    }
}

#[test]
fn its_latency_is_the_limiters_look_ahead() {
    let mut master = Master::new();
    master.prepare(SR, &MasterConfig::new());
    let mut limiter = fontelle_fx::Limiter::new();
    limiter.prepare(
        SR,
        &fontelle_fx::LimiterConfig {
            ceiling: 1.0,
            lookahead_ms: fontelle_types::LIMITER_LOOKAHEAD_MS,
            release_ms: 80.0,
        },
    );
    assert!(master.latency_samples() > 0);
    assert_eq!(master.latency_samples(), limiter.latency_samples());
}

/// What the window shows (Ty, 2026-11-12: *"loudness readout on master would
/// be good"*): how loud the master comes out, how far the leveler is riding
/// it, and how hard the ceiling is holding it.
#[test]
fn the_reading_says_how_loud_it_comes_out_and_what_the_leveler_did() {
    let mix = a_mix(14.0, 0.05);
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    let (mut l, mut r) = (mix.clone(), mix.clone());
    for start in (0..l.len()).step_by(256) {
        let end = (start + 256).min(l.len());
        let mut channels: Vec<&mut [f32]> = vec![&mut l[start..end], &mut r[start..end]];
        master.process(&mut channels, &config);
    }
    let reading = master.reading();
    // The meter agrees with an independent one over the last seconds.
    let tail = l.len() - (3.0 * SR) as usize;
    let measured = lufs(&l[tail..], &r[tail..]);
    assert!(
        (reading.short_term_lufs - measured).abs() < 1.0,
        "reads {} where it measures {measured}",
        reading.short_term_lufs
    );
    // A quiet mix is brought up, and says so.
    assert!(reading.level_db > 6.0, "{}", reading.level_db);
    assert!(reading.reduction_db >= 0.0);
}

#[test]
fn a_silent_master_reads_as_silence_and_the_ceiling_reading_is_taken() {
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    let mut l = vec![0.0f32; 256];
    let mut r = vec![0.0f32; 256];
    for _ in 0..200 {
        let mut channels: Vec<&mut [f32]> = vec![&mut l, &mut r];
        master.process(&mut channels, &config);
    }
    let reading = master.reading();
    assert!(
        reading.short_term_lufs <= -60.0,
        "{}",
        reading.short_term_lufs
    );
    assert!(
        reading.momentary_lufs <= -60.0,
        "{}",
        reading.momentary_lufs
    );
    assert_eq!(reading.level_db, 0.0, "nothing to level");
    assert_eq!(reading.reduction_db, 0.0);

    // Driven into the ceiling, it holds — and reading takes the most it held.
    let config = MasterConfig {
        auto_level: false,
        ..MasterConfig::new()
    };
    let loud = a_mix(1.0, 3.0);
    let (mut l, mut r) = (loud.clone(), loud);
    for start in (0..l.len()).step_by(256) {
        let end = (start + 256).min(l.len());
        let mut channels: Vec<&mut [f32]> = vec![&mut l[start..end], &mut r[start..end]];
        master.process(&mut channels, &config);
    }
    assert!(master.reading().reduction_db > 3.0);
    assert_eq!(master.reading().reduction_db, 0.0, "read once, then reset");
}

// ---- The leveler as a mastering engineer would set it (Ty, 2026-11-13:
// *"the master shouldnt be raising quiet intros and stuff it needs to work
// how people would expect and want it to like raise the average of the song
// until the average loudness is right"*).

/// A song with sections: a quiet intro, then the body at full tilt.
fn a_song(intro_s: f32, intro: f32, body_s: f32, body: f32) -> Vec<f32> {
    let mut song = a_mix(intro_s, intro);
    song.extend(a_mix(body_s, body));
    song
}

/// BS.1770-4's integrated loudness, gated, written out here rather than
/// borrowed: 400 ms blocks on a 100 ms hop, the absolute gate at -70 LUFS
/// and the relative one 10 LU under what passes it.
fn integrated(l: &[f32], r: &[f32]) -> f32 {
    let (kl, kr) = (k_weighted(l), k_weighted(r));
    let hop = (0.1 * SR) as usize;
    let block = 4 * hop;
    let mut powers = Vec::new();
    let mut start = 0;
    while start + block <= kl.len() {
        let p = |k: &[f32]| {
            k[start..start + block]
                .iter()
                .map(|v| f64::from(*v) * f64::from(*v))
                .sum::<f64>()
                / block as f64
        };
        powers.push(p(&kl) + p(&kr));
        start += hop;
    }
    let loud = |p: f64| -0.691 + 10.0 * p.max(1e-20).log10();
    let mean = |ps: &[f64]| ps.iter().sum::<f64>() / ps.len().max(1) as f64;
    let absolute: Vec<f64> = powers
        .iter()
        .copied()
        .filter(|p| loud(*p) > -70.0)
        .collect();
    let gate = loud(mean(&absolute)) - 10.0;
    let relative: Vec<f64> = absolute
        .iter()
        .copied()
        .filter(|p| loud(*p) > gate)
        .collect();
    loud(mean(&relative)) as f32
}

/// Runs a master over a stereo pair in blocks of 256, keeping it, so a test
/// can ask it what it heard.
fn run(master: &mut Master, config: &MasterConfig, l: &mut [f32], r: &mut [f32]) {
    for start in (0..l.len()).step_by(256) {
        let end = (start + 256).min(l.len());
        let mut channels: Vec<&mut [f32]> = vec![&mut l[start..end], &mut r[start..end]];
        master.process(&mut channels, config);
    }
}

/// What a master makes of a whole song: played through once to measure.
fn measured(config: &MasterConfig, song: &[f32]) -> fontelle_types::MasterSong {
    let mut master = Master::new();
    master.prepare(SR, config);
    let (mut l, mut r) = (song.to_vec(), song.to_vec());
    run(&mut master, config, &mut l, &mut r);
    master
        .song_measure()
        .expect("a whole song is enough to measure")
}

#[test]
fn the_song_is_measured_the_way_a_streaming_service_measures_it() {
    let song = a_song(10.0, 0.02, 20.0, 0.25);
    let song_lufs = measured(&MasterConfig::new(), &song).lufs;
    // What goes into the leveler: the song after clean-up, tone and glue —
    // close enough to the input here that the input's own measure stands.
    let expected = integrated(&song, &song);
    assert!(
        (song_lufs - expected).abs() < 1.0,
        "measured {song_lufs}, a BS.1770 meter says {expected}"
    );
}

#[test]
fn a_quiet_intro_stays_quiet_and_the_songs_average_lands_on_target() {
    let song = a_song(15.0, 0.02, 25.0, 0.3);
    let split = (15.0 * SR) as usize;
    let input_gap = lufs(
        &song[(SR as usize)..split - SR as usize],
        &song[(SR as usize)..split - SR as usize],
    ) - lufs(&song[split + SR as usize..], &song[split + SR as usize..]);

    let config = MasterConfig {
        song: Some(measured(&MasterConfig::new(), &song)),
        ..MasterConfig::new()
    };
    let (l, r) = through(&config, &song, &song);
    let intro = lufs(
        &l[(SR as usize)..split - SR as usize],
        &r[(SR as usize)..split - SR as usize],
    );
    let body = lufs(&l[split + SR as usize..], &r[split + SR as usize..]);
    assert!(
        ((intro - body) - input_gap).abs() < 1.5,
        "the intro sat {input_gap:.1} dB under the body and now sits {:.1} under it",
        intro - body
    );
    let average = integrated(&l, &r);
    assert!(
        (average - config.target_lufs).abs() < 1.0,
        "the song's average came out at {average}, aimed at {}",
        config.target_lufs
    );
}

#[test]
fn a_measured_song_gets_one_steady_gain_from_its_first_sample() {
    let song = a_song(8.0, 0.02, 12.0, 0.3);
    let measure = measured(&MasterConfig::new(), &song);
    let config = MasterConfig {
        song: Some(measure),
        ..MasterConfig::new()
    };
    let mut master = Master::new();
    master.prepare(SR, &config);
    let (mut l, mut r) = (song.clone(), song.clone());
    let (mut low, mut high) = (f32::MAX, f32::MIN);
    for start in (0..l.len()).step_by(256) {
        let end = (start + 256).min(l.len());
        let mut channels: Vec<&mut [f32]> = vec![&mut l[start..end], &mut r[start..end]];
        master.process(&mut channels, &config);
        let level = master.reading().level_db;
        low = low.min(level);
        high = high.max(level);
    }
    let wanted = config.target_lufs - measure.lufs;
    assert!(
        (low - wanted).abs() < 3.5 && (high - low) < 0.5,
        "a ride from {low:.1} to {high:.1} dB where one gain of about {wanted:.1} was wanted"
    );
}

#[test]
fn live_it_waits_to_have_heard_enough_before_it_moves() {
    let mix = a_mix(2.0, 0.03);
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    let (mut l, mut r) = (mix.clone(), mix);
    run(&mut master, &config, &mut l, &mut r);
    assert_eq!(
        master.reading().level_db,
        0.0,
        "two seconds is a guess about a song, not a measure of it"
    );
    assert!(master.song_measure().is_none());
}

#[test]
fn stopping_does_not_forget_what_it_has_heard() {
    let mix = a_mix(14.0, 0.05);
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    let (mut l, mut r) = (mix.clone(), mix.clone());
    run(&mut master, &config, &mut l, &mut r);
    let before = master.reading().level_db;
    assert!(before > 6.0, "{before}");

    // A transport stop resets every effect; play again from anywhere.
    master.reset();
    let (mut l, mut r) = (mix[..2_560].to_vec(), mix[..2_560].to_vec());
    run(&mut master, &config, &mut l, &mut r);
    let after = master.reading().level_db;
    assert!(
        (after - before).abs() < 1.0,
        "{before:.1} dB before the stop, {after:.1} dB after it"
    );
}

#[test]
fn a_rebuilt_master_sharing_the_meter_remembers_the_song() {
    let meter = std::sync::Arc::new(fontelle_fx::SongMeter::new());
    let mix = a_mix(10.0, 0.05);
    let config = MasterConfig::new();
    let mut first = Master::new();
    first.share_song_meter(std::sync::Arc::clone(&meter));
    first.prepare(SR, &config);
    let (mut l, mut r) = (mix.clone(), mix);
    run(&mut first, &config, &mut l, &mut r);
    let heard = first.song_measure().expect("ten seconds is enough");

    // The graph is rebuilt: a new Master, the same meter.
    let mut second = Master::new();
    second.share_song_meter(meter);
    second.prepare(SR, &config);
    let again = second.song_measure().expect("it remembers");
    assert!(
        (again.lufs - heard.lufs).abs() < 0.01,
        "{heard:?} / {again:?}"
    );
}

#[test]
fn a_held_song_beats_the_config_and_what_it_heard() {
    // Export's second pass: the first pass's measure, held.
    let song = a_song(8.0, 0.02, 12.0, 0.3);
    let measure = measured(&MasterConfig::new(), &song);
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    master.hold_song(Some(measure));
    let (mut l, mut r) = (song[..2_560].to_vec(), song[..2_560].to_vec());
    run(&mut master, &config, &mut l, &mut r);
    let wanted = config.target_lufs - measure.lufs;
    assert!(
        (master.reading().level_db - wanted).abs() < 3.5,
        "{} where {wanted} was wanted",
        master.reading().level_db
    );
}

#[test]
fn the_reading_has_momentary_short_term_integrated_peak_and_correlation() {
    let mix = a_mix(12.0, 0.2);
    let config = MasterConfig {
        auto_level: false,
        ..MasterConfig::new()
    };
    let mut master = Master::new();
    master.prepare(SR, &config);
    let (mut l, mut r) = (mix.clone(), mix.clone());
    run(&mut master, &config, &mut l, &mut r);
    let reading = master.reading();
    let tail = l.len() - (3.0 * SR) as usize;
    let measured = lufs(&l[tail..], &r[tail..]);
    for (name, value) in [
        ("momentary", reading.momentary_lufs),
        ("short-term", reading.short_term_lufs),
        ("integrated", reading.integrated_lufs),
    ] {
        assert!(
            (value - measured).abs() < 1.0,
            "{name} reads {value}, a meter says {measured}"
        );
    }
    let peak_db = db(peak(&l).max(peak(&r)));
    assert!(
        (reading.peak_db - peak_db).abs() < 0.5,
        "peak {} vs {peak_db}",
        reading.peak_db
    );
    assert!(
        reading.correlation > 0.95,
        "the same both sides: {}",
        reading.correlation
    );
    assert!(
        master.reading().peak_db < -60.0,
        "the peak is taken by a read"
    );

    // Out of phase reads as such.
    let flipped: Vec<f32> = mix.iter().map(|v| -v).collect();
    let (mut l, mut r) = (mix, flipped);
    run(&mut master, &config, &mut l, &mut r);
    assert!(master.reading().correlation < -0.9);
}

#[test]
fn a_master_measuring_the_song_holds_its_gain_at_unity() {
    // An export's first pass: what goes in is measured as it is, with no
    // gain moving under the measure.
    let mix = a_mix(10.0, 0.03);
    let config = MasterConfig::new();
    let mut master = Master::new();
    master.prepare(SR, &config);
    master.set_measuring(true);
    let (mut l, mut r) = (mix.clone(), mix.clone());
    run(&mut master, &config, &mut l, &mut r);
    assert_eq!(master.reading().level_db, 0.0);
    assert!(master.song_measure().is_some(), "and it measured");

    master.set_measuring(false);
    let (mut l, mut r) = (mix[..9_600].to_vec(), mix[..9_600].to_vec());
    run(&mut master, &config, &mut l, &mut r);
    assert!(master.reading().level_db > 3.0, "leveling again after");
}
