//! The SoundFont suite's host half (board report #64,
//! `docs/soundfont-suite.md` §6): a soundfont channel's patch read as a
//! stack of layers, and the edits that change the stack.
//!
//! A layer is a [`LayerGroup`] and the zones that name it. A patch with no
//! groups is the instrument as it always was; the first edit that needs a
//! layer gives it one — [`ensure_groups`] — holding every zone and the
//! patch's own amp envelope, so it sounds the same until somebody moves a
//! knob. Everything here edits the patch the project keeps: nothing is
//! ever written to a `.sf2` (W's spec: *"Edits are stored as per-instrument
//! overrides in the project, never written to the source .sf2"*).

use std::collections::HashMap;
use std::path::Path;

use fontelle_core::{LayerGroup, MAX_LAYER_GROUPS, Patch, SampleStore, Source};
use fontelle_types::AssetId;
use fontelle_ui::canvas::{InstrumentParam, ParamKind};
use fontelle_ui::document::{
    SUITE_OVERVIEW_POINTS, SUITE_ZONE_POINTS, SoundfontSuiteView, SuiteLayerView, SuiteZoneView,
};

use crate::instrument::{pan_display, param, seconds, value};

/// The longest stretch a layer's picture covers. A drum is over long before
/// this; a sustained pad's first four seconds say what it is.
const OVERVIEW_MAX_MS: f32 = 4_000.0;
const OVERVIEW_MIN_MS: f32 = 50.0;

/// A recording's two pictures, worked out once per sample and kept: the
/// view is rebuilt every frame and a piano is eighty recordings.
#[derive(Debug, Clone)]
pub(crate) struct SamplePicture {
    /// The whole recording, [`SUITE_ZONE_POINTS`] buckets, 0..=1.
    peaks: Vec<f32>,
    /// Its loudest point in every millisecond, against its loudest point
    /// overall — what the layer's averaged picture is made of.
    per_ms: Vec<f32>,
    rate: u32,
    frames: usize,
}

pub(crate) type Pictures = HashMap<AssetId, SamplePicture>;

fn picture(store: &SampleStore, id: AssetId) -> Option<SamplePicture> {
    let buffer = store.get(id)?;
    let data: &[f32] = &buffer.data;
    let rate = buffer.sample_rate.max(1);
    let loudest = data.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-9);
    let bucket = |from: usize, to: usize| {
        data[from.min(data.len())..to.min(data.len())]
            .iter()
            .fold(0.0f32, |m, v| m.max(v.abs()))
            / loudest
    };
    let peaks = (0..SUITE_ZONE_POINTS)
        .map(|i| {
            bucket(
                i * data.len() / SUITE_ZONE_POINTS,
                ((i + 1) * data.len() / SUITE_ZONE_POINTS)
                    .max(i * data.len() / SUITE_ZONE_POINTS + 1),
            )
        })
        .collect();
    let per = (rate as usize / 1000).max(1);
    let per_ms = (0..data.len().div_ceil(per))
        .map(|i| bucket(i * per, (i + 1) * per))
        .collect();
    Some(SamplePicture {
        peaks,
        per_ms,
        rate,
        frames: data.len(),
    })
}

/// Whether the patch is made of recordings the suite can show.
pub(crate) fn has_zones(patch: &Patch) -> bool {
    patch
        .layers
        .iter()
        .any(|layer| matches!(layer.source, Source::Sample { .. }))
}

/// Gives a patch with no layers its one: every zone, the patch's own amp
/// envelope, and `name` over it.
pub(crate) fn ensure_groups(patch: &mut Patch, name: &str) {
    if !patch.groups.is_empty() {
        return;
    }
    patch.groups.push(LayerGroup {
        id: 0,
        name: name.to_string(),
        envelope: patch.envelopes.first().cloned().unwrap_or_default(),
        ..LayerGroup::default()
    });
    for layer in &mut patch.layers {
        layer.group = 0;
    }
}

/// "Font — Preset", for a header.
pub(crate) fn layer_name(file: &Path, preset: &str) -> String {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match (stem.is_empty(), preset.is_empty()) {
        (false, false) => format!("{stem} — {preset}"),
        (false, true) => stem,
        _ => preset.to_string(),
    }
}

