//! The left edge does what the right edge does (Ty, 2026-12-04: *"right now
//! you can only drag clips from the right side of them, and you can't from
//! the left. whether you're cutting it shorter, extending it, or stretching
//! it, you can only do it from the right. make it so you can do the same from
//! the left as well"*).
//!
//! A part's front trims in and back out with its notes staying where they
//! are in the song; a stretched take's front stretches it, its end held
//! still and its whole take kept.

mod common;

use fontelle_model::ClipSource;
use fontelle_types::{ClipStretch, PPQN, Tick};
use fontelle_ui::canvas::{ArrangeEdit, RollEdit};
use fontelle_ui::document::{DocumentHost, StudioHost};

fn note(start: Tick, key: u8) -> fontelle_model::Note {
    fontelle_model::Note {
        start,
        length: PPQN / 2,
        key,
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

/// Where each of the clip's notes is **in the song**, sorted.
fn song_ticks(session: &fontelle_app::Session, clip: fontelle_types::ClipId) -> Vec<Tick> {
    let clip = &session.project().clips[clip];
    let ClipSource::Notes(data) = &clip.source else {
        panic!("a part");
    };
    let mut ticks: Vec<Tick> = data.notes.values().map(|n| clip.start + n.start).collect();
    ticks.sort_unstable();
    ticks
}

#[test]
fn a_parts_front_trims_in_and_back_out_with_its_notes_kept_where_they_are() {
    let mut session = common::a_session_for(common::a_clip_project(4));
    let clip = session.clips()[0].id;
    for (start, key) in [(0, 60), (PPQN, 62), (PPQN * 2, 64), (PPQN * 3, 65)] {
        session.edit(RollEdit::Add {
            note: note(start, key),
        });
    }
    let start = session.project().clips[clip].start;
    let end = start + session.project().clips[clip].length;
    let before = song_ticks(&session, clip);

    session.arrange(ArrangeEdit::TrimStart {
        ids: vec![clip],
        tick_delta: PPQN * 2,
    });
    let c = &session.project().clips[clip];
    assert_eq!(c.start, start + PPQN * 2, "the front moved");
    assert_eq!(c.start + c.length, end, "the end stayed put");
    assert_eq!(
        song_ticks(&session, clip),
        before,
        "every note is where it was in the song, the hidden ones kept"
    );

    session.arrange(ArrangeEdit::TrimStart {
        ids: vec![clip],
        tick_delta: -PPQN * 2,
    });
    assert_eq!(session.project().clips[clip].start, start);
    assert_eq!(song_ticks(&session, clip), before);
}

#[test]
fn a_parts_front_trim_undoes_in_one_step() {
    let mut session = common::a_session_for(common::a_clip_project(4));
    let clip = session.clips()[0].id;
    session.edit(RollEdit::Add {
        note: note(PPQN * 3, 60),
    });
    let start = session.project().clips[clip].start;
    session.arrange(ArrangeEdit::TrimStart {
        ids: vec![clip],
        tick_delta: PPQN,
    });
    session.arrange(ArrangeEdit::TrimStart {
        ids: vec![clip],
        tick_delta: PPQN,
    });
    session.undo();
    assert_eq!(session.project().clips[clip].start, start);
}

#[test]
fn a_stretched_takes_front_stretches_it_and_keeps_the_whole_take() {
    let mut session = common::a_session_for(common::a_clip_project(8));
    let dir = std::env::temp_dir().join(format!(
        "fontelle-left-edges-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let take = dir.join("Take.wav");
    common::write_tone_wav(&take, 48_000, 2.0);
    session.drop_file(&take).expect("imports");
    let clip = session
        .clips()
        .into_iter()
        .find(|c| c.kind == fontelle_ui::document::ClipKind::Audio)
        .unwrap()
        .id;
    session.arrange(ArrangeEdit::Move {
        ids: vec![clip],
        tick_delta: PPQN * 8,
        lane_delta: 0,
    });
    for mode in [ClipStretch::Stretch, ClipStretch::Resample] {
        session.arrange(ArrangeEdit::SetStretch {
            ids: vec![clip],
            stretch: mode,
        });
        let c = session.project().clips[clip].clone();
        let take_before = match &c.source {
            ClipSource::Audio(d) => (d.source_start, d.source_end),
            _ => unreachable!(),
        };
        // In, then out past where the take began: a stretch has no "start of
        // the take" to stop at — the take is the whole block, wherever the
        // block begins.
        for delta in [PPQN, -PPQN * 3] {
            session.arrange(ArrangeEdit::TrimStart {
                ids: vec![clip],
                tick_delta: delta,
            });
        }
        let after = &session.project().clips[clip];
        assert_eq!(after.start, c.start - PPQN * 2, "{mode:?}");
        assert_eq!(after.start + after.length, c.start + c.length, "{mode:?}");
        let take_after = match &after.source {
            ClipSource::Audio(d) => (d.source_start, d.source_end),
            _ => unreachable!(),
        };
        assert_eq!(take_after, take_before, "{mode:?}: the whole take, still");
        session.undo();
        session.undo();
    }
    std::fs::remove_dir_all(&dir).ok();
}
