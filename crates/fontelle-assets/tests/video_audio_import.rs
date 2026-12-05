//! The sound out of a video, or out of an `.m4a` (board report #53, Ty,
//! 2026-12-03: *"ability to drag mp4 mov m4a etc. files into fontelle and
//! them be loaded and converted into the project as an audio clip."*).
//!
//! An `.mp4`, a `.mov` and an `.m4a` are one container (ISO base media);
//! the audio inside is AAC (or ALAC). The video track is passed over.
//!
//! The three files in `data/` are half a second of a 440 Hz sine, made with
//! ffmpeg — a compressed format cannot be written by hand the way a WAV is:
//!
//! ```text
//! ffmpeg -f lavfi -i "sine=frequency=440:duration=0.5:sample_rate=44100" \
//!     -c:a aac -b:a 48k tone.m4a
//! ffmpeg -f lavfi -i "color=c=black:s=16x16:r=2:d=0.5" \
//!     -f lavfi -i "sine=frequency=440:duration=0.5:sample_rate=44100" \
//!     -c:v mpeg4 -c:a aac -b:a 48k -shortest tone-video.mp4   # and .mov
//! ```

use std::path::PathBuf;

use fontelle_assets::import_audio;
use fontelle_types::FolderKind;

fn data(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
        .join(name)
}

/// The share of the signal's energy at `hz`, against its whole energy.
fn tone_at(samples: &[f32], rate: f32, hz: f32) -> f32 {
    let (mut re, mut im) = (0.0f32, 0.0f32);
    for (i, s) in samples.iter().enumerate() {
        let phase = std::f32::consts::TAU * hz * i as f32 / rate;
        re += s * phase.cos();
        im += s * phase.sin();
    }
    let at = (re * re + im * im).sqrt() * 2.0 / samples.len() as f32;
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    at / (rms * std::f32::consts::SQRT_2).max(1e-9)
}

#[test]
fn the_sound_in_an_m4a_an_mp4_and_a_mov_decodes() {
    for name in ["tone.m4a", "tone-video.mp4", "tone-video.mov"] {
        let asset = import_audio(&data(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(asset.sample_rate, 44_100, "{name}");
        let seconds = asset.frames as f32 / asset.sample_rate as f32;
        assert!(
            (0.4..0.7).contains(&seconds),
            "{name}: half a second, read {seconds}"
        );
        let mono: Vec<f32> = asset
            .samples
            .chunks(asset.channels as usize)
            .map(|frame| frame[0])
            .collect();
        let middle = &mono[mono.len() / 4..mono.len() * 3 / 4];
        assert!(
            tone_at(middle, 44_100.0, 440.0) > 0.8,
            "{name}: the sine came through"
        );
    }
}

#[test]
fn the_audio_folder_and_a_drop_take_video_and_m4a_files() {
    for name in [
        "take.mp4",
        "TAKE.MOV",
        "song.m4a",
        "clip.m4v",
        "loop.aiff",
        "loop.aif",
    ] {
        assert!(
            FolderKind::Audio.accepts(std::path::Path::new(name)),
            "{name} is not taken"
        );
    }
}
