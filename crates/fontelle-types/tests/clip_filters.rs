//! An audio clip's filters are a stack (board report #63, Ty, 2026-12-05:
//! *"instead of having a filter section there by default with knobs and
//! stuff, we should restructure is so it shows the filter section empty at
//! the start, with a + new filter button … you could click that to add
//! another filter after that one. you should be able to reorder the filters
//! too"*).
//!
//! The stack's own rules, before any window or player: empty to start, each
//! block named by an id that survives a reorder, a ceiling on how many, and
//! a bypassed block doing nothing.

use fontelle_types::{
    AssetId, AssetKind, AssetRef, AudioClipData, ClipFilterParam, FilterShape, MAX_CLIP_FILTERS,
};

fn a_clip() -> AudioClipData {
    AudioClipData::whole(
        AssetRef {
            id: AssetId::default(),
            path: "take.wav".into(),
            content_hash: 0,
            size: 0,
            kind: AssetKind::Sample,
        },
        48_000,
        48_000,
    )
}

#[test]
fn a_clip_starts_with_no_filters_and_writes_none() {
    let clip = a_clip();
    assert!(clip.filters.is_empty());
    assert!(!clip.filter_engaged());
    let written = serde_json::to_string(&clip).unwrap();
    assert!(!written.contains("filters"), "{written}");
    assert!(
        !written.contains("\"filter\""),
        "the single filter is gone: {written}"
    );
}

#[test]
fn filters_are_added_after_the_last_each_with_its_own_id_up_to_a_ceiling() {
    let mut clip = a_clip();
    let mut ids = Vec::new();
    for _ in 0..MAX_CLIP_FILTERS {
        ids.push(clip.add_filter().expect("room for another"));
    }
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "every block its own id: {ids:?}");
    let order: Vec<u32> = clip.filters.iter().map(|b| b.id).collect();
    assert_eq!(order, ids, "each one after the last");
    assert_eq!(clip.add_filter(), None, "no more than {MAX_CLIP_FILTERS}");
}

#[test]
fn a_new_filter_is_a_low_pass_that_starts_doing_something() {
    // An empty-sounding new block would read as broken: it opens as a
    // low-pass part-way down, so the first thing heard is the filter.
    let mut clip = a_clip();
    let id = clip.add_filter().unwrap();
    let block = clip.filter_block(id).unwrap();
    assert_eq!(block.filter.shape, FilterShape::LowPass24);
    assert!(block.filter.cutoff_hz < fontelle_types::MAX_FILTER_HZ);
    assert!(!block.bypass);
    assert!(clip.filter_engaged());
}

#[test]
fn a_filter_moves_by_its_id_and_ids_never_come_back_after_a_removal() {
    let mut clip = a_clip();
    let a = clip.add_filter().unwrap();
    let b = clip.add_filter().unwrap();
    let c = clip.add_filter().unwrap();
    clip.move_filter(c, 0);
    let order: Vec<u32> = clip.filters.iter().map(|f| f.id).collect();
    assert_eq!(order, vec![c, a, b]);
    clip.move_filter(c, 99);
    let order: Vec<u32> = clip.filters.iter().map(|f| f.id).collect();
    assert_eq!(order, vec![a, b, c], "past the end is last");
    assert!(clip.remove_filter(b));
    assert!(!clip.remove_filter(b), "already gone");
    let d = clip.add_filter().unwrap();
    assert!(
        ![a, b, c].contains(&d),
        "a lane aimed at a removed block must not wake up on a new one"
    );
}

#[test]
fn a_bypassed_block_does_nothing() {
    let mut clip = a_clip();
    let id = clip.add_filter().unwrap();
    clip.filter_block_mut(id).unwrap().bypass = true;
    assert!(!clip.filter_engaged());
    assert_eq!(clip.engaged_filters().count(), 0);
}

#[test]
fn a_stack_survives_a_save() {
    let mut clip = a_clip();
    let a = clip.add_filter().unwrap();
    let b = clip.add_filter().unwrap();
    clip.filter_block_mut(b).unwrap().filter.shape = FilterShape::HighPass12;
    clip.filter_block_mut(a).unwrap().bypass = true;
    let back: AudioClipData = serde_json::from_str(&serde_json::to_string(&clip).unwrap()).unwrap();
    assert_eq!(back.filters, clip.filters);
}

/// Each block's knobs travel 0..1 the way a lane writes them, and back.
#[test]
fn each_knob_of_a_block_has_a_travel() {
    let mut clip = a_clip();
    let id = clip.add_filter().unwrap();
    for param in ClipFilterParam::ALL {
        let block = clip.filter_block_mut(id).unwrap();
        param.set(&mut block.filter, 0.25);
        assert!(
            (param.get(&block.filter) - 0.25).abs() < 1e-4,
            "{param:?} came back as {}",
            param.get(&block.filter)
        );
    }
}
