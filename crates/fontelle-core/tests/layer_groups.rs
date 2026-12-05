//! A soundfont instrument as a stack of layers (board report #64, the
//! SoundFont suite: *"an instrument holds a stack of SoundFont layers. Each
//! layer has its own font/preset, volume, pan, tune, start offset and
//! envelope, plus mute/solo"*).
//!
//! A `LayerGroup` is one such layer: the zones of one font's preset, with
//! its own settings on top of each zone's. These are the voice's half — what
//! a group does to the sound — and the patch file's, which is where the
//! project keeps it (`docs/soundfont-suite.md` §6).

use fontelle_core::{
    Layer, LayerGroup, LoopMode, MAX_LAYER_GROUPS, NoteTrigger, Patch, PlaybackConfig,
    PrepareContext, SampleBuffer, SampleStore, Sampler, Source, patch_params,
};
use fontelle_dsp::{EnvelopeConfig, EnvelopeCurve, Interpolation};

const SR: f32 = 48_000.0;

/// Straight to full, held, and down over `release_s`.
fn flat(release_s: f32) -> EnvelopeConfig {
    EnvelopeConfig {
        sustain_level: 1.0,
        release_s,
        curve: EnvelopeCurve::Linear,
        ..Default::default()
    }
}

/// A looping zone over `data`, on every key, at its own pitch on C4.
fn zone(store: &mut SampleStore, data: Vec<f32>, group: u32) -> Layer {
    let frames = data.len() as f64;
    let file = store.insert(SampleBuffer {
        data: std::sync::Arc::from(data),
        sample_rate: SR as u32,
    });
    Layer {
        source: Source::Sample { file },
        key_range: (0, 127),
        vel_range: (0, 127),
        root_key: 60,
        fine_tune_cents: 0.0,
        playback: PlaybackConfig {
            loop_mode: LoopMode::Forward,
            interpolation: Some(Interpolation::Draft),
            loop_start: 0.0,
            loop_end: frames,
            end_offset: frames,
            ..PlaybackConfig::default()
        },
        gain_db: 0.0,
        pan: 0.0,
        group,
    }
}

fn dc(level: f32) -> Vec<f32> {
    vec![level; 48_000]
}

fn group(id: u32) -> LayerGroup {
    LayerGroup {
        id,
        name: format!("Layer {id}"),
        envelope: flat(0.01),
        ..LayerGroup::default()
    }
}

/// Two groups, A (id 1) a steady 0.25 and B (id 2) a steady 0.5.
fn two(store: &mut SampleStore) -> Patch {
    let mut patch = Patch {
        layers: vec![zone(store, dc(0.25), 1), zone(store, dc(0.5), 2)],
        envelopes: vec![flat(0.01), flat(0.01)],
        groups: vec![group(1), group(2)],
        ..Default::default()
    };
    for slot in &mut patch.filters {
        slot.enabled = false;
    }
    patch
}

fn ready(patch: Patch) -> Sampler {
    let mut sampler = Sampler::new(patch);
    sampler.prepare(&PrepareContext {
        sample_rate: SR,
        max_block_size: 128,
    });
    sampler
}

fn render(sampler: &mut Sampler, store: &SampleStore, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut block = [0.0f32; 128];
    let mut left = frames;
    while left > 0 {
        let n = left.min(128);
        block[..n].fill(0.0);
        sampler.render(store, &mut [&mut block[..n]]);
        out.extend_from_slice(&block[..n]);
        left -= n;
    }
    out
}

/// The steady level of a held C4 at full velocity, mono.
fn held(patch: Patch, store: &SampleStore) -> f32 {
    let mut sampler = ready(patch);
    sampler.trigger(NoteTrigger::new(60, 127));
    let out = render(&mut sampler, store, 4_800);
    out[2_400..].iter().sum::<f32>() / 2_400.0
}

#[test]
fn a_patch_with_groups_plays_every_groups_zones_together() {
    let mut store = SampleStore::new();
    let both = held(two(&mut store), &store);
    // The two summed: the zones of every layer sound on the one note.
    let mut only_a = two(&mut store);
    only_a.layers.truncate(1);
    let a = held(only_a, &store);
    assert!(a > 0.01, "A alone sounds: {a}");
    assert!(
        (both / a - 3.0).abs() < 0.05,
        "A and B (0.25 + 0.5) are three times A: {both} against {a}"
    );
}

