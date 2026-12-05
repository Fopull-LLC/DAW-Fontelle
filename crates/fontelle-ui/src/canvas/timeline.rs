//! The arrangement canvas (TDD §16.4; the half of item 9 of
//! `docs/first-usable-plan.md` that was outstanding).
//!
//! Clips as blocks on lanes: move them, size them, duplicate them, mute them,
//! delete them, and click one to open it in the piano roll. It is the piano
//! roll's shape at a coarser grain and it obeys the same two rules —
//!
//! - **Virtualisation is mandatory** (§16.4). [`visible_lanes`] and
//!   [`visible_ticks`](crate::canvas::visible_ticks)'s counterpart here bound
//!   every loop, so a project with two hundred lanes costs a screenful of
//!   rectangles.
//! - **The canvas is a view, never a mutator** (INVARIANT 2). It reads
//!   [`ClipInfo`] and returns [`ArrangeEdit`] values; turning those into
//!   `Command`s is `fontelle-app`'s job.
//!
//! Direct-draw, not a widget tree, for the reason §16.4 gives: grid, clips and
//! playhead are separate layers with independent invalidation, so a moving
//! playhead never redirties clip geometry.

use std::ops::Range;

use fontelle_types::{ClipId, ClipStretch, PPQN, PointId, Tick};

use crate::canvas::MeterView;
use crate::canvas::automation::{automation_block, block_tick_at, block_value_at};
use crate::canvas::menu::MenuEntry;
use crate::canvas::piano_roll::{SnapDivision, subdivision_unit};
use crate::canvas::{Modifiers, MouseButton, clamp_to_grid};
use crate::document::{ClipInfo, ClipKind};
use crate::layout::Rect;
use crate::theme::Metrics;

/// How wide the grab handle on a clip's right-hand edge is.
const HANDLE_PX: f32 = 7.0;

/// How wide `block`'s right-hand resize grip actually is.
///
/// A block narrower than three grips has none: moving a clip is more common
/// than sizing one, and a clip you cannot grab is worse than one you cannot
/// size without zooming in.
///
/// Public because an automation block's curve has to keep clear of it — see
/// [`automation_block`](crate::canvas::automation_block). Two answers to
/// "where does the grip start" would be a point drawn under a grip that then
/// swallows every press aimed at it.
pub fn clip_grip(block: Rect) -> f32 {
    HANDLE_PX.min(block.width / 3.0)
}

/// How tall the caption band across the top of a clip block is, at most.
///
/// A third of the block when the block is short, so a shallow lane still has
/// more content than caption: what is *in* a clip is the thing you are
/// reading, and the name only says which clip it is.
pub const CLIP_HEADER_PX: f32 = 12.0;

/// A clip block's two bands: the caption across the top, and the room its
/// content gets under it.
///
/// One function for both kinds of clip. An automation block's curve and a
/// note block's notes sit in the same place for the same reason — a caption
/// drawn *over* the content of one and *beside* the content of the other is
/// two pictures where there should be one.
pub fn clip_bands(block: Rect) -> (Rect, Rect) {
    let header = CLIP_HEADER_PX.min(block.height / 3.0).max(0.0);
    block.split_top(header)
}

/// How few semitones the note preview's pitch axis may span.
///
/// Scaled to the notes present a single note fills the block's whole height
/// and reads as a solid bar rather than as a note, and a two-note clip draws
/// two slabs. An octave is the floor, which is also about the range a bar of
/// music usually moves in, so the common case is not stretched either.
pub const NOTE_PREVIEW_MIN_KEYS: u8 = 12;

/// How short a block may be before its notes stop being drawn.
///
/// Under this a row of one-pixel smudges is less readable than the plain
/// block the arrangement used to draw.
const MIN_NOTE_BLOCK_PX: f32 = 10.0;

/// Which end of a clip a fade is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeEnd {
    In,
    Out,
}

/// How wide a fade handle is, at most.
const FADE_HANDLE_PX: f32 = 10.0;

/// How big the node on a fade's curve is.
const FADE_NODE_PX: f32 = 8.0;

/// An audio block's fade handles (TDD §15.2) — see [`fade_anatomy`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeAnatomy {
    /// The handle at the top-left corner, or — with a fade in place — at
    /// the top of the block where the fade ends.
    pub handle_in: Rect,
    /// The same at the top-right, where the fade out begins.
    pub handle_out: Rect,
    /// The node at the midpoint of the fade-in curve, when there is one.
    pub node_in: Option<Rect>,
    pub node_out: Option<Rect>,
}

/// The fade handles of an audio block, and `None` for any other kind.
///
/// > *"you can manually (like fl studios clip fades) drag in from the start
/// > or end of an audio clip to create a clip fade ... and you can bend the
/// > control node to bend the curve like fl studios too."*
///
/// FL's anatomy: a handle at each **top corner**, in the caption band.
/// Dragged along the block it sets the fade's length; with a fade in place
/// it sits where the fade ends, so what you grab is what you set. A fade
/// also has a **node** at the midpoint of its curve, in the content band,
/// which is what bends it. Both are measured against the block's whole
/// rectangle, the same one the waveform and the pointer are.
pub fn fade_anatomy(block: Rect, clip: &ClipInfo) -> Option<FadeAnatomy> {
    if clip.kind != ClipKind::Audio || block.width <= 0.0 {
        return None;
    }
    let (header, content) = clip_bands(block);
    let size = FADE_HANDLE_PX.min(block.width / 2.0).max(1.0);
    let fade_in = clip.audio.fade_in.clamp(0.0, 1.0);
    let fade_out = clip.audio.fade_out.clamp(0.0, 1.0);
    // Against the **file**, not the block: a fade is frames of the file and
    // the player measures it from the file's own start and end, so on an
    // unstretched block longer than its file the out handle sits where the
    // sound stops rather than at a corner nothing is playing under.
    let (file_px, file_end) = content_span(block, clip);
    let end_in = block.x + file_px * fade_in;
    let start_out = file_end - file_px * fade_out;
    // Never off the block: a handle drawn past the corner is one nobody can
    // find, and the hit-test is measured inside the block.
    let clamp_x = |x: f32| x.clamp(block.x, (block.right() - size).max(block.x));
    let handle_in = if fade_in > 0.0 {
        Rect::new(clamp_x(end_in - size / 2.0), header.y, size, header.height)
    } else {
        Rect::new(block.x, header.y, size, header.height)
    };
    let handle_out = if fade_out > 0.0 {
        Rect::new(
            clamp_x(start_out - size / 2.0),
            header.y,
            size,
            header.height,
        )
    } else {
        Rect::new(clamp_x(file_end - size), header.y, size, header.height)
    };
    let node = |x: f32, tension: f32| {
        if content.height <= 0.0 {
            return None;
        }
        let gain = fontelle_types::bend(0.5, tension) as f32;
        let y = content.bottom() - content.height * gain;
        Some(Rect::new(
            x - FADE_NODE_PX / 2.0,
            y - FADE_NODE_PX / 2.0,
            FADE_NODE_PX,
            FADE_NODE_PX,
        ))
    };
    let node_in = (fade_in > 0.0)
        .then(|| {
            node(
                block.x + file_px * fade_in * 0.5,
                clip.audio.fade_in_tension,
            )
        })
        .flatten();
    let node_out = (fade_out > 0.0)
        .then(|| {
            node(
                file_end - file_px * fade_out * 0.5,
                clip.audio.fade_out_tension,
            )
        })
        .flatten();
    Some(FadeAnatomy {
        handle_in,
        handle_out,
        node_in,
        node_out,
    })
}

/// What a fade drag has hold of — see [`Timeline::fade_grip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeGrip {
    /// A handle: the fade's length, dragged along the block.
    Handle,
    /// A node: the fade's bend, dragged up and down.
    Node,
}

/// Where one fade **ends** on the block, in screen points — the point a
/// handle drag carries. Measured against the file the way
/// [`fade_anatomy`] measures the handles, so the two agree.
fn fade_end_x(block: Rect, clip: &ClipInfo, end: FadeEnd) -> f32 {
    let (file_px, file_end) = content_span(block, clip);
    match end {
        FadeEnd::In => block.x + file_px * clip.audio.fade_in.clamp(0.0, 1.0),
        FadeEnd::Out => file_end - file_px * clip.audio.fade_out.clamp(0.0, 1.0),
    }
}

/// What a clip still on its way from somebody sharing the song says across
/// its body (`docs/collab-plan.md` §7.3): how much of its file has arrived.
pub fn fetching_caption(fraction: f32) -> String {
    format!(
        "fetching {:.0} %",
        (fraction.clamp(0.0, 1.0) * 100.0).floor()
    )
}

/// A fade's length in words, for the caption a block shows while its
/// handle is being dragged: seconds of the file, or milliseconds when it is
/// under a tenth of a second, which is how a fade that short is spoken of.
pub fn fade_caption(clip: &ClipInfo, end: FadeEnd) -> String {
    let fraction = match end {
        FadeEnd::In => clip.audio.fade_in,
        FadeEnd::Out => clip.audio.fade_out,
    }
    .clamp(0.0, 1.0);
    let seconds = fraction * clip.audio.seconds.max(0.0);
    let which = match end {
        FadeEnd::In => "fade in",
        FadeEnd::Out => "fade out",
    };
    if seconds < 0.1 {
        format!("{which} {:.0} ms", seconds * 1000.0)
    } else {
        format!("{which} {seconds:.2} s")
    }
}

/// How many points a fade curve is drawn with.
const FADE_CURVE_POINTS: usize = 24;

/// One pass of an audio clip, in ticks: its period when it loops, and the
/// whole block when it does not.
fn pass_ticks(clip: &ClipInfo) -> Tick {
    clip.loop_length
        .filter(|p| *p > 0)
        .unwrap_or(clip.length)
        .max(1)
}

/// How many ticks of each pass the clip's **file** covers.
///
/// This is the whole of the difference between the two things an edge drag
/// can mean (the Stretch switch, [`TimelineControl::Stretch`]):
///
/// - **Stretched**, the file fills its pass, whatever the pass is — drag the
///   block longer and the file plays slower to fill it.
/// - **Not stretched**, the file plays at its own rate and takes the ticks
///   it takes (`AudioPreview::natural_length`); the block is a window onto
///   it, and dragging the block longer shows silence past the file's end.
///
/// A clip whose natural length is not known yet is drawn filling its pass,
/// which is §15.3's "draw what exists" — never nothing.
pub fn content_ticks(clip: &ClipInfo) -> Tick {
    let pass = pass_ticks(clip);
    if clip.audio.stretched || clip.audio.natural_length <= 0 {
        pass
    } else {
        clip.audio.natural_length
    }
}

/// Where along the clip's file the point `along` ticks into the block falls,
/// 0..1 — or `None` where the block is past the file's end, which is silence.
///
/// One answer for the waveform, the fade handles, the fade drag and the
/// crossfade curves, so the four cannot disagree about where the sound is.
/// Ticks rather than pixels, and fractional, because a column of the
/// waveform is narrower than a tick at some zooms and wider at others.
pub fn content_fraction(clip: &ClipInfo, along: f32) -> Option<f32> {
    let pass = pass_ticks(clip) as f32;
    // A block that begins part-way through its cycle is that far along it.
    let along = along + clip.audio.loop_offset.max(0) as f32;
    let within = if clip.loop_length.is_some_and(|p| p > 0) {
        along.rem_euclid(pass)
    } else {
        along
    };
    let content = content_ticks(clip) as f32;
    if within < 0.0 || within >= content {
        return None;
    }
    Some(within / content)
}

/// The file's span on `block`, in screen points: how wide one pass of it is
/// drawn, and where the **first** pass ends — clamped to the block, since
/// that is all there is to draw on.
fn content_span(block: Rect, clip: &ClipInfo) -> (f32, f32) {
    let per_tick = if clip.length > 0 {
        block.width / clip.length as f32
    } else {
        0.0
    };
    let file_px = (content_ticks(clip) as f32 * per_tick).max(1.0);
    let file_end = (block.x + file_px).min(block.right());
    (file_px, file_end)
}

/// One fade's curve across the content band, in screen points — the shape
/// the player uses, drawn: silence at the block's corner, full where the
/// fade ends, bent by the fade's tension. Empty for no fade, and for any
/// block that is not audio.
pub fn fade_curve(block: Rect, clip: &ClipInfo, end: FadeEnd) -> Vec<(f32, f32)> {
    if clip.kind != ClipKind::Audio {
        return Vec::new();
    }
    let (_, content) = clip_bands(block);
    if content.width <= 0.0 || content.height <= 0.0 {
        return Vec::new();
    }
    let (fraction, tension) = match end {
        FadeEnd::In => (clip.audio.fade_in, clip.audio.fade_in_tension),
        FadeEnd::Out => (clip.audio.fade_out, clip.audio.fade_out_tension),
    };
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction <= 0.0 {
        return Vec::new();
    }
    // Against the **file**, not the block — the same span `fade_anatomy`
    // places the handles against, and for the same reason: a fade is frames of
    // the file, so a block dragged out past its file must not draw a longer
    // one. *"extending a loop on a clip is affecting the fade lengths on the
    // clip"* was this measured against `content.width` instead, which made the
    // curve and its own handle disagree by however far the block had been
    // dragged.
    let (file_px, file_end) = content_span(block, clip);
    let span = file_px * fraction;
    (0..=FADE_CURVE_POINTS)
        .map(|i| {
            let t = i as f32 / FADE_CURVE_POINTS as f32;
            let gain = fontelle_types::bend(f64::from(t), tension) as f32;
            match end {
                FadeEnd::In => (
                    content.x + span * t,
                    content.bottom() - content.height * gain,
                ),
                // Mirrored: full where the fade starts, silence at the end —
                // and "the end" is where the file stops, not where the block
                // does.
                FadeEnd::Out => (
                    file_end - span * (1.0 - t),
                    content.bottom()
                        - content.height * fontelle_types::bend(f64::from(1.0 - t), tension) as f32,
                ),
            }
        })
        .collect()
}

/// The waveform inside an audio clip's block (TDD §15.3).
///
/// Reported from using the window: *"i should be able to see the waveform of
/// the audio inside the clip."*
///
/// One rectangle per **pixel column**, from the summary
/// `AudioPreview::peaks` holds — resampled onto the columns rather than drawn
/// one bucket per bucket, so a clip zoomed in past its own summary is stretched
/// smoothly instead of drawn as a comb.
///
/// The rules the picture keeps, each of which is a test:
///
/// - It lives in the **content band** and never the caption, like the
///   automation curve and the note preview — one picture, not three.
/// - It is **centred**: zero is the middle of the band, so a quiet take and a
///   loud one are different shapes rather than the same shape hung differently.
/// - **Silence is a line, not nothing.** A gap in a take is part of the take;
///   nothing at all reads as the clip ending early.
/// - The **fades shape it**, because what you see has to be what you hear.
/// - Only the part on screen is built, like the note preview: a twenty-minute
///   take scrolled mostly off must not cost twenty minutes of columns a frame.
/// - **A column is the loudest of everything it covers.** The summary is
///   built fine — a bucket is milliseconds — so a zoomed-out column spans
///   dozens of them, and one that read the bucket under its middle dropped
///   the rest: forty hits in a take drew as eight. Folding the range is what
///   keeps the picture the same picture as the block is zoomed.
pub fn clip_waveform(block: Rect, visible: Rect, clip: &ClipInfo) -> Vec<Rect> {
    if clip.audio.peaks.is_empty() {
        return Vec::new();
    }
    let peaks = &clip.audio.peaks;
    let mut columns = Vec::new();
    waveform_columns(
        block,
        visible,
        clip,
        peaks.len(),
        |x, first, last, envelope, band| {
            let (low, high) = peaks[first..=last]
                .iter()
                .fold((f32::INFINITY, f32::NEG_INFINITY), |acc, (lo, hi)| {
                    (acc.0.min(*lo), acc.1.max(*hi))
                });
            let top = band.middle - (high.clamp(-1.0, 1.0) * band.half * envelope).max(0.0);
            let bottom = band.middle - (low.clamp(-1.0, 1.0) * band.half * envelope).min(0.0);
            // At least a pixel: silence is a line through the middle, which is
            // what says "this part of the take is quiet" rather than "the take
            // stops here".
            let height = (bottom - top).max(1.0);
            columns.push(Rect::new(x, top.min(band.middle), 1.0, height));
        },
    );
    columns
}

/// The **loudness core** of an audio clip's waveform: one rectangle per
/// pixel column, as [`clip_waveform`] makes them, but from the RMS of the
/// buckets rather than their extremes — centred on the middle of the band
/// and inside the outline by construction, since a bucket's RMS is never
/// above its peak.
///
/// > *"please help make the clip audio visualization look much better."*
///
/// The outline says how far the take swung; this says how loud it was, and
/// for a voice the two are far apart — a syllable's peaks are twice its
/// body. Drawn solid inside the outline's lighter ink, the picture reads as
/// syllables rather than as a fuzz of peaks, which is the two-tone waveform
/// every editor people call good draws. Empty when the preview has no
/// loudness yet: the outline is then all there is, never a guess.
pub fn clip_waveform_core(block: Rect, visible: Rect, clip: &ClipInfo) -> Vec<Rect> {
    let rms = &clip.audio.rms;
    if rms.is_empty() {
        return Vec::new();
    }
    let mut columns = Vec::new();
    waveform_columns(
        block,
        visible,
        clip,
        rms.len(),
        |x, first, last, envelope, band| {
            // The loudest bucket under the column, like the outline: a column
            // is what it covers at its loudest, or a hit disappears as the
            // block is zoomed out.
            let loud = rms[first..=last].iter().fold(0.0f32, |acc, v| acc.max(*v));
            let reach = (loud.clamp(0.0, 1.0) * band.half * envelope).max(0.0);
            columns.push(Rect::new(x, band.middle - reach, 1.0, reach * 2.0));
        },
    );
    columns
}

/// The content band's vertical geometry, handed to each column of a
/// waveform walk.
struct WaveformBand {
    middle: f32,
    half: f32,
}

/// The column walk the outline and the core share: which pixel columns of
/// the block are on screen, which run of `buckets` each covers, and the
/// fade envelope there. `draw` is called once per column with the column's
/// x, the first and last bucket under it, the envelope, and the band.
///
/// One walk rather than two so the two pictures cannot disagree about a
/// column — the core of a column is inside the outline of the *same*
/// column, at the same x, over the same buckets.
fn waveform_columns(
    block: Rect,
    visible: Rect,
    clip: &ClipInfo,
    buckets: usize,
    mut draw: impl FnMut(f32, usize, usize, f32, &WaveformBand),
) {
    if clip.kind != ClipKind::Audio || buckets == 0 {
        return;
    }
    let (_, content) = clip_bands(block);
    if content.is_empty() || content.width <= 0.0 || content.height < MIN_WAVEFORM_BLOCK_PX {
        return;
    }
    // The columns actually on screen. The block may run for a screen either
    // way, and a column outside the grid is one nobody sees.
    let from = content.x.max(visible.x).floor();
    let to = content.right().min(visible.right()).ceil();
    if to <= from {
        return;
    }

    let band = WaveformBand {
        middle: content.y + content.height / 2.0,
        half: content.height / 2.0,
    };
    let ticks_per_px = clip.length.max(1) as f32 / content.width;
    let half_px = 0.5 * ticks_per_px / content_ticks(clip).max(1) as f32;
    let mut x = from;
    while x < to {
        // Where this column sits along the **file**, 0..1 — through the
        // clip's passes and its mode (`content_fraction`), and measured
        // against the whole content band rather than the visible part, so
        // the picture does not slide as the arrangement scrolls. Past the
        // file's end there is no column: the sound is over there, and a line
        // would say it was quiet.
        let along = (x + 0.5 - content.x) * ticks_per_px;
        let Some(t) = content_fraction(clip, along) else {
            x += 1.0;
            continue;
        };
        // The stretch of the file under this column, half a pixel either
        // side of its middle and held inside the pass — a column astride a
        // loop's seam is the end of one pass, not a mix of two.
        let first = (((t - half_px).max(0.0) * buckets as f32) as usize).min(buckets - 1);
        let last = (((t + half_px).min(1.0) * buckets as f32).ceil() as usize)
            .saturating_sub(1)
            .clamp(first, buckets - 1);
        let envelope = preview_fade(&clip.audio, t);
        draw(x, first, last, envelope, &band);
        x += 1.0;
    }
}

/// **Where the take runs out inside its block**, in screen points — or `None`
/// when the file fills the block, which is the ordinary case.
///
/// A block can be longer than the sound in it, and when it is, the rest is
/// drawn as nothing. That is honest and it is not *legible*: blank reads as
/// "this picture is broken" rather than as "the take ends here", and the
/// difference matters because somebody is trimming against it.
///
/// > *"is making the audio show completely blank after that even though it
/// > actually does have content"*
///
/// Measured: a clip shortened with Stretch on and then switched off carries
/// the compression as `speed`, so growing the block back leaves the file
/// covering a fifth of it and four fifths empty. The arithmetic is right and
/// the picture said nothing about why. This is what lets the renderer put a
/// mark at the end of the take and dim what is past it — a *stated* end
/// rather than an absence.
pub fn content_end(block: Rect, clip: &ClipInfo) -> Option<f32> {
    if clip.kind != ClipKind::Audio || clip.audio.peaks.is_empty() {
        return None;
    }
    // A looping clip has no single end: it restarts every pass, and the gap at
    // the end of one pass is a rhythm rather than a mistake.
    if clip.loop_length.is_some_and(|p| p > 0) {
        return None;
    }
    let content = content_ticks(clip);
    if content <= 0 || content >= clip.length {
        return None;
    }
    let per_tick = if clip.length > 0 {
        block.width / clip.length as f32
    } else {
        return None;
    };
    let at = block.x + content as f32 * per_tick;
    (at < block.right() - 1.0).then_some(at)
}