/// The zones of `imported`, as a layer of their own under the others.
///
/// Its id is past every layer's and every id in `named` — the ids a lane
/// still names. A layer that went and was replaced by a new one must not
/// hand it its id, or the lane drawn for the one that went would drive the
/// one that came.
pub(crate) fn add_layer(
    patch: &mut Patch,
    imported: Patch,
    name: String,
    named: &[u32],
) -> Result<u32, String> {
    if patch.groups.len() >= MAX_LAYER_GROUPS {
        return Err(format!(
            "An instrument holds {MAX_LAYER_GROUPS} layers at most"
        ));
    }
    let id = patch
        .groups
        .iter()
        .map(|g| g.id)
        .chain(named.iter().copied())
        .max()
        .map_or(0, |most| most + 1);
    let envelope = imported.envelopes.first().cloned().unwrap_or_default();
    take_zones(patch, imported, id)?;
    patch.groups.push(LayerGroup {
        id,
        name,
        envelope,
        ..LayerGroup::default()
    });
    Ok(id)
}

/// Layer `id`'s zones swapped for `imported`'s. Its level, place, tune and
/// start stay — they are how it sits in the mix, which is not the sound's —
/// and its envelope becomes the new sound's own.
pub(crate) fn replace_layer(
    patch: &mut Patch,
    id: u32,
    imported: Patch,
    name: String,
) -> Result<(), String> {
    let at = place(patch, id)?;
    let envelope = imported.envelopes.first().cloned().unwrap_or_default();
    patch.layers.retain(|layer| layer.group != id);
    take_zones(patch, imported, id)?;
    let group = &mut patch.groups[at];
    group.name = name;
    group.envelope = envelope;
    Ok(())
}

pub(crate) fn remove_layer(patch: &mut Patch, id: u32) -> Result<(), String> {
    let at = place(patch, id)?;
    if patch.groups.len() == 1 {
        return Err("An instrument keeps one layer at least".to_string());
    }
    patch.groups.remove(at);
    patch.layers.retain(|layer| layer.group != id);
    Ok(())
}

pub(crate) fn move_layer(patch: &mut Patch, id: u32, to: usize) -> Result<(), String> {
    let at = place(patch, id)?;
    let group = patch.groups.remove(at);
    let to = to.min(patch.groups.len());
    patch.groups.insert(to, group);
    Ok(())
}

fn place(patch: &Patch, id: u32) -> Result<usize, String> {
    patch
        .groups
        .iter()
        .position(|g| g.id == id)
        .ok_or_else(|| "that layer is not on this instrument".to_string())
}

fn take_zones(patch: &mut Patch, imported: Patch, id: u32) -> Result<(), String> {
    let zones: Vec<_> = imported
        .layers
        .into_iter()
        .filter(|layer| matches!(layer.source, Source::Sample { .. }))
        .collect();
    if zones.is_empty() {
        return Err("that preset has no recordings in it".to_string());
    }
    for mut zone in zones {
        zone.group = id;
        patch.layers.push(zone);
    }
    Ok(())
}

/// The suite as the window draws it. `patch` has its groups already
/// ([`ensure_groups`]); `name` is what a sample is called in its font.
pub(crate) fn view(
    patch: &Patch,
    store: &SampleStore,
    name: impl Fn(AssetId) -> Option<String>,
    pictures: &mut Pictures,
) -> SoundfontSuiteView {
    let layers = patch
        .groups
        .iter()
        .take(MAX_LAYER_GROUPS)
        .map(|group| {
            let zones: Vec<(usize, AssetId)> = patch
                .layers
                .iter()
                .enumerate()
                .filter(|(_, layer)| layer.group == group.id)
                .filter_map(|(index, layer)| match layer.source {
                    Source::Sample { file } => Some((index, file)),
                    _ => None,
                })
                .collect();
            for (_, file) in &zones {
                if !pictures.contains_key(file)
                    && let Some(p) = picture(store, *file)
                {
                    pictures.insert(*file, p);
                }
            }
            let (overview, span_ms) = overview(patch, &zones, pictures);
            SuiteLayerView {
                id: group.id,
                name: group.name.clone(),
                muted: group.muted,
                soloed: group.soloed,
                knobs: group_knobs(patch, group),
                overview,
                span_ms,
                start: value(patch, &format!("patch/group[{}]/start", group.id)).unwrap_or(0.0),
                start_ms: group.start_ms,
                start_max_ms: fontelle_core::patch_params::GROUP_START_MAX_MS,
                zones: zones
                    .iter()
                    .map(|(index, file)| zone_view(patch, *index, *file, &name, pictures))
                    .collect(),
            }
        })
        .collect();
    SoundfontSuiteView {
        layers,
        can_add: patch.groups.len() < MAX_LAYER_GROUPS,
    }
}

