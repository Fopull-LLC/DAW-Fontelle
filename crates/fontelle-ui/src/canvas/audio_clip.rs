//! The audio clip editor (TDD §15.1).
//!
//! Reported from using the window:
//!
//! > *"double clicking on an audio clip should open a menu that lets me make
//! > changes to that audio like basic changes that would be widely general
//! > useful across all audio editing so for example changing the boost or the
//! > cutoff or resonance of the sound or even changing a fade in or fade out or
//! > stuff like that. just need all the features we would expect or need for a
//! > full audio suite."*
//!
//! # The shape, and why it is this one
//!
//! **Rows of a name and a control**, under headings that say what each group is
//! for. Which control a row gets is decided by what the row *is* (see
//! [`AudioControl`]) rather than by what was easiest to draw:
//!
//! - a **slider** for anything continuous — the boost, the pitch, a fade;
//! - a **switch** for anything that is on or off;
//! - a **drop-down** for anything that is one of a list.
//!
//! This is the second shape. The first was a click that stepped every row
//! forward and a Ctrl+click that stepped it back, which is the settings tab's
//! shape and was reported as the wrong one here:
//!
//! > *"right now a lot of options that could be knobs or sliders or dropdowns
//! > for some reason are instead shown as buttons you click to toggle through a
//! > list of options in order iteratively. this is really annoying please
//! > ensure we have cleaner and more polshed ux. for example, this is happening
//! > in the audio clip editing panel right now the pitch changing should be a
//! > knob but instead its a button i click to iteratively go through a list of
//! > pre made values."*
//!
//! Stepping survives as the **arrow keys** — a value is nudged by exactly one
//! of whatever it is measured in, see [`nudge_audio_row`] — not as the wheel.
//! The wheel only ever scrolls now, so looking around a panel never edits a
//! control by accident. What went is stepping being the *only* way in: a pitch
//! you have to click twelve times to move an octave is not a pitch control.
//!
//! A slider rather than a knob because the panel is a **list of rows**: a knob
//! in a 22-pixel row is a smudge with no readable travel, and a horizontal
//! track has the row's whole width to spend on precision. The number stays on
//! the row, over the track, because a control whose value you cannot read is a
//! control you cannot set.
//!
//! Across the top is the clip's **own waveform**, because a fade you cannot see
//! is a fade you are aiming blind, and a list of numbers with nothing to look at
//! is a list of numbers.
//!
//! # What is on it, and what is deliberately not
//!
//! Everything §15.1 names except the two it defers: `time_lock` needs the
//! stretch engine (§3.3, a v2 feature), and the inline three-band EQ is left out
//! because the clip already carries a whole multimode filter with drive — a
//! third tone control on one clip is a panel nobody can read.
//!
//! Everything is pure: the panel is geometry, the properties are
//! [`AudioClipData`], and *"what does a click on this row do"* is a function
//! from one of those to another. So the whole editor is checkable without a
//! window (§2.5 of `docs/first-usable-plan.md`).

use std::borrow::Cow;

use fontelle_types::{
    AudioClipData, ClipFilterParam, ClipLoopMode, ClipStretch, FadeCurve, FilterConfig,
    FilterShape, MAX_CLIP_FILTERS, MAX_CLIP_GAIN_DB, MAX_CLIP_SPEED, MAX_FILTER_HZ,
    MIN_CLIP_GAIN_DB, MIN_CLIP_SPEED, MIN_FILTER_HZ, Sample,
};

use crate::layout::Rect;
use crate::theme::Metrics;

/// One row of the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioField {
    /// A section title. Nothing to set, and a click does nothing — it is what
    /// makes "Cutoff" read as the *filter's* rather than as something the fade
    /// does.
    Heading(&'static str),
    /// Which mixer track the clip plays through — `AudioClipData::mixer_track`.
    ///
    /// *"soundclips dont have options right now for selecting their mixer
    /// track."* The field has always been there; a take is given one so that
    /// recording through a strip means something. What was missing was a row.
    Route,
    /// *"the boost"*, in decibels.
    Gain,
    Pan,
    Normalize,
    /// Whether the clip follows the song's tempo — see
    /// [`fontelle_types::ClipStretch`]. First in the Time group, because it
    /// decides what the two below it are *relative to*.
    Stretch,
    Pitch,
    Speed,
    Reverse,
    Loop,
    FadeIn,
    FadeInCurve,
    FadeOut,
    FadeOutCurve,
    /// One filter block's header (board report #63): its name, the grip it
    /// is reordered by, its bypass and its remove — see
    /// [`filter_block_parts`]. Every block row carries the block's **id**,
    /// not its place, so a row stays aimed at its block through a reorder.
    FilterBlock(u32),
    FilterShape(u32),
    /// *"the cutoff"*.
    Cutoff(u32),
    /// *"or resonance"*.
    Resonance(u32),
    Drive(u32),
    /// The block's output, a cut or a boost.
    FilterGain(u32),
    /// *"+ New filter"*, under the last block.
    AddFilter,
}

/// The rows of a clip with no filters, in the order the editor draws them —
/// [`audio_rows`] for a clip that has some.
///
/// Grouped by what you are doing rather than by what kind of control it is:
/// how loud, how fast, how it starts and ends, and what colour it is.
///
/// The filter section starts **empty**, with its button (board report #63,
/// Ty, 2026-12-05: *"shows the filter section empty at the start, with a +
/// new filter button"*). It had been one filter on every clip, its four rows
/// always there — a section people did not know was a filter until they
/// turned something.
pub const AUDIO_ROWS: [AudioField; 19] = [
    AudioField::Heading("Track"),
    AudioField::Route,
    AudioField::Heading("Level"),
    AudioField::Gain,
    AudioField::Pan,
    AudioField::Normalize,
    AudioField::Heading("Time"),
    AudioField::Stretch,
    AudioField::Pitch,
    AudioField::Speed,
    AudioField::Reverse,
    AudioField::Loop,
    AudioField::Heading("Fades"),
    AudioField::FadeIn,
    AudioField::FadeInCurve,
    AudioField::FadeOut,
    AudioField::FadeOutCurve,
    AudioField::Heading("Filters"),
    AudioField::AddFilter,
];

/// The rows `clip` is drawn with: [`AUDIO_ROWS`], with each of its filter
/// blocks in stack order between the Filters heading and the button — the
/// block's header, its shape, and its four knobs. A full stack has no
/// button.
pub fn audio_rows(clip: &AudioClipData) -> Vec<AudioField> {
    let mut rows: Vec<AudioField> = AUDIO_ROWS[..AUDIO_ROWS.len() - 1].to_vec();
    for block in &clip.filters {
        let id = block.id;
        rows.extend([
            AudioField::FilterBlock(id),
            AudioField::FilterShape(id),
            AudioField::Cutoff(id),
            AudioField::Resonance(id),
            AudioField::Drive(id),
            AudioField::FilterGain(id),
        ]);
    }
    if clip.filters.len() < MAX_CLIP_FILTERS {
        rows.push(AudioField::AddFilter);
    }
    rows
}