/// The fade envelope at `t` along a clip, 0..1 — the drawn form of
/// `AudioClipData::fade_gain`.
///
/// The two multiply, as they do in the player, so a short clip with a long fade
/// at each end is a shape rather than a step where one of them wins.
fn preview_fade(audio: &crate::document::AudioPreview, t: f32) -> f32 {
    let mut gain = 1.0;
    if audio.fade_in > 0.0 {
        let along = (t / audio.fade_in).clamp(0.0, 1.0);
        gain *= fontelle_types::bend(f64::from(along), audio.fade_in_tension) as f32;
    }
    if audio.fade_out > 0.0 {
        let along = ((1.0 - t) / audio.fade_out).clamp(0.0, 1.0);
        gain *= fontelle_types::bend(f64::from(along), audio.fade_out_tension) as f32;
    }
    gain
}

/// A block shorter than this has no room for a waveform, only for its caption.
const MIN_WAVEFORM_BLOCK_PX: f32 = 6.0;

/// The notes inside a clip's block, in screen points (TDD §16.4).
///
/// *"show a preview of the notes drawn out inside of it like how other daws
/// do... ensure it actually displays cleanly so the sections actually line up
/// with what youre editing."* Lining up is the whole of it: a note is placed
/// against the block's own time axis, which is the axis the ruler above it is
/// drawn against, so bar 3 of the clip is bar 3 of the song.
///
/// `block` is the clip's **whole** rectangle, unclipped — the same one
/// [`clip_rect`] returns — because that is what the time axis is measured
/// against; a block measured from the part of it on screen would slide as the
/// arrangement scrolled. `visible` bounds what is *built*: §16.4 makes
/// virtualisation mandatory, and a two-hundred-bar loop is otherwise two
/// hundred passes of geometry for a screenful of pixels.
///
/// Empty for a clip that is not [`ClipKind::Notes`], one with no notes, and
/// one drawn too small to read.
pub fn clip_notes(block: Rect, visible: Rect, clip: &ClipInfo) -> Vec<Rect> {
    if clip.kind != ClipKind::Notes || clip.notes.is_empty() || clip.length <= 0 {
        return Vec::new();
    }
    let (_, content) = clip_bands(block);
    if content.is_empty() || content.height < MIN_NOTE_BLOCK_PX || block.width <= 0.0 {
        return Vec::new();
    }

    // The pitch axis: the notes that are there, with a floor so a clip of one
    // note is not one slab. Centred on what is present, so a bass part sits
    // low in its block and a lead sits high — which is a thing you can read at
    // a glance without any numbers.
    let (low, high) = clip.notes.iter().fold((u8::MAX, u8::MIN), |(lo, hi), n| {
        (lo.min(n.key), hi.max(n.key))
    });
    let span = u32::from(high - low) + 1;
    let span = span.max(u32::from(NOTE_PREVIEW_MIN_KEYS));
    // Centred: half the slack below the lowest note and half above the
    // highest, so the picture does not sit against one edge.
    let slack = span - (u32::from(high - low) + 1);
    let bottom_key = i32::from(low) - (slack / 2) as i32;
    let row = content.height / span as f32;

    // The passes to build. A clip that does not loop is one pass at zero; a
    // looped one repeats every `period` until the clip runs out — the same
    // arithmetic `loop_marks` uses, so the notes and the seams agree.
    let period = clip.loop_length.filter(|p| *p > 0);
    let per_tick = block.width / clip.length as f32;

    let mut rects = Vec::new();
    let mut base: Tick = 0;
    loop {
        let pass_left = content.x + base as f32 * per_tick;
        // Off the right of what can be seen: every pass after this one is
        // further right, so there is nothing left to build.
        if pass_left > visible.right() {
            break;
        }
        let pass_right = match period {
            Some(p) => content.x + ((base + p) as f32).min(clip.length as f32) * per_tick,
            None => content.right(),
        };
        if pass_right >= visible.x {
            for note in &clip.notes {
                // A note at or past the period is content the loop does not
                // contain — the compiler drops it, so drawing it would be a
                // picture of something the song does not play.
                // Nor one before the front: a trimmed part keeps what its
                // left edge passed, unplayed (`fontelle_sequencer::compile`).
                if period.is_some_and(|p| note.start >= p) || note.start < 0 {
                    continue;
                }
                let start = base + note.start;
                if start >= clip.length {
                    continue;
                }
                // And a pass that rings past the clip's end is cut there, the
                // same rule again.
                let end = (start + note.length.max(1)).min(clip.length);
                if end <= start {
                    continue;
                }
                let x = content.x + start as f32 * per_tick;
                let width = ((end - start) as f32 * per_tick).max(1.0);
                let top = content.bottom() - (i32::from(note.key) - bottom_key + 1) as f32 * row;
                let rect = Rect::new(x, top, width, row.max(1.0))
                    .clamped()
                    .intersection(&content);
                if !rect.is_empty() {
                    rects.push(rect);
                }
            }
        }
        let Some(p) = period else { break };
        base += p;
        if base >= clip.length {
            break;
        }
    }
    rects
}

/// Zoom limits. A pixels-per-tick of zero is a division by zero in every
/// conversion here; a lane taller than the panel is not a zoom.
///
/// The deepest is **sixteen pixels to a tick**. It was half a pixel, which is
/// the snap-off report: *"in fl studio, this is solved by just zooming in
/// super far and you can see the tiny individual snaps of moving with none
/// snapping but in our daw no matter how far you zoom in it looks extremely
/// smooth"*. At half a pixel a tick, no step of a snap-off drag was ever as
/// wide as a pixel, so there was no zoom at which an edge could be put down
/// on the tick you wanted by eye. Now the steps can be seen, and
/// [`timeline_grid_units`] draws one line per tick once they can.
pub const MIN_TIMELINE_PPT: f32 = 0.0005;
pub const MAX_TIMELINE_PPT: f32 = 16.0;
pub const MIN_LANE_ROW: f32 = 14.0;
pub const MAX_LANE_ROW: f32 = 96.0;

/// Where the arrangement is looking, and how closely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineView {
    /// The tick at the left edge of the grid.
    pub scroll_tick: Tick,
    /// The lane in the top row. Lanes read downwards, unlike the roll's keys —
    /// a track list is a list, not a keyboard.
    pub top_lane: usize,
    /// How much of `top_lane`'s row is scrolled up out of the grid, 0..1 —
    /// so the rows can be scrolled by less than a row, and glided
    /// (`canvas::Glide`). Zero is the top row flush with the grid.
    pub lane_offset: f32,
    pub pixels_per_tick: f32,
    pub lane_height: f32,
    pub snap: SnapDivision,
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            scroll_tick: 0,
            top_lane: 0,
            lane_offset: 0.0,
            // About a hundred pixels to the bar: enough of a piece on screen to
            // be an arrangement rather than a magnified clip.
            pixels_per_tick: 0.025,
            lane_height: 34.0,
            // Bars, because that is what an arrangement is built out of.
            snap: SnapDivision::Bar,
        }
    }
}

/// The arrangement's parts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineLayout {
    pub frame: Rect,
    /// The controls across the top: the snap chip, repeat, the clipboard,
    /// mute. Added because the arrangement had none at all — see
    /// [`TimelineControl`].
    pub toolbar: Rect,
    /// The bar ruler, under the toolbar. Clicking it moves the time marker.
    pub ruler: Rect,
    /// The lane names down the left, beside the grid.
    pub headers: Rect,
    /// Where the clips are.
    pub grid: Rect,
}

/// Wide enough for a lane name and narrow enough not to eat the arrangement.
const HEADER_WIDTH: f32 = 120.0;

pub fn timeline_layout(frame: Rect, metrics: &Metrics) -> TimelineLayout {
    let row = metrics.row_height.min(frame.height.max(0.0));
    let (toolbar, under_toolbar) = frame.split_top(row);
    let (ruler, below) =
        under_toolbar.split_top(metrics.row_height.min(under_toolbar.height.max(0.0)));
    let header_width = HEADER_WIDTH.min(below.width.max(0.0));
    let headers = Rect::new(below.x, below.y, header_width, below.height).clamped();
    let grid = Rect::new(
        headers.right(),
        below.y,
        below.width - headers.width,
        below.height,
    )
    .clamped();
    TimelineLayout {
        frame,
        toolbar,
        ruler,
        headers,
        grid,
    }
}

/// One control on the arrangement's toolbar.
///
/// The arrangement had none. `TimelineView` has carried a `snap` since it was
/// written and `duplicate` has existed since the arrangement did; neither had
/// anywhere to appear, so both were rumours rather than controls — which is
/// exactly how they were reported (*"I can only change the length and move
/// them around"*, *"I don't see snap controls"*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineControl {
    /// Draw: a double-click on empty grid makes a clip, and Shift+click puts
    /// down a copy of the clip in hand.
    Draw,
    /// Paint: drag along a row to lay copies of the clip in hand end to end
    /// — [`TimelineTool::Paint`].
    Paint,
    /// Select: a press on empty grid marquees, the way it always did.
    Select,
    /// Cut: a press on a clip divides it where you pressed.
    Slice,
    /// Cycles the arrangement's snap; the chip says which division is on.
    Snap,
    /// What dragging an audio clip's edge does: **on**, the file is fitted
    /// to the block, so a longer block is a slower file; **off**, the file
    /// keeps its own speed and the block is a window onto it, so a longer
    /// block runs into silence and a shorter one cuts the file off.
    ///
    /// *"i cannot loop clips, whenever i drag them it is ALWAYS stretching
    /// them. we should make it so theres a stretch on/off toggle control
    /// with the arrangement controls and that defines whether it cuts the
    /// clip or stretches it."* Off by default, because a take has to sound
    /// like the take. A switch rather than a modifier because it is a
    /// setting you work in, not a thing you hold.
    Stretch,
    /// The selection again, after itself — the answer to *"I made this drum
    /// loop but I can't repeat it"*.
    ///
    /// A **copy**: new clips with notes of their own, which edit
    /// independently. [`Loop`](Self::Loop) is the other reading of the same
    /// sentence and they are deliberately two buttons, because they are two
    /// features and conflating them is what the arrangement used to do.
    Repeat,
    /// Makes the selection repeat its own content, or stops it.
    ///
    /// One clip, one set of notes, played again every period — so editing bar
    /// one changes every repeat. Shift-dragging a clip's right-hand grip is
    /// the same thing without coming up here for it.
    Loop,
    Cut,
    Copy,
    Paste,
    /// Mutes the selection, or unmutes it when all of it is muted.
    Mute,
    ZoomOut,
    ZoomIn,
}

impl TimelineControl {
    /// What the button says. The snap chip is the exception — it says its
    /// division, because the state is the useful half.
    pub fn label(self) -> &'static str {
        match self {
            Self::Draw => "Draw",
            Self::Paint => "Paint",
            Self::Select => "Sel",
            Self::Slice => "Cut",
            Self::Snap => "snap",
            Self::Stretch => "Stretch",
            Self::Repeat => "Repeat",
            Self::Loop => "Loop",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::Mute => "Mute",
            Self::ZoomOut => "-",
            Self::ZoomIn => "+",
        }
    }

    /// The glyph this control draws, or `None` when it draws its own value.
    /// The same rule the roll's toolbar follows — see [`crate::canvas::RollControl::icon`].
    pub fn icon(self) -> Option<crate::icon::Icon> {
        use crate::icon::Icon;
        Some(match self {
            Self::Draw => Icon::Pencil,
            // The roll's brush: one tool, one picture, wherever it is.
            Self::Paint => Icon::Brush,
            Self::Select => Icon::Marquee,
            // A blade, not the scissors `Cut` uses: dividing a clip and taking
            // one away are two different things.
            Self::Slice => Icon::Blade,
            // One clip coming round again, against copies laid after it. Two
            // features, two pictures.
            Self::Loop => Icon::Loop,
            Self::Repeat => Icon::Repeat,
            Self::Cut => Icon::Cut,
            Self::Copy => Icon::Copy,
            Self::Paste => Icon::Paste,
            Self::Mute => Icon::Mute,
            Self::ZoomOut => Icon::ZoomOut,
            Self::ZoomIn => Icon::ZoomIn,
            // The snap chip says its division, which is a value — and the
            // stretch switch says its word, which is the state you read.
            Self::Snap | Self::Stretch => return None,
        })
    }

    /// What a hover tip says (see [`crate::tooltip`]).
    ///
    /// Beside `label` and `icon` rather than in a table somewhere else, so
    /// that a control added without an explanation is a hole in this match
    /// rather than a silent miss.
    ///
    /// The shortcut is **not** repeated here — the renderer appends
    /// [`shortcut`](Self::shortcut) to the tip it draws, so the two cannot
    /// drift.
    pub fn tip(self) -> Option<&'static str> {
        Some(match self {
            Self::Draw => "Double-click empty bars for a clip, Shift+click for a copy",
            Self::Paint => "Paint copies of the clip in hand; Shift crosses rows",
            Self::Select => "Select clips; drag on empty bars to marquee",
            Self::Slice => "Cut a clip in two where you click it",
            Self::Snap => "What clips snap to \u{2014} click to choose",
            Self::Stretch => {
                // The key is on the tip, the way Legato's is on its menu row:
                // a control nobody can find is a control nobody uses.
                "S \u{2014} what an edge drag does to a take: trims it, stretches it \
                 keeping its pitch, or resamples it"
            }
            // The two readings of "repeat this" are two buttons on purpose,
            // and the tips are where the difference is said out loud.
            Self::Repeat => "Copy the selection after itself \u{2014} edits apart",
            Self::Loop => "Repeat one clip's own notes \u{2014} edits together",
            Self::Cut => "Cut the selected clips",
            Self::Copy => "Copy the selected clips",
            Self::Paste => "Paste at the marker",
            Self::Mute => "Mute the selected clips",
            Self::ZoomOut => "Zoom out",
            Self::ZoomIn => "Zoom in",
        })
    }

    /// The keymap action that does what this button does, for the tip — the
    /// key is the keymap's to say, since the shortcuts page can change it.
    pub fn action(self) -> Option<super::keymap::Action> {
        use super::keymap::Action;
        Some(match self {
            Self::Draw => Action::DrawTool,
            Self::Paint => Action::PaintTool,
            Self::Select => Action::SelectTool,
            Self::Slice => Action::SliceTool,
            Self::Snap => Action::RollSnap,
            Self::Stretch => Action::Stretch,
            Self::Repeat => Action::Duplicate,
            Self::Cut => Action::Cut,
            Self::Copy => Action::Copy,
            Self::Paste => Action::Paste,
            Self::Mute => Action::MuteClips,
            Self::ZoomIn => Action::ZoomIn,
            Self::ZoomOut => Action::ZoomOut,
            _ => return None,
        })
    }

    /// A gesture worth writing on the tip that is not a key: the loop grip.
    pub fn gesture(self) -> Option<&'static str> {
        match self {
            Self::Loop => Some("Shift+drag"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineToolbar {
    pub items: Vec<(TimelineControl, Rect)>,
}

/// The controls, left to right: what the grid is, then what to do to a clip,
/// then how close you are looking. The same order as the roll's toolbar, for
/// the same reason — the two panels are read the same way.
const TIMELINE_TOOLBAR: [(TimelineControl, f32); 14] = [
    // The tools first: they decide what every other press on the grid means,
    // and the roll's toolbar is read the same way round — pencil, then brush.
    (TimelineControl::Draw, 26.0),
    (TimelineControl::Paint, 26.0),
    (TimelineControl::Select, 26.0),
    (TimelineControl::Slice, 26.0),
    (TimelineControl::Snap, 62.0),
    // Beside snap, because it is the same kind of thing: not an action but
    // what the next drag means.
    // Wide enough for "Resample", the longest of its three words.
    (TimelineControl::Stretch, 62.0),
    // Loop next to Repeat, deliberately: they are the two readings of "play
    // this again" and seeing them side by side is what teaches the
    // difference. One makes copies you edit separately; the other makes one
    // clip come round again.
    (TimelineControl::Loop, 26.0),
    (TimelineControl::Repeat, 26.0),
    (TimelineControl::Cut, 26.0),
    (TimelineControl::Copy, 26.0),
    (TimelineControl::Paste, 26.0),
    (TimelineControl::Mute, 26.0),
    (TimelineControl::ZoomOut, 26.0),
    (TimelineControl::ZoomIn, 26.0),
];

const TOOLBAR_PAD: f32 = 4.0;
const TOOLBAR_GAP: f32 = 4.0;

/// Lays the arrangement's controls out inside `toolbar`.
///
/// A control that will not fit is **left out** rather than squeezed or drawn
/// off the end — the same rule the roll's toolbar follows, and the reason a
/// narrow panel degrades to the controls it has room for instead of a row of
/// overlapping boxes.
pub fn timeline_toolbar_layout(toolbar: Rect, metrics: &Metrics) -> TimelineToolbar {
    let mut items = Vec::with_capacity(TIMELINE_TOOLBAR.len());
    if toolbar.is_empty() {
        return TimelineToolbar { items };
    }
    // Never taller than a row, so a toolbar in a stretched panel stays a
    // toolbar rather than a band of tall buttons.
    let height = (toolbar.height - TOOLBAR_PAD).clamp(0.0, metrics.row_height);
    let mut x = toolbar.x + TOOLBAR_PAD;
    for (control, width) in TIMELINE_TOOLBAR {
        if x + width > toolbar.right() - TOOLBAR_PAD {
            continue;
        }
        items.push((
            control,
            Rect::new(x, toolbar.y + TOOLBAR_PAD / 2.0, width, height).clamped(),
        ));
        x += width + TOOLBAR_GAP;
    }
    TimelineToolbar { items }
}

/// Which control `(x, y)` is on, if any.
pub fn timeline_toolbar_hit(bar: &TimelineToolbar, x: f32, y: f32) -> Option<TimelineControl> {
    bar.items
        .iter()
        .find(|(_, rect)| rect.contains(x, y))
        .map(|(control, _)| *control)
}

// ------------------------------------------------------------- geometry ---

pub fn timeline_tick_to_x(view: &TimelineView, grid: Rect, tick: Tick) -> f32 {
    grid.x + (tick - view.scroll_tick) as f32 * view.pixels_per_tick
}

/// Clamped at zero: left of bar 1 is the start of the song, not a negative tick
/// every conversion downstream would have to defend against.
pub fn timeline_x_to_tick(view: &TimelineView, grid: Rect, x: f32) -> Tick {
    if view.pixels_per_tick <= 0.0 {
        return view.scroll_tick.max(0);
    }
    let tick = view.scroll_tick as f32 + (x - grid.x) / view.pixels_per_tick;
    (tick.round() as Tick).max(0)
}

pub fn lane_to_y(view: &TimelineView, grid: Rect, lane: usize) -> f32 {
    grid.y + (lane as f32 - view.top_lane as f32 - view.lane_offset) * view.lane_height
}

pub fn y_to_lane(view: &TimelineView, grid: Rect, y: f32) -> usize {
    if view.lane_height <= 0.0 {
        return view.top_lane;
    }
    let rows = ((y - grid.y) / view.lane_height + view.lane_offset).floor() as i64;
    (view.top_lane as i64 + rows).max(0) as usize
}

/// The tick range the grid can show, inclusive of the partly visible column on
/// the right — build geometry for this and nothing else (§16.4).
pub fn timeline_visible_ticks(view: &TimelineView, grid: Rect) -> Range<Tick> {
    if view.pixels_per_tick <= 0.0 || grid.width <= 0.0 {
        return view.scroll_tick..view.scroll_tick;
    }
    let span = (grid.width / view.pixels_per_tick).ceil() as Tick;
    view.scroll_tick..view.scroll_tick + span + 1
}

/// One level of the arrangement's grid, faintest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineLine {
    /// One line per tick — only once a tick is several pixels wide, where it
    /// is the step a snap-off drag moves by.
    Tick,
    /// The subdivision the roll draws too ([`subdivision_unit`]).
    Sub,
    Beat,
    Bar,
    /// Every fourth bar, so a long arrangement can be counted at a glance.
    Phrase,
}

/// How far apart two lines of a level must be before the level is drawn.
/// Bars keep the old four pixels; anything finer waits for more room, so the
/// arrangement at its ordinary zoom stays a picture of bars with the beats
/// in them, not a comb.
const BAR_LINE_PX: f32 = 4.0;
const FINE_LINE_PX: f32 = 16.0;
const TICK_LINE_PX: f32 = 6.0;

/// The levels the arrangement's grid draws at this zoom, as `(unit,
/// level)`, faintest first so the stronger one wins where two coincide.
///
/// The grid used to be bars and nothing else, so zoomed in there was nothing
/// on screen to read a drag against — half the reason the snap-off drag
/// "looks extremely smooth". Beats come in once a beat has room, the
/// subdivision after them, and single ticks at the deepest zooms.
///
/// `bar` and `beat` are the lengths in view (the meter's, where the view
/// starts): the levels are chosen by how wide those are on screen.
pub fn timeline_grid_units(
    view: &TimelineView,
    bar: Tick,
    beat: Tick,
) -> Vec<(Tick, TimelineLine)> {
    let ppt = view.pixels_per_tick;
    let bar = bar.max(1);
    let sub = subdivision_unit(view.snap);
    let wide = |unit: Tick, px: f32| unit > 0 && unit as f32 * ppt >= px;
    let mut units = Vec::new();
    if wide(1, TICK_LINE_PX) {
        units.push((1, TimelineLine::Tick));
    }
    if sub < beat && wide(sub, FINE_LINE_PX) {
        units.push((sub, TimelineLine::Sub));
    }
    if beat < bar && wide(beat, FINE_LINE_PX) {
        units.push((beat, TimelineLine::Beat));
    }
    if wide(bar, BAR_LINE_PX) {
        units.push((bar, TimelineLine::Bar));
    }
    if wide(bar * 4, BAR_LINE_PX) {
        units.push((bar * 4, TimelineLine::Phrase));
    }
    units
}

/// How wide a beat must be before the ruler numbers it, and how far apart
/// any two of its finer numbers must be.
const BEAT_LABEL_PX: f32 = 40.0;
const FINE_LABEL_PX: f32 = 64.0;

/// The steps the ruler may number within a beat, coarsest first: halves of a
/// beat down to fifteen ticks, then five, then one.
const LABEL_UNITS: [Tick; 9] = [
    PPQN,
    PPQN / 2,
    PPQN / 4,
    PPQN / 8,
    PPQN / 16,
    PPQN / 32,
    PPQN / 64,
    5,
    1,
];

/// The lanes the grid can show, clamped to how many the project has.
pub fn visible_lanes(view: &TimelineView, grid: Rect, lane_count: usize) -> Range<usize> {
    if view.lane_height <= 0.0 || grid.height <= 0.0 || lane_count == 0 {
        return 0..0;
    }
    // One more than fit, for the row cut off at the bottom — and one more
    // again when the top row is part-way up, for the one cut off there.
    let rows = (grid.height / view.lane_height).ceil() as usize + 2;
    let top = view.top_lane.min(lane_count.saturating_sub(1));
    top..(top + rows).min(lane_count)
}

/// The `top_lane` that brings `lane` into view, leaving the scroll exactly
/// where it is when that lane is already on screen.
///
/// The arrangement's answer to [`crate::canvas::scroll_to_show`], and it
/// exists for the same reason the rack's does: something has just been added
/// to the **end** of a list, and a list scrolled away from what you just made
/// is a gesture that looks like it did nothing. An imported sound arrives on a
/// lane past the bottom of the stack (`fontelle_model::AddAudioClip`), so in
/// any project with a screenful of lanes that is exactly where it lands.
///
/// Whole rows only: a lane brought half into view at the bottom edge is a clip
/// you still cannot read.
pub fn lane_scroll_to_show(view: &TimelineView, grid: Rect, lane: usize) -> usize {
    if view.lane_height <= 0.0 || grid.height < view.lane_height {
        return view.top_lane;
    }
    let rows = (grid.height / view.lane_height).floor().max(1.0) as usize;
    if lane < view.top_lane {
        lane
    } else if lane >= view.top_lane + rows {
        lane + 1 - rows
    } else {
        view.top_lane
    }
}

/// The row a sound with **no position of its own** should arrive on: the
/// middle of the rows that are on screen.
///
/// > *"if i wasnt dragging however and imported some other way it should go
/// > on a new lane added in between the lane in the middlemost of your
/// > arrangement screen that way its cleanly visible for you."*
///
/// A recording, a double-click in the Import tab and a `.mid` all used to go
/// past the foot of the stack, which in any project with a screenful of rows
/// is under everything — the report above. This is the index the window
/// hands the host for those (`StudioHost::set_arrival_row`), and
/// `fontelle_model::AddAudioClip::at_row` is what puts the row there.
///
/// The rows counted are the ones actually showing, `top_lane` up to whichever
/// comes first of the grid's foot and the stack's; an odd count rounds
/// towards the foot, so the new row goes *under* the middle one. A grid with
/// no height, or a stack the scroll has run past, still answers with an index
/// inside `0..=lanes` — the model would clamp anything else, but a question
/// that can be answered here should be.
pub fn arrival_row(view: &TimelineView, grid: Rect, lanes: usize) -> usize {
    let top = view.top_lane.min(lanes);
    let showing = if view.lane_height > 0.0 && grid.height >= view.lane_height {
        (grid.height / view.lane_height).floor() as usize
    } else {
        lanes
    };
    let count = showing.min(lanes - top);
    top + count.div_ceil(2)
}

/// The block a clip draws as.
///
/// Always at least a pixel wide, for the same reason a note is: a clip too
/// short to see is still a clip, and one that vanishes cannot be clicked to
/// find out why.
/// Where a line drawn from `from` to `to` cuts the clips it crosses.
///
/// The arrangement's half of [`crate::canvas::slice_cuts`], and the same rule:
/// **a clip is cut where the line crosses the middle of its own row**, and only
/// if that lands strictly inside the clip. What follows from it is what makes
/// the gesture worth having — a diagonal stroke cuts four rows at four
/// different bars, and a line drawn *along* a row never crosses its middle and
/// so cuts nothing, rather than cutting somewhere nobody aimed at.
///
/// The cut is **snapped**, unlike the roll's, because a clip boundary half a
/// beat off the bar is a boundary somebody has to nudge before they can use it
/// — and a cut snapped out of its own clip lands on the edge, where it is
/// refused, which is the honest answer to "you aimed at a bar this clip does
/// not cover".
pub fn clip_cuts(
    view: &TimelineView,
    grid: Rect,
    clips: &[ClipInfo],
    from: (f32, f32),
    to: (f32, f32),
    snap: SnapDivision,
    meter: &MeterView,
) -> Vec<(ClipId, Tick)> {
    let mut cuts = Vec::new();
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    // A press with no drag is somebody putting the pointer down, not a cut.
    if dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON {
        return cuts;
    }
    if dy.abs() < f32::EPSILON {
        return cuts; // drawn along the rows: it crosses none of their middles
    }

    for clip in clips {
        let row = lane_to_y(view, grid, clip.lane) + view.lane_height / 2.0;
        let along = (row - from.1) / dy;
        if !(0.0..=1.0).contains(&along) {
            continue; // the row is beyond one end of the stroke
        }
        let x = from.0 + dx * along;
        let at = meter.snap(timeline_x_to_tick(view, grid, x), snap);
        if at <= clip.start || at >= clip.start + clip.length {
            continue;
        }
        cuts.push((clip.id, at));
    }
    cuts
}

/// **Where the blade will actually cut**, as a mark per cut.
///
/// > *"it is displaying the actual visuals of the tool from the exact pixel of
/// > where I'm clicking and dragging my mouse instead of actually displaying
/// > it rounded to the grid that it's going to cut the actual clip at."*
///
/// The stroke and the cut are two different things and always were: a cut
/// snaps to the arrangement's grid, per clip, in [`clip_cuts`]. Drawing the
/// stroke was drawing the gesture rather than its consequence, so a line
/// aimed a third of a beat late looked like a cut a third of a beat late and
/// landed on the beat.
///
/// This is the consequence: it asks [`clip_cuts`] the same question the
/// release will ask, and turns each answer into a rectangle across that clip's
/// own row. **The same call**, so the two cannot drift apart — a preview
/// computed from a second copy of the snapping rule is a preview that is right
/// until somebody edits one of them.
pub fn slice_marks(
    view: &TimelineView,
    grid: Rect,
    clips: &[ClipInfo],
    from: (f32, f32),
    to: (f32, f32),
    snap: SnapDivision,
    meter: &MeterView,
) -> Vec<Rect> {
    /// How wide the mark is. Two pixels: thick enough to see against a clip's
    /// own fill, thin enough that it reads as a *place* rather than as a
    /// region — a cut has no width.
    const WIDTH: f32 = 2.0;
    clip_cuts(view, grid, clips, from, to, snap, meter)
        .into_iter()
        .filter_map(|(id, at)| {
            let clip = clips.iter().find(|clip| clip.id == id)?;
            let x = timeline_tick_to_x(view, grid, at);
            let y = lane_to_y(view, grid, clip.lane);
            Some(Rect::new(x - WIDTH / 2.0, y, WIDTH, view.lane_height).intersection(&grid))
        })
        .filter(|mark| !mark.is_empty())
        .collect()
}

/// Two blocks on one row, and the part of the row they both claim.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipOverlap {
    /// What they share, clipped to the grid — where the stripes go.
    pub area: Rect,
    /// The **later** clip coming in over the overlap, as a polyline across
    /// the content band. Empty unless the two actually crossfade — see
    /// [`clip_overlaps`].
    pub fade_in: Vec<(f32, f32)>,
    /// The **earlier** clip going out over it, crossing the other.
    pub fade_out: Vec<(f32, f32)>,
}