/// Every zone's loudness from its own start, averaged — the layer's one
/// picture, which is what moving the layer's start is judged against.
fn overview(patch: &Patch, zones: &[(usize, AssetId)], pictures: &Pictures) -> (Vec<f32>, f32) {
    let starts: Vec<(f32, &SamplePicture)> = zones
        .iter()
        .filter_map(|(index, file)| {
            let p = pictures.get(file)?;
            let frames = patch.layers[*index].playback.start_offset as f32;
            Some((frames * 1000.0 / p.rate as f32, p))
        })
        .collect();
    let longest = starts
        .iter()
        .map(|(start, p)| p.per_ms.len() as f32 - start)
        .fold(0.0f32, f32::max)
        .clamp(OVERVIEW_MIN_MS, OVERVIEW_MAX_MS);
    let average = |span: f32| -> Vec<f32> {
        let mut sum = vec![0.0f32; SUITE_OVERVIEW_POINTS];
        for (start, p) in &starts {
            for (i, slot) in sum.iter_mut().enumerate() {
                let ms = (start + i as f32 * span / SUITE_OVERVIEW_POINTS as f32) as usize;
                *slot += p.per_ms.get(ms).copied().unwrap_or(0.0);
            }
        }
        let n = starts.len().max(1) as f32;
        sum.into_iter().map(|v| v / n).collect()
    };
    // Ended where the average has died away, not where the longest sample
    // does: one cymbal's tail drew a kit's every hit into the first third
    // of its picture (seen on `:99`).
    let first = average(longest);
    let loudest = first.iter().copied().fold(0.0f32, f32::max);
    let last = first
        .iter()
        .rposition(|v| *v >= loudest * OVERVIEW_TAIL)
        .map_or(SUITE_OVERVIEW_POINTS, |i| i + 1);
    let span = (longest * last as f32 / SUITE_OVERVIEW_POINTS as f32 * 1.15)
        .clamp(OVERVIEW_MIN_MS, longest);
    (average(span), span)
}

/// Where a layer's picture stops: the average this far below its peak.
const OVERVIEW_TAIL: f32 = 0.03;

const GROUP_KNOBS: [(&str, &str); 8] = [
    ("gain", "Volume"),
    ("pan", "Pan"),
    ("tune", "Tune"),
    ("start", "Start"),
    ("attack", "Attack"),
    ("decay", "Decay"),
    ("sustain", "Sustain"),
    ("release", "Release"),
];

/// Every address a layer's knobs write, for the automation wiring
/// (`instrument::patch_addresses`). By the layer's id, as every group
/// address is (`patch_params::set_group`).
pub(crate) fn group_addresses(patch: &Patch) -> Vec<String> {
    patch
        .groups
        .iter()
        .take(MAX_LAYER_GROUPS)
        .flat_map(|group| {
            GROUP_KNOBS
                .iter()
                .map(move |(field, _)| format!("patch/group[{}]/{field}", group.id))
        })
        .collect()
}