/// The block a row belongs to, if it is one of a filter block's.
pub fn audio_row_block(field: AudioField) -> Option<u32> {
    match field {
        AudioField::FilterBlock(id)
        | AudioField::FilterShape(id)
        | AudioField::Cutoff(id)
        | AudioField::Resonance(id)
        | AudioField::Drive(id)
        | AudioField::FilterGain(id) => Some(id),
        _ => None,
    }
}

/// Which of a block's knobs a row is, for its automation lane.
pub fn audio_row_filter_param(field: AudioField) -> Option<(u32, ClipFilterParam)> {
    Some(match field {
        AudioField::Cutoff(id) => (id, ClipFilterParam::Cutoff),
        AudioField::Resonance(id) => (id, ClipFilterParam::Resonance),
        AudioField::Drive(id) => (id, ClipFilterParam::Drive),
        AudioField::FilterGain(id) => (id, ClipFilterParam::Gain),
        _ => return None,
    })
}

/// The filter a row is aimed at, if it is a block's and the block is there.
fn block_of(clip: &AudioClipData, field: AudioField) -> Option<&FilterConfig> {
    clip.filter_block(audio_row_block(field)?)
        .map(|b| &b.filter)
}

fn block_of_mut(clip: &mut AudioClipData, field: AudioField) -> Option<&mut FilterConfig> {
    clip.filter_block_mut(audio_row_block(field)?)
        .map(|b| &mut b.filter)
}

/// What kind of control a row gets, and so what a press on it means.
///
/// Asked of the field rather than listed at each call site, so the hit-test,
/// the drawing and the gesture cannot disagree about what a row is — the way
/// they did when everything was a step and the panel had one gesture for
/// eighteen different kinds of value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioControl {
    /// A heading. Nothing to set.
    None,
    /// A continuous value along a track, set by where you press and dragged
    /// from there — see [`audio_row_fraction`] and [`set_audio_row_fraction`].
    /// Kept for the fades, where long horizontal travel is what a fade wants.
    Slider,
    /// A continuous value as a **rotary knob**, dragged up and down, with its
    /// label under it — the FL-style control for the compact tone and level
    /// params. The value model is a slider's (`audio_row_fraction` /
    /// `set_audio_row_fraction`); only the shape and the drag axis differ.
    Knob,
    /// Off or on, clicked.
    Switch,
    /// One of a list, chosen from a drop-down — see [`audio_row_choices`].
    Choice,
    /// A filter block's header: its parts are pressed, not the row — see
    /// [`filter_block_parts`].
    Block,
    /// Pressed once to do something — *+ New filter*.
    Button,
}

/// Which control `field` gets.
pub fn audio_row_control(field: AudioField) -> AudioControl {
    match field {
        AudioField::Heading(_) => AudioControl::None,
        AudioField::Normalize | AudioField::Reverse => AudioControl::Switch,
        AudioField::Route
        | AudioField::Stretch
        | AudioField::Loop
        | AudioField::FadeInCurve
        | AudioField::FadeOutCurve
        | AudioField::FilterShape(_) => AudioControl::Choice,
        AudioField::FilterBlock(_) => AudioControl::Block,
        AudioField::AddFilter => AudioControl::Button,
        // The fades stay sliders: a fade wants long, readable horizontal travel.
        AudioField::FadeIn | AudioField::FadeOut => AudioControl::Slider,
        // The compact tone and level params are knobs, laid out as a labelled
        // grid under the waveform.
        AudioField::Gain
        | AudioField::Pan
        | AudioField::Pitch
        | AudioField::Speed
        | AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_) => AudioControl::Knob,
    }
}

/// What a [`AudioControl::Choice`] row's drop-down lists, in order.
///
/// Empty for every other row, and empty for [`AudioField::Route`] — the one
/// choice whose entries are not the clip's to know. Which mixer tracks exist
/// is the document's, and this crate may not see one (INVARIANT 2), so the
/// window supplies that list and [`nudge_route`] and
/// [`choose_audio_route`] take it.
pub fn audio_row_choices(field: AudioField) -> Vec<&'static str> {
    match field {
        AudioField::Stretch => ClipStretch::ALL.iter().map(|c| c.label()).collect(),
        AudioField::Loop => ClipLoopMode::ALL.iter().map(|c| c.label()).collect(),
        AudioField::FadeInCurve | AudioField::FadeOutCurve => {
            FadeCurve::ALL.iter().map(|c| c.label()).collect()
        }
        AudioField::FilterShape(_) => FilterShape::ALL.iter().map(|c| c.label()).collect(),
        _ => Vec::new(),
    }
}

/// Which entry of [`audio_row_choices`] the clip is on, for the tick beside
/// the open drop-down's rows.
pub fn audio_row_chosen(clip: &AudioClipData, field: AudioField) -> Option<usize> {
    let at = |all: &[&str], label: &str| all.iter().position(|c| *c == label);
    let choices = audio_row_choices(field);
    match field {
        AudioField::Stretch => at(&choices, clip.stretch.label()),
        AudioField::Loop => at(&choices, clip.loop_mode.label()),
        AudioField::FadeInCurve => at(&choices, clip.fade_in.curve.label()),
        AudioField::FadeOutCurve => at(&choices, clip.fade_out.curve.label()),
        AudioField::FilterShape(_) => at(&choices, block_of(clip, field)?.shape.label()),
        _ => None,
    }
}

/// Picks the `index`th entry of [`audio_row_choices`].
///
/// Out of range does nothing rather than wrapping: a drop-down hands back a
/// row it drew, so an index it did not draw is a bug somewhere else and not a
/// reason to change the clip.
pub fn choose_audio_row(clip: &mut AudioClipData, field: AudioField, index: usize) {
    match field {
        AudioField::Stretch => {
            if let Some(v) = ClipStretch::ALL.get(index) {
                clip.stretch = *v;
            }
        }
        AudioField::Loop => {
            if let Some(v) = ClipLoopMode::ALL.get(index) {
                clip.loop_mode = *v;
            }
        }
        AudioField::FadeInCurve => {
            if let Some(v) = FadeCurve::ALL.get(index) {
                clip.fade_in.curve = *v;
            }
        }
        AudioField::FadeOutCurve => {
            if let Some(v) = FadeCurve::ALL.get(index) {
                clip.fade_out.curve = *v;
            }
        }
        AudioField::FilterShape(_) => {
            if let (Some(v), Some(filter)) =
                (FilterShape::ALL.get(index), block_of_mut(clip, field))
            {
                filter.shape = *v;
            }
        }
        _ => {}
    }
}

/// Points `clip` at the `index`th entry of `tracks` — [`nudge_route`]'s
/// drop-down half. Master is `tracks[0]`, as `None`.
pub fn choose_audio_route(
    clip: &mut AudioClipData,
    index: usize,
    tracks: &[Option<fontelle_types::MixerTrackId>],
) {
    if let Some(track) = tracks.get(index) {
        clip.mixer_track = *track;
    }
}