/// Where clips on one row lie over each other, and what that overlap sounds
/// like.
///
/// *"when theyre overlapped, there should be a kind of diagonal stripe
/// pattern on the overlapping part so the user can see what parts are
/// overlapping."* One entry per overlapping **pair**, measured on the same
/// block rectangles the pointer is tested against and clipped to the grid,
/// so the stripes fall exactly where two blocks share pixels. Clips that
/// only touch share nothing: end-to-end is the ordinary shape of a song, and
/// a stripe at every seam would say every song was wrong.
///
/// # The curves
///
/// > *"i do want it to also show the graph line drawn to show the fade on
/// > the overlap as well so it resembles the other fades but just with them
/// > crossing through eachother like how fls displays."*
///
/// Two overlapping **audio** clips crossfade, and the stripes alone say that
/// something happens there without saying what. So the pair carries the two
/// curves as well: the later clip rising, the earlier one falling, crossing
/// at three decibels down apiece.
///
/// They are the player's own envelope rather than a decoration, and the
/// rules are the compiler's (`fontelle_sequencer`), so that what is drawn is
/// what is heard:
///
/// - **Equal power** — a sine against a cosine, the shape
///   `AudioPlacement::auto_gain` applies. Two different recordings blended
///   linearly dip three decibels in the middle.
/// - **Times the clip's own fade**, because both apply: a clip's fades go
///   with it wherever it is put, and the crossfade is about the clip beside
///   it.
/// - Only a clip whose **end** the overlap reaches fades out, so a clip
///   dropped wholly inside another comes in and the outer one carries on.
/// - A muted clip, and anything that is not audio, is placed with no
///   crossfade — and is drawn with none. (A clip on a muted *row* is the one
///   case this cannot see, the same blind spot the waveform and the fade
///   handles have.)
pub fn clip_overlaps(view: &TimelineView, grid: Rect, clips: &[ClipInfo]) -> Vec<ClipOverlap> {
    let mut shared = Vec::new();
    for (i, a) in clips.iter().enumerate() {
        for b in &clips[i + 1..] {
            if a.lane != b.lane {
                continue;
            }
            let from = a.start.max(b.start);
            let to = (a.start + a.length).min(b.start + b.length);
            if to <= from {
                continue;
            }
            let area = clip_rect(view, grid, a)
                .intersection(&clip_rect(view, grid, b))
                .intersection(&grid);
            if area.is_empty() {
                continue;
            }
            // Which one is leaving and which is arriving, tie broken the way
            // the compiler breaks it — by position in the list.
            let (earlier, later) = if a.start <= b.start { (a, b) } else { (b, a) };
            let (mut fade_in, mut fade_out) = (Vec::new(), Vec::new());
            let crossfades = [earlier, later]
                .iter()
                .all(|clip| clip.kind == ClipKind::Audio && !clip.muted);
            if crossfades {
                // Against the **whole** span, not the part on screen: a
                // curve measured from the visible part would slide as the
                // arrangement scrolled. The renderer clips it to `area`.
                let x0 = timeline_tick_to_x(view, grid, from);
                let x1 = timeline_tick_to_x(view, grid, to);
                let (_, content) = clip_bands(clip_rect(view, grid, earlier));
                if content.height > 0.0 && x1 > x0 {
                    let point = |clip: &ClipInfo, t: f32, gain: f32| {
                        let x = x0 + (x1 - x0) * t;
                        // The clip's own fade where this point falls on it —
                        // and nothing at all past its file's end, which is
                        // where an unstretched clip has gone quiet.
                        let block = clip_rect(view, grid, clip);
                        let along = if block.width > 0.0 {
                            (x - block.x) * clip.length as f32 / block.width
                        } else {
                            0.0
                        };
                        let own = content_fraction(clip, along)
                            .map_or(0.0, |t| preview_fade(&clip.audio, t));
                        (x, content.bottom() - content.height * gain * own)
                    };
                    fade_in = (0..=FADE_CURVE_POINTS)
                        .map(|i| {
                            let t = i as f32 / FADE_CURVE_POINTS as f32;
                            point(later, t, (t * std::f32::consts::FRAC_PI_2).sin())
                        })
                        .collect();
                    // Only a clip the overlap carries to its end has a tail
                    // to fade: a clip dropped inside another does not end
                    // here, and neither does the one around it.
                    if earlier.start + earlier.length <= later.start + later.length {
                        fade_out = (0..=FADE_CURVE_POINTS)
                            .map(|i| {
                                let t = i as f32 / FADE_CURVE_POINTS as f32;
                                point(earlier, t, (t * std::f32::consts::FRAC_PI_2).cos())
                            })
                            .collect();
                    }
                }
            }
            shared.push(ClipOverlap {
                area,
                fade_in,
                fade_out,
            });
        }
    }
    shared
}

pub fn clip_rect(view: &TimelineView, grid: Rect, clip: &ClipInfo) -> Rect {
    let x0 = timeline_tick_to_x(view, grid, clip.start);
    let x1 = timeline_tick_to_x(view, grid, clip.start + clip.length);
    Rect::new(
        x0,
        lane_to_y(view, grid, clip.lane),
        (x1 - x0).max(1.0),
        view.lane_height,
    )
}

/// Zooms time about `anchor_x`, so whatever is under the pointer stays under
/// it — [`crate::canvas::zoom_x`]'s counterpart, and the same arithmetic.
pub fn timeline_zoom_x(view: &mut TimelineView, grid: Rect, anchor_x: f32, factor: f32) {
    if view.pixels_per_tick <= 0.0 || !factor.is_finite() || factor <= 0.0 {
        return;
    }
    let offset = f64::from(anchor_x - grid.x);
    let anchor_tick = view.scroll_tick as f64 + offset / f64::from(view.pixels_per_tick);
    view.pixels_per_tick =
        (view.pixels_per_tick * factor).clamp(MIN_TIMELINE_PPT, MAX_TIMELINE_PPT);
    let scroll = anchor_tick - offset / f64::from(view.pixels_per_tick);
    view.scroll_tick = (scroll.round() as Tick).max(0);
}

pub fn timeline_zoom_y(view: &mut TimelineView, factor: f32) {
    if !factor.is_finite() || factor <= 0.0 {
        return;
    }
    view.lane_height = (view.lane_height * factor).clamp(MIN_LANE_ROW, MAX_LANE_ROW);
}

// ---------------------------------------------------------- hit-testing ---

/// Which bit of a clip is under the pointer.
///
/// A note block has a body and a grip. An automation block has those — its
/// body is the caption band across its top — and, under the band, the curve
/// it is for: a point of it, or the bare curve between points. See
/// `canvas::automation_block` for the anatomy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipPart {
    Body,
    RightEdge,
    /// The left edge of an audio block or a part: dragged, it trims the
    /// front in or back out, or stretches a take that follows its block
    /// (`ArrangeEdit::TrimStart`). An automation block has none — its left
    /// edge is its body.
    LeftEdge,
    /// The fade handle at one top corner of an audio block — see
    /// [`fade_anatomy`]. Dragged along the block, it sets how long the fade
    /// at that end is.
    FadeHandle(FadeEnd),
    /// The node at the midpoint of an audio block's fade curve. Dragged up
    /// or down, it bends the fade.
    FadeNode(FadeEnd),
    /// A point of an automation block's curve.
    Point(PointId),
    /// The curve area of an automation block, away from any point, at this
    /// tick **of the clip** (unsnapped) and this value.
    Curve {
        tick: Tick,
        value: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimelineHit {
    Clip(ClipId, ClipPart),
    /// Bare grid. The tick is **unsnapped**, for the reason
    /// [`crate::canvas::RollHit::Empty`] gives.
    Empty {
        tick: Tick,
        lane: usize,
    },
    /// The bar ruler, at this tick — where the time marker is set.
    Ruler(Tick),
    /// A lane's name column.
    Lane(usize),
    Outside,
}

pub fn timeline_hit(
    view: &TimelineView,
    layout: &TimelineLayout,
    clips: &[ClipInfo],
    x: f32,
    y: f32,
) -> TimelineHit {
    if layout.ruler.contains(x, y) {
        // Measured against the *grid*, not the ruler: the ruler runs the whole
        // width of the panel and the grid starts after the header column, so
        // taking the ruler's own x would put every bar line in the wrong place.
        return TimelineHit::Ruler(timeline_x_to_tick(view, layout.grid, x.max(layout.grid.x)));
    }
    if layout.headers.contains(x, y) {
        return TimelineHit::Lane(y_to_lane(view, layout.grid, y));
    }
    if !layout.grid.contains(x, y) {
        return TimelineHit::Outside;
    }

    // Last match wins: later clips are drawn over earlier ones, so the one on
    // top is the one that was clicked.
    let mut found = None;
    for clip in clips {
        let block = clip_rect(view, layout.grid, clip);
        if !block.contains(x, y) {
            continue;
        }
        let handle = clip_grip(block);
        // An audio block's fade handles and nodes come before its grip: the
        // out handle shares the top-right corner with the grip, and a corner
        // that always meant "resize" would leave no way to fade out.
        let fade = fade_anatomy(block, clip).and_then(|anatomy| {
            if anatomy.node_in.is_some_and(|node| node.contains(x, y)) {
                Some(ClipPart::FadeNode(FadeEnd::In))
            } else if anatomy.node_out.is_some_and(|node| node.contains(x, y)) {
                Some(ClipPart::FadeNode(FadeEnd::Out))
            } else if anatomy.handle_in.contains(x, y) {
                Some(ClipPart::FadeHandle(FadeEnd::In))
            } else if anatomy.handle_out.contains(x, y) {
                Some(ClipPart::FadeHandle(FadeEnd::Out))
            } else {
                None
            }
        });
        let part = if let Some(part) = fade {
            part
        } else if x >= block.right() - handle {
            ClipPart::RightEdge
        } else if has_front_grip(clip) && x <= block.x + handle {
            ClipPart::LeftEdge
        } else if clip.kind == ClipKind::Automation {
            automation_part(block, clip, x, y)
        } else {
            ClipPart::Body
        };
        found = Some(TimelineHit::Clip(clip.id, part));
    }
    found.unwrap_or(TimelineHit::Empty {
        tick: timeline_x_to_tick(view, layout.grid, x),
        lane: y_to_lane(view, layout.grid, y),
    })
}

/// What the Stretch chip says: its own name while it is off and while it
/// keeps the pitch, and "Resample" when an edge drag will move the pitch.
pub fn stretch_caption(mode: ClipStretch) -> &'static str {
    match mode {
        ClipStretch::Off | ClipStretch::Stretch | ClipStretch::IgnoreTempo => {
            TimelineControl::Stretch.label()
        }
        ClipStretch::Resample => ClipStretch::Resample.label(),
    }
}

/// Whether a block's left edge is a grip: audio, whose front trims or
/// stretches, and parts, whose front trims with their notes kept in place
/// (Ty, 2026-12-04: *"make it so you can do the same from the left as
/// well"*). An automation block's left edge stays its body.
fn has_front_grip(clip: &ClipInfo) -> bool {
    matches!(clip.kind, ClipKind::Audio | ClipKind::Notes)
}

/// How far past a clip's edge the pointer may be and still take hold of it.
///
/// > *"im finding it kind of hard to grab the edges of clips to size them."*
///
/// The grip was only the [`clip_grip`] inside the block — seven pixels, a
/// third of a narrow one, less the fade handle's corner on audio — so a
/// press a hair past the edge landed on empty grid. The edge is a line, and
/// a line is grabbed from either side of it.
pub const EDGE_REACH_PX: f32 = 6.0;