#[test]
fn a_groups_volume_moves_its_zones_and_no_others() {
    let mut store = SampleStore::new();
    let plain = held(two(&mut store), &store);
    let mut quieter = two(&mut store);
    // B down to nothing: what is left is A, a third of the whole.
    quieter.groups[1].gain_db = -120.0;
    let level = held(quieter, &store);
    assert!(
        (level / plain - 1.0 / 3.0).abs() < 0.02,
        "B silenced leaves A's third: {level} of {plain}"
    );
}

#[test]
fn a_muted_group_is_not_heard_and_a_solo_is_heard_alone() {
    let mut store = SampleStore::new();
    let plain = held(two(&mut store), &store);

    let mut muted = two(&mut store);
    muted.groups[0].muted = true;
    let level = held(muted, &store);
    assert!(
        (level / plain - 2.0 / 3.0).abs() < 0.02,
        "A muted leaves B: {level} of {plain}"
    );

    let mut solo = two(&mut store);
    solo.groups[0].soloed = true;
    let level = held(solo, &store);
    assert!(
        (level / plain - 1.0 / 3.0).abs() < 0.02,
        "A soloed is A alone: {level} of {plain}"
    );
}

#[test]
fn each_group_rings_out_on_its_own_envelope() {
    let mut store = SampleStore::new();
    let mut patch = two(&mut store);
    patch.groups[0].envelope = flat(0.005);
    patch.groups[1].envelope = flat(2.0);
    let mut sampler = ready(patch);
    sampler.trigger(NoteTrigger::new(60, 127));
    render(&mut sampler, &store, 2_400);
    sampler.note_off(60, 0);
    // A short release on A, a long one on B: a tenth of a second after the
    // note-off, A has gone and B is most of the way up still.
    let out = render(&mut sampler, &store, 4_800);
    let late = out[4_700..].iter().sum::<f32>() / 100.0;
    let full_b = 0.5 * velocity_gain_at_127();
    assert!(
        late > full_b * 0.8 && late < full_b * 1.0,
        "B still ringing alone: {late} against B's {full_b}"
    );
    assert!(
        sampler.active_voices() > 0,
        "the voice lives on B's envelope"
    );
}

/// The gain velocity 127 plays at: one, on every curve.
fn velocity_gain_at_127() -> f32 {
    1.0
}

#[test]
fn a_groups_tune_moves_the_pitch_of_its_zones() {
    let mut store = SampleStore::new();
    // A ramp of 100-sample cycles: its period is its pitch.
    let ramp: Vec<f32> = (0..48_000).map(|i| (i % 100) as f32 / 100.0).collect();
    let mut patch = Patch {
        layers: vec![zone(&mut store, ramp, 1)],
        envelopes: vec![flat(0.01)],
        groups: vec![group(1)],
        ..Default::default()
    };
    for slot in &mut patch.filters {
        slot.enabled = false;
    }
    patch.groups[0].tune_cents = 1200.0;
    let mut sampler = ready(patch);
    sampler.trigger(NoteTrigger::new(60, 127));
    let out = render(&mut sampler, &store, 4_800);
    let crossings: Vec<usize> = out
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0.5 && w[1] >= 0.5)
        .map(|(i, _)| i)
        .collect();
    let period =
        (crossings[crossings.len() - 1] - crossings[0]) as f32 / (crossings.len() - 1) as f32;
    assert!(
        (period - 50.0).abs() < 1.0,
        "an octave up halves the period: {period}"
    );
}

#[test]
fn a_groups_start_skips_into_every_zone_by_the_same_time() {
    let mut store = SampleStore::new();
    // A ramp from 0 to 1 over the second, not looping: where the first
    // sample lands says where the read began.
    let ramp: Vec<f32> = (0..48_000).map(|i| i as f32 / 48_000.0).collect();
    let mut layer = zone(&mut store, ramp, 1);
    layer.playback.loop_mode = LoopMode::Off;
    let mut patch = Patch {
        layers: vec![layer],
        envelopes: vec![flat(0.01)],
        groups: vec![group(1)],
        ..Default::default()
    };
    for slot in &mut patch.filters {
        slot.enabled = false;
    }
    patch.groups[0].start_ms = 250.0;
    let mut sampler = ready(patch);
    sampler.trigger(NoteTrigger::new(60, 127));
    let out = render(&mut sampler, &store, 128);
    assert!(
        (out[1] - 0.25).abs() < 0.01,
        "a quarter of a second in: {}",
        out[1]
    );
}