/// Flips a [`AudioControl::Switch`] row.
pub fn toggle_audio_row(clip: &mut AudioClipData, field: AudioField) {
    match field {
        AudioField::Normalize => clip.normalize = !clip.normalize,
        AudioField::Reverse => clip.reverse = !clip.reverse,
        _ => {}
    }
}

/// Whether a [`AudioControl::Switch`] row is on.
pub fn audio_row_is_on(clip: &AudioClipData, field: AudioField) -> bool {
    match field {
        AudioField::Normalize => clip.normalize,
        AudioField::Reverse => clip.reverse,
        _ => false,
    }
}

/// Where a [`AudioControl::Slider`] row's value sits along its track, 0..=1.
///
/// `None` for every row that is not a slider, which is what makes "is this a
/// slider" one question rather than two lists to keep in step.
///
/// **Not always linear.** A speed and a cutoff are *ratios* — ten per cent of
/// half speed and ten per cent of double speed are the same musical distance
/// and different numbers — so those two run logarithmically, exactly as their
/// stepping already did. A fade runs on a square, because the useful lengths
/// span three orders of magnitude and a linear track would spend nine tenths
/// of itself on lengths nobody asks for.
pub fn audio_row_fraction(clip: &AudioClipData, field: AudioField) -> Option<f32> {
    let linear = |value: f32, min: f32, max: f32| ((value - min) / (max - min)).clamp(0.0, 1.0);
    let log = |value: f64, min: f64, max: f64| {
        ((value.max(f64::MIN_POSITIVE) / min).ln() / (max / min).ln()).clamp(0.0, 1.0) as f32
    };
    Some(match field {
        AudioField::Gain => linear(clip.gain_db, MIN_CLIP_GAIN_DB, MAX_CLIP_GAIN_DB),
        AudioField::Pan => linear(clip.pan, -1.0, 1.0),
        AudioField::Pitch => linear(clip.pitch_semitones, MIN_CLIP_PITCH, MAX_CLIP_PITCH),
        AudioField::Speed => log(clip.speed, MIN_CLIP_SPEED, MAX_CLIP_SPEED),
        AudioField::FadeIn | AudioField::FadeOut => {
            let longest = clip.source_frames();
            if longest <= 0 {
                return Some(0.0);
            }
            let fade = if field == AudioField::FadeIn {
                &clip.fade_in
            } else {
                &clip.fade_out
            };
            (fade.frames as f32 / longest as f32).clamp(0.0, 1.0).sqrt()
        }
        // A block's knobs travel the way a lane on them does — one table,
        // `ClipFilterParam`, for the window, the lane and the player.
        AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_) => {
            let (_, param) = audio_row_filter_param(field)?;
            param.get(block_of(clip, field)?)
        }
        _ => return None,
    })
}

/// The other direction: writes the value `t` along the track stands for.
///
/// **Detented**, which is the difference between a slider you can use and one
/// you can only get near: unity gain, dead centre and normal speed are the
/// values a mix is actually built out of, and a track a few hundred points
/// long cannot land on them by hand. Pitch goes further and quantises to whole
/// semitones — see below.
///
/// Does nothing to a row that is not a slider.
pub fn set_audio_row_fraction(clip: &mut AudioClipData, field: AudioField, t: f32) {
    let t = t.clamp(0.0, 1.0);
    let linear = |min: f32, max: f32| min + t * (max - min);
    let log = |min: f64, max: f64| min * (max / min).powf(f64::from(t));
    match field {
        AudioField::Gain => {
            clip.gain_db = detent(linear(MIN_CLIP_GAIN_DB, MAX_CLIP_GAIN_DB), 0.0, 0.75);
        }
        AudioField::Pan => clip.pan = detent(linear(-1.0, 1.0), 0.0, 0.04),
        // **Whole semitones.** Four octaves each way over a track a couple of
        // hundred points long is about two points a semitone, so the cents
        // between them are not something a hand can aim at — a track that
        // offered them would be a track that could not reliably land on a
        // note. Nothing is lost: stepping never offered cents either.
        AudioField::Pitch => {
            clip.pitch_semitones = linear(MIN_CLIP_PITCH, MAX_CLIP_PITCH).round();
        }
        AudioField::Speed => {
            let wanted = log(MIN_CLIP_SPEED, MAX_CLIP_SPEED);
            clip.speed = f64::from(detent(wanted as f32, 1.0, 0.03));
        }
        AudioField::FadeIn | AudioField::FadeOut => {
            // Squared back out of the square above, and never longer than the
            // clip — a fade over more than it fades is a clip that never
            // reaches full level.
            let longest = clip.source_frames();
            let frames = ((t * t) as f64 * longest as f64).round() as Sample;
            let fade = if field == AudioField::FadeIn {
                &mut clip.fade_in
            } else {
                &mut clip.fade_out
            };
            fade.frames = frames.clamp(0, longest);
        }
        AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_) => {
            let Some((_, param)) = audio_row_filter_param(field) else {
                return;
            };
            // The same detents the old single filter had, and the gain's
            // at nothing done, in the middle.
            let t = match param {
                ClipFilterParam::Cutoff => t,
                ClipFilterParam::Resonance | ClipFilterParam::Drive => detent(t, 0.0, 0.02),
                ClipFilterParam::Gain => detent(t, 0.5, 0.015),
            };
            if let Some(filter) = block_of_mut(clip, field) {
                param.set(filter, t);
            }
        }
        _ => {}
    }
}

/// Where a slider's fill grows **from**: the value that means "nothing done
/// to this clip".
///
/// Unity gain, dead centre, unison, normal speed, a filter wide open. A bar
/// that always grew from the left would say a clip cut two decibels and one
/// boosted twenty look like the same kind of thing done by different amounts,
/// which is the one fact a level control has to get across.
pub fn audio_row_neutral(field: AudioField) -> Option<f32> {
    let clip = identity();
    Some(match field {
        AudioField::Gain | AudioField::Pan | AudioField::Pitch | AudioField::Speed => {
            audio_row_fraction(&clip, field)?
        }
        // Wide open does nothing, and that is the top of the track.
        AudioField::Cutoff(_) => ClipFilterParam::Cutoff.get(&FilterConfig {
            cutoff_hz: MAX_FILTER_HZ,
            ..FilterConfig::default()
        }),
        AudioField::FilterGain(_) => 0.5,
        AudioField::FadeIn
        | AudioField::FadeOut
        | AudioField::Resonance(_)
        | AudioField::Drive(_) => 0.0,
        _ => return None,
    })
}

/// A clip with every knob where it does nothing — `AudioClipData::whole` over
/// a file that is not there, which is all [`audio_row_neutral`] needs.
fn identity() -> AudioClipData {
    AudioClipData::whole(
        fontelle_types::AssetRef {
            id: fontelle_types::AssetId::default(),
            path: std::path::PathBuf::new(),
            content_hash: 0,
            size: 0,
            kind: fontelle_types::AssetKind::Sample,
        },
        0,
        0,
    )
}