/// [`timeline_hit`] for a **left press** and the cursor it promises: bare
/// grid within [`EDGE_REACH_PX`] of a clip's resizable edge, in that clip's
/// row, is that edge. The nearer edge wins where two are in reach.
///
/// Only the left button and the pointer ask this. The eraser, the menus and
/// the drop targets keep the plain answer — a right-click beside a clip must
/// not rub it out.
pub fn timeline_grab(
    view: &TimelineView,
    layout: &TimelineLayout,
    clips: &[ClipInfo],
    x: f32,
    y: f32,
) -> TimelineHit {
    let hit = timeline_hit(view, layout, clips, x, y);
    if !matches!(hit, TimelineHit::Empty { .. }) {
        return hit;
    }
    let mut best: Option<(f32, ClipId, ClipPart)> = None;
    for clip in clips {
        let block = clip_rect(view, layout.grid, clip);
        if y < block.y || y >= block.bottom() {
            continue;
        }
        let mut consider = |distance: f32, part: ClipPart| {
            if (0.0..=EDGE_REACH_PX).contains(&distance)
                && best.is_none_or(|(nearest, _, _)| distance <= nearest)
            {
                best = Some((distance, clip.id, part));
            }
        };
        consider(x - block.right(), ClipPart::RightEdge);
        if has_front_grip(clip) {
            consider(block.x - x, ClipPart::LeftEdge);
        }
    }
    match best {
        Some((_, id, part)) => TimelineHit::Clip(id, part),
        None => hit,
    }
}

/// What is under `(x, y)` inside an automation block, the grip aside.
///
/// The band is the block; a handle is its point — the last one first, since
/// points drawn later sit on top; and anything else under the band is the
/// curve, reported with the tick and value the pointer is at so a press can
/// make a point there.
fn automation_part(block: Rect, clip: &ClipInfo, x: f32, y: f32) -> ClipPart {
    let anatomy = automation_block(block, clip);
    if anatomy.header.contains(x, y) {
        return ClipPart::Body;
    }
    if let Some((id, _)) = anatomy
        .handles
        .iter()
        .rev()
        .find(|(_, rect)| rect.contains(x, y))
    {
        return ClipPart::Point(*id);
    }
    ClipPart::Curve {
        tick: block_tick_at(anatomy.area, clip.length, x),
        value: block_value_at(anatomy.area, y),
    }
}

// ----------------------------------------------------- time selection ---

/// The stretch of time a right-drag along a ruler selects, on the grid.
///
/// *"right click and drag on the time bar to loop a time section you are
/// editing either in the piano roll or arrangement."* One function for both
/// rulers: `anchor` is where the button went down and `to` is where the
/// pointer is now, both unsnapped; the answer is both ends on the grid, in
/// order, never before the song. A drag whose ends land on the same line is
/// a click, and a click **clears** the selection — `None` — which is what
/// makes the same button both make and unmake a loop.
pub fn time_selection(
    anchor: Tick,
    to: Tick,
    snap: SnapDivision,
    meter: &MeterView,
) -> Option<(Tick, Tick)> {
    let a = meter.snap(anchor.max(0), snap);
    let b = meter.snap(to.max(0), snap);
    let (from, to) = (a.min(b), a.max(b));
    (to > from).then_some((from, to))
}

// -------------------------------------------------------------- editing ---

/// What the arrangement wants done to the document.
///
/// Values, not commands, for the reason [`crate::canvas::RollEdit`] gives.
#[derive(Debug, Clone, PartialEq)]
pub enum ArrangeEdit {
    /// Deltas, **relative to the previous step of the same drag** — which is
    /// what `MoveClip` takes and what lets `merge_with` coalesce a drag into
    /// one history entry.
    Move {
        ids: Vec<ClipId>,
        tick_delta: Tick,
        lane_delta: i32,
    },
    Resize {
        ids: Vec<ClipId>,
        tick_delta: Tick,
    },
    /// The first step of a **Shift**-drag on the right-hand edge: every clip
    /// in `ids` grows by `tick_delta`, and `loops[i]` is the period `ids[i]`
    /// starts looping at first — its own length — or `None` for a clip that
    /// already loops and keeps its loop. The steps after it are plain
    /// [`Resize`](Self::Resize)s of the same `ids`, and the host folds them
    /// all into one undo.
    ResizeLooping {
        ids: Vec<ClipId>,
        tick_delta: Tick,
        loops: Vec<Option<Tick>>,
    },
    Duplicate {
        ids: Vec<ClipId>,
        tick_offset: Tick,
    },
    Remove(Vec<ClipId>),
    SetMuted {
        ids: Vec<ClipId>,
        muted: bool,
    },
    /// Keep these clips, so a later [`Paste`](Self::Paste) can put them down
    /// again.
    ///
    /// The clips themselves are **the host's** to hold, not this canvas's. A
    /// [`ClipInfo`] is a flattened view for drawing — no notes, no channel —
    /// so a canvas holding copied clips would be holding something INVARIANT 2
    /// says it may not see. It is also what makes cut work: paste has to put
    /// something down after the clip it copied from has been deleted.
    Copy(Vec<ClipId>),
    /// Put whatever was copied down, earliest clip at `at`.
    Paste {
        at: Tick,
    },
    /// Make a clip on `lane`, starting at `start` — the draw tool.
    ///
    /// The one thing the arrangement could not do: it could move, resize,
    /// duplicate, delete, copy, cut, paste, mute and loop clips, and a press
    /// on empty grid always started a marquee. What channel the clip plays and
    /// how long it is are the host's to decide — a canvas may not see a
    /// `Project` (INVARIANT 2), and "the channel already on this lane" is a
    /// question only the document can answer.
    Add {
        lane: usize,
        start: Tick,
    },
    /// A copy of `source` — whatever kind of clip it is, notes and settings
    /// and all — put down on `lane` at `start`.
    ///
    /// *"to create a copy of your last selected item its shift + click."* The
    /// host copies; the canvas only says which and where, because it cannot
    /// see what a clip holds (INVARIANT 2).
    Stamp {
        source: ClipId,
        lane: usize,
        start: Tick,
    },
    /// One step of a **paint stroke**: a copy of `source` — or, with nothing
    /// in hand, what the double-click draws (a blank bar on the rack's
    /// selection, or a place for the prefab picked on the prefab tab) — on
    /// `lane` at `start`.
    ///
    /// Its own edit rather than a run of [`Stamp`](Self::Stamp)s and
    /// [`Add`](Self::Add)s because a stroke is **one gesture**: the host
    /// folds every step into one undo entry, which a stamp — a gesture of
    /// its own every time — must not do. And a painted copy is not opened
    /// in the roll: a stroke of sixteen hats would otherwise move the roll
    /// sixteen times under the hand.
    Paint {
        source: Option<ClipId>,
        lane: usize,
        start: Tick,
    },
    /// An audio clip's fade at one end, as a **fraction of the block** —
    /// the canvas can see the block and not the file, and the host turns it
    /// into frames (TDD §15.2). Absolute, not a delta: a fade is *how far
    /// the handle was dragged*, which is a position.
    SetFade {
        clip: ClipId,
        end: FadeEnd,
        fraction: f32,
    },
    /// The bend of that fade's curve, −1..1 — see `fontelle_types::Fade`.
    SetFadeTension {
        clip: ClipId,
        end: FadeEnd,
        tension: f32,
    },
    /// The same fade on several audio clips at once — the dragged one and
    /// the rest of the selection (board report #57) — each as its own
    /// fraction, so the fade lasts as long on each.
    SetFades {
        end: FadeEnd,
        fades: Vec<(ClipId, f32)>,
    },
    /// The same bend on several.
    SetFadeTensions {
        end: FadeEnd,
        clips: Vec<ClipId>,
        tension: f32,
    },
    /// Cut each of these clips in two, at the song tick given.
    ///
    /// The arrangement's cut tool. One edit carrying every clip the stroke
    /// crossed, because a line drawn across four rows is **one gesture** and
    /// taking it back should be one press of Ctrl+Z.
    Split {
        cuts: Vec<(ClipId, Tick)>,
    },
    /// Move these audio clips' **fronts** by `tick_delta`, their ends staying
    /// put — the left grip. The take under the rest of the block does not
    /// move; the host stops the edge at the first frame of the take.
    TrimStart {
        ids: Vec<ClipId>,
        tick_delta: Tick,
    },
    /// Make these clips repeat their content every `loop_length` ticks, or
    /// stop them repeating.
    ///
    /// **Not a duplicate.** A duplicate makes new clips with notes of their
    /// own; this is one clip whose one set of notes plays again every period,
    /// so editing bar 1 changes every repeat. See `fontelle_model::Clip`'s
    /// `loop_length`.
    SetLoop {
        ids: Vec<ClipId>,
        loop_length: Option<Tick>,
    },
    /// Put these audio clips in this mode — see [`TimelineControl::Stretch`].
    ///
    /// Sent once, as the first step of an edge drag, and only for the clips
    /// the switch would actually change; a note clip is never named, since
    /// its edge drag has only ever cut. The host writes it to the clip's own
    /// `ClipStretch`, which is what the player reads, so the switch and the
    /// sound cannot disagree.
    SetStretch {
        ids: Vec<ClipId>,
        stretch: ClipStretch,
    },
    /// Put a point on an automation clip's curve, at `tick` **of the clip**.
    ///
    /// The host hands the new point's id back (`Created::points`), and the
    /// drag that made it carries it — see [`Timeline::points_inserted`].
    AddPoint {
        clip: ClipId,
        tick: Tick,
        value: f64,
    },
    /// Deltas, **relative to the previous step of the same drag**, like
    /// [`Move`](Self::Move) and for the same reason.
    MovePoints {
        clip: ClipId,
        ids: Vec<PointId>,
        tick_delta: Tick,
        value_delta: f64,
    },
    RemovePoints {
        clip: ClipId,
        ids: Vec<PointId>,
    },
    /// The shape of the segment after each of these points.
    SetPointCurve {
        clip: ClipId,
        ids: Vec<PointId>,
        curve: fontelle_model::CurveShape,
    },
}

/// How far a point may go before the clip would refuse it, **measured once
/// when the gesture started** — [`MoveLimits`]'s reason exactly.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct PointLimits {
    min_tick: Tick,
    max_tick: Tick,
    min_value: f64,
    max_value: f64,
}

impl PointLimits {
    fn of(clip: &ClipInfo, selection: &[PointId]) -> Self {
        let mut limits = Self {
            min_tick: Tick::MIN,
            max_tick: Tick::MAX,
            min_value: f64::MIN,
            max_value: f64::MAX,
        };
        for point in clip.curve.iter().filter(|p| selection.contains(&p.id)) {
            limits.min_tick = limits.min_tick.max(-point.tick);
            limits.max_tick = limits.max_tick.min(clip.length - point.tick);
            limits.min_value = limits.min_value.max(-point.value);
            limits.max_value = limits.max_value.min(1.0 - point.value);
        }
        limits
    }

    /// For a point that has just been made at `(tick, value)` and is not yet
    /// in anybody's list.
    fn at(clip: &ClipInfo, tick: Tick, value: f64) -> Self {
        Self {
            min_tick: -tick,
            max_tick: clip.length - tick,
            min_value: -value,
            max_value: 1.0 - value,
        }
    }
}

/// How far a move may go before it would take a clip somewhere the document
/// would refuse, **measured once when the gesture started**.
///
/// The same type and the same reason as the roll's `MoveLimits`: a drag emits
/// deltas relative to its own previous step, so a clamp recomputed from the
/// live clips — which the drag is changing, and which the window refreshes
/// between events — chases the thing it is clamping. The clip reaches bar one,
/// the clamp becomes "cannot move at all", `wanted` snaps to zero against an
/// `applied` of minus four bars, and the clip is asked to jump four bars
/// forward. Then back. See `tests/arrange_gestures.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MoveLimits {
    /// The furthest back in time the selection may go.
    min_tick: Tick,
    /// And the furthest up the lanes.
    min_lane: i32,
}

impl MoveLimits {
    fn of(selection: &[ClipId], clips: &[ClipInfo]) -> Self {
        let mut earliest = Tick::MAX;
        let mut highest = i32::MAX;
        for clip in clips.iter().filter(|c| selection.contains(&c.id)) {
            earliest = earliest.min(clip.start);
            highest = highest.min(clip.lane as i32);
        }
        if earliest == Tick::MAX {
            return Self::default();
        }
        Self {
            min_tick: -earliest,
            min_lane: -highest,
        }
    }
}

/// How near, in pixels, a dragged edge must come to another clip's edge to
/// land exactly on it while the snap is off.
///
/// > *"when i have snapping set to none, its really hard to snap it exactly
/// > to an edge but sometimes i have to do it that way to get the result i
/// > want."*
///
/// In pixels, not ticks, so it is the same reach for the hand at every zoom:
/// zoomed right in it is under a tick and pulls nothing, which is where the
/// visible steps take over. Alt, held, lets go of it — an edge placed a
/// hair *beside* another is still possible.
pub const MAGNET_PX: f32 = 8.0;

/// The edges a snap-off drag measures against, fixed when the drag starts for
/// the reason [`MoveLimits`] is: the clips the drag is moving are changing
/// under it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Magnet {
    /// The dragged edges, where they were when the drag began.
    own: Vec<Tick>,
    /// Every edge of every clip not being dragged.
    targets: Vec<Tick>,
}

impl Magnet {
    fn of(own: Vec<Tick>, selection: &[ClipId], clips: &[ClipInfo]) -> Self {
        let mut targets: Vec<Tick> = clips
            .iter()
            .filter(|clip| !selection.contains(&clip.id))
            .flat_map(|clip| [clip.start, clip.start + clip.length])
            .collect();
        targets.sort_unstable();
        targets.dedup();
        Self { own, targets }
    }

    /// The delta that puts one dragged edge exactly on a target, when one is
    /// within [`MAGNET_PX`] of where `delta` would put it — and that target.
    /// The nearest wins.
    fn pull(&self, delta: Tick, pixels_per_tick: f32) -> Option<(Tick, Tick)> {
        if pixels_per_tick <= 0.0 {
            return None;
        }
        let reach = (MAGNET_PX / pixels_per_tick) as Tick;
        let mut best: Option<(Tick, Tick, Tick)> = None;
        for &edge in &self.own {
            let at = edge + delta;
            let from = self.targets.partition_point(|&t| t < at - reach);
            for &target in self.targets[from..]
                .iter()
                .take_while(|&&t| t <= at + reach)
            {
                let distance = (target - at).abs();
                if best.is_none_or(|(nearest, _, _)| distance < nearest) {
                    best = Some((distance, target - edge, target));
                }
            }
        }
        best.map(|(_, delta, target)| (delta, target))
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Gesture {
    None,
    /// The cut tool, drawing its line. Like the roll's, and for the same
    /// reason: the cut lands on **release**, because a line half-drawn is not
    /// a cut.
    Slicing {
        from: (f32, f32),
        to: (f32, f32),
    },
    Moving {
        applied_tick: Tick,
        applied_lane: i32,
        /// Where the grabbed clip started: what lands on the grid. The
        /// selection moves so that **this** sits on a line, and every other
        /// clip keeps its distance from it.
        anchor: Tick,
        limits: MoveLimits,
    },
    Resizing {
        applied_tick: Tick,
        /// Where the grabbed clip ended: what lands on the grid.
        anchor: Tick,
        /// The shortest clip in the selection when the gesture started — same
        /// reason as [`MoveLimits`].
        shortest: Tick,
        /// Shift was held when the grip was taken, so this drag is making the
        /// clip **loop** rather than merely making it longer.
        ///
        /// Decided at the press and kept, not read live: a modifier let go
        /// halfway through a drag must not turn a loop back into a stretch
        /// under the pointer. The same rule the roll's gestures follow.
        looping: bool,
        /// The period each selected clip starts looping at, in the
        /// selection's order — its length **when the drag started** — or
        /// `None` for one that already loops and keeps its loop. Kept for the
        /// same reason `shortest` is: the drag is changing the clips it would
        /// otherwise be reading. See [`Timeline::loop_periods`].
        periods: Vec<Option<Tick>>,
        /// The Stretch switch as it was at the press, kept for the reason
        /// `looping` is: flipped halfway through a drag, it must not change
        /// what the drag has been doing.
        stretch: ClipStretch,
    },
    /// The left grip of the clips in the selection — audio and parts.
    TrimmingStart {
        applied_tick: Tick,
        /// The Stretch switch at the press: on its first step a plain take
        /// is given this mode, as the right edge gives it.
        stretch: ClipStretch,
        /// Where the grabbed clip started: what lands on the grid.
        anchor: Tick,
        /// The furthest left the fronts may go: the song's start under the
        /// earliest of them.
        earliest: Tick,
        /// The shortest of them when the drag began, which is how far right
        /// the fronts may go before a block is less than a snap long.
        shortest: Tick,
    },
    /// A selection box. The first corner is **on the song**, in ticks and
    /// lanes, so an edge scroll carries the music past it rather than
    /// carrying it along — the roll's reason (its `Gesture::Marquee`). The
    /// other is the pointer held inside `grid`.
    Marquee {
        anchor: (f64, f32),
        to: (f32, f32),
        grid: Rect,
    },
    /// A fade handle, carried along the block. What has been asked for so
    /// far, so a stationary pointer asks for nothing new.
    Fading {
        clip: ClipId,
        end: FadeEnd,
        /// The other audio clips selected with it, which take the same fade.
        others: Vec<ClipId>,
        applied: Option<f32>,
        /// How far right of the fade's end the press landed, in points —
        /// so the drag is **relative**: the end moves by the distance the
        /// pointer moves, and a handle grabbed by its edge does not jump
        /// under the finger on the first move. *"feels a little janky"*
        /// was, in part, that jump.
        grab: f32,
    },
    /// A fade's node, carried up or down the content band.
    Bending {
        clip: ClipId,
        end: FadeEnd,
        others: Vec<ClipId>,
        applied: Option<f32>,
        /// How far below the node's centre the press landed, for the
        /// reason `Fading::grab` gives.
        grab: f32,
    },
    /// Points on an automation block's curve, carried. **Relative**, like a
    /// note drag and for the same reason: several can move at once and they
    /// have to keep their shape.
    MovingPoints {
        clip: ClipId,
        /// The clip tick and the value under the pointer when it was pressed.
        origin_tick: Tick,
        origin_value: f64,
        applied_tick: Tick,
        applied_value: f64,
        limits: PointLimits,
        /// The press made the point and the host has not yet said which
        /// point it made. Nothing moves until it does.
        pending: bool,
    },
    /// Rubbing clips out: the right button held down. Stateless, for the same
    /// reason the roll's `Erasing` is — it asks the current clips what is
    /// under the pointer, so one already removed is simply not found again.
    Erasing,
    /// The brush, laying copies along a row. See [`TimelineTool::Paint`].
    Painting {
        /// What each copy is of — `None` asks the host for a blank.
        source: Option<ClipId>,
        /// The row the press was on, which the stroke stays on unless Shift
        /// is held.
        row: usize,
        /// Where the stroke's copies line up from, and how far apart they
        /// are: the first copy's start and the clip's length. A copy goes
        /// at `anchor + k * period`, so a stroke lays clips end to end on
        /// the grid it began on.
        anchor: Tick,
        period: Tick,
        /// The row and the `k` the pointer was last over, so a jump fills
        /// what it skipped.
        last: (usize, i64),
        /// What this stroke has asked for, row, start and length. The host
        /// has put them down by the next step, but the canvas does not count
        /// on the window re-reading the clips between two pointer events.
        painted: Vec<(usize, Tick, Tick)>,
    },
}

/// What a press on empty grid means.
///
/// FL Studio's two, and the roll next door already works this way — so it is
/// one idea rather than two. **Draw is the default**, because the first thing
/// anybody wants from an empty arrangement is a clip, and a marquee over
/// nothing selects nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimelineTool {
    /// A double-click on empty grid makes a clip and a Shift+press puts down
    /// a copy of the clip in hand; a plain press only lets go of the
    /// selection. See `Timeline::press`.
    #[default]
    Draw,
    /// **Paint**: press and drag along a row to lay copies of the clip in
    /// hand end to end — FL's playlist paint tool. Ty: *"no brush tool in
    /// the arrangement."*
    ///
    /// Locked to the row the press was on, the way the roll's brush is,
    /// unless Shift is held. A press on a clip takes that clip in hand and
    /// paints on from it. The right button erases, as with every tool.
    Paint,
    /// A press on empty grid marquees.
    Select,
    /// **Cut**: a press on a clip divides it where you pressed.
    ///
    /// FL Studio's, and the same key (`C`) the piano roll's slice tool has —
    /// which is what somebody using the studio reached for and did not find:
    /// *"theres no tool for cutting up clips in the arrangement right now
    /// (should be c key)."*
    Slice,
}

/// The arrangement's own state: where it is looking, what is selected, what the
/// mouse is doing.
pub struct Timeline {
    pub view: TimelineView,
    /// The song's meter, which every snap, step and copy here is measured
    /// in (`set_meter`): a bar as long as the signature it is in.
    meter: MeterView,
    tool: TimelineTool,
    /// The Stretch switch — see [`TimelineControl::Stretch`]: what an edge
    /// drag gives a take that does not stretch yet. Off until it is pressed.
    stretch: ClipStretch,
    selection: Vec<ClipId>,
    gesture: Gesture,
    /// What is held down. The window pushes these in rather than the canvas
    /// asking, because only the window sees a `ModifiersChanged` — the same
    /// shape `PianoRoll::set_modifiers` has.
    modifiers: Modifiers,
    /// Where the pointer was when the gesture started, in document units.
    origin: (Tick, usize),
    /// A clip the canvas wants the roll to open, waiting to be collected.
    ///
    /// Handed over rather than acted on, because opening a clip is the
    /// *document's* business (it changes which channel is selected) and this
    /// canvas may not touch the document (INVARIANT 2).
    open: Option<ClipId>,
    /// The selected points of an automation block, and whose they are.
    ///
    /// One clip's at a time: a point selection spanning two clips is two
    /// curves moved by one drag, which nobody asks for and nothing draws.
    point_clip: Option<ClipId>,
    point_selection: Vec<PointId>,
    /// A point the right button asked about, waiting to be collected — the
    /// same handshake `open` is, for the same reason: the menu is the
    /// window's.
    point_menu: Option<(ClipId, PointId)>,
    /// **The clip in hand**: the last one chosen, of any kind, which is what
    /// a Shift+press on empty grid puts a copy of down. Outlives the
    /// selection — Escape drops the selection and keeps this, the way FL
    /// keeps the pattern you picked after you click away from it. See
    /// [`ArrangeEdit::Stamp`].
    stamp: Option<ClipId>,
    /// The last press asked for a stamp, and the copy it makes is not known
    /// yet. `clips_inserted` makes the copy the thing in hand.
    stamp_pending: bool,
    /// The press was on the clip that was **already open**, and nothing has
    /// moved since: if the button comes up like this it was a click, and a
    /// second click on the open clip steps the rack to the next instrument
    /// playing in it (`take_cycle`).
    cycle_pending: Option<ClipId>,
    /// A click on the open clip, waiting for the window to collect it — the
    /// handshake `open` is.
    cycle: Option<ClipId>,
    /// Where the last press landed, in points — what says a click from a
    /// drag.
    pressed_at: (f32, f32),
    /// The edges a snap-off drag may land on, taken when it started — see
    /// [`Magnet`].
    magnet: Magnet,
    /// The edge the drag in hand is sitting on because of it, for the guide
    /// line the window draws.
    magnet_at: Option<Tick>,
}

impl Timeline {
    /// The song's meter, as the window last read it.
    pub fn set_meter(&mut self, meter: fontelle_types::Meter) {
        self.meter = MeterView::song(meter);
    }

