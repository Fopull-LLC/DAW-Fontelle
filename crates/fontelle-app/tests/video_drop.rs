//! A video dropped on the studio lands as its sound (board report #53, Ty,
//! 2026-12-03: *"ability to drag mp4 mov m4a etc. files into fontelle and
//! them be loaded and converted into the project as an audio clip."*).

mod common;

use fontelle_ui::document::{ClipKind, StudioHost};

#[test]
fn a_dropped_mp4_becomes_an_audio_clip() {
    let video = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fontelle-assets/tests/data/tone-video.mp4");
    let mut session = common::a_session_for(common::a_clip_project(4));
    session
        .drop_file(&video)
        .expect("the video's sound imports");
    let clip = session
        .clips()
        .into_iter()
        .find(|c| c.kind == ClipKind::Audio)
        .expect("an audio clip on the arrangement");
    assert!(clip.length > 0);
}