/// `value`, snapped to `to` when it is within `window` of it.
fn detent(value: f32, to: f32, window: f32) -> f32 {
    if (value - to).abs() <= window {
        to
    } else {
        value
    }
}

/// The furthest a clip may be repitched, in semitones — the clamp
/// `AudioClipData::rate` already applies, named so the slider and the step
/// share it rather than each writing 48 down.
pub const MIN_CLIP_PITCH: f32 = -48.0;
pub const MAX_CLIP_PITCH: f32 = 48.0;

/// The name in the row's left-hand column.
///
/// A filter block's header is named by its id here, which is its place only
/// until the stack is reordered — the window names it by its place, through
/// [`audio_row_caption`].
pub fn audio_row_label(field: AudioField) -> Cow<'static, str> {
    match field {
        AudioField::FilterBlock(id) => Cow::Owned(format!("Filter {}", id + 1)),
        other => Cow::Borrowed(audio_row_word(other)),
    }
}

/// What the window writes for `field` on `clip`: [`audio_row_label`], with
/// a block's header named by where it is in the stack — *Filter 1* is the
/// one on top, whichever was added first.
pub fn audio_row_caption(clip: &AudioClipData, field: AudioField) -> Cow<'static, str> {
    match field {
        AudioField::FilterBlock(id) => match clip.filter_number(id) {
            Some(n) => Cow::Owned(format!("Filter {n}")),
            None => audio_row_label(field),
        },
        other => audio_row_label(other),
    }
}

fn audio_row_word(field: AudioField) -> &'static str {
    match field {
        AudioField::Heading(title) => title,
        // "Boost" rather than "Gain", because that is the word that was used
        // and because a clip's own level is not the mixer's.
        AudioField::Route => "Mixer track",
        AudioField::Gain => "Boost",
        AudioField::Pan => "Pan",
        AudioField::Normalize => "Normalize",
        AudioField::Stretch => "Stretch",
        AudioField::Pitch => "Pitch",
        AudioField::Speed => "Speed",
        AudioField::Reverse => "Reverse",
        AudioField::Loop => "When it ends",
        AudioField::FadeIn => "Fade in",
        AudioField::FadeInCurve => "In shape",
        AudioField::FadeOut => "Fade out",
        AudioField::FadeOutCurve => "Out shape",
        AudioField::FilterBlock(_) => "Filter",
        AudioField::FilterShape(_) => "Shape",
        AudioField::Cutoff(_) => "Cutoff",
        AudioField::Resonance(_) => "Resonance",
        AudioField::Drive(_) => "Drive",
        AudioField::FilterGain(_) => "Gain",
        AudioField::AddFilter => "+ New filter",
    }
}

/// What a hover tip says about the row.
pub fn audio_row_tip(field: AudioField) -> Option<&'static str> {
    Some(match field {
        AudioField::Heading(_) => return None,
        AudioField::Route => "Which mixer track this clip plays through",
        AudioField::Stretch => {
            "Whether it follows the song's tempo. Resample moves its pitch with it"
        }
        AudioField::Gain => "How loud this clip is \u{2014} the file is not changed",
        AudioField::Pan => "Where it sits, left to right",
        AudioField::Normalize => "Bring its loudest moment up to full scale",
        AudioField::Pitch => "In semitones. Speed follows, until time-stretch lands",
        AudioField::Speed => "How fast it is read. Pitch follows",
        AudioField::Reverse => "Play it backwards",
        AudioField::Loop => "Whether it comes round again when the block outlasts it",
        AudioField::FadeIn => "How long it takes to arrive",
        AudioField::FadeInCurve => "The shape it arrives with",
        AudioField::FadeOut => "How long it takes to leave",
        AudioField::FadeOutCurve => "The shape it leaves with",
        AudioField::FilterBlock(_) => {
            "Drag the grip to reorder. The switch bypasses it; the bin removes it"
        }
        AudioField::FilterShape(_) => "Which way the filter cuts",
        AudioField::Cutoff(_) => "Where the filter sits. Wide open does nothing",
        AudioField::Resonance(_) => "How much it sings at the corner",
        AudioField::Drive(_) => "Harmonics into the filter, before it cuts",
        AudioField::FilterGain(_) => "A cut or a boost after it",
        AudioField::AddFilter => "Another filter, after the last. They run top to bottom",
    })
}

/// What it is set to, in the row's right-hand column.
///
/// `sample_rate` is the file's, so a fade reads in **milliseconds** — the unit
/// a fade is thought about in — rather than in frames, which is the unit it is
/// stored in and means nothing to anybody.
pub fn audio_row_value_at(
    clip: &AudioClipData,
    field: AudioField,
    sample_rate: u32,
    route: &str,
) -> String {
    let ms = |frames: Sample| {
        if sample_rate == 0 {
            return "0 ms".to_string();
        }
        let ms = frames as f64 * 1000.0 / f64::from(sample_rate);
        if ms >= 1000.0 {
            format!("{:.2} s", ms / 1000.0)
        } else {
            format!("{ms:.0} ms")
        }
    };
    match field {
        AudioField::Heading(_) => String::new(),
        // With its sign, always: "+0" against "0" is the difference between a
        // number that can go either way and one that might not.
        AudioField::Gain => format!("{:+.1} dB", clip.gain_db),
        AudioField::Pan => match clip.pan {
            p if p.abs() < 0.005 => "centre".to_string(),
            p if p < 0.0 => format!("{:.0}% left", -p * 100.0),
            p => format!("{:.0}% right", p * 100.0),
        },
        AudioField::Normalize => on_off(clip.normalize),
        AudioField::Pitch => format!("{:+.2} st", clip.pitch_semitones),
        AudioField::Speed => format!("{:.0}%", clip.speed * 100.0),
        AudioField::Reverse => on_off(clip.reverse),
        AudioField::Loop => clip.loop_mode.label().to_string(),
        AudioField::Stretch => clip.stretch.label().to_string(),
        // The **name** is the caller's: this crate may not see a `Project`
        // (INVARIANT 2), so what a `MixerTrackId` is called is something only
        // the window knows. It is passed in rather than left blank, because a
        // row that says nothing about what it is at reads as a broken row —
        // the rule every other panel of rows in this window keeps.
        AudioField::Route => route.to_string(),
        AudioField::FadeIn => ms(clip.fade_in.frames),
        AudioField::FadeInCurve => clip.fade_in.curve.label().to_string(),
        AudioField::FadeOut => ms(clip.fade_out.frames),
        AudioField::FadeOutCurve => clip.fade_out.curve.label().to_string(),
        AudioField::FilterBlock(_) | AudioField::AddFilter => String::new(),
        AudioField::FilterShape(_)
        | AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_) => {
            // A row for a block that has gone says nothing rather than
            // something wrong.
            let Some(filter) = block_of(clip, field) else {
                return String::new();
            };
            match field {
                AudioField::FilterShape(_) => filter.shape.label().to_string(),
                AudioField::Cutoff(_) => {
                    if filter.cutoff_hz >= 1000.0 {
                        format!("{:.1} kHz", filter.cutoff_hz / 1000.0)
                    } else {
                        format!("{:.0} Hz", filter.cutoff_hz)
                    }
                }
                AudioField::Resonance(_) => format!("{:.0}%", filter.resonance * 100.0),
                AudioField::Drive(_) => format!("{:.0}%", filter.drive * 100.0),
                _ => format!("{:+.1} dB", filter.output_db),
            }
        }
    }
}