    pub fn meter(&self) -> &MeterView {
        &self.meter
    }

    /// `tick` on the arrangement's grid, never before the song.
    pub fn snapped(&self, tick: Tick) -> Tick {
        self.meter.snap(tick, self.view.snap)
    }

    /// How far a drag that has moved `raw` ticks from its press moves what it
    /// holds, so that `anchor` — the grabbed clip's edge — lands on the grid:
    /// a bar of whatever signature it lands in. With the snap off, the
    /// magnet's.
    fn landed(&mut self, anchor: Tick, raw: Tick) -> Tick {
        if super::grid_step(self.view.snap).is_some() {
            self.meter.snap(anchor + raw, self.view.snap) - anchor
        } else {
            self.magnetised(raw)
        }
    }

    pub fn new(view: TimelineView) -> Self {
        Self {
            view,
            meter: MeterView::default(),
            tool: TimelineTool::default(),
            stretch: ClipStretch::Off,
            selection: Vec::new(),
            gesture: Gesture::None,
            modifiers: Modifiers::default(),
            origin: (0, 0),
            open: None,
            point_clip: None,
            point_selection: Vec::new(),
            point_menu: None,
            stamp: None,
            stamp_pending: false,
            cycle_pending: None,
            cycle: None,
            pressed_at: (0.0, 0.0),
            magnet: Magnet::default(),
            magnet_at: None,
        }
    }

    /// The clip a Shift+press on empty grid would copy, if any.
    pub fn stamp_source(&self) -> Option<ClipId> {
        self.stamp
    }

    /// The audio clips a fade on `id` carries to: the rest of the
    /// selection when `id` is in it — so a fade on one of several selected
    /// takes fades them all (board report #57) — and none otherwise, when
    /// `id` becomes the selection on its own.
    fn fade_partners(&mut self, id: ClipId, clips: &[ClipInfo]) -> Vec<ClipId> {
        if !self.selection.contains(&id) {
            self.selection = vec![id];
            return Vec::new();
        }
        self.selection
            .iter()
            .copied()
            .filter(|other| *other != id)
            .filter(|other| {
                clips
                    .iter()
                    .any(|c| c.id == *other && c.kind == crate::document::ClipKind::Audio)
            })
            .collect()
    }

    pub fn selection(&self) -> &[ClipId] {
        &self.selection
    }

    pub fn select(&mut self, ids: Vec<ClipId>) {
        self.selection = ids;
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
        self.clear_point_selection();
    }

    /// The selected points of an automation block, if any are.
    pub fn point_selection(&self) -> &[PointId] {
        &self.point_selection
    }

    /// Which block those points belong to.
    pub fn point_clip(&self) -> Option<ClipId> {
        self.point_clip
    }

    fn clear_point_selection(&mut self) {
        self.point_selection.clear();
        self.point_clip = None;
    }

    /// The points a press on a curve just made, as the host reports them —
    /// they become the point selection, and the drag in progress carries
    /// them. The same handshake `PianoRoll::note_added` has.
    pub fn points_inserted(&mut self, clip: ClipId, ids: Vec<PointId>) {
        if ids.is_empty() {
            return;
        }
        self.point_clip = Some(clip);
        self.point_selection = ids;
        if let Gesture::MovingPoints {
            clip: gesture_clip,
            pending,
            ..
        } = &mut self.gesture
            && *gesture_clip == clip
        {
            *pending = false;
        }
    }

    /// The point the right button asked about, once.
    pub fn take_point_menu(&mut self) -> Option<(ClipId, PointId)> {
        self.point_menu.take()
    }

    /// Gives the selected points a shape.
    pub fn set_point_curve(&mut self, curve: fontelle_model::CurveShape) -> Vec<ArrangeEdit> {
        match self.point_clip {
            Some(clip) if !self.point_selection.is_empty() => vec![ArrangeEdit::SetPointCurve {
                clip,
                ids: self.point_selection.clone(),
                curve,
            }],
            _ => Vec::new(),
        }
    }

    /// What `Delete` does while points are selected: takes them off their
    /// curve, and leaves the clip alone.
    pub fn delete_points(&mut self) -> Vec<ArrangeEdit> {
        let Some(clip) = self.point_clip else {
            return Vec::new();
        };
        if self.point_selection.is_empty() {
            return Vec::new();
        }
        let ids = std::mem::take(&mut self.point_selection);
        self.point_clip = None;
        vec![ArrangeEdit::RemovePoints { clip, ids }]
    }

    /// One step of an erase: whatever `hit` found, gone. Shared by the press
    /// and the drag so the rule is written once.
    fn erase_at(&mut self, hit: TimelineHit) -> Vec<ArrangeEdit> {
        match hit {
            TimelineHit::Clip(id, _) => {
                self.selection.retain(|s| *s != id);
                vec![ArrangeEdit::Remove(vec![id])]
            }
            _ => Vec::new(),
        }
    }

    /// The clip the arrangement wants opened in the roll, once.
    pub fn take_open(&mut self) -> Option<ClipId> {
        self.open.take()
    }

    /// The selection box being dragged, for drawing.
    pub fn marquee(&self) -> Option<Rect> {
        match self.gesture {
            Gesture::Marquee { anchor, to, grid } => {
                Some(box_between(song_pixel(&self.view, grid, anchor), to))
            }
            _ => None,
        }
    }

    /// The cut tool's line, while it is being drawn, so the canvas can show
    /// where the blade is going. A stroke you cannot see is one you aim twice.
    /// Whether the gesture in progress paints something the document does not
    /// know about — the arrangement's half of
    /// [`PianoRoll::draws_overlay`](crate::canvas::PianoRoll::draws_overlay),
    /// and it had the same invisible-cut-tool bug for the same reason.
    pub fn draws_overlay(&self) -> bool {
        matches!(
            self.gesture,
            Gesture::Marquee { .. } | Gesture::Slicing { .. }
        )
    }

    pub fn slice_line(&self) -> Option<((f32, f32), (f32, f32))> {
        match self.gesture {
            Gesture::Slicing { from, to } => Some((from, to)),
            _ => None,
        }
    }