#[test]
fn a_zone_outside_every_group_still_plays_on_the_patchs_envelope() {
    // A patch whose groups do not name a zone — written by hand, or a
    // group removed under it — still plays that zone, as before groups.
    let mut store = SampleStore::new();
    let mut patch = two(&mut store);
    patch.layers[1].group = 99;
    let level = held(patch, &store);
    assert!(level > 0.7, "both still sound: {level}");
}

#[test]
fn groups_and_each_zones_group_survive_a_save() {
    let mut store = SampleStore::new();
    let mut patch = two(&mut store);
    patch.groups[1].gain_db = -3.0;
    patch.groups[1].pan = 0.25;
    patch.groups[1].tune_cents = -50.0;
    patch.groups[1].start_ms = 12.0;
    patch.groups[1].muted = true;
    patch.groups[0].soloed = true;
    patch.groups[0].envelope.release_s = 0.7;
    let data = patch
        .to_data(&std::collections::HashMap::new())
        .expect("a patch writes");
    let back = Patch::from_data(&data, |_| None).expect("and reads").patch;
    assert_eq!(back.groups, patch.groups);
    let groups: Vec<u32> = back.layers.iter().map(|l| l.group).collect();
    assert_eq!(groups, vec![1, 2]);
}

#[test]
fn a_patch_without_groups_writes_none() {
    let patch = Patch::default();
    let data = patch
        .to_data(&std::collections::HashMap::new())
        .expect("a patch writes");
    let text = data.body.to_string();
    assert!(!text.contains("groups"), "{text}");
    assert!(!text.contains("\"group\""), "{text}");
}

#[test]
/// By the layer's id rather than its place: a lane drawn for one layer keeps
/// driving it whatever the stack is reordered to.
fn a_groups_knobs_are_addressed_by_its_id() {
    let mut store = SampleStore::new();
    let mut patch = two(&mut store);
    let id = patch.groups[1].id;
    assert_ne!(id, 1, "an id that is not its place, or this proves nothing");
    for (field, read) in [
        (
            "gain",
            (|g: &LayerGroup| g.gain_db) as fn(&LayerGroup) -> f32,
        ),
        ("pan", |g| g.pan),
        ("tune", |g| g.tune_cents),
        ("start", |g| g.start_ms),
        ("attack", |g| g.envelope.attack_s),
        ("decay", |g| g.envelope.decay_s),
        ("sustain", |g| g.envelope.sustain_level),
        ("release", |g| g.envelope.release_s),
    ] {
        let address = format!("patch/group[{id}]/{field}");
        let before = read(&patch.groups[1]);
        assert!(patch_params::set(&mut patch, &address, 0.8), "{address}");
        assert_ne!(read(&patch.groups[1]), before, "{address} moved nothing");
        let value = patch_params::value(&patch, &address).expect("reads back");
        assert!((value - 0.8).abs() < 1e-3, "{address} reads {value}");
        assert_eq!(patch.groups[0], group(1), "{address} touched the other");
    }
    assert!(!patch_params::set(&mut patch, "patch/group[5]/gain", 0.5));
}

#[test]
fn a_sampled_zones_start_and_loop_are_set_through_its_length() {
    let mut store = SampleStore::new();
    let mut patch = two(&mut store);
    let frames = patch.layers[0].playback.end_offset;
    assert!(patch_params::set(&mut patch, "patch/layer[0]/start", 0.5));
    assert!((patch.layers[0].playback.start_offset - frames * 0.5).abs() < 1.0);
    assert!(patch_params::set(
        &mut patch,
        "patch/layer[0]/loop_start",
        0.25
    ));
    assert!(patch_params::set(
        &mut patch,
        "patch/layer[0]/loop_end",
        0.75
    ));
    assert!((patch.layers[0].playback.loop_start - frames * 0.25).abs() < 1.0);
    assert!((patch.layers[0].playback.loop_end - frames * 0.75).abs() < 1.0);
    // A loop's start never passes its end.
    assert!(patch_params::set(
        &mut patch,
        "patch/layer[0]/loop_start",
        0.9
    ));
    assert!(patch.layers[0].playback.loop_start < patch.layers[0].playback.loop_end);
    // And a zone's own tune, which a sampled zone may now have: its fine
    // tune in cents, two octaves either way, nothing in the middle.
    assert!(patch_params::set(
        &mut patch,
        "patch/layer[1]/zone_tune",
        0.75
    ));
    assert!((patch.layers[1].fine_tune_cents - 1200.0).abs() < 1.0);
    assert_eq!(MAX_LAYER_GROUPS, 8);
}