/// [`audio_row_value_at`] at the rate a file is most likely to be.
///
/// The window knows the real one and passes it; this is for the tests and for
/// a clip whose asset has gone missing, where a fade reading in 48 kHz
/// milliseconds is better than one reading in frames.
pub fn audio_row_value(clip: &AudioClipData, field: AudioField) -> String {
    // A clip on the master, at the commonest rate: the convenience form, for
    // callers that are asking about a value rather than about a project.
    audio_row_value_at(clip, field, 48_000, MASTER_ROUTE)
}

/// What the route row says for a clip that goes straight out.
///
/// `AudioClipData::mixer_track` spells the master `None`, the same convention
/// `Channel::mixer_track` follows, so there is no name to look up for it — and
/// one place to write the word rather than three.
pub const MASTER_ROUTE: &str = "Master";

fn on_off(value: bool) -> String {
    if value { "on" } else { "off" }.to_string()
}

/// How far one click moves a fade, in milliseconds.
///
/// A ladder rather than a step, because the useful lengths span three orders of
/// magnitude: a click-remover is five milliseconds and a long swell is four
/// seconds, and stepping by one from one to the other is not a control.
const FADE_LADDER_MS: [f64; 14] = [
    0.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 1500.0, 2000.0, 3000.0, 4000.0, 8000.0,
];

/// Steps `field` one place in the direction `direction` says.
///
/// **A choice wraps and a number stops**, the same rule the settings tab and
/// the tool dialogs follow: six filter shapes are a set with no ends, so
/// stopping at one would mean knowing to go back through the others; ±24 dB are
/// the ends of a range, and running off one and arriving at the other is a
/// control that cannot be trusted to a held press.
///
/// `sample_rate` is the file's, for the two rows measured in time.
pub fn nudge_audio_row(
    clip: &mut AudioClipData,
    field: AudioField,
    direction: i32,
    sample_rate: u32,
) {
    if direction == 0 {
        return;
    }
    let step = direction.signum();
    let forward = step > 0;
    match field {
        AudioField::Heading(_) | AudioField::FilterBlock(_) | AudioField::AddFilter => {}
        AudioField::Gain => {
            clip.gain_db = (clip.gain_db + step as f32).clamp(MIN_CLIP_GAIN_DB, MAX_CLIP_GAIN_DB);
        }
        AudioField::Pan => {
            clip.pan = (clip.pan + step as f32 * 0.1).clamp(-1.0, 1.0);
        }
        AudioField::Normalize => clip.normalize = !clip.normalize,
        AudioField::Pitch => {
            clip.pitch_semitones =
                (clip.pitch_semitones + step as f32).clamp(MIN_CLIP_PITCH, MAX_CLIP_PITCH);
        }
        AudioField::Speed => {
            // By a ratio, like the cutoff and for the same reason: ten per cent
            // of half speed and ten per cent of double speed are different
            // amounts of the same musical distance.
            let ratio = if forward { 1.0594631 } else { 1.0 / 1.0594631 };
            clip.speed = (clip.speed * ratio).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED);
        }
        AudioField::Reverse => clip.reverse = !clip.reverse,
        AudioField::Stretch => {
            clip.stretch = cycle(&ClipStretch::ALL, clip.stretch, forward);
        }
        // Stepped by `nudge_route`, which needs the list of tracks and
        // therefore cannot be answered from the clip alone.
        AudioField::Route => {}
        AudioField::Loop => {
            clip.loop_mode = match clip.loop_mode {
                ClipLoopMode::Once => ClipLoopMode::Loop,
                ClipLoopMode::Loop => ClipLoopMode::Once,
            };
        }
        AudioField::FadeIn | AudioField::FadeOut => {
            let longest = clip.source_frames();
            let rate = f64::from(sample_rate.max(1));
            let fade = if field == AudioField::FadeIn {
                &mut clip.fade_in
            } else {
                &mut clip.fade_out
            };
            let now_ms = fade.frames as f64 * 1000.0 / rate;
            let next = ladder_step(&FADE_LADDER_MS, now_ms, step);
            // Never longer than the clip: a fade over more than it fades is a
            // clip that never reaches full level, which is a thing to be able
            // to ask for by mistake and not a thing to be stuck with.
            fade.frames = ((next * rate / 1000.0) as Sample).clamp(0, longest);
        }
        AudioField::FadeInCurve => {
            clip.fade_in.curve = cycle(&FadeCurve::ALL, clip.fade_in.curve, forward);
        }
        AudioField::FadeOutCurve => {
            clip.fade_out.curve = cycle(&FadeCurve::ALL, clip.fade_out.curve, forward);
        }
        AudioField::FilterShape(_)
        | AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_) => {
            let Some(filter) = block_of_mut(clip, field) else {
                return;
            };
            match field {
                AudioField::FilterShape(_) => {
                    filter.shape = cycle(&FilterShape::ALL, filter.shape, forward);
                }
                AudioField::Cutoff(_) => {
                    // By a ratio — a **semitone**, so a filter can be tuned
                    // to the music. Equal steps in hertz are useless: a
                    // hundred hertz is a third of the way up the bass and
                    // inaudible at the top.
                    let ratio = if forward { 1.0594631 } else { 1.0 / 1.0594631 };
                    filter.cutoff_hz =
                        (filter.cutoff_hz * ratio).clamp(MIN_FILTER_HZ, MAX_FILTER_HZ);
                }
                AudioField::Resonance(_) => {
                    filter.resonance = (filter.resonance + step as f32 * 0.05).clamp(0.0, 1.0);
                }
                AudioField::Drive(_) => {
                    filter.drive = (filter.drive + step as f32 * 0.05).clamp(0.0, 1.0);
                }
                _ => {
                    let most = fontelle_types::CLIP_FILTER_GAIN_DB;
                    filter.output_db = (filter.output_db + step as f32).clamp(-most, most);
                }
            }
        }
    }
}

/// `value` moved one rung along `ladder`, stopping at both ends.
fn ladder_step(ladder: &[f64], value: f64, step: i32) -> f64 {
    if step > 0 {
        ladder
            .iter()
            .copied()
            .find(|rung| *rung > value + 1e-6)
            .unwrap_or_else(|| ladder.last().copied().unwrap_or(value))
    } else {
        ladder
            .iter()
            .copied()
            .rev()
            .find(|rung| *rung < value - 1e-6)
            .unwrap_or_else(|| ladder.first().copied().unwrap_or(value))
    }
}