    pub fn press(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        layout: &TimelineLayout,
        clips: &[ClipInfo],
    ) -> Vec<ArrangeEdit> {
        self.magnet = Magnet::default();
        self.magnet_at = None;
        self.cycle_pending = None;
        self.pressed_at = (x, y);
        let hit = if button == MouseButton::Left {
            timeline_grab(&self.view, layout, clips, x, y)
        } else {
            timeline_hit(&self.view, layout, clips, x, y)
        };

        // Right-click deletes, as it does in the roll — and keeps deleting
        // while the button is down. Note what it deliberately does *not* do:
        // set `self.open`. A clip being rubbed out is not a clip being opened
        // for editing, and a sweep across a row would otherwise leave the
        // piano roll showing the last thing it destroyed.
        //
        // Inside an automation block's curve the right button is a question,
        // not an eraser: on a point it asks for that point's menu, and on the
        // bare curve it does nothing at all — the pointer being two pixels
        // off a point must not cost the whole clip.
        if button == MouseButton::Right {
            match hit {
                TimelineHit::Clip(clip, ClipPart::Point(id)) => {
                    self.point_clip = Some(clip);
                    if !self.point_selection.contains(&id) {
                        self.point_selection = vec![id];
                    }
                    self.point_menu = Some((clip, id));
                    self.gesture = Gesture::None;
                    return Vec::new();
                }
                TimelineHit::Clip(_, ClipPart::Curve { .. }) => {
                    self.gesture = Gesture::None;
                    return Vec::new();
                }
                _ => {}
            }
            self.gesture = Gesture::Erasing;
            return self.erase_at(hit);
        }

        // The cut tool draws a line, and it draws it over **anything** — the
        // same rule the roll's has, and the same reason: it is the one tool
        // whose press does not care what is under it.
        if self.tool == TimelineTool::Slice {
            self.gesture = Gesture::Slicing {
                from: (x, y),
                to: (x, y),
            };
            return Vec::new();
        }

        match hit {
            // A point of an automation block: picked up, to be carried.
            TimelineHit::Clip(id, ClipPart::Point(point)) => {
                self.selection = vec![id];
                self.open = Some(id);
                if self.point_clip != Some(id) || !self.point_selection.contains(&point) {
                    self.point_clip = Some(id);
                    self.point_selection = vec![point];
                }
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    self.gesture = Gesture::None;
                    return Vec::new();
                };
                let block = clip_rect(&self.view, layout.grid, clip);
                let area = automation_block(block, clip).area;
                self.gesture = Gesture::MovingPoints {
                    clip: id,
                    origin_tick: block_tick_at(area, clip.length, x),
                    origin_value: block_value_at(area, y),
                    applied_tick: 0,
                    applied_value: 0.0,
                    limits: PointLimits::of(clip, &self.point_selection),
                    pending: false,
                };
                Vec::new()
            }
            // The bare curve: a point is made where you pressed, on the grid,
            // and the drag that follows carries it — the same handshake
            // drawing a note has.
            TimelineHit::Clip(id, ClipPart::Curve { tick, value }) => {
                self.selection = vec![id];
                self.open = Some(id);
                self.point_clip = Some(id);
                self.point_selection.clear();
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    self.gesture = Gesture::None;
                    return Vec::new();
                };
                let snapped = self
                    .meter
                    .snap_in(clip.start, tick, self.view.snap)
                    .clamp(0, clip.length);
                let block = clip_rect(&self.view, layout.grid, clip);
                let area = automation_block(block, clip).area;
                self.gesture = Gesture::MovingPoints {
                    clip: id,
                    origin_tick: block_tick_at(area, clip.length, x),
                    origin_value: block_value_at(area, y),
                    applied_tick: 0,
                    applied_value: 0.0,
                    limits: PointLimits::at(clip, snapped, value),
                    pending: true,
                };
                vec![ArrangeEdit::AddPoint {
                    clip: id,
                    tick: snapped,
                    value,
                }]
            }
            // A fade handle or node: the fade is what moves, and nothing
            // else — the clip is chosen, not picked up and not opened.
            TimelineHit::Clip(id, ClipPart::FadeHandle(end)) => {
                let others = self.fade_partners(id, clips);
                self.stamp = Some(id);
                self.clear_point_selection();
                // Relative to the fade's end when there is one — the handle
                // is centred on it, and stays centred under the finger. A
                // handle **at rest** sits inside the corner rather than on
                // it, so it is taken hold of absolutely: the fade grows to
                // wherever the pointer goes, which is what the corner is
                // for, and the handle recentres itself on the first move.
                let (grab, applied) =
                    clips
                        .iter()
                        .find(|c| c.id == id)
                        .map_or((0.0, None), |clip| {
                            let fraction = match end {
                                FadeEnd::In => clip.audio.fade_in,
                                FadeEnd::Out => clip.audio.fade_out,
                            }
                            .clamp(0.0, 1.0);
                            let grab = if fraction > 0.0 {
                                x - fade_end_x(clip_rect(&self.view, layout.grid, clip), clip, end)
                            } else {
                                0.0
                            };
                            (grab, Some(fraction))
                        });
                self.gesture = Gesture::Fading {
                    clip: id,
                    end,
                    others,
                    applied,
                    grab,
                };
                Vec::new()
            }
            TimelineHit::Clip(id, ClipPart::FadeNode(end)) => {
                let others = self.fade_partners(id, clips);
                self.stamp = Some(id);
                self.clear_point_selection();
                // Relative to the node's centre, and starting from the bend
                // the fade already has: a press that has not moved asks for
                // nothing, and the node stays under the finger when it does.
                let (grab, applied) = clips
                    .iter()
                    .find(|c| c.id == id)
                    .and_then(|clip| {
                        let anatomy = fade_anatomy(clip_rect(&self.view, layout.grid, clip), clip)?;
                        let (node, tension) = match end {
                            FadeEnd::In => (anatomy.node_in, clip.audio.fade_in_tension),
                            FadeEnd::Out => (anatomy.node_out, clip.audio.fade_out_tension),
                        };
                        let node = node?;
                        Some((y - (node.y + node.height / 2.0), Some(tension)))
                    })
                    .unwrap_or((0.0, None));
                self.gesture = Gesture::Bending {
                    clip: id,
                    end,
                    others,
                    applied,
                    grab,
                };
                Vec::new()
            }
            // The brush on a clip: that clip is the one in hand, and the
            // stroke paints on from it — FL's paint tool, pressed on the
            // pattern you want and dragged out. Ctrl is still the marquee's,
            // and the grips and fades keep their own gestures.
            TimelineHit::Clip(id, ClipPart::Body)
                if self.tool == TimelineTool::Paint && !self.modifiers.ctrl =>
            {
                self.selection = vec![id];
                self.stamp = Some(id);
                self.clear_point_selection();
                self.open = Some(id);
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    self.gesture = Gesture::None;
                    return Vec::new();
                };
                self.gesture = Gesture::Painting {
                    source: Some(id),
                    row: clip.lane,
                    anchor: clip.start,
                    period: clip.length.max(1),
                    last: (clip.lane, 0),
                    painted: Vec::new(),
                };
                Vec::new()
            }
            TimelineHit::Clip(id, part) => {
                if !self.selection.contains(&id) {
                    self.selection = vec![id];
                }
                // The open clip, clicked again: if the button comes up
                // without the clip having moved, that is a request for the
                // next instrument playing in it. *"maybe cycle through?"*
                // Only a plain press on the body of a note clip — a grip, a
                // modifier or another kind of clip is some other gesture.
                if part == ClipPart::Body
                    && !self.modifiers.shift
                    && !self.modifiers.ctrl
                    && clips
                        .iter()
                        .any(|c| c.id == id && c.open && c.kind == ClipKind::Notes)
                {
                    self.cycle_pending = Some(id);
                }
                // Chosen, so it is the thing in hand from here on.
                self.stamp = Some(id);
                // A block picked up is a block, not its points: whatever
                // points were selected — on it or on another — let go.
                self.clear_point_selection();
                // Clicking a clip opens it: the roll and the arrangement are
                // two views of the same piece, and having to find the channel
                // in the rack to edit the clip you just pointed at is the
                // difference between two panels and one workflow.
                self.open = Some(id);
                self.origin = (
                    timeline_x_to_tick(&self.view, layout.grid, x),
                    y_to_lane(&self.view, layout.grid, y),
                );
                let grabbed = clips.iter().find(|c| c.id == id);
                let grabbed_start = grabbed.map_or(self.origin.0, |c| c.start);
                let grabbed_end = grabbed.map_or(self.origin.0, |c| c.start + c.length);
                self.gesture = match part {
                    ClipPart::LeftEdge => {
                        let fronts = self.selected(clips).filter(|clip| has_front_grip(clip));
                        let (earliest, shortest) =
                            fronts.fold((Tick::MAX, Tick::MAX), |(earliest, shortest), clip| {
                                (earliest.min(clip.start), shortest.min(clip.length))
                            });
                        Gesture::TrimmingStart {
                            applied_tick: 0,
                            stretch: self.stretch,
                            anchor: grabbed_start,
                            earliest: if earliest == Tick::MAX { 0 } else { earliest },
                            shortest: if shortest == Tick::MAX { 1 } else { shortest },
                        }
                    }
                    ClipPart::RightEdge => Gesture::Resizing {
                        applied_tick: 0,
                        anchor: grabbed_end,
                        shortest: self.shortest_selected(clips),
                        // Shift on the edge grip means **loop**, and it is
                        // decided here rather than read live: a modifier let
                        // go halfway through a drag must not turn a loop back
                        // into a stretch under the pointer.
                        looping: self.modifiers.shift,
                        periods: self.loop_periods(clips),
                        stretch: self.stretch,
                    },
                    ClipPart::Body
                    | ClipPart::Point(_)
                    | ClipPart::Curve { .. }
                    | ClipPart::FadeHandle(_)
                    | ClipPart::FadeNode(_) => Gesture::Moving {
                        applied_tick: 0,
                        applied_lane: 0,
                        anchor: grabbed_start,
                        limits: MoveLimits::of(&self.selection, clips),
                    },
                };
                // Only with the snap off: on a grid, the grid is where things
                // land, and two answers to "where" would fight.
                if self.view.snap == SnapDivision::None {
                    let own = match &self.gesture {
                        Gesture::Moving { .. } => self
                            .selected(clips)
                            .flat_map(|clip| [clip.start, clip.start + clip.length])
                            .collect(),
                        Gesture::Resizing { .. } => self
                            .selected(clips)
                            .map(|clip| clip.start + clip.length)
                            .collect(),
                        Gesture::TrimmingStart { .. } => self
                            .selected(clips)
                            .filter(|clip| has_front_grip(clip))
                            .map(|clip| clip.start)
                            .collect(),
                        _ => Vec::new(),
                    };
                    self.magnet = Magnet::of(own, &self.selection, clips);
                }
                Vec::new()
            }
            TimelineHit::Empty { tick, lane } => {
                self.selection.clear();
                self.clear_point_selection();
                // Ctrl is the marquee whichever tool is on — the same
                // modifier the roll uses for the same thing, so selecting a
                // few clips does not cost two trips to the toolbar.
                if self.tool == TimelineTool::Select || self.modifiers.ctrl {
                    self.gesture = Gesture::Marquee {
                        anchor: song_point(&self.view, layout.grid, x, y),
                        to: (x, y),
                        grid: layout.grid,
                    };
                    return Vec::new();
                }
                // The brush: the first copy goes down here, and the drag
                // that follows lays the rest. The clip in hand when it is
                // still there; otherwise a blank bar on the rack's selection,
                // which is the host's to make (`ArrangeEdit::Paint`).
                if self.tool == TimelineTool::Paint {
                    let source = self.stamp.filter(|id| clips.iter().any(|c| c.id == *id));
                    let start = self.snapped(tick).max(0);
                    let period = source
                        .and_then(|id| clips.iter().find(|c| c.id == id))
                        .map_or(self.meter.bar_ticks_at(start), |clip| clip.length.max(1));
                    self.gesture = Gesture::Painting {
                        source,
                        row: lane,
                        anchor: start,
                        period,
                        last: (lane, 0),
                        painted: Vec::new(),
                    };
                    return self.paint_cells(lane, 0, 0, clips);
                }
                self.gesture = Gesture::None;
                // **A plain press makes nothing.** *"single clicking in the
                // arrangement no longer makes anything ... that way single
                // click is freed up so it can be used freely for deselecting
                // things without a hassle."* It has already let go of the
                // selection above, and that is the whole of what it does. A
                // blank clip is a double-click (`double_press`); a copy is
                // the Shift+press below.
                if !self.modifiers.shift {
                    return Vec::new();
                }
                // On the grid, not where the pointer was: a clip half a beat
                // off the bar is one somebody has to nudge before they can use
                // it, and the snap is right there in the toolbar saying what
                // it should have been.
                let start = self.snapped(tick).max(0);
                // *"to create a copy of your last selected item its shift +
                // click."* A copy of the clip in hand, when there is one and
                // it is still there. Nothing in hand is nothing to copy, and
                // a press that drew a blank clip instead would be a copy of
                // something you never picked — the double-click is the way to
                // a blank one.
                let Some(source) = self.stamp.filter(|id| clips.iter().any(|c| c.id == *id)) else {
                    return Vec::new();
                };
                self.stamp_pending = true;
                vec![ArrangeEdit::Stamp {
                    source,
                    lane,
                    start,
                }]
            }
            _ => {
                self.gesture = Gesture::None;
                Vec::new()
            }
        }
    }

    /// The second press of a double-click.
    ///
    /// *"we leave creating a new empty clip as double click."* A double-click
    /// on empty grid asks for a blank clip there. Its first press has already
    /// gone through [`press`](Self::press), which on empty grid made nothing
    /// — so there is nothing to take back, and one gesture leaves exactly one
    /// clip behind.
    ///
    /// With Shift held the first press *did* make something — a copy of the
    /// clip in hand — and the second asks for nothing, or two quick
    /// Shift+clicks would put a blank clip on top of the copy.
    ///
    /// Anywhere else — on some other block — it asks for nothing: opening a
    /// block on a double-click is the window's business, and a gesture that
    /// deleted the block under it would be the worst kind of surprise.
    pub fn double_press(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        layout: &TimelineLayout,
        clips: &[ClipInfo],
    ) -> Vec<ArrangeEdit> {
        self.gesture = Gesture::None;
        if button != MouseButton::Left || self.modifiers.shift {
            return Vec::new();
        }
        // The select tool and Ctrl are the marquee, on the second press as on
        // the first: a box being drawn is not a request for a clip.
        if self.tool == TimelineTool::Select || self.modifiers.ctrl {
            return Vec::new();
        }
        match timeline_grab(&self.view, layout, clips, x, y) {
            TimelineHit::Empty { tick, lane } => {
                let start = self.snapped(tick).max(0);
                vec![ArrangeEdit::Add { lane, start }]
            }
            // **A fade's way back.** Double-click on a handle takes the fade
            // off; on a node, straightens its curve. Dragging a handle into
            // the corner by eye used to be the only way to *no fade*, and a
            // bend, once made, could only be unmade by finding the middle
            // of the band again.
            TimelineHit::Clip(id, ClipPart::FadeHandle(end)) => {
                self.selection = vec![id];
                self.stamp = Some(id);
                vec![ArrangeEdit::SetFade {
                    clip: id,
                    end,
                    fraction: 0.0,
                }]
            }
            TimelineHit::Clip(id, ClipPart::FadeNode(end)) => {
                self.selection = vec![id];
                self.stamp = Some(id);
                vec![ArrangeEdit::SetFadeTension {
                    clip: id,
                    end,
                    tension: 0.0,
                }]
            }
            _ => Vec::new(),
        }
    }

    /// Which fade gesture is in hand, if one is — so the window can keep
    /// the cursor it showed over the handle for the whole drag rather than
    /// letting the pointer's travel over the body turn it into a hand.
    pub fn fade_grip(&self) -> Option<FadeGrip> {
        match self.gesture {
            Gesture::Fading { .. } => Some(FadeGrip::Handle),
            Gesture::Bending { .. } => Some(FadeGrip::Node),
            _ => None,
        }
    }

    /// The fade being dragged right now, for the caption the block shows
    /// while it is: which clip and which end. `None` when no fade is in hand.
    pub fn fading(&self) -> Option<(ClipId, FadeEnd)> {
        match self.gesture {
            Gesture::Fading { clip, end, .. } => Some((clip, end)),
            _ => None,
        }
    }

    pub fn drag(
        &mut self,
        x: f32,
        y: f32,
        layout: &TimelineLayout,
        // Read by exactly one gesture, and it is worth saying which. A
        // *move* or *resize* must not look here: its limits are the ones its
        // press measured (see `MoveLimits`), and reaching for the live clips
        // — which the drag is itself changing — is the bug this canvas was
        // fixed for. An **erase** is the opposite case and the reason the
        // parameter was kept: it holds no state, so the live clips are the
        // only thing that can tell it what is still under the pointer.
        clips: &[ClipInfo],
    ) -> Vec<ArrangeEdit> {
        let grid = layout.grid;
        // Clamped for the reason the roll clamps: a drag that strays off the
        // canvas means the nearest cell inside it, not a teleport.
        let (cx, cy) = clamp_to_grid(grid, x, y);
        let tick = timeline_x_to_tick(&self.view, grid, cx);
        let lane = y_to_lane(&self.view, grid, cy);
        // A click is a press that stayed put; travel makes it a drag, and a
        // drag on the open clip is moving it, not asking for an instrument.
        if self.cycle_pending.is_some()
            && ((x - self.pressed_at.0).abs() > CLICK_SLOP_PX
                || (y - self.pressed_at.1).abs() > CLICK_SLOP_PX)
        {
            self.cycle_pending = None;
        }

        match self.gesture.clone() {
            Gesture::None => Vec::new(),

            // On the press's row, unless Shift is held **now**: read live, so
            // a stroke can step onto another row for a fill and come back.
            Gesture::Painting {
                anchor,
                period,
                row,
                last,
                ..
            } => {
                let lane = if self.modifiers.shift { lane } else { row };
                let k = (tick - anchor).div_euclid(period.max(1));
                // Every copy between where the pointer was and where it is —
                // one pointer event can cross several bars zoomed out — but
                // only along one row: a Shift-stroke that changed rows paints
                // where it landed, not a line across the rows between.
                let from = if lane == last.0 { last.1 } else { k };
                self.set_paint_last((lane, k));
                self.paint_cells(lane, from, k, clips)
            }

            // The raw pointer, not the clamped one: an erase dragged off the
            // grid must find nothing rather than rubbing out whatever sits at
            // the edge it slid past. Same rule as the roll's.
            Gesture::Erasing => self.erase_at(timeline_hit(&self.view, layout, clips, x, y)),

            // Clamped, like the roll's: held off the edge the box ends there
            // while the view scrolls the song in under it.
            Gesture::Marquee { anchor, .. } => {
                self.gesture = Gesture::Marquee {
                    anchor,
                    to: (cx, cy),
                    grid,
                };
                Vec::new()
            }

            Gesture::Slicing { from, .. } => {
                self.gesture = Gesture::Slicing { from, to: (x, y) };
                Vec::new()
            }

            // The raw pointer, not the clamped one: a handle dragged past
            // the block's end means the whole block, and one dragged back
            // past the corner means no fade. The block is read live and
            // that is fine — a fade drag does not move the block.
            Gesture::Fading {
                clip: id,
                end,
                others,
                applied,
                grab,
            } => {
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    return Vec::new();
                };
                let block = clip_rect(&self.view, grid, clip);
                if block.width <= 0.0 {
                    return Vec::new();
                }
                // A fraction of the **file**, which is what the host turns
                // into frames — measured the way `fade_anatomy` places the
                // handles, so the handle stays under the pointer: the end
                // is where the pointer is, less where on the handle it was
                // taken hold of.
                let (file_px, file_end) = content_span(block, clip);
                let at = x - grab;
                let raw = match end {
                    FadeEnd::In => (at - block.x) / file_px,
                    FadeEnd::Out => (file_end - at) / file_px,
                };
                let fraction = raw.clamp(0.0, 1.0);
                if applied == Some(fraction) {
                    return Vec::new();
                }
                self.gesture = Gesture::Fading {
                    clip: id,
                    end,
                    others: others.clone(),
                    applied: Some(fraction),
                    grab,
                };
                if others.is_empty() {
                    return vec![ArrangeEdit::SetFade {
                        clip: id,
                        end,
                        fraction,
                    }];
                }
                // The same fade **in time** on every other selected clip:
                // as many points of its block as the dragged one's took.
                let length = fraction * file_px;
                let mut fades = vec![(id, fraction)];
                for other in &others {
                    let Some(clip) = clips.iter().find(|c| c.id == *other) else {
                        continue;
                    };
                    let (px, _) = content_span(clip_rect(&self.view, grid, clip), clip);
                    if px > 0.0 {
                        fades.push((*other, (length / px).clamp(0.0, 1.0)));
                    }
                }
                vec![ArrangeEdit::SetFades { end, fades }]
            }

            // The node's height is the gain wanted at the fade's midpoint,
            // and the tension is whatever puts the curve through it — so the
            // node lands under the pointer rather than near it.
            Gesture::Bending {
                clip: id,
                end,
                others,
                applied,
                grab,
            } => {
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    return Vec::new();
                };
                let (_, content) = clip_bands(clip_rect(&self.view, grid, clip));
                if content.height <= 0.0 {
                    return Vec::new();
                }
                // Where the node's centre is now, not where the pointer is:
                // the difference is where on the node it was taken hold of.
                let gain = ((content.bottom() - (y - grab)) / content.height).clamp(0.0, 1.0);
                let tension = fontelle_types::tension_for_midpoint(gain);
                if applied == Some(tension) {
                    return Vec::new();
                }
                self.gesture = Gesture::Bending {
                    clip: id,
                    end,
                    others: others.clone(),
                    applied: Some(tension),
                    grab,
                };
                if others.is_empty() {
                    return vec![ArrangeEdit::SetFadeTension {
                        clip: id,
                        end,
                        tension,
                    }];
                }
                let mut all = vec![id];
                all.extend(others);
                vec![ArrangeEdit::SetFadeTensions {
                    end,
                    clips: all,
                    tension,
                }]
            }

            Gesture::MovingPoints {
                clip: id,
                origin_tick,
                origin_value,
                applied_tick,
                applied_value,
                limits,
                pending,
            } => {
                if pending || self.point_selection.is_empty() {
                    return Vec::new();
                }
                // The block's geometry is read live and that is fine: a point
                // drag does not move the block. The *points* are not read —
                // their positions are what the drag is changing, and the
                // deltas below are measured against what this gesture has
                // already asked for. See `MoveLimits`.
                let Some(clip) = clips.iter().find(|c| c.id == id) else {
                    return Vec::new();
                };
                let block = clip_rect(&self.view, grid, clip);
                let area = automation_block(block, clip).area;
                // Line to line on the grid of the bar it is in, in the
                // clip's own ticks: the press's line, moved as far as the
                // pointer has, and snapped there.
                let raw = block_tick_at(area, clip.length, cx) - origin_tick;
                let snap = self.view.snap;
                let wanted_tick = if super::grid_step(snap).is_some() {
                    let base = self.meter.snap_in(clip.start, origin_tick, snap);
                    self.meter.snap_in(clip.start, base + raw, snap) - base
                } else {
                    raw
                }
                .clamp(limits.min_tick, limits.max_tick.max(limits.min_tick));
                let wanted_value = (block_value_at(area, cy) - origin_value)
                    .clamp(limits.min_value, limits.max_value.max(limits.min_value));
                let d_tick = wanted_tick - applied_tick;
                let d_value = wanted_value - applied_value;
                if d_tick == 0 && d_value.abs() < 1e-9 {
                    return Vec::new();
                }
                self.gesture = Gesture::MovingPoints {
                    clip: id,
                    origin_tick,
                    origin_value,
                    applied_tick: wanted_tick,
                    applied_value: wanted_value,
                    limits,
                    pending,
                };
                vec![ArrangeEdit::MovePoints {
                    clip: id,
                    ids: self.point_selection.clone(),
                    tick_delta: d_tick,
                    value_delta: d_value,
                }]
            }

            Gesture::Moving {
                applied_tick,
                applied_lane,
                anchor,
                limits,
            } => {
                if self.selection.is_empty() {
                    return Vec::new();
                }
                let raw = tick - self.origin.0;
                let wanted_tick = self.landed(anchor, raw);
                // Never before the start of the song, and never above the
                // first lane — against the limits this gesture *started* with.
                let wanted_tick = wanted_tick.max(limits.min_tick);
                let wanted_lane = (lane as i32 - self.origin.1 as i32).max(limits.min_lane);

                let d_tick = wanted_tick - applied_tick;
                let d_lane = wanted_lane - applied_lane;
                if d_tick == 0 && d_lane == 0 {
                    // No zero-delta edits: a sub-bar mouse move is not a
                    // history entry and not a timeline recompile.
                    return Vec::new();
                }
                self.gesture = Gesture::Moving {
                    applied_tick: wanted_tick,
                    applied_lane: wanted_lane,
                    anchor,
                    limits,
                };
                vec![ArrangeEdit::Move {
                    ids: self.selection.clone(),
                    tick_delta: d_tick,
                    lane_delta: d_lane,
                }]
            }

            Gesture::TrimmingStart {
                applied_tick,
                stretch,
                anchor,
                earliest,
                shortest,
            } => {
                let ids: Vec<ClipId> = self
                    .selected(clips)
                    .filter(|clip| has_front_grip(clip))
                    .map(|clip| clip.id)
                    .collect();
                if ids.is_empty() {
                    return Vec::new();
                }
                let raw = tick - self.origin.0;
                let wanted = self.landed(anchor, raw);
                let unit = self.meter.unit_at(anchor, self.view.snap);
                // Not before the song, and never past the other edge: at
                // least a snap unit of block is left.
                let wanted = wanted.max(-earliest).min((shortest - unit.max(1)).max(0));
                let delta = wanted - applied_tick;
                if delta == 0 {
                    return Vec::new();
                }
                let first = applied_tick == 0;
                self.gesture = Gesture::TrimmingStart {
                    applied_tick: wanted,
                    stretch,
                    anchor,
                    earliest,
                    shortest,
                };
                let mut edits = Vec::new();
                // The right edge's rule, mirrored: with the switch on, the
                // first step gives a take that does not stretch yet the
                // switch's mode, and a take that already stretches keeps its
                // own (Ty, 2026-12-04: *"it doesn't matter what stretch
                // setting it currently has … it always forces resample"*).
                if first && stretch.follows_block() {
                    let plain: Vec<ClipId> = self
                        .selected(clips)
                        .filter(|clip| clip.kind == ClipKind::Audio && !clip.audio.stretched)
                        .map(|clip| clip.id)
                        .collect();
                    if !plain.is_empty() {
                        edits.push(ArrangeEdit::SetStretch {
                            ids: plain,
                            stretch,
                        });
                    }
                }
                edits.push(ArrangeEdit::TrimStart {
                    ids,
                    tick_delta: delta,
                });
                edits
            }

            Gesture::Resizing {
                applied_tick,
                anchor,
                shortest,
                looping,
                ref periods,
                stretch,
            } => {
                let periods = periods.clone();
                if self.selection.is_empty() {
                    return Vec::new();
                }
                let raw = tick - self.origin.0;
                let wanted = self.landed(anchor, raw);
                let unit = self.meter.unit_at(anchor, self.view.snap);
                // Never past nothing: the shortest a clip may become is one
                // snap unit, measured against the length it had when the drag
                // started.
                let wanted = wanted.max(-(shortest - unit.max(1)).max(0));
                let delta = wanted - applied_tick;
                if delta == 0 {
                    return Vec::new();
                }
                let first = applied_tick == 0;
                self.gesture = Gesture::Resizing {
                    applied_tick: wanted,
                    anchor,
                    shortest,
                    looping,
                    periods: periods.clone(),
                    stretch,
                };
                let mut edits = Vec::new();
                // **A loop dragged back to its period stops being one.**
                // Reported from using the window: *"i cant figure out (if
                // there even is a way) how to turn it back into just a normal
                // clip i can extend the length of ... if i drag it back to the
                // original length it is no longer a looping clip."*
                //
                // The gesture is the one that made it, without Shift, and the
                // rule is the arithmetic of what a loop is: a block no longer
                // than one pass has nothing to repeat, so calling it a loop is
                // a state you can be in and cannot see. Undoing it here is
                // what makes the edge grip a toggle rather than a trapdoor.
                //
                // Not while Shift is held: that drag is *asking* for a loop,
                // and one that unlooped on its way past its own period could
                // never make a short one.
                if !looping {
                    let ids: Vec<ClipId> = self
                        .selected(clips)
                        .filter(|clip| {
                            clip.loop_length
                                .is_some_and(|period| period > 0 && clip.length + delta <= period)
                        })
                        .map(|clip| clip.id)
                        .collect();
                    if !ids.is_empty() {
                        edits.push(ArrangeEdit::SetLoop {
                            ids,
                            loop_length: None,
                        });
                    }
                }
                // The mode first, once, and **only ever turning stretching
                // on**: what a longer block means has to be settled before the
                // block gets longer, and a clip already stretching has nothing
                // to be told. Note clips are never named — their edge has only
                // ever cut, and the switch is not about them.
                //
                // **A drag does not turn stretching off.** It used to, whenever
                // the switch was off, and that is the fault behind both reports
                // of a take "going blank" after being shortened and grown back:
                // turning a stretched clip off *freezes* the rate it was being
                // played at into the clip's own speed (`with_stretch`, and for
                // a good reason — the sound must not jump). So a clip stretched
                // down to a quarter and then dragged became a clip genuinely
                // playing four times too fast, whose take really was a quarter
                // as long, and no drag could bring the rest back.
                //
                // A trim must never be lossy. Turning stretching off is a
                // deliberate act with a switch for it, and doing it
                // deliberately still freezes; a drag only ever turns it on.
                if first && stretch.follows_block() {
                    let ids: Vec<ClipId> = self
                        .selected(clips)
                        .filter(|clip| clip.kind == ClipKind::Audio && !clip.audio.stretched)
                        .map(|clip| clip.id)
                        .collect();
                    if !ids.is_empty() {
                        // The switch's mode — Stretch keeps the pitch,
                        // Resample moves it — never Resample regardless.
                        edits.push(ArrangeEdit::SetStretch { ids, stretch });
                    }
                }
                // The loops are set once, on the first step of the drag, in
                // the same edit as that step's growth, and the clips then
                // simply grow: one command for the whole drag
                // (`fontelle_model::ResizeClips`), so one undo.
                //
                // **Each clip its own period.** Ty: *"it should make any
                // nonlooping clips loop from their end point and extend from
                // there looping, any already looping clips just extend like
                // normal. it would basically be like if you dragged each one
                // out manually. however whenever i do this, it chops
                // everything up into the same loop time and then squishes it
                // weirdly."* One period, the shortest in the selection, used
                // to be set on every clip.
                if looping && first {
                    edits.push(ArrangeEdit::ResizeLooping {
                        ids: self.selection.clone(),
                        tick_delta: delta,
                        loops: periods,
                    });
                    return edits;
                }
                edits.push(ArrangeEdit::Resize {
                    ids: self.selection.clone(),
                    tick_delta: delta,
                });
                edits
            }
        }
    }

    pub fn release(&mut self) {
        self.cycle_pending = None;
        self.gesture = Gesture::None;
        self.magnet = Magnet::default();
        self.magnet_at = None;
    }

    /// The edge a snap-off drag is sitting on because it came near it, if it
    /// is — where the window draws its guide line. See [`MAGNET_PX`].
    pub fn magnet_tick(&self) -> Option<Tick> {
        self.magnet_at
    }

    /// Whether the drag in hand is an edge — the right-hand grip or an audio
    /// block's left one — so the window keeps the ↔ cursor for all of it
    /// rather than the hand the pointer's travel over the body would show.
    pub fn sizing_edge(&self) -> bool {
        matches!(
            self.gesture,
            Gesture::Resizing { .. } | Gesture::TrimmingStart { .. }
        )
    }

    /// Whether a paint stroke is in hand, so the window keeps the brush for
    /// the whole of it rather than the hand a drag otherwise shows.
    pub fn painting(&self) -> bool {
        matches!(self.gesture, Gesture::Painting { .. })
    }

    /// A snap-off drag's delta, pulled onto a nearby edge unless Alt is held,
    /// remembering which edge for [`magnet_tick`](Self::magnet_tick).
    fn magnetised(&mut self, raw: Tick) -> Tick {
        let pulled = (!self.modifiers.alt)
            .then(|| self.magnet.pull(raw, self.view.pixels_per_tick))
            .flatten();
        self.magnet_at = pulled.map(|(_, target)| target);
        pulled.map_or(raw, |(delta, _)| delta)
    }

    /// [`release`](Self::release), knowing where the button came up — which a
    /// marquee needs, because that is when it decides what it caught.
    pub fn release_over(
        &mut self,
        x: f32,
        y: f32,
        layout: &TimelineLayout,
        clips: &[ClipInfo],
    ) -> Vec<ArrangeEdit> {
        let mut edits = Vec::new();
        match self.gesture {
            Gesture::Marquee { anchor, .. } => {
                let grid = layout.grid;
                let from = song_pixel(&self.view, grid, anchor);
                let box_ = box_between(from, clamp_to_grid(grid, x, y));
                self.selection = clips
                    .iter()
                    .filter(|clip| clip_rect(&self.view, layout.grid, clip).intersects(&taut(box_)))
                    .map(|clip| clip.id)
                    .collect();
                // A box around one clip chose it as surely as a click did.
                if let Some(last) = self.selection.last() {
                    self.stamp = Some(*last);
                }
            }
            // The cut tool's whole edit lands here: a line half-drawn is not a
            // cut, and one gesture is one history entry.
            Gesture::Slicing { from, .. } => {
                let cuts = clip_cuts(
                    &self.view,
                    layout.grid,
                    clips,
                    from,
                    (x, y),
                    self.view.snap,
                    &self.meter,
                );
                if !cuts.is_empty() {
                    edits.push(ArrangeEdit::Split { cuts });
                }
            }
            _ => {}
        }
        // Down and up on the open clip without it moving: a click.
        self.cycle = self.cycle_pending.take().or(self.cycle);
        self.gesture = Gesture::None;
        self.magnet = Magnet::default();
        self.magnet_at = None;
        edits
    }

    /// A click on the clip that was already open, if one has landed since
    /// the last call — the window asks the document for the next instrument
    /// playing in it (`StudioHost::cycle_clip_channel`). Handed over rather
    /// than acted on, for the reason [`take_open`](Self::take_open) is.
    pub fn take_cycle(&mut self) -> Option<ClipId> {
        self.cycle.take()
    }

    /// The copies a paint stroke lays from `from` to `to` (in steps of the
    /// stroke's period, either way round) on `lane`, skipping any that would
    /// sit on a clip already there or on one this stroke has laid, and any
    /// before the song.
    fn paint_cells(
        &mut self,
        lane: usize,
        from: i64,
        to: i64,
        clips: &[ClipInfo],
    ) -> Vec<ArrangeEdit> {
        let Gesture::Painting {
            source,
            anchor,
            period,
            painted,
            ..
        } = &mut self.gesture
        else {
            return Vec::new();
        };
        let ks: Vec<i64> = if from <= to {
            (from..=to).collect()
        } else {
            (to..=from).rev().collect()
        };
        let mut edits = Vec::new();
        for k in ks {
            let start = *anchor + k * *period;
            if start < 0 {
                continue;
            }
            let end = start + *period;
            let overlaps =
                |(l, s, len): (usize, Tick, Tick)| l == lane && s < end && start < s + len;
            if clips.iter().any(|c| overlaps((c.lane, c.start, c.length)))
                || painted.iter().any(|p| overlaps(*p))
            {
                continue;
            }
            painted.push((lane, start, *period));
            edits.push(ArrangeEdit::Paint {
                source: *source,
                lane,
                start,
            });
        }
        edits
    }

    fn set_paint_last(&mut self, now: (usize, i64)) {
        if let Gesture::Painting { last, .. } = &mut self.gesture {
            *last = now;
        }
    }

    /// The shortest selected clip, which is what a resize is floored against.
    fn shortest_selected(&self, clips: &[ClipInfo]) -> Tick {
        self.selected(clips).map(|c| c.length).min().unwrap_or(1)
    }

    /// The period a Shift-drag gives each selected clip, in the selection's
    /// order: `None` for one that **already** loops, and its length for one
    /// that does not.
    ///
    /// Already-looping wins, which is the whole of the rule people get wrong:
    /// dragging a one-bar loop out to eight bars must not make it an eight-bar
    /// loop. The period is the content, and stretching the window does not
    /// change the content. And per clip, not one for the selection — see the
    /// drag's own note.
    fn loop_periods(&self, clips: &[ClipInfo]) -> Vec<Option<Tick>> {
        self.selection
            .iter()
            .map(|id| {
                clips
                    .iter()
                    .find(|clip| clip.id == *id)
                    .filter(|clip| clip.loop_length.is_none() && clip.length > 0)
                    .map(|clip| clip.length)
            })
            .collect()
    }

    /// What is held down, from the window.
    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    pub fn tool(&self) -> TimelineTool {
        self.tool
    }

    pub fn set_tool(&mut self, tool: TimelineTool) {
        self.tool = tool;
    }

    /// Whether an edge drag on an audio clip fits the file to the block —
    /// see [`TimelineControl::Stretch`].
    pub fn stretch(&self) -> bool {
        self.stretch.follows_block()
    }

    /// On means [`ClipStretch::Stretch`], which keeps the pitch: what
    /// "stretch" means to somebody who did not ask for the other.
    pub fn set_stretch(&mut self, stretch: bool) {
        self.stretch = if stretch {
            ClipStretch::Stretch
        } else {
            ClipStretch::Off
        };
    }

    /// Which of the three the switch says: trim, stretch keeping the pitch,
    /// or resample.
    pub fn stretch_mode(&self) -> ClipStretch {
        self.stretch
    }

    pub fn set_stretch_mode(&mut self, mode: ClipStretch) {
        self.stretch = mode;
    }

    /// Flips the switch, and says what that means for the clips selected now.
    ///
    /// **Turning it off is the deliberate act that freezes a stretch.** A drag
    /// only ever turns stretching *on* (see `press`'s edge arm), because a
    /// drag that turned it off was silently making trims lossy. So this is the
    /// one place a stretched clip comes back down, and it does it the way it
    /// always did — through `with_stretch`, which keeps the sound where it is
    /// by writing the rate the clip was being played at into its own speed.
    ///
    /// Turning it **on** changes nothing by itself: what a longer block means
    /// is settled when the block is actually dragged, and a clip switched to
    /// stretching without being dragged would change length for no gesture.
    pub fn toggle_stretch(&mut self, clips: &[ClipInfo]) -> Vec<ArrangeEdit> {
        // Off, Stretch, Resample, and round (Ty, 2026-12-04: *"making a
        // stretch and resample mode"*). Only the step to Off touches clips.
        self.stretch = match self.stretch {
            ClipStretch::Off => ClipStretch::Stretch,
            ClipStretch::Stretch => ClipStretch::Resample,
            // The chip is what an edge drag does, and a take that ignores
            // the tempo is trimmed by one as an `Off` one is: it is a mode
            // of the clip (its panel's Stretch row), not of the drag.
            ClipStretch::Resample | ClipStretch::IgnoreTempo => ClipStretch::Off,
        };
        if self.stretch != ClipStretch::Off {
            return Vec::new();
        }
        let ids: Vec<ClipId> = self
            .selected(clips)
            .filter(|clip| clip.kind == ClipKind::Audio && clip.audio.stretched)
            .map(|clip| clip.id)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        vec![ArrangeEdit::SetStretch {
            ids,
            stretch: ClipStretch::Off,
        }]
    }

    // ---------------------------------------------------- from the keyboard ---

    /// Moves the selection, the way a drag does but by a known amount.
    ///
    /// Clamped exactly as the drag is, and empty when there is nothing to move
    /// or nowhere left to move it — an arrow key at the end of its travel is
    /// not an undo entry. The roll's [`PianoRoll::nudge`] in every respect
    /// except that clips have lanes where notes have keys.
    ///
    /// [`PianoRoll::nudge`]: crate::canvas::PianoRoll::nudge
    pub fn nudge(
        &mut self,
        clips: &[ClipInfo],
        tick_delta: Tick,
        lane_delta: i32,
    ) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let limits = MoveLimits::of(&self.selection, clips);
        let tick_delta = tick_delta.max(limits.min_tick);
        let lane_delta = lane_delta.max(limits.min_lane);
        if tick_delta == 0 && lane_delta == 0 {
            return Vec::new();
        }
        vec![ArrangeEdit::Move {
            ids: self.selection.clone(),
            tick_delta,
            lane_delta,
        }]
    }

    /// How far one arrow key moves the selection, signed: from the
    /// earliest selected clip's start (or, `resize`, its end) to the next
    /// line of the arrangement's grid — the bar's, with `by_bar` — or the
    /// last one before it. A bar is the bar the clip is in, whatever its
    /// signature. With the snap off, a beat.
    pub fn arrow_delta(
        &self,
        clips: &[ClipInfo],
        forward: bool,
        by_bar: bool,
        resize: bool,
    ) -> Tick {
        let anchor = if resize {
            self.selected(clips).map(|c| c.start + c.length).min()
        } else {
            self.selected(clips).map(|c| c.start).min()
        }
        .unwrap_or(0);
        let snap = if by_bar {
            SnapDivision::Bar
        } else if self.view.snap == SnapDivision::None {
            SnapDivision::Beat
        } else {
            self.view.snap
        };
        let to = if forward {
            self.meter.next(anchor, snap)
        } else {
            self.meter.previous(anchor, snap)
        };
        to - anchor
    }

    /// Lengthens or shortens the selection, floored at its shortest clip.
    pub fn resize_selection(&mut self, clips: &[ClipInfo], tick_delta: Tick) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let tick_delta = tick_delta.max(-(self.shortest_selected(clips) - 1).max(0));
        if tick_delta == 0 {
            return Vec::new();
        }
        vec![ArrangeEdit::Resize {
            ids: self.selection.clone(),
            tick_delta,
        }]
    }

    /// What `Delete` should do.
    pub fn delete_selection(&mut self) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            // Not an empty removal — that would still be a history entry, and
            // an undo that puts nothing back is worse than a key that did
            // nothing.
            return Vec::new();
        }
        vec![ArrangeEdit::Remove(std::mem::take(&mut self.selection))]
    }

    /// `Ctrl+D`: the selection again, starting where it ends.
    ///
    /// Rounded up to the next bar, so duplicating a phrase produces a phrase
    /// twice as long rather than an overlap nobody asked for — the same rule
    /// the roll's duplicate follows.
    pub fn duplicate(&mut self, clips: &[ClipInfo]) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let earliest = self.selected(clips).map(|c| c.start).min().unwrap_or(0);
        let end = self
            .selected(clips)
            .map(|c| c.start + c.length)
            .max()
            .unwrap_or(earliest);
        // As many whole bars on as the selection spans, on the same beat of
        // its bar — bars of whatever signature they are in.
        let offset = self.meter.copy_starts(earliest, end, 1)[0] - earliest;
        vec![ArrangeEdit::Duplicate {
            ids: self.selection.clone(),
            tick_offset: offset,
        }]
    }

    /// Steps the arrangement's snap to the next division.
    ///
    /// Its own, not the roll's: the two are different grids and a person sets
    /// them separately — bars on the arrangement while writing sixteenths in
    /// the roll is the ordinary case, not an edge one.
    pub fn cycle_snap(&mut self) {
        self.view.snap = self.view.snap.next();
    }

    /// The clips a duplicate or a paste just created, as the host reports
    /// them — they become the selection.
    ///
    /// The same handshake `PianoRoll::notes_inserted` has, and for a sharper
    /// reason: a duplicate's offset is measured from the selection, so leaving
    /// the selection on the *original* makes pressing the key twice put two
    /// copies at the same offset, on top of each other. Selecting the copy is
    /// what turns "duplicate" into "repeat".
    ///
    /// An empty list leaves the selection alone: a duplicate that created
    /// nothing must not clear it.
    pub fn clips_inserted(&mut self, ids: Vec<ClipId>) {
        if ids.is_empty() {
            return;
        }
        // A stroke's copies are not chosen one by one: the selection and the
        // clip in hand stay what they were, so the next stroke paints the
        // same clip. A stroke of blanks leaves the blank in hand, so the next
        // one paints it rather than another blank.
        if let Gesture::Painting { source, .. } = &self.gesture {
            if source.is_none() {
                self.stamp = ids.first().copied();
            }
            return;
        }
        // The copy a Shift+press just stamped is the thing in hand now —
        // which is what makes a row of Shift+presses a row of the same clip.
        if std::mem::take(&mut self.stamp_pending)
            && let Some(copy) = ids.first()
        {
            self.stamp = Some(*copy);
        } else if let Some(last) = ids.last() {
            self.stamp = Some(*last);
        }
        self.selection = ids;
    }

    /// `Ctrl+C`: keep the selection. See [`ArrangeEdit::Copy`] for why the
    /// clips go to the host rather than into this canvas.
    pub fn copy(&mut self) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        vec![ArrangeEdit::Copy(self.selection.clone())]
    }

    /// `Ctrl+X`: keep it, then take it away.
    ///
    /// In that order, and the order is the whole of it — removing first copies
    /// a clip that is already gone.
    pub fn cut(&mut self) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let ids = std::mem::take(&mut self.selection);
        vec![ArrangeEdit::Copy(ids.clone()), ArrangeEdit::Remove(ids)]
    }

    /// `Ctrl+V`: the clipboard down at `at`, **snapped**.
    ///
    /// Snapped here for the reason `PianoRoll::paste` snaps there: `at` comes
    /// from the playhead or from the pointer, and neither of those is ever on
    /// a bar line by itself.
    pub fn paste(&mut self, at: Tick) -> Vec<ArrangeEdit> {
        let at = self.snapped(at.max(0)).max(0);
        vec![ArrangeEdit::Paste { at }]
    }

    /// The selection again, `times` more, each copy starting where the last
    /// one ends.
    ///
    /// Reported as *"I made this drum loop but I can't repeat it"*. One edit
    /// per copy rather than one edit meaning "n copies", because each copy's
    /// offset is different and a single edit carrying a count would have to
    /// re-derive them somewhere that cannot see the clips.
    pub fn repeat(&mut self, clips: &[ClipInfo], times: usize) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() || times == 0 {
            return Vec::new();
        }
        let earliest = self.selected(clips).map(|c| c.start).min().unwrap_or(0);
        let end = self
            .selected(clips)
            .map(|c| c.start + c.length)
            .max()
            .unwrap_or(earliest);
        // The span the selection occupies, rounded up to whole bars so a loop
        // that is not quite a whole number of bars still repeats on the beat
        // — bars of whatever signature each copy lands in.
        self.meter
            .copy_starts(earliest, end.max(earliest + 1), times)
            .into_iter()
            .map(|start| ArrangeEdit::Duplicate {
                ids: self.selection.clone(),
                tick_offset: start - earliest,
            })
            .collect()
    }

    /// Cuts every selected clip `at` is inside, there — the blade's cut
    /// from the keyboard, and the same edit, so one press of Ctrl+Z takes
    /// the whole cut back. The window hands it the **marker**, the blue
    /// mark play returns to: *"make ctrl b split my selection at ... where
    /// the blue marker where the play marker returns to is."*
    ///
    /// **Inside**, strictly: a mark on a clip's start or end would cut a
    /// half of nothing off it, and a clip the mark is not on is not asked
    /// to change at all.
    pub fn split_at(&self, clips: &[ClipInfo], at: Tick) -> Vec<ArrangeEdit> {
        let cuts: Vec<(ClipId, Tick)> = self
            .selected(clips)
            .filter(|clip| at > clip.start && at < clip.start + clip.length)
            .map(|clip| (clip.id, at))
            .collect();
        if cuts.is_empty() {
            return Vec::new();
        }
        vec![ArrangeEdit::Split { cuts }]
    }

    /// Mutes the selection, or unmutes it when all of it is already muted —
    /// one key for both, which is what a person means by "mute this".
    pub fn toggle_mute(&mut self, clips: &[ClipInfo]) -> Vec<ArrangeEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let all_muted = self.selected(clips).all(|c| c.muted);
        vec![ArrangeEdit::SetMuted {
            ids: self.selection.clone(),
            muted: !all_muted,
        }]
    }

    fn selected<'a>(&'a self, clips: &'a [ClipInfo]) -> impl Iterator<Item = &'a ClipInfo> + 'a {
        clips.iter().filter(|c| self.selection.contains(&c.id))
    }
}