fn group_knobs(patch: &Patch, group: &LayerGroup) -> Vec<InstrumentParam> {
    GROUP_KNOBS
        .iter()
        .map(|(field, label)| {
            let address = format!("patch/group[{}]/{field}", group.id);
            let display = match *field {
                "gain" => decibels(group.gain_db),
                "pan" => pan_display(group.pan),
                "tune" => cents(group.tune_cents),
                "start" => format!("{:.0} ms", group.start_ms),
                "attack" => seconds(group.envelope.attack_s),
                "decay" => seconds(group.envelope.decay_s),
                "sustain" => format!("{:.0}%", group.envelope.sustain_level * 100.0),
                _ => seconds(group.envelope.release_s),
            };
            let at_value = value(patch, &address).unwrap_or(0.0);
            param(&address, label, at_value, display, ParamKind::Knob)
        })
        .collect()
}

fn zone_view(
    patch: &Patch,
    index: usize,
    file: AssetId,
    name: &impl Fn(AssetId) -> Option<String>,
    pictures: &Pictures,
) -> SuiteZoneView {
    let layer = &patch.layers[index];
    let p = pictures.get(&file);
    let frames = p
        .map_or(layer.playback.end_offset, |p| p.frames as f64)
        .max(1.0);
    let share = |at: f64| (at / frames).clamp(0.0, 1.0) as f32;
    let looped = !matches!(layer.playback.loop_mode, fontelle_core::LoopMode::Off)
        && layer.playback.loop_end > layer.playback.loop_start;
    let rate = p.map_or(44_100, |p| p.rate) as f64;
    let field = |f: &str| format!("patch/layer[{index}]/{f}");
    let knob = |f: &str, label: &str, display: String| {
        let address = field(f);
        let at = value(patch, &address).unwrap_or(0.0);
        param(&address, label, at, display, ParamKind::Knob)
    };
    let ms = |at: f64| format!("{:.0} ms", at * 1000.0 / rate);
    let mut knobs = vec![
        knob("start", "Start", ms(layer.playback.start_offset)),
        knob("zone_tune", "Tune", cents(layer.fine_tune_cents)),
        knob("gain", "Gain", decibels(layer.gain_db)),
    ];
    if looped {
        knobs.push(knob(
            "loop_start",
            "Loop start",
            ms(layer.playback.loop_start),
        ));
        knobs.push(knob("loop_end", "Loop end", ms(layer.playback.loop_end)));
    }
    SuiteZoneView {
        layer: index,
        name: name(file).unwrap_or_else(|| format!("Zone {}", index + 1)),
        keys: layer.key_range,
        vels: layer.vel_range,
        peaks: p.map(|p| p.peaks.clone()).unwrap_or_default(),
        start: share(layer.playback.start_offset),
        looped: looped.then(|| {
            (
                share(layer.playback.loop_start),
                share(layer.playback.loop_end),
            )
        }),
        knobs,
    }
}

fn decibels(db: f32) -> String {
    if db <= crate::instrument::GAIN_MIN_DB + 0.05 {
        "-inf dB".to_string()
    } else {
        format!("{db:+.1} dB")
    }
}

fn cents(c: f32) -> String {
    let c = c.round() as i32;
    if c == 0 {
        "0 ct".to_string()
    } else if c % 100 == 0 {
        format!("{:+} st", c / 100)
    } else {
        format!("{c:+} ct")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_zone() -> Patch {
        Patch {
            layers: vec![fontelle_core::Layer {
                source: Source::Sample {
                    file: AssetId::default(),
                },
                key_range: (0, 127),
                vel_range: (0, 127),
                root_key: 60,
                fine_tune_cents: 0.0,
                playback: fontelle_core::PlaybackConfig::default(),
                gain_db: 0.0,
                pan: 0.0,
                group: 0,
            }],
            ..Patch::default()
        }
    }

    /// A layer taken away and another added: the new one is not handed the
    /// old one's id while a lane still names it, or the lane drawn for the
    /// layer that went would start driving the one that came.
    #[test]
    fn a_new_layer_never_takes_an_id_a_lane_still_names() {
        let mut patch = one_zone();
        ensure_groups(&mut patch, "kit");
        let first = add_layer(&mut patch, one_zone(), "a".into(), &[]).unwrap();
        remove_layer(&mut patch, first).unwrap();
        let second = add_layer(&mut patch, one_zone(), "b".into(), &[first]).unwrap();
        assert_ne!(second, first);
        assert_ne!(second, 0, "nor the kit's");
    }
}