/// The next value round a set of choices.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, forward: bool) -> T {
    if all.is_empty() {
        return current;
    }
    let at = all.iter().position(|c| *c == current).unwrap_or(0) as i32;
    let next = (at + if forward { 1 } else { -1 }).rem_euclid(all.len() as i32) as usize;
    all[next]
}

// ------------------------------------------------------------- geometry ---

/// The editor window's insides, laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEditorLayout {
    /// The clip's own waveform, across the top. A fade you cannot see is a fade
    /// you are aiming blind.
    pub waveform: Rect,
    /// One rectangle per row, in the order of the rows it was laid out for.
    /// A row scrolled out of view, or with no room left, is an **empty**
    /// rectangle, which draws as nothing and hit-tests as absent — the list
    /// stays the same length either way, so a caller can index it. One
    /// half in view is cut to the half that is.
    pub rows: Vec<(AudioField, Rect)>,
    /// How far the rows can be scrolled: how much taller they are than the
    /// room under the waveform. Zero when everything fits.
    pub scroll_max: f32,
    /// The scroll they were laid out at, clamped to `0..=scroll_max`.
    pub scroll: f32,
}

/// How much of the panel the waveform takes, in rows' worth of height.
///
/// Three rows: enough to read a shape, and not so much that the list below it
/// needs scrolling on a window that opens at its default size.
const WAVEFORM_ROWS: f32 = 3.0;

/// How tall a knob cell is, in rows' worth: the knob, its label, and its value.
const KNOB_CELL_ROWS: f32 = 3.0;

/// The narrowest a knob cell is allowed to get; the column count falls out of
/// how many of these fit across the panel (capped, so a wide window does not
/// spread four knobs into a thin line).
///
/// 88 so a filter block's four knobs share one row in the window's default
/// width (#63): at 96 they took two, and two blocks ran the window past
/// the tallest it opens.
const KNOB_CELL_MIN_WIDTH: f32 = 88.0;

/// The most knob columns, however wide the window is — four reads as a bank,
/// more reads as a scatter.
const KNOB_MAX_COLS: usize = 4;

/// The air between one knob cell and the next, so adjacent cells never touch.
const KNOB_CELL_GAP: f32 = 2.0;

/// How many knob columns fit across `inner`.
fn knob_columns(inner_width: f32) -> usize {
    ((inner_width / KNOB_CELL_MIN_WIDTH).floor() as usize).clamp(1, KNOB_MAX_COLS)
}

/// Lays the editor out inside `body`: the waveform across the top, then the
/// rows and the **knob grid**. Knob fields flow into a grid of labelled cells;
/// everything else (headings, sliders, drop-downs, switches) is a full-width
/// row. A run of knobs is closed — the cursor drops past the grid row — before
/// a non-knob row is placed, so the two never overlap.
///
/// The rows scroll by `scroll` under a waveform that stays put (#63: a
/// stack of eight filters is taller than any screen, and the window stops
/// growing at one).
pub fn audio_editor_layout(
    body: Rect,
    metrics: &Metrics,
    rows: &[AudioField],
    scroll: f32,
) -> AudioEditorLayout {
    let pad = metrics.panel_padding;
    let row_height = metrics.row_height.max(1.0);
    let inner = Rect::new(
        body.x + pad,
        body.y + pad,
        (body.width - pad * 2.0).max(0.0),
        (body.height - pad * 2.0).max(0.0),
    )
    .clamped();

    let waveform = Rect::new(inner.x, inner.y, inner.width, row_height * WAVEFORM_ROWS)
        .intersection(&inner)
        .clamped();

    let cols = knob_columns(inner.width);
    let cell_w = inner.width / cols as f32;
    let knob_cell_h = row_height * KNOB_CELL_ROWS;

    // Where the rows may be seen: under the waveform, to the bottom.
    let top = waveform.bottom() + pad;
    let view = Rect::new(body.x, top, body.width, (body.bottom() - top).max(0.0)).clamped();
    let mut laid = Vec::with_capacity(rows.len());
    let mut y = top;
    let mut col = 0usize;
    for field in rows.iter().copied() {
        let rect = if audio_row_control(field) == AudioControl::Knob {
            let x = inner.x + col as f32 * cell_w;
            let cell = Rect::new(
                x + KNOB_CELL_GAP * 0.5,
                y + KNOB_CELL_GAP * 0.5,
                (cell_w - KNOB_CELL_GAP).max(0.0),
                (knob_cell_h - KNOB_CELL_GAP).max(0.0),
            );
            col += 1;
            if col >= cols {
                col = 0;
                y += knob_cell_h;
            }
            cell
        } else {
            // Close an open grid row before dropping a full-width row onto it.
            if col > 0 {
                col = 0;
                y += knob_cell_h;
            }
            let r = Rect::new(inner.x, y, inner.width, row_height);
            y += row_height;
            r
        };
        laid.push((field, rect));
    }
    if col > 0 {
        y += knob_cell_h;
    }
    let scroll_max = (y + pad - body.bottom()).max(0.0);
    let scroll = scroll.clamp(0.0, scroll_max);
    // A row wholly in view is shown; any other is an empty rectangle, so a
    // control that ran off the end of a short window, or is scrolled part
    // way under the waveform, draws as nothing and hit-tests as absent, and
    // the list keeps its length. Hidden rather than cut: a knob cell cut to
    // a sliver drew a knob a few pixels across. A panel too short for even
    // one row still cuts it to fit, so it shows something.
    for (_, rect) in &mut laid {
        let moved = Rect::new(rect.x, rect.y - scroll, rect.width, rect.height);
        let seen = moved.intersection(&view).clamped();
        *rect = if (seen.height - moved.height).abs() < 0.01 || view.height < moved.height {
            seen
        } else {
            Rect::ZERO
        };
    }

    AudioEditorLayout {
        waveform,
        rows: laid,
        scroll_max,
        scroll,
    }
}

/// How tall the editor's insides are at `width` points across — the
/// waveform, every row and every knob, and the padding under the last —
/// for sizing its window to show all of it (Ty, 2026-12-04: *"with audio
/// clips you don't see the filter section at all ppl might not even realize
/// it's there"*).
pub fn audio_editor_content_height(width: f32, metrics: &Metrics, rows: &[AudioField]) -> f32 {
    let body = Rect::new(0.0, 0.0, width, 100_000.0);
    let laid = audio_editor_layout(body, metrics, rows, 0.0);
    let bottom = laid
        .rows
        .iter()
        .map(|(_, r)| r.bottom())
        .fold(laid.waveform.bottom(), f32::max);
    bottom + metrics.panel_padding
}