/// A pixel as a place in the song: a fractional tick and a fractional lane.
fn song_point(view: &TimelineView, grid: Rect, x: f32, y: f32) -> (f64, f32) {
    let tick = if view.pixels_per_tick > 0.0 {
        view.scroll_tick as f64 + f64::from(x - grid.x) / f64::from(view.pixels_per_tick)
    } else {
        view.scroll_tick as f64
    };
    let lane = if view.lane_height > 0.0 {
        view.top_lane as f32 + view.lane_offset + (y - grid.y) / view.lane_height
    } else {
        view.top_lane as f32
    };
    (tick, lane)
}

/// Where [`song_point`]'s place is on screen at `view`, off the grid or not.
fn song_pixel(view: &TimelineView, grid: Rect, (tick, lane): (f64, f32)) -> (f32, f32) {
    (
        grid.x + ((tick - view.scroll_tick as f64) * f64::from(view.pixels_per_tick)) as f32,
        grid.y + (lane - view.top_lane as f32 - view.lane_offset) * view.lane_height,
    )
}

/// The rectangle two corners describe, whichever way round they came.
fn box_between(a: (f32, f32), b: (f32, f32)) -> Rect {
    Rect::new(
        a.0.min(b.0),
        a.1.min(b.1),
        (a.0 - b.0).abs(),
        (a.1 - b.1).abs(),
    )
}

/// A selection box with no zero dimension: a box dragged along one axis is a
/// line, and a line through a row of clips is an ordinary way to select them.
fn taut(box_: Rect) -> Rect {
    Rect::new(box_.x, box_.y, box_.width.max(1.0), box_.height.max(1.0))
}

// -------------------------------------------------------- loop seams ---

/// How few pixels a repeat may be before the seams stop being drawn.
///
/// At one pixel per repeat a mark per seam is a filled rectangle, which reads
/// as a solid block — the exact opposite of what the marks are for. Below this
/// the clip is drawn plain and the loop is a fact you find by zooming in.
const MIN_REPEAT_PX: f32 = 6.0;

/// Where the seams between a looped clip's repeats fall, in screen x.
///
/// **Between** them, not around them: a line at the start and the end is a
/// border, and a block with a border is exactly the copy-and-paste picture
/// looping is meant to stop looking like.
///
/// Empty for a clip that does not loop, and for one zoomed out past legibility.
pub fn loop_marks(view: &TimelineView, grid: Rect, clip: &ClipInfo) -> Vec<f32> {
    let Some(period) = clip.loop_length.filter(|p| *p > 0) else {
        return Vec::new();
    };
    let step = period as f32 * view.pixels_per_tick;
    if step < MIN_REPEAT_PX {
        return Vec::new();
    }
    let block = clip_rect(view, grid, clip);
    if block.is_empty() {
        return Vec::new();
    }

    let mut marks = Vec::new();
    // A block that begins part-way through its cycle — the right half of a
    // cut through a loop — comes round sooner: what is left of that pass.
    let phase = clip.audio.loop_offset.max(0).rem_euclid(period);
    let mut tick = period - phase;
    while tick < clip.length {
        let x = block.x + tick as f32 * view.pixels_per_tick;
        // Clipped to the block rather than to the grid: a seam scrolled off
        // the left is not drawn, and the renderer clips the rest.
        if x > block.x && x < block.right() {
            marks.push(x);
        }
        tick += period;
    }
    marks
}

/// A row's mute and solo switches, at the right end of its header: `(mute,
/// solo)`, both empty on a header too narrow to spare them — the row's
/// right-click menu has both anyway.
///
/// A click on the header **selects** the row now
/// (`docs/ux-routing-and-learning-plan.md` §2), so the mute it used to be
/// needs a place of its own, and the solo is new. Mute first, as the rack has
/// them.
pub fn lane_switches(header: Rect) -> (Rect, Rect) {
    const MIN_HEADER: f32 = 90.0;
    const GAP: f32 = 3.0;
    const INSET: f32 = 6.0;
    if header.width < MIN_HEADER {
        return (Rect::ZERO, Rect::ZERO);
    }
    let side = (header.height - 10.0).clamp(0.0, 16.0);
    if side <= 0.0 {
        return (Rect::ZERO, Rect::ZERO);
    }
    let y = header.y + (header.height - side) / 2.0;
    let solo = Rect::new(header.right() - INSET - side, y, side, side);
    let mute = Rect::new(solo.x - GAP - side, y, side, side);
    (mute, solo)
}

/// Where a lane-style lane's track chip sits in its header: a square the
/// size of a switch, just left of them. Empty where the switches are.
pub fn lane_track_chip(header: Rect) -> Rect {
    let (mute, _) = lane_switches(header);
    if mute.is_empty() {
        return Rect::ZERO;
    }
    let side = (mute.height - 4.0).max(0.0);
    Rect::new(
        mute.x - 6.0 - side,
        mute.y + (mute.height - side) / 2.0,
        side,
        side,
    )
}

// ------------------------------------------- the ghost of a first clip ---
//
// Ty: *"whenever there are no clips in the arrangement, theres a small ghost
// of a clip in the arrangement that is kind of pulsating / flickering and it
// has a tip text saying double click with the pencil to create a new clip or
// something along those lines. ... doesnt really get in the way of returning
// users"*.
//
// A picture and nothing more. Nothing in this canvas's input reads it, so a
// press where it is drawn is a press on empty grid — and a double-click
// there, with the draw tool, is exactly the gesture it describes, and makes
// the clip where the ghost was.

/// How far a press may wander, in points, and still be a click — the roll's
/// `CLICK_SLOP` for the same question.
const CLICK_SLOP_PX: f32 = 3.0;

/// How many bars the ghost spans.
const GHOST_BARS: u32 = 2;

/// Where the ghost of a first clip is drawn: two bars from the start of the
/// first lane, inset like a block — or `None` once there is any clip at all,
/// or no lane to put one on.
pub fn ghost_clip(
    view: &TimelineView,
    grid: Rect,
    clips: &[ClipInfo],
    lanes: usize,
    meter: &fontelle_types::Meter,
) -> Option<Rect> {
    if !clips.is_empty() || lanes == 0 || grid.is_empty() {
        return None;
    }
    let x0 = timeline_tick_to_x(view, grid, 0);
    let x1 = timeline_tick_to_x(view, grid, meter.tick_of_bar(GHOST_BARS));
    // Never thinner than a word, so a zoomed-out arrangement still has one.
    let width = (x1 - x0).max(96.0);
    let rect = Rect::new(x0, lane_to_y(view, grid, 0), width, view.lane_height).inset(2.0);
    let shown = rect.intersection(&grid);
    (!shown.is_empty()).then_some(rect)
}

