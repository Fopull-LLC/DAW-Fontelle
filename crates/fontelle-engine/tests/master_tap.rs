//! What a Master insert's window reads (Ty, 2026-11-12: *"loudness readout
//! on master would be good"*): the node writes its reading to a tap the
//! window holds, with relaxed atomics only (INVARIANT 1), and the tap
//! outlives a graph rebuild because the session keeps it.

use std::sync::Arc;

use fontelle_engine::{AudioNode, EffectNode, MasterTap, PrepareContext};
use fontelle_types::{EffectConfig, MasterConfig};

mod common;
use common::process;

const SR: f32 = 48_000.0;
const BLOCK: usize = 512;

#[test]
fn a_master_insert_writes_its_reading_to_the_tap() {
    let tap = Arc::new(MasterTap::new());
    let fresh = tap.read();
    assert!(
        fresh.short_term_lufs <= -60.0,
        "an unplayed tap reads silence"
    );

    let mut node = EffectNode::new(EffectConfig::Master(MasterConfig::new()))
        .with_master_tap(Arc::clone(&tap));
    node.prepare(&PrepareContext {
        sample_rate: SR,
        max_block_size: BLOCK as u32,
    });
    // Four seconds of a quiet tone: the leveler lifts it, and says so.
    for block in 0..(4 * 48_000 / BLOCK) {
        let mut left: Vec<f32> = (0..BLOCK)
            .map(|i| {
                let n = (block * BLOCK + i) as f32;
                0.03 * (std::f32::consts::TAU * 220.0 * n / SR).sin()
            })
            .collect();
        let mut right = left.clone();
        process(&mut node, &mut [&mut left, &mut right]);
    }
    let reading = tap.read();
    assert!(
        reading.short_term_lufs > -40.0,
        "{}",
        reading.short_term_lufs
    );
    assert!(reading.momentary_lufs > -40.0, "{}", reading.momentary_lufs);
    assert!(reading.level_db > 1.0, "{}", reading.level_db);
    assert!(reading.reduction_db >= 0.0);
    assert!(reading.peak_db > -40.0, "{}", reading.peak_db);
    assert!(reading.correlation > 0.9, "{}", reading.correlation);
    assert!(reading.heard_s > 3.0, "{}", reading.heard_s);
    assert!(!reading.measured, "only heard");
    assert!(tap.read().peak_db < -60.0, "the peak is taken by a read");
}

/// Four seconds of a quiet tone through `node`.
fn play(node: &mut EffectNode, seconds: usize) {
    for block in 0..(seconds * 48_000 / BLOCK) {
        let mut left: Vec<f32> = (0..BLOCK)
            .map(|i| {
                let n = (block * BLOCK + i) as f32;
                0.03 * (std::f32::consts::TAU * 220.0 * n / SR).sin()
            })
            .collect();
        let mut right = left.clone();
        process(node, &mut [&mut left, &mut right]);
    }
}

fn a_master_on(tap: &Arc<MasterTap>) -> EffectNode {
    let mut node =
        EffectNode::new(EffectConfig::Master(MasterConfig::new())).with_master_tap(Arc::clone(tap));
    node.prepare(&PrepareContext {
        sample_rate: SR,
        max_block_size: BLOCK as u32,
    });
    node
}

#[test]
fn the_song_heard_survives_a_rebuild_because_the_tap_holds_it() {
    // Ty, 2026-11-13: the leveler sets one gain for the song. A graph rebuild
    // makes a new node; what the old one heard is the tap's, not the node's.
    let tap = Arc::new(MasterTap::new());
    let mut first = a_master_on(&tap);
    play(&mut first, 6);
    let heard = tap.song().expect("six seconds is enough");
    drop(first);
    let mut second = a_master_on(&tap);
    play(&mut second, 1);
    assert!(
        tap.read().level_db > 1.0,
        "the new node starts at the song's gain"
    );
    let again = tap.song().expect("still known");
    assert!(
        (again.lufs - heard.lufs).abs() < 0.5,
        "{heard:?} / {again:?}"
    );
}

#[test]
fn a_song_held_on_the_tap_sets_the_gain_for_an_exports_second_pass() {
    let tap = Arc::new(MasterTap::new());
    let song = fontelle_types::MasterSong {
        lufs: -30.0,
        loss_db: 0.0,
    };
    tap.hold_song(Some(song));
    let mut node = a_master_on(&tap);
    play(&mut node, 1);
    let reading = tap.read();
    assert!(reading.measured);
    assert!(
        (reading.level_db - 16.0).abs() < 0.5,
        "-14 less -30 is +16, read {}",
        reading.level_db
    );
}

#[test]
fn an_insert_that_is_not_a_master_leaves_the_tap_alone() {
    let tap = Arc::new(MasterTap::new());
    let mut node = EffectNode::new(EffectConfig::Width(fontelle_types::WidthConfig::new()))
        .with_master_tap(Arc::clone(&tap));
    node.prepare(&PrepareContext {
        sample_rate: SR,
        max_block_size: BLOCK as u32,
    });
    let mut left = vec![0.5f32; BLOCK];
    let mut right = left.clone();
    process(&mut node, &mut [&mut left, &mut right]);
    assert!(tap.read().short_term_lufs <= -60.0);
}

#[test]
fn a_tap_measuring_holds_its_node_at_unity() {
    let tap = Arc::new(MasterTap::new());
    tap.set_measuring(true);
    let mut node = a_master_on(&tap);
    play(&mut node, 6);
    assert_eq!(tap.read().level_db, 0.0, "measuring, nothing moves");
    assert!(tap.song().is_some(), "and the song was heard");
    tap.set_measuring(false);
    play(&mut node, 1);
    assert!(tap.read().level_db > 1.0);
}