/// The pressable parts of a filter block's header row (#63).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterBlockParts {
    /// At the front: pressed and dragged up or down to move the block.
    pub grip: Rect,
    /// Where the block's name is written.
    pub name: Rect,
    /// A switch: on is heard, off is bypassed.
    pub bypass: Rect,
    /// At the end: takes the block out.
    pub remove: Rect,
}

/// Where a block header's parts sit inside its `row`.
pub fn filter_block_parts(row: Rect, metrics: &Metrics) -> FilterBlockParts {
    if row.is_empty() {
        return FilterBlockParts {
            grip: Rect::ZERO,
            name: Rect::ZERO,
            bypass: Rect::ZERO,
            remove: Rect::ZERO,
        };
    }
    let pad = metrics.panel_padding.min(row.width / 8.0).max(1.0);
    let side = row.height;
    let grip = Rect::new(row.x, row.y, side.min(row.width / 4.0), row.height);
    let remove = Rect::new(row.right() - side, row.y, side, row.height).intersection(&row);
    let switch_w = (side * 1.8).min(row.width / 4.0);
    let inset = (row.height * 0.18).min(4.0);
    let bypass = Rect::new(
        remove.x - pad - switch_w,
        row.y + inset,
        switch_w,
        (row.height - inset * 2.0).max(0.0),
    );
    let name = Rect::new(
        grip.right(),
        row.y,
        (bypass.x - pad - grip.right()).max(0.0),
        row.height,
    );
    FilterBlockParts {
        grip: grip.clamped(),
        name: name.clamped(),
        bypass: bypass.intersection(&row).clamped(),
        remove: remove.clamped(),
    }
}

/// The knob's own circle inside a knob `cell` — a square near the top, with the
/// label and value drawn under it. A knob you cannot read is a knob you cannot
/// set, so it takes the width it can and leaves two lines of text below.
pub fn audio_knob_rect(cell: Rect, metrics: &Metrics) -> Rect {
    if cell.is_empty() {
        return Rect::ZERO;
    }
    let row_height = metrics.row_height.max(1.0);
    // Two lines under the knob: the name and the value.
    let text = (row_height * 1.4).min(cell.height * 0.5);
    let side = (cell.height - text).min(cell.width).max(0.0);
    let x = cell.x + (cell.width - side) / 2.0;
    Rect::new(x, cell.y, side, side)
        .intersection(&cell)
        .clamped()
}

/// How much of a row its control takes, as a fraction of the row's width.
///
/// Half: the names are short and the numbers are short, and a track with less
/// than this has too little travel to set a cutoff on.
const CONTROL_FRACTION: f32 = 0.5;

/// The control's own rectangle inside `row` — the track a slider is dragged
/// along, the box a switch is drawn in, the field a drop-down hangs under.
///
/// Right-aligned, so a column of controls reads down the panel rather than
/// wandering with the names, and inset vertically so a row still reads as a
/// row rather than as a solid bar.
pub fn audio_row_control_rect(row: Rect, metrics: &Metrics) -> Rect {
    if row.is_empty() {
        return Rect::ZERO;
    }
    let pad = metrics.panel_padding.min(row.width / 4.0);
    let width = (row.width * CONTROL_FRACTION - pad).max(0.0);
    let inset = (row.height * 0.18).min(4.0);
    Rect::new(
        row.right() - pad - width,
        row.y + inset,
        width,
        (row.height - inset * 2.0).max(0.0),
    )
    .intersection(&row)
    .clamped()
}

/// The fraction a press at `x` along `row`'s track is asking for.
///
/// **Absolute**, the way the mixer's fader and pan are: a press jumps the
/// value to where it landed and the drag follows from there, because that is
/// how a track works everywhere and because the alternative makes "take it all
/// the way down" a long haul rather than one click.
pub fn audio_slider_at(row: Rect, metrics: &Metrics, x: f32) -> f32 {
    let track = audio_row_control_rect(row, metrics);
    if track.width <= 0.0 {
        return 0.0;
    }
    ((x - track.x) / track.width).clamp(0.0, 1.0)
}

/// The other direction: where along the track a fraction sits.
pub fn audio_slider_x_of(row: Rect, metrics: &Metrics, t: f32) -> f32 {
    let track = audio_row_control_rect(row, metrics);
    track.x + track.width * t.clamp(0.0, 1.0)
}

/// Which row `(x, y)` is on, if it is on one.
///
/// The waveform is not one: it says what the clip is and there is nothing to
/// press. A heading **is** one, unlike a greyed menu entry, so the caller knows
/// the press landed on the panel — [`nudge_audio_row`] already does nothing to
/// a heading.
pub fn audio_editor_hit(layout: &AudioEditorLayout, x: f32, y: f32) -> Option<AudioField> {
    layout
        .rows
        .iter()
        .find(|(_, rect)| !rect.is_empty() && rect.contains(x, y))
        .map(|(field, _)| *field)
}

/// Points `clip` at the next mixer track in `tracks`, or the previous one.
///
/// > *"soundclips dont have options right now for selecting their mixer
/// > track."*
///
/// Its own function rather than an arm of [`nudge_audio_row`] because it is
/// the one row whose answer is not in the clip: which tracks exist is the
/// document's, and this crate may not see one (INVARIANT 2). `tracks` is the
/// list the window already keeps for every other route control — **master
/// first, as `None`**, then each track somebody made, in the order the mixer
/// lays them out.
///
/// A choice, so it **wraps**: the same rule the loop mode and the filter shape
/// follow, and for the same reason — a list of destinations has no ends, and
/// stopping at one would mean going back through the others to reach it.
///
/// A clip pointed at a track that has since been deleted is not in the list at
/// all, so a step from there lands on the master rather than on nothing: a row
/// that cannot be stepped is a clip that can never be re-routed.
pub fn nudge_route(
    clip: &mut AudioClipData,
    direction: i32,
    tracks: &[Option<fontelle_types::MixerTrackId>],
) {
    if direction == 0 || tracks.is_empty() {
        return;
    }
    let at = tracks.iter().position(|t| *t == clip.mixer_track);
    let next = match at {
        Some(at) => {
            let len = tracks.len() as i32;
            let step = direction.signum();
            (((at as i32 + step) % len) + len) % len
        }
        // Somewhere that no longer exists: the master, which is where a clip
        // whose track was deleted is already being heard.
        None => 0,
    };
    clip.mixer_track = tracks[next as usize];
}