/// What the ghost says: the gesture that really makes a clip
/// ([`Timeline::double_press`], which only the draw tool answers), and with
/// another tool on, how to get the draw tool back first.
pub fn ghost_clip_hint(tool: TimelineTool) -> &'static str {
    match tool {
        TimelineTool::Draw => "Double-click to draw a clip",
        TimelineTool::Paint => "Drag along a row to paint clips",
        TimelineTool::Select | TimelineTool::Slice => "Press P, then double-click to draw a clip",
    }
}

/// How strongly the ghost is drawn at `seconds`, 0..1: a slow breath while
/// the theme's motion is on (`moving`), and held halfway when it is Still or
/// Off — a picture that moves is the one thing Still promises it will not.
pub fn ghost_pulse(seconds: f32, moving: bool) -> f32 {
    const MID: f32 = 0.55;
    const SWING: f32 = 0.2;
    /// One breath, in seconds: slow enough to read as a pulse rather than a
    /// flicker, which is the thing that would get in a returning user's way.
    const PERIOD: f32 = 2.4;
    if !moving || !seconds.is_finite() {
        return MID;
    }
    MID + SWING * (seconds * std::f32::consts::TAU / PERIOD).sin()
}

// ------------------------------------------------- a clip's name, centred ---
//
// Ty: *"there should be a name on each clip that is in the center of the clip
// so its not overlapping any of the end of clip controls like looping
// extending etc. and make it so you can click that name to open a little
// menu thats like a right click menu"*.

/// How narrow a name may be cut before it is not worth drawing: a letter and
/// its ellipsis.
const MIN_CAPTION_PX: f32 = 18.0;

/// How tall a line of a name is, for where it goes and what a press on it
/// is.
const NAME_LINE_PX: f32 = 16.0;

/// How far down from the block's top edge the name's line starts.
///
/// > *"the names of the arrangement clips also are slightly too low make
/// > them anchored closer to the top so the name isnt positioned weirdly."*
///
/// A title, a couple of pixels under the edge, whatever the lane's height —
/// down the middle it sat over the notes and the wave it names.
const NAME_TOP_PX: f32 = 2.0;

/// The room a clip's name has: one line across the top of the part of the
/// block on screen, with the edge grips and an audio block's corner fade
/// handles kept clear on **both** sides, so the name sits in the middle of
/// what is left.
pub fn clip_name_slot(block: Rect, grid: Rect, clip: &ClipInfo) -> Rect {
    let shown = block.intersection(&grid);
    if shown.is_empty() {
        return Rect::ZERO;
    }
    let mut keep_clear = clip_grip(block) + 4.0;
    if clip.kind == ClipKind::Audio {
        keep_clear = keep_clear.max(FADE_HANDLE_PX.min(block.width / 2.0) + 4.0);
    }
    // A block too shallow for the line and its gap gives the line what it
    // has, from its top.
    let top = NAME_TOP_PX.min((block.height - NAME_LINE_PX).max(0.0));
    let height = NAME_LINE_PX.min(block.height - top).max(0.0);
    // Measured against the whole block's ends, so a name on a block running
    // off the edge of the grid is still clear of the grip it will come to.
    let left = shown.x.max(block.x + keep_clear);
    let right = shown.right().min(block.right() - keep_clear);
    Rect::new(left, block.y + top, (right - left).max(0.0), height)
}

/// Where a name `text_width` wide is drawn in `slot`: centred across it, at
/// its top, one line tall — which is also what a press on the name is, so
/// the rest of the block is still the block. `None` when it does not fit —
/// [`clip_caption`] is what makes it fit.
pub fn clip_name_rect(slot: Rect, text_width: f32) -> Option<Rect> {
    if slot.is_empty() || text_width <= 0.0 || text_width > slot.width {
        return None;
    }
    Some(Rect::new(
        slot.x + (slot.width - text_width) / 2.0,
        slot.y,
        text_width,
        NAME_LINE_PX.min(slot.height),
    ))
}

/// `name` as it fits in `room` pixels, `measure` saying how wide a string
/// is: whole when it fits, cut short with an ellipsis when it does not, and
/// `None` when not even a letter and its ellipsis would.
pub fn clip_caption(name: &str, room: f32, mut measure: impl FnMut(&str) -> f32) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || room < MIN_CAPTION_PX {
        return None;
    }
    if measure(name) <= room {
        return Some(name.to_string());
    }
    let chars: Vec<char> = name.chars().collect();
    // The longest front of it that fits with its ellipsis: a binary search,
    // because each guess is a string to shape.
    let (mut fits, mut fails) = (0usize, chars.len());
    while fails - fits > 1 {
        let mid = (fits + fails) / 2;
        let cut: String = chars[..mid].iter().collect();
        if measure(&format!("{}\u{2026}", cut.trim_end())) <= room {
            fits = mid;
        } else {
            fails = mid;
        }
    }
    if fits == 0 {
        return None;
    }
    let cut: String = chars[..fits].iter().collect();
    Some(format!("{}\u{2026}", cut.trim_end()))
}

/// Which clip's **name** is under the point, if any — the topmost block's,
/// and only where a press on the block would be a press on its body: a fade
/// handle, a grip, a point or an automation curve keeps its own press even
/// where a name is drawn over it. `width` is how wide each block's caption
/// is drawn, `None` for a block too narrow to show one.
pub fn clip_name_hit(
    view: &TimelineView,
    layout: &TimelineLayout,
    clips: &[ClipInfo],
    width: impl Fn(&ClipInfo) -> Option<f32>,
    x: f32,
    y: f32,
) -> Option<ClipId> {
    let TimelineHit::Clip(id, ClipPart::Body) = timeline_hit(view, layout, clips, x, y) else {
        return None;
    };
    let clip = clips.iter().rev().find(|clip| clip.id == id)?;
    let block = clip_rect(view, layout.grid, clip);
    let name = clip_name_rect(clip_name_slot(block, layout.grid, clip), width(clip)?)?;
    name.contains(x, y).then_some(id)
}

/// What a row of a clip's menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipMenuRow {
    /// The clip's name, greyed: whose menu this is.
    Heading,
    Rename,
    /// Just this clip, bounced to audio on a row of its own under it.
    Render,
    Duplicate,
    Delete,
    Mute,
    Loop,
    /// An audio clip's key, tempo and chords — `StudioHost::analyze_musically`.
    AnalyzeMusically,
}

/// The menu a clip's name opens: the right-click menu a clip would have, with
/// what can be done to this one clip.
pub fn clip_menu(clip: &ClipInfo) -> (Vec<MenuEntry>, Vec<ClipMenuRow>) {
    let mut entries = vec![MenuEntry::disabled(clip.name.clone())];
    let mut rows = vec![ClipMenuRow::Heading];
    let mut push = |entry: MenuEntry, row| {
        entries.push(entry);
        rows.push(row);
    };
    push(MenuEntry::new("Rename\u{2026}"), ClipMenuRow::Rename);
    push(MenuEntry::new("Render to audio"), ClipMenuRow::Render);
    if clip.kind == ClipKind::Audio {
        push(
            MenuEntry::new("Analyze Musically"),
            ClipMenuRow::AnalyzeMusically,
        );
    }
    push(
        MenuEntry::new("Duplicate").after_rule(),
        ClipMenuRow::Duplicate,
    );
    push(
        MenuEntry::new(if clip.muted { "Unmute" } else { "Mute" }),
        ClipMenuRow::Mute,
    );
    push(
        MenuEntry::new(if clip.loop_length.is_some() {
            "Stop looping"
        } else {
            "Loop"
        }),
        ClipMenuRow::Loop,
    );
    push(MenuEntry::new("Delete").after_rule(), ClipMenuRow::Delete);
    (entries, rows)
}

/// What a row of a clip's menu does to the arrangement: to the whole
/// selection when `clip` is part of it, and to `clip` alone when it is not.
///
/// > *"selecting multiple clips and then doing edits ... all need to apply to
/// > every selected clip in the selection"* (2026-10-18)
///
/// Duplicating a selection is `Ctrl+D`'s (after it, on the next bar); one
/// clip lands straight after itself, as it always did. Looping gives each
/// clip its own length, and the clip whose menu it is decides on or off.
/// Rows that are not an arrangement edit give nothing.
pub fn clip_menu_edits(
    row: ClipMenuRow,
    clip: &ClipInfo,
    selection: &[ClipId],
    clips: &[ClipInfo],
    meter: &MeterView,
) -> Vec<ArrangeEdit> {
    let ids: Vec<ClipId> = if selection.contains(&clip.id) {
        selection.to_vec()
    } else {
        vec![clip.id]
    };
    match row {
        ClipMenuRow::Delete => vec![ArrangeEdit::Remove(ids)],
        ClipMenuRow::Mute => vec![ArrangeEdit::SetMuted {
            ids,
            muted: !clip.muted,
        }],
        ClipMenuRow::Duplicate if ids.len() == 1 => vec![ArrangeEdit::Duplicate {
            ids,
            tick_offset: clip.length,
        }],
        ClipMenuRow::Duplicate => {
            let mut timeline = Timeline::new(TimelineView::default());
            timeline.set_meter(meter.meter().clone());
            timeline.select(ids);
            timeline.duplicate(clips)
        }
        ClipMenuRow::Loop => ids
            .iter()
            .filter_map(|id| clips.iter().find(|c| c.id == *id))
            .map(|c| ArrangeEdit::SetLoop {
                ids: vec![c.id],
                loop_length: if clip.loop_length.is_some() {
                    None
                } else {
                    Some(c.length)
                },
            })
            .collect(),
        ClipMenuRow::Heading
        | ClipMenuRow::Rename
        | ClipMenuRow::Render
        | ClipMenuRow::AnalyzeMusically => Vec::new(),
    }
}

/// The arrangement's grid lines in view, placed: bar and beat lines where
/// the song's meter puts them — a bar that changes signature is a bar of
/// its own length — and the finer levels evenly, as before. Faintest
/// first, so the stronger wins where two land on one tick.
pub fn timeline_grid_lines(
    view: &TimelineView,
    grid: Rect,
    meter: &fontelle_types::Meter,
) -> Vec<(Tick, TimelineLine)> {
    let ticks = timeline_visible_ticks(view, grid);
    let (bar_here, _) = meter.bar_at(ticks.start.max(0));
    let levels = timeline_grid_units(view, meter.bar_ticks(bar_here), meter.beat_ticks(bar_here));
    let has = |level: TimelineLine| levels.iter().any(|(_, l)| *l == level);
    let mut lines = Vec::new();
    let view_of = MeterView::song(meter.clone());
    for (unit, level) in &levels {
        match level {
            TimelineLine::Tick => {
                let mut tick = ticks.start - ticks.start.rem_euclid(*unit);
                while tick < ticks.end {
                    lines.push((tick, *level));
                    tick += unit;
                }
            }
            // From each bar line, so they meet it in any signature.
            TimelineLine::Sub => lines.extend(
                view_of
                    .fine_lines(ticks.start.max(0)..ticks.end, *unit)
                    .into_iter()
                    .map(|t| (t, TimelineLine::Sub)),
            ),
            _ => {}
        }
    }
    let placed = meter.lines(ticks.start.max(0)..ticks.end);
    if has(TimelineLine::Beat) {
        lines.extend(
            placed
                .iter()
                .filter(|(_, l)| {
                    matches!(
                        l,
                        fontelle_types::MeterLine::Beat | fontelle_types::MeterLine::Group
                    )
                })
                .map(|(t, _)| (*t, TimelineLine::Beat)),
        );
    }
    let (bars, phrases) = (has(TimelineLine::Bar), has(TimelineLine::Phrase));
    for (t, l) in &placed {
        if let fontelle_types::MeterLine::Bar(n) = l {
            if phrases && n % 4 == 0 {
                lines.push((*t, TimelineLine::Phrase));
            } else if bars {
                lines.push((*t, TimelineLine::Bar));
            }
        }
    }
    lines
}

/// Every bar starting in view, numbered from 1 as the ruler numbers them.
pub fn timeline_bar_numbers(
    view: &TimelineView,
    grid: Rect,
    meter: &fontelle_types::Meter,
) -> Vec<(Tick, u32)> {
    let ticks = timeline_visible_ticks(view, grid);
    meter
        .lines(ticks.start.max(0)..ticks.end)
        .into_iter()
        .filter_map(|(t, l)| match l {
            fontelle_types::MeterLine::Bar(n) => Some((t, n + 1)),
            fontelle_types::MeterLine::Beat | fontelle_types::MeterLine::Group => None,
        })
        .collect()
}

/// The ruler's numbers finer than a bar, on screen: `"bar.beat"` on a beat,
/// `"bar.beat.tick"` between beats once there is room for them, each bar
/// counted in its own signature's beats. A bar's own first beat is left out
/// — it is the bar number, drawn already.
///
/// Zoomed in far enough, a bar and then a beat is wider than the panel, and
/// the ruler had no number on it at all: nowhere to read where you are
/// while placing an edge by the tick. The finer numbers are counted from
/// each beat, so they sit on the beat lines in any signature.
pub fn timeline_beat_labels(
    view: &TimelineView,
    grid: Rect,
    meter: &fontelle_types::Meter,
) -> Vec<(Tick, String)> {
    let ppt = view.pixels_per_tick;
    let ticks = timeline_visible_ticks(view, grid);
    let from = ticks.start.max(0);
    let (bar_here, _) = meter.bar_at(from);
    if (meter.beat_ticks(bar_here) as f32) * ppt < BEAT_LABEL_PX {
        return Vec::new();
    }
    let unit = LABEL_UNITS
        .iter()
        .copied()
        .rfind(|unit| (*unit as f32) * ppt >= FINE_LABEL_PX)
        .unwrap_or(PPQN);
    let mut labels = Vec::new();
    // From the beat the view starts in, so its finer numbers are there too.
    let (bar, beat, _) = meter.beat_at(from);
    let first = meter.beat_tick(bar, beat);
    let mut beats = meter.clicks(first..ticks.end).into_iter().peekable();
    while let Some((start, _)) = beats.next() {
        let next = beats.peek().map_or_else(
            || meter.next_line(start, fontelle_types::GridStep::Beat),
            |b| b.0,
        );
        let (bar, beat, _) = meter.beat_at(start);
        let mut tick = start;
        while tick < next && tick < ticks.end {
            let within = tick - start;
            if tick >= ticks.start && (beat != 0 || within != 0) {
                labels.push((
                    tick,
                    if within == 0 {
                        format!("{}.{}", bar + 1, beat + 1)
                    } else {
                        format!("{}.{}.{within}", bar + 1, beat + 1)
                    },
                ));
            }
            tick += unit;
        }
    }
    labels
}

/// Where each signature change is flagged on the ruler: a pill just right of
/// its bar line, clear of the bar's number, by the bar (counted from 0) it
/// starts.
pub fn meter_flags(
    view: &TimelineView,
    grid: Rect,
    ruler: Rect,
    meter: &fontelle_types::Meter,
) -> Vec<(u32, Rect)> {
    let ticks = timeline_visible_ticks(view, grid);
    meter
        .changes()
        .into_iter()
        .filter_map(|change| {
            let tick = meter.tick_of_bar(change.bar);
            if tick < ticks.start - PPQN * 8 || tick > ticks.end {
                return None;
            }
            let x = timeline_tick_to_x(view, grid, tick);
            let height = (ruler.height - 4.0).max(0.0);
            // As wide as what it says: "7/8" and "3+2+2/8" are both a flag.
            let chars = change.signature().label().chars().count() as f32;
            let flag = Rect::new(
                x + 24.0,
                ruler.y + 2.0,
                (chars * 7.0 + 12.0).max(34.0),
                height,
            );
            (flag.right() > grid.x).then_some((change.bar, flag))
        })
        .collect()
}

/// Where each key change's flag sits on the arrangement's ruler, by its bar
/// (board report #59): where a signature flag would be, and on a bar that
/// has one of those too, just right of it — the two never cover each other.
pub fn key_flags(
    view: &TimelineView,
    grid: Rect,
    ruler: Rect,
    meter: &fontelle_types::Meter,
    changes: &[fontelle_types::KeyChange],
) -> Vec<(u32, Rect)> {
    let ticks = timeline_visible_ticks(view, grid);
    let signatures = meter_flags(view, grid, ruler, meter);
    changes
        .iter()
        .filter_map(|change| {
            let tick = meter.tick_of_bar(change.bar);
            if tick < ticks.start - PPQN * 8 || tick > ticks.end {
                return None;
            }
            let x = timeline_tick_to_x(view, grid, tick);
            let left = signatures
                .iter()
                .find(|(bar, _)| *bar == change.bar)
                .map_or(x + 24.0, |(_, flag)| flag.right() + 4.0);
            let chars = change.label().chars().count() as f32;
            let flag = Rect::new(
                left,
                ruler.y + 2.0,
                (chars * 7.0 + 12.0).max(34.0),
                (ruler.height - 4.0).max(0.0),
            );
            (flag.right() > grid.x).then_some((change.bar, flag))
        })
        .collect()
}

/// A signature change's pin on the ruler: where the change really is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterPin {
    /// The head, at the top of the ruler, centred on the bar line — drawn as
    /// a point downwards.
    pub head: Rect,
    /// A line down the ruler, on the bar line.
    pub stem: Rect,
    /// From the stem across to the change's flag, so the two read as one.
    pub leader: Rect,
}

/// Where each signature change's pin is ([`MeterPin`]), by the bar it
/// starts — beside [`meter_flags`], whose flags sit right of their line.
///
/// Ty, 2026-10-20: *"kind of hard to tell where time change markers are
/// right now due to the offset add a little marker indicator into the time
/// bar at the top to show where its actually placed like a pin."* No pin
/// for a line scrolled off the left; its flag may still be showing.
pub fn meter_pins(
    view: &TimelineView,
    grid: Rect,
    ruler: Rect,
    meter: &fontelle_types::Meter,
) -> Vec<(u32, MeterPin)> {
    meter_flags(view, grid, ruler, meter)
        .into_iter()
        .filter_map(|(bar, flag)| {
            let x = timeline_tick_to_x(view, grid, meter.tick_of_bar(bar));
            if x < grid.x || x > grid.right() {
                return None;
            }
            let head = Rect::new(x - 4.0, ruler.y, 8.0, 6.0).intersection(&ruler);
            let stem = Rect::new(x.floor(), ruler.y, 1.0, ruler.height).intersection(&ruler);
            // Along the top, level with the head: through the middle it
            // crossed the bar's number.
            let reach = flag.x + flag.height / 2.0 - x.floor();
            let leader =
                Rect::new(x.floor(), ruler.y + 1.0, reach.max(0.0), 1.0).intersection(&ruler);
            Some((bar, MeterPin { head, stem, leader }))
        })
        .collect()
}

/// A key change's pin on its bar line, joined to its flag — the same shape
/// as a signature change's ([`meter_pins`]).
pub fn key_pins(
    view: &TimelineView,
    grid: Rect,
    ruler: Rect,
    meter: &fontelle_types::Meter,
    changes: &[fontelle_types::KeyChange],
) -> Vec<(u32, MeterPin)> {
    key_flags(view, grid, ruler, meter, changes)
        .into_iter()
        .filter_map(|(bar, flag)| {
            let x = timeline_tick_to_x(view, grid, meter.tick_of_bar(bar));
            if x < grid.x || x > grid.right() {
                return None;
            }
            let head = Rect::new(x - 4.0, ruler.y, 8.0, 6.0).intersection(&ruler);
            let stem = Rect::new(x.floor(), ruler.y, 1.0, ruler.height).intersection(&ruler);
            // Along the bottom, so it does not run into a signature
            // change's leader along the top on a bar with both.
            let reach = flag.x + flag.height / 2.0 - x.floor();
            let leader = Rect::new(x.floor(), ruler.bottom() - 2.0, reach.max(0.0), 1.0)
                .intersection(&ruler);
            Some((bar, MeterPin { head, stem, leader }))
        })
        .collect()
}

/// The meter's lines over `range` of a clip that starts at song tick
/// `clip_start`, in the clip's own ticks — a bar numbered from the clip's
/// first bar, as the roll numbers them.
pub fn clip_meter_lines(
    meter: &fontelle_types::Meter,
    clip_start: Tick,
    range: Range<Tick>,
) -> Vec<(Tick, fontelle_types::MeterLine)> {
    let first = meter.bar_at(clip_start.max(0)).0;
    meter
        .lines((range.start + clip_start).max(0)..range.end + clip_start)
        .into_iter()
        .map(|(t, l)| {
            let l = match l {
                fontelle_types::MeterLine::Bar(n) => {
                    fontelle_types::MeterLine::Bar(n.saturating_sub(first))
                }
                other => other,
            };
            (t - clip_start, l)
        })
        .collect()
}