/// Carries the row `field` from `from` onto `to`, and nothing else.
///
/// How an edit on the panel reaches the rest of a selection: *"selecting
/// multiple clips and then doing edits like changing the track, changing the
/// volume, pan, etc. all need to apply to every selected clip"*. The one row
/// is copied, never the whole list of numbers — each clip keeps its own file,
/// trim and every other setting.
///
/// A switch is copied as on or off, not flipped, so a mixed selection ends up
/// as the panel shows it. A fade is the same **time** long on each clip (its
/// frames are at the clip's own rate) and never longer than the clip.
pub fn copy_audio_field(field: AudioField, from: &AudioClipData, to: &mut AudioClipData) {
    let fade_frames = |fade: Sample, to: &AudioClipData| -> Sample {
        let frames = if from.sample_rate > 0 && to.sample_rate > 0 {
            (fade as f64 * f64::from(to.sample_rate) / f64::from(from.sample_rate)).round()
                as Sample
        } else {
            fade
        };
        frames.clamp(0, to.source_frames().max(0))
    };
    match field {
        AudioField::Heading(_) => {}
        AudioField::Route => to.mixer_track = from.mixer_track,
        AudioField::Gain => to.gain_db = from.gain_db,
        AudioField::Pan => to.pan = from.pan,
        AudioField::Normalize => to.normalize = from.normalize,
        AudioField::Stretch => to.stretch = from.stretch,
        AudioField::Pitch => to.pitch_semitones = from.pitch_semitones,
        AudioField::Speed => to.speed = from.speed,
        AudioField::Reverse => to.reverse = from.reverse,
        AudioField::Loop => to.loop_mode = from.loop_mode,
        AudioField::FadeIn => to.fade_in.frames = fade_frames(from.fade_in.frames, to),
        AudioField::FadeInCurve => {
            to.fade_in.curve = from.fade_in.curve;
            to.fade_in.tension = from.fade_in.tension;
        }
        AudioField::FadeOut => to.fade_out.frames = fade_frames(from.fade_out.frames, to),
        AudioField::FadeOutCurve => {
            to.fade_out.curve = from.fade_out.curve;
            to.fade_out.tension = from.fade_out.tension;
        }
        // **The whole stack** (#63's multi-select question). A block on one
        // clip has no counterpart on another — a different number of
        // blocks, in another order, with ids of its own — so "this knob, on
        // the others" names nothing. What the panel shows is what every
        // selected clip ends up with, the rule the switches follow.
        AudioField::FilterBlock(_)
        | AudioField::FilterShape(_)
        | AudioField::Cutoff(_)
        | AudioField::Resonance(_)
        | AudioField::Drive(_)
        | AudioField::FilterGain(_)
        | AudioField::AddFilter => {
            to.filters = from.filters.clone();
            // The ids come too, so a knob moved again lands on the same
            // blocks rather than churning new ones; and the next new block
            // is past every id either clip has used.
            to.next_filter = to.next_filter.max(from.next_filter);
        }
    }
}

/// The header's button: *Analyze Musically* on the clip the window has open.
pub const ANALYZE_CLIP: &str = "Analyze Musically";

/// Where [`ANALYZE_CLIP`] sits: at the header's right end, clear of the
/// clip's name on the left. Empty on a window too narrow for both.
pub fn audio_analyze_button(header: Rect) -> Rect {
    const WIDTH: f32 = 140.0;
    if header.width < WIDTH * 2.0 {
        return Rect::ZERO;
    }
    let height = (header.height * 0.75).round();
    Rect::new(
        header.right() - WIDTH - 6.0,
        header.y + (header.height - height) / 2.0,
        WIDTH,
        height,
    )
}

/// Sets `field` on `clip` from what somebody typed into its *Type value…*
/// prompt — written the way the row reads out ("-6 dB", "500 Hz", "1.2k",
/// "30% left", "250 ms") or as a bare number in the row's own unit. Says
/// whether it was a value the row takes; on `false` the clip is untouched.
///
/// Board report #58 asked for every knob to take a typed value, and the
/// clip window's had been missed.
pub fn set_audio_row_from_text(clip: &mut AudioClipData, field: AudioField, text: &str) -> bool {
    let text = text.trim();
    let lower = text.to_lowercase();
    // A pan as it reads: "centre", "30% left", "30L", or -100..100.
    if field == AudioField::Pan {
        if matches!(lower.as_str(), "c" | "centre" | "center") {
            clip.pan = 0.0;
            return true;
        }
        let (number, side) = if let Some(n) = lower.strip_suffix("left") {
            (n, -1.0)
        } else if let Some(n) = lower.strip_suffix("right") {
            (n, 1.0)
        } else {
            (lower.as_str(), 1.0)
        };
        let Some(t) = super::parse_typed(number) else {
            return false;
        };
        let percent = match t.unit.as_str() {
            "l" => -t.value,
            "r" | "" => t.value * side,
            "%" => t.value * 100.0 * side,
            _ => return false,
        };
        clip.pan = (percent / 100.0).clamp(-1.0, 1.0);
        return true;
    }
    let Some(t) = super::parse_typed(text) else {
        return false;
    };
    let unit = t.unit.as_str();
    let v = t.value;
    if !v.is_finite() {
        return false;
    }
    match field {
        AudioField::Gain if matches!(unit, "" | "db") => {
            clip.gain_db = v.clamp(MIN_CLIP_GAIN_DB, MAX_CLIP_GAIN_DB);
        }
        AudioField::Pitch if matches!(unit, "" | "st") => {
            clip.pitch_semitones = v.clamp(MIN_CLIP_PITCH, MAX_CLIP_PITCH);
        }
        AudioField::Speed if matches!(unit, "" | "%" | "x") => {
            // "150" and "150%" are the read-out's; "1.5x" is a ratio.
            let ratio = match unit {
                "" => v / 100.0,
                _ => v,
            };
            clip.speed = f64::from(ratio).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED);
        }
        AudioField::FadeIn | AudioField::FadeOut if matches!(unit, "" | "ms" | "s") => {
            let seconds = if unit == "s" { v } else { v / 1000.0 };
            let frames =
                (f64::from(seconds.max(0.0)) * f64::from(clip.sample_rate)).round() as Sample;
            let longest = clip.source_frames().max(0);
            let fade = if field == AudioField::FadeIn {
                &mut clip.fade_in
            } else {
                &mut clip.fade_out
            };
            fade.frames = frames.clamp(0, longest);
        }
        AudioField::Cutoff(_) if matches!(unit, "" | "hz") => {
            let Some(filter) = block_of_mut(clip, field) else {
                return false;
            };
            filter.cutoff_hz = v.clamp(MIN_FILTER_HZ, MAX_FILTER_HZ);
        }
        AudioField::Resonance(_) | AudioField::Drive(_) if matches!(unit, "" | "%") => {
            let share = if unit == "%" { v } else { v / 100.0 };
            let Some(filter) = block_of_mut(clip, field) else {
                return false;
            };
            if matches!(field, AudioField::Resonance(_)) {
                filter.resonance = share.clamp(0.0, 1.0);
            } else {
                filter.drive = share.clamp(0.0, 1.0);
            }
        }
        AudioField::FilterGain(_) if matches!(unit, "" | "db") => {
            let most = fontelle_types::CLIP_FILTER_GAIN_DB;
            let Some(filter) = block_of_mut(clip, field) else {
                return false;
            };
            filter.output_db = v.clamp(-most, most);
        }
        _ => return false,
    }
    true
}
