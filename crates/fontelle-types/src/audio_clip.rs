//! What an audio clip is (TDD §15.1).
//!
//! Reported from using the window:
//!
//! > *"double clicking on an audio clip should open a menu that lets me make
//! > changes to that audio like basic changes that would be widely general
//! > useful across all audio editing so for example changing the boost or the
//! > cutoff or resonance of the sound or even changing a fade in or fade out or
//! > stuff like that."*
//!
//! §15.1 is emphatic about the shape, and it is the right shape: **every
//! property is stored on the clip and applied at playback; the source file is
//! never modified.** So a clip is a reference plus a list of numbers. Nothing
//! is destructive, undo costs nothing, two clips can point at one file and
//! sound completely different, and *"make this one clip darker"* does not cost
//! a mixer track and a plugin slot — which is the reason §15.1 puts the filter
//! here rather than in an insert.
//!
//! # Why this lives in `fontelle-types` rather than in the document
//!
//! Because both ends need it. The **document** owns it, serialises it, and
//! undoes edits to it; the **engine** reads it on the audio thread to decide
//! which frame of the file to play and how loud. `fontelle-engine` may not
//! depend on `fontelle-model` (INVARIANT 4, TDD §4.1), so the shape lives here
//! beside [`AssetRef`] and [`crate::FilterConfig`], which are here for exactly
//! the same reason.
//!
//! The arithmetic lives here too, and that is deliberate: *"where in the file
//! does frame n of this clip come from"* is asked by the player, by the
//! waveform, and by the editor's read-outs, and three answers that drift apart
//! is a clip that sounds like one thing and draws as another.

use std::ops::Range;

use crate::{AssetRef, ClipId, FilterConfig, MixerTrackId, NodeId, Sample, Tick};

/// The steepest boost a clip may be given, in dB.
///
/// A number typed into a box reaches the audio thread as a multiplier, and
/// `10^(1e9/20)` is `inf`: one silent NaN through a mixer takes the whole
/// output with it. Twenty-four decibels is four times, which is past anything
/// a take needs and well short of anything that breaks.
pub const MAX_CLIP_GAIN_DB: f32 = 24.0;

/// And the deepest cut, past which it may as well be muted.
pub const MIN_CLIP_GAIN_DB: f32 = -60.0;

/// The fastest and slowest a clip may be read.
///
/// Sixteen times either way is four octaves, which is as far as varispeed is
/// musical; the floor matters more than the ceiling, because a speed of zero
/// is a player that never advances and a negative one runs backwards through
/// [`AudioClipData::reverse`]'s arithmetic as well as its own.
pub const MAX_CLIP_SPEED: f64 = 16.0;
pub const MIN_CLIP_SPEED: f64 = 1.0 / 16.0;

/// The shape a fade takes between silence and full level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FadeCurve {
    /// A straight line. Correct for a crossfade of correlated material and
    /// the one everybody pictures.
    #[default]
    Linear,
    /// Slow to start, then quick — what a fade *in* usually wants, because
    /// loudness is not linear and a linear fade in sounds like it arrives
    /// early.
    Exponential,
    /// Quick to start, then slow. The same argument pointed the other way,
    /// and what a fade out usually wants.
    Logarithmic,
    /// Flat at both ends. The equal-power-ish one: two of these crossing over
    /// hold their level through the middle, where two linear fades dip.
    SCurve,
}

impl FadeCurve {
    pub const ALL: [Self; 4] = [
        Self::Linear,
        Self::Exponential,
        Self::Logarithmic,
        Self::SCurve,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Exponential => "Exponential",
            Self::Logarithmic => "Logarithmic",
            Self::SCurve => "S-curve",
        }
    }

    /// The curve at `t`, which is 0 at the silent end and 1 at the loud one.
    ///
    /// Every shape here is monotonic and lands exactly on 0 and 1 at the ends —
    /// a fade that overshoots is one that makes a clip *louder* than it is,
    /// which on a full mix is a click.
    pub fn at(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::Exponential => t * t,
            Self::Logarithmic => 1.0 - (1.0 - t) * (1.0 - t),
            // Smoothstep. Its derivative is zero at both ends, which is what
            // makes two of them meeting in the middle sound like one gesture.
            Self::SCurve => t * t * (3.0 - 2.0 * t),
        }
    }
}

/// A fade: how long, and what shape (§15.2).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Fade {
    /// In **source frames**, not ticks.
    ///
    /// A fade measured in ticks would change length when the tempo changed,
    /// and a fade that changes length is a different sound. The window
    /// converts for the handle it draws.
    pub frames: Sample,
    pub curve: FadeCurve,
    /// How the curve is **bent** between its ends, −1..1 (§15.2's "curve
    /// adjustable by dragging the fade's midpoint").
    ///
    /// *"you can bend the control node to bend the curve like fl studios
    /// too."* Zero is the shape as `curve` draws it; positive holds the
    /// gain back before letting it rise, negative brings it up early. The
    /// ends never move, so a bend is a bend and not a different length.
    /// Applied over `curve` by [`Fade::at`], which the player, the block on
    /// the arrangement and the editor's waveform all read.
    pub tension: f32,
}

impl Fade {
    /// No fade at all.
    pub const NONE: Self = Self {
        frames: 0,
        curve: FadeCurve::Linear,
        tension: 0.0,
    };

    /// The fade's gain at `t` along it, 0..1: the curve's shape, bent by the
    /// tension. The one function every reading of a fade goes through, so
    /// what is drawn is what is heard.
    pub fn at(&self, t: f64) -> f64 {
        bend(self.curve.at(t), self.tension)
    }
}

/// `t` bent by `tension`: a power curve, `t` raised to four-to-the-tension,
/// so ±1 is a quarter or four times — brought forward or held back — and 0
/// is `t` itself. The ends stay put whatever the tension.
pub fn bend(t: f64, tension: f32) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let tension = f64::from(tension.clamp(-1.0, 1.0));
    if tension == 0.0 {
        return t;
    }
    t.powf(4f64.powf(tension))
}

/// The tension that puts a linear fade's midpoint at `gain` — the inverse
/// of [`bend`] at a half, so a node dragged to a height lands under the
/// pointer rather than near it. Clamped to what a bend can reach.
pub fn tension_for_midpoint(gain: f32) -> f32 {
    // bend(0.5, k) = 0.5 ^ (4 ^ k)  ⇒  4 ^ k = ln(gain) / ln(0.5)
    let reachable = f64::from(gain).clamp(0.5f64.powi(4), 0.5f64.powf(0.25));
    let exponent = reachable.ln() / 0.5f64.ln();
    (exponent.ln() / 4f64.ln()).clamp(-1.0, 1.0) as f32
}

/// What a clip does when it reaches the end of the section it was trimmed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ClipLoopMode {
    /// Plays once and then nothing. A take.
    #[default]
    Once,
    /// Comes round again for as long as the block is long. A loop, which is
    /// what half of *"import different sounds and loops"* means.
    Loop,
}

impl ClipLoopMode {
    pub const ALL: [Self; 2] = [Self::Once, Self::Loop];

    pub fn label(self) -> &'static str {
        match self {
            Self::Once => "Once",
            Self::Loop => "Loop",
        }
    }
}

/// Whether a clip follows the song's tempo, and how (§15.1's stretch mode).
///
/// > *"audio clips arent stretching to match tempo changes in realtime right
/// > now."*
///
/// The block a clip occupies on the arrangement is measured in **ticks**, so
/// the sequencer already turns it into a sample range through the tempo map: a
/// tempo change moves that range without the player being told anything. All
/// a following clip has to do is *fill* the range it is given rather than read
/// its file at the file's own rate and stop when it runs out. That is why
/// this needs no clock of its own and no new plumbing — see
/// [`AudioClipData::read_ratio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ClipStretch {
    /// The file plays at its own rate and the block is a window onto it.
    ///
    /// **The default, and it has to be**: a take you just recorded and a
    /// one-shot you dropped in are both things whose speed is not the song's,
    /// and a clip that changed pitch the moment somebody nudged the tempo box
    /// would be the worst possible default.
    #[default]
    Off,
    /// The file is read faster or slower so that it fills its block exactly,
    /// which makes it follow the tempo — and **moves its pitch with it**,
    /// because that is what varispeed is.
    ///
    /// The mode a loop wants when its pitch should go with the tempo.
    Resample,
    /// The file fills its block exactly, as under `Resample` — so it follows
    /// the tempo — and is **heard at its own pitch**: time comes from the
    /// block, the pitch from the file (board report #60, Ty, 2026-12-03: *"an
    /// option for time stretching with stretch mode not just off and
    /// resample"*; 2026-12-04: *"i am trying to just stretch it without
    /// having it repitch"*).
    ///
    /// Read in the same aligned grains a pitch move with the switch off is
    /// (`grain_offset`, and the player's WSOLA slide), so it is that
    /// shifter's sound: clean on most material, a little granular on a large
    /// stretch of something sustained. The formant-preserving engine TDD
    /// §3.3 defers to v2 would replace the reading, not the mode.
    Stretch,
    /// At its own speed and pitch, as `Off` is — and it stays there when the
    /// song's tempo changes. Its front is on its bar like everything else;
    /// from there it plays the way it was recorded, however fast the bars
    /// go by. For a one-shot, a riser, a line of dialogue.
    ///
    /// Ty, 2026-12-04: *"there should be a setting in addition to off
    /// stretch and resample called off + ignore tempo or something along
    /// those lines that cleanly communicates what the setting does and gives
    /// users that level of control"*. `Off` follows the tempo since that
    /// day (`AudioClipData::tempo`); this is what `Off` was before it.
    IgnoreTempo,
}

impl ClipStretch {
    pub const ALL: [Self; 4] = [Self::Off, Self::Stretch, Self::Resample, Self::IgnoreTempo];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Resample => "Resample",
            Self::Stretch => "Stretch",
            Self::IgnoreTempo => "Ignore tempo",
        }
    }

    /// Whether the file fills its block — either way of stretching.
    pub fn follows_block(self) -> bool {
        matches!(self, Self::Stretch | Self::Resample)
    }

    /// Whether the file plays at its own rate and the block is a window
    /// onto it: `Off` and `IgnoreTempo`, which differ only in what a tempo
    /// change does to it.
    pub fn at_own_speed(self) -> bool {
        !self.follows_block()
    }
}

/// An audio clip's content: a reference to a file, and everything done to it
/// on the way out (TDD §15.1).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default = "AudioClipData::placeholder")]
pub struct AudioClipData {
    pub asset: AssetRef,
    /// Which mixer track this clip's audio arrives on. **`None` is the
    /// master**, matching `Channel::mixer_track`.
    ///
    /// On the **clip**, not on the lane, and for TDD §10.3's reason: a lane is
    /// a visual strip with no audio identity, so a clip dragged from one row to
    /// another must not change what it is routed through. A note clip carries
    /// its channel for exactly the same reason.
    pub mixer_track: Option<MixerTrackId>,
    /// Where in the file this clip starts and stops, in frames. Trimming is
    /// moving these; the file is untouched either way.
    pub source_start: Sample,
    pub source_end: Sample,
    /// The rate the **file** was recorded at.
    ///
    /// Held on the clip rather than looked up in whatever is holding the audio,
    /// because it is what relates the clip's *time* to the file's *frames* and
    /// two of the things that need it cannot see an audio store: the editor
    /// showing a fade in milliseconds, and the cut tool deciding where in the
    /// file a seam falls. A split that guessed proportionally is right exactly
    /// when the clip is the same length as its audio.
    ///
    /// Zero for a clip whose file could not be read, which every reader treats
    /// as "say nothing about time" rather than dividing by it.
    pub sample_rate: u32,
    /// *"changing the boost"*.
    pub gain_db: f32,
    /// −1 (left) to 1 (right).
    pub pan: f32,
    /// What is heard, in semitones, without moving through the file any
    /// faster — the player reads a shifted clip in grains
    /// ([`grain_offset`](Self::grain_offset)). Coupled to
    /// [`speed`](Self::speed) only under [`ClipStretch::Resample`], which is
    /// varispeed and couples them by definition.
    pub pitch_semitones: f32,
    /// How fast the clip moves through the file, as a multiple. With stretch
    /// off it moves the time and not the pitch; under `Resample` it is a
    /// varispeed offset on top of the block fill.
    pub speed: f64,
    pub reverse: bool,
    pub fade_in: Fade,
    pub fade_out: Fade,
    /// The clip's filters, run in order, top to bottom — empty to start
    /// (board report #63, Ty, 2026-12-05: *"this lets you easily do basic
    /// eqing without needing it on a track with an eq or filter you can
    /// easily just tweak your clips"*). Each block is the same
    /// [`FilterConfig`] the mixer's filter insert uses, so it is the same
    /// sound, the same knobs and the same code.
    ///
    /// Was one `filter`, always there; a format-3 song's is moved into the
    /// first block when it opens (`fontelle_model::storage`), and a song
    /// using a stack is written as format 4.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<ClipFilterBlock>,
    /// The id the next block is given. Never reused, so a lane aimed at a
    /// removed block does not wake up on a new one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub next_filter: u32,
    /// Bring the loudest sample up to full scale. A *display* of intent rather
    /// than a destructive pass: the player scales, the file does not change.
    pub normalize: bool,
    pub loop_mode: ClipLoopMode,
    /// Whether the clip follows the song's tempo — see [`ClipStretch`].
    ///
    /// A project written before this field carries none, and absent reads as
    /// `Off`, which is what every clip already did.
    #[serde(default)]
    pub stretch: ClipStretch,
    /// How many frames the **file** has — the most a trimmed edge can be
    /// dragged back out to.
    ///
    /// > *"if i edit my clips enough and dragging them in after cutting them
    /// > it removes the content of the audio for the section after the
    /// > cutoff if i try to expand it again."*
    ///
    /// The trim moves with the block's edges (see `fontelle_model`'s
    /// `fit_window`), and a trim cannot grow past a file it cannot see the
    /// end of. Zero is "not known", which a project written before this field
    /// reads as until the session fills it in from the take it opened.
    #[serde(default)]
    pub file_frames: Sample,
    /// Where in its cycle a **repeating** clip begins, in ticks.
    ///
    /// > *"when cutting up audio clips it actually moves the start of the
    /// > audio clip to where i cut it."*
    ///
    /// A repeating clip — looped on the arrangement (`Clip::loop_length`) or
    /// coming round in the file (`ClipLoopMode::Loop`) — has no single place
    /// in the file its block begins at, so a cut through the middle of a pass
    /// (or a left edge trimmed in) cannot be written as a trim. It is written
    /// here instead: the right half of such a cut begins this far into the
    /// cycle, and plays on from there. Zero for everything else.
    #[serde(default)]
    pub loop_phase: Tick,
    /// The tempo a clip at its own speed (`Off`) belongs to, in beats per
    /// minute: at that tempo it plays exactly as the file does, and at any
    /// other it is stretched by the difference — its pitch kept — so every
    /// beat in it stays on its beat in the song (Ty, 2026-12-04: *"change
    /// the tempo and make sure everything lines up right to fit the new
    /// tempo similar to how fl just automatically restretches everything"*).
    ///
    /// `None` is the tempo box's at the clip's start, which is what every
    /// clip written before this field was made at; a change of the box pins
    /// it first (`SetNumber` on the tempo), so the clip follows from then on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo: Option<f64>,
}

impl AudioClipData {
    /// A clip over the whole of a file `frames` frames long, changing nothing
    /// about it.
    ///
    /// **The identity.** Dragging a file onto the arrangement has to sound
    /// exactly like the file, and opening the editor and closing it again has
    /// to not be an edit — which is only true if every knob starts where it
    /// does nothing.
    pub fn whole(asset: AssetRef, frames: Sample, sample_rate: u32) -> Self {
        Self {
            asset,
            mixer_track: None,
            source_start: 0,
            source_end: frames.max(0),
            sample_rate,
            gain_db: 0.0,
            pan: 0.0,
            pitch_semitones: 0.0,
            speed: 1.0,
            reverse: false,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            filters: Vec::new(),
            next_filter: 0,
            normalize: false,
            loop_mode: ClipLoopMode::Once,
            stretch: ClipStretch::Off,
            file_frames: frames.max(0),
            loop_phase: 0,
            tempo: None,
        }
    }

    /// What `serde` fills in for a clip whose JSON is missing everything.
    ///
    /// Only ever reached through `#[serde(default)]`, and only for fields the
    /// file left out — `asset` is not one of them in any file a build of this
    /// program wrote.
    fn placeholder() -> Self {
        Self::whole(
            AssetRef {
                id: crate::AssetId::default(),
                path: std::path::PathBuf::new(),
                content_hash: 0,
                size: 0,
                kind: crate::AssetKind::Sample,
            },
            0,
            0,
        )
    }

    /// How long it is, at the file's own rate. Zero when the rate is not
    /// known.
    pub fn seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.source_frames() as f64 / f64::from(self.sample_rate)
    }

    /// How many frames of the file this clip covers.
    ///
    /// Never negative: a negative length reaches the audio thread as a loop
    /// bound and a capacity, and both of those are a crash rather than a wrong
    /// sound.
    pub fn source_frames(&self) -> Sample {
        (self.source_end - self.source_start).max(0)
    }

    /// How fast the clip moves **through the file**: file frames per clip
    /// frame, before the device-rate or block-fill ratio of
    /// [`read_ratio`](Self::read_ratio) is applied.
    ///
    /// Two answers, and the difference between them is the whole of what the
    /// stretch switch means for the pitch and speed knobs:
    ///
    /// - **Off**: the speed alone. Pitch moves what is heard and nothing
    ///   about time — *"changing pitch is stretching the audio even when
    ///   stretch is off"* was the report, and it was, because pitch used to
    ///   be folded in here.
    /// - **Resample**: speed and pitch together, because varispeed is what
    ///   `Resample` *is* — the file is read faster to fill its block, and
    ///   the pitch goes with it. An octave up and double speed are one
    ///   number here, and saying it twice gives one answer.
    pub fn time_rate(&self) -> f64 {
        let speed = self.speed.clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED);
        match self.stretch {
            // `Stretch` is `Off` here: its pitch is a pitch, not a speed.
            ClipStretch::Off | ClipStretch::Stretch | ClipStretch::IgnoreTempo => speed,
            ClipStretch::Resample => {
                (speed * self.pitch_ratio()).clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED)
            }
        }
    }

    /// How fast the file is **heard**: the rate a grain reads at, in file
    /// frames per clip frame, which is what sets the pitch.
    ///
    /// Equal to [`time_rate`](Self::time_rate) whenever the sound is a plain
    /// read of the file — every `Resample` clip, and an `Off` clip whose
    /// pitch and speed agree. Different for an `Off` clip with its pitch
    /// moved (heard faster than time moves) or its speed moved (time moves,
    /// the pitch does not), and the player then reads in grains: see
    /// [`grain_offset`](Self::grain_offset).
    pub fn read_rate(&self) -> f64 {
        match self.stretch {
            ClipStretch::Off | ClipStretch::Stretch | ClipStretch::IgnoreTempo => {
                self.pitch_ratio().clamp(MIN_CLIP_SPEED, MAX_CLIP_SPEED)
            }
            ClipStretch::Resample => self.time_rate(),
        }
    }

    /// Whether the player has to read this clip in grains, because what is
    /// heard moves at a different rate from time.
    ///
    /// A tolerance rather than an equality, because a stretch frozen onto a
    /// clip as a speed and a pitch is two numbers that agree to within the
    /// rounding of the one that was written in semitones.
    pub fn shifts_pitch(&self) -> bool {
        let time = self.time_rate();
        (self.read_rate() - time).abs() > time * 1e-6
    }

    /// The semitones, as a frequency ratio.
    fn pitch_ratio(&self) -> f64 {
        let semitones = f64::from(self.pitch_semitones.clamp(-48.0, 48.0));
        2f64.powf(semitones / 12.0)
    }

    /// Where in the file (as an offset from the clip's start, before trim,
    /// loop and reverse are applied) the grain anchored at clip frame
    /// `anchor` reads clip frame `position` from.
    ///
    /// **The whole of the pitch shifter's arithmetic.** A grain starts where
    /// the time map puts its anchor — `anchor × time_rate` — and from there
    /// reads at the heard rate. Grains are anchored every
    /// [`grain_hop`](Self::grain_hop) frames and last two hops, so any frame
    /// is inside two of them; the player sums the two under a raised-cosine
    /// window each, which adds to one exactly. When the two rates agree every
    /// grain reads the same frame and the sum is the plain read, which is why
    /// that case needs no grains at all ([`shifts_pitch`](Self::shifts_pitch)).
    ///
    /// Plain overlap-add rather than anything that looks for a period: it is
    /// pure arithmetic on the position, so it needs no state per clip and
    /// gives the same sample whatever the block size — the property every
    /// other reading here has. The cost is the usual granular colouring on a
    /// large shift, which is an honest sound for a v1 shifter and a *pure
    /// Rust* one (TDD §3.3 defers the formant-preserving engine to v2).
    pub fn grain_offset(&self, position: f64, anchor: f64) -> f64 {
        self.grain_offset_heard(position, anchor, 1.0)
    }

    /// [`grain_offset`](Self::grain_offset) with the heard rate scaled by
    /// `heard` — the [`heard_scale`](Self::heard_scale) of a `Stretch` clip,
    /// whose grains read at the file's own rate while time fills the block.
    pub fn grain_offset_heard(&self, position: f64, anchor: f64, heard: f64) -> f64 {
        anchor * self.time_rate() + (position - anchor) * self.read_rate() * heard
    }

    /// How much faster than a clip frame a `Stretch` clip's grains read:
    /// the file's own rate against the block-filling `ratio`
    /// ([`read_ratio`](Self::read_ratio)), so what is heard keeps the file's
    /// pitch however long the block is. One for every other mode, and for a
    /// clip with no block to fill.
    pub fn heard_scale(&self, file_rate: u32, device_rate: f64, ratio: f64) -> f64 {
        if self.stretch != ClipStretch::Stretch || ratio <= 0.0 || !ratio.is_finite() {
            return 1.0;
        }
        (f64::from(file_rate.max(1)) / device_rate.max(1.0)) / ratio
    }

    /// How far apart grains are anchored, in clip frames — about twenty
    /// milliseconds at the file's own rate.
    ///
    /// Long enough to hold a cycle of anything a bass plays, short enough not
    /// to smear a hit. A clip whose rate is unknown gets a hop anyway rather
    /// than a zero to divide by.
    pub fn grain_hop(&self) -> f64 {
        (f64::from(self.sample_rate) * 0.022).max(64.0)
    }

    /// How many frames of the **file** one frame of the song consumes, before
    /// [`rate`](Self::rate)'s pitch and speed are applied on top.
    ///
    /// `span` is how long one pass of the block is, in song frames — the
    /// arrangement's repeat period when it has one, and the whole block when
    /// it does not.
    ///
    /// The two modes are two different questions, and that is the whole of
    /// [`ClipStretch`]:
    ///
    /// - **Off** asks *how fast is this file*, and answers with the ratio
    ///   between its rate and the device's. The block is a window; when the
    ///   file runs out, so does the sound.
    /// - **Resample** asks *how long is this bar*, and answers with the ratio
    ///   that makes the file exactly fill it. Nothing about the file's own
    ///   rate comes into it, which is why a tempo change re-stretches the clip
    ///   with no other part of the program being told.
    ///
    /// [`time_rate`](Self::time_rate) still multiplies on top in either
    /// mode, deliberately: at their defaults a following clip locks to the
    /// bar, and moving speed or pitch is then a deliberate offset from it
    /// rather than a control that has silently stopped working.
    ///
    /// Zero for a clip with no audio or no block — the caller reads that as
    /// silence, which is the only honest answer and is never a division by it.
    pub fn read_ratio(&self, file_rate: u32, device_rate: f64, span: Sample) -> f64 {
        match self.stretch {
            ClipStretch::Off | ClipStretch::IgnoreTempo => {
                f64::from(file_rate.max(1)) / device_rate.max(1.0)
            }
            ClipStretch::Resample | ClipStretch::Stretch => {
                let frames = self.source_frames();
                if span <= 0 || frames <= 0 {
                    return 0.0;
                }
                frames as f64 / span as f64
            }
        }
    }

    /// Which frame of the **file** the clip's frame `position` comes from.
    ///
    /// Fractional, because the player interpolates between two frames — §7.6's
    /// argument, and the reason import does not resample.
    ///
    /// Past the end of a non-looping clip this is below every file — silence
    /// — rather than wrapping: a clip that wrapped instead would repeat its
    /// own front, which is the wrong sound and a confusing one to diagnose.
    pub fn source_position(&self, position: f64) -> f64 {
        self.source_at_offset(position.max(0.0) * self.time_rate())
    }

    /// Which frame of the **file** an offset of `offset` frames into the
    /// clip's range comes from — the trim, the loop and the reverse applied.
    ///
    /// One function for the plain read ([`source_position`]
    /// (Self::source_position)) and for every grain of a shifted one, so the
    /// two cannot disagree about where a loop comes round.
    pub fn source_at_offset(&self, offset: f64) -> f64 {
        let length = self.source_frames();
        let mut offset = offset;
        if self.loop_mode == ClipLoopMode::Loop && length > 0 {
            offset = offset.rem_euclid(length as f64);
        } else if offset >= length as f64 {
            // **Past the trim is silence**, not the rest of the file. The trim
            // is what the block's edge shows and where its fade-out ends; a
            // player that read on past it sounded a part of the take the
            // picture said was not there. `-1` is below every file.
            return -1.0;
        }
        if self.reverse {
            // From the last frame *inside* the clip, not from one past it: one
            // past is silence, and a reversed clip that begins with a gap is
            // the classic version of this bug.
            (self.source_start + length - 1) as f64 - offset
        } else {
            self.source_start as f64 + offset
        }
    }

    /// The fade envelope at the clip's frame `position`.
    ///
    /// The two fades **multiply**. A short clip given a long fade at each end
    /// is a real thing to ask for by dragging, and it has to produce a shape
    /// rather than a step where one of them wins.
    pub fn fade_gain(&self, position: f64) -> f32 {
        let length = self.source_frames() as f64;
        let mut gain = 1.0;
        if self.fade_in.frames > 0 {
            gain *= self.fade_in.at(position / self.fade_in.frames as f64);
        }
        if self.fade_out.frames > 0 && length > 0.0 {
            let left = length - position;
            gain *= self.fade_out.at(left / self.fade_out.frames as f64);
        }
        gain as f32
    }

    /// Whether any of the clip's filters would do anything at all.
    ///
    /// A fresh [`FilterConfig`] is a wire — a 24 dB low-pass wide open, no
    /// resonance, no drive, nothing moving it — and running an SVF per sample
    /// to reproduce its input exactly is a cost every unfiltered clip in a
    /// project would pay. This is the question the player asks before it
    /// bothers.
    pub fn filter_engaged(&self) -> bool {
        self.engaged_filters().next().is_some()
    }

    /// The blocks that do something, in order: not bypassed, and not a wire.
    pub fn engaged_filters(&self) -> impl Iterator<Item = &ClipFilterBlock> {
        self.filters
            .iter()
            .filter(|b| !b.bypass && filter_does_something(&b.filter))
    }

    /// Adds a block after the last, and says its id — `None` when the stack
    /// already holds [`MAX_CLIP_FILTERS`].
    ///
    /// A low-pass part-way down, so the first thing heard is the filter: a
    /// block that opened as a wire would read as one that does not work.
    pub fn add_filter(&mut self) -> Option<u32> {
        if self.filters.len() >= MAX_CLIP_FILTERS {
            return None;
        }
        let id = self
            .next_filter
            .max(self.filters.iter().map(|b| b.id + 1).max().unwrap_or(0));
        self.next_filter = id + 1;
        let mut filter = FilterConfig::new();
        filter.cutoff_hz = NEW_FILTER_CUTOFF_HZ;
        self.filters.push(ClipFilterBlock {
            id,
            filter,
            bypass: false,
        });
        Some(id)
    }

    /// Takes block `id` away. Whether there was one.
    pub fn remove_filter(&mut self, id: u32) -> bool {
        let before = self.filters.len();
        self.filters.retain(|b| b.id != id);
        self.filters.len() != before
    }

    /// Moves block `id` to place `to` in the stack — past the end is last.
    pub fn move_filter(&mut self, id: u32, to: usize) {
        let Some(at) = self.filters.iter().position(|b| b.id == id) else {
            return;
        };
        let block = self.filters.remove(at);
        let to = to.min(self.filters.len());
        self.filters.insert(to, block);
    }

    pub fn filter_block(&self, id: u32) -> Option<&ClipFilterBlock> {
        self.filters.iter().find(|b| b.id == id)
    }

    pub fn filter_block_mut(&mut self, id: u32) -> Option<&mut ClipFilterBlock> {
        self.filters.iter_mut().find(|b| b.id == id)
    }

    /// Where block `id` is in the stack, counting from one — what its header
    /// calls it.
    pub fn filter_number(&self, id: u32) -> Option<usize> {
        self.filters.iter().position(|b| b.id == id).map(|i| i + 1)
    }

    /// The boost as a multiplier.
    pub fn gain(&self) -> f32 {
        10f32.powf(self.gain_db.clamp(MIN_CLIP_GAIN_DB, MAX_CLIP_GAIN_DB) / 20.0)
    }
}

/// The most filters one clip holds (board report #63). Eight is more EQ
/// than a clip wants, and a ceiling keeps the player's state for them a
/// fixed size on the audio thread.
pub const MAX_CLIP_FILTERS: usize = 8;

/// Where a new block's cutoff opens.
pub const NEW_FILTER_CUTOFF_HZ: f32 = 2_000.0;

/// The most a block's gain lifts or cuts, in dB, either way.
pub const CLIP_FILTER_GAIN_DB: f32 = 24.0;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Whether one filter would change what passes through it.
pub fn filter_does_something(f: &FilterConfig) -> bool {
    f.mix > 0.0
        && (f.cutoff_hz < crate::MAX_FILTER_HZ
            || f.resonance > 0.0
            || f.drive > 0.0
            || f.env_amount != 0.0
            || f.lfo_amount > 0.0
            || f.output_db != 0.0)
}

/// One filter in a clip's stack (board report #63).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClipFilterBlock {
    /// The clip's own name for it: what a lane on one of its knobs is aimed
    /// at, and what the player keeps its state by, so a reorder moves the
    /// block and its ringing together.
    pub id: u32,
    pub filter: FilterConfig,
    /// Off for now, kept: the sound passes it untouched.
    #[serde(default)]
    pub bypass: bool,
}

/// A knob on a clip's filter block that a lane can move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ClipFilterParam {
    Cutoff,
    Resonance,
    Drive,
    /// The block's output, a cut or a boost — and on a Peak, with the
    /// resonance, how far the corner is lifted.
    Gain,
}

impl ClipFilterParam {
    pub const ALL: [Self; 4] = [Self::Cutoff, Self::Resonance, Self::Drive, Self::Gain];

    pub fn label(self) -> &'static str {
        match self {
            Self::Cutoff => "Cutoff",
            Self::Resonance => "Resonance",
            Self::Drive => "Drive",
            Self::Gain => "Gain",
        }
    }

    /// Its word in an automation address: `clip:<id>/filter<block>/<key>`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Cutoff => "cutoff",
            Self::Resonance => "resonance",
            Self::Drive => "drive",
            Self::Gain => "gain",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.key() == key)
    }

    /// Where the knob sits on its travel, 0..=1. The cutoff runs by ratio,
    /// as every cutoff knob here does; the gain from a cut to a boost with
    /// nothing done in the middle.
    pub fn get(self, f: &FilterConfig) -> f32 {
        match self {
            Self::Cutoff => {
                let (lo, hi) = (crate::MIN_FILTER_HZ, crate::MAX_FILTER_HZ);
                ((f.cutoff_hz.max(lo) / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0)
            }
            Self::Resonance => f.resonance.clamp(0.0, 1.0),
            Self::Drive => f.drive.clamp(0.0, 1.0),
            Self::Gain => {
                ((f.output_db + CLIP_FILTER_GAIN_DB) / (2.0 * CLIP_FILTER_GAIN_DB)).clamp(0.0, 1.0)
            }
        }
    }

    /// The other way: sets the knob to `t` of its travel.
    pub fn set(self, f: &mut FilterConfig, t: f32) {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Cutoff => {
                let (lo, hi) = (crate::MIN_FILTER_HZ, crate::MAX_FILTER_HZ);
                f.cutoff_hz = lo * (hi / lo).powf(t);
            }
            Self::Resonance => f.resonance = t,
            Self::Drive => f.drive = t,
            Self::Gain => f.output_db = -CLIP_FILTER_GAIN_DB + t * 2.0 * CLIP_FILTER_GAIN_DB,
        }
    }
}

/// A lane on one knob of one of a clip's filter blocks, compiled: `(song
/// sample, travel 0..=1)` points, read between in a straight line and held
/// past the ends.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipFilterCurve {
    pub block: u32,
    pub param: ClipFilterParam,
    pub points: Vec<(Sample, f32)>,
}

impl ClipFilterCurve {
    /// Its travel at song sample `at`.
    pub fn at(&self, at: Sample) -> Option<f32> {
        curve_at(&self.points, at)
    }
}

/// One audio clip, placed on the song (TDD §11.1's job, for §15's content).
///
/// The compiled counterpart of a `TimedEvent`, and it is a different shape for
/// a real reason: a note clip becomes **events** and a sampler turns them into
/// sound, but an audio clip is a **continuous stream** that has to be at one
/// place on the song and nowhere else. There is no moment to send; there is a
/// range to be inside of.
///
/// Built by `fontelle-sequencer` and read on the audio thread, so everything in
/// it is owned and nothing in it allocates once it exists.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioPlacement {
    /// Which node plays it — the audio player in front of a mixer track.
    pub target: NodeId,
    /// Which clip it came from, so the player can keep a filter's state with
    /// the clip it belongs to rather than with a position in a list.
    pub clip: ClipId,
    /// Where on the song it sounds, in samples.
    pub range: Range<Sample>,
    /// How often the content comes round, in samples — the compiled form of
    /// `Clip::loop_length`. **Zero is no repeat**, which is what every clip
    /// does by default.
    ///
    /// Not the same thing as [`ClipLoopMode`], and both exist: this is *the
    /// arrangement* repeating a block, and that is *the file* coming round
    /// when the block outlasts it. A four-bar loop dragged out to sixteen bars
    /// uses one; a one-shot dropped on a long block uses neither.
    pub repeat: Sample,
    /// How far in from the **front** of the block the automatic crossfade
    /// runs, in song samples — the length of the overlap with the clip
    /// before it on the same row (TDD §15.2). Zero is none.
    ///
    /// *"when audio clips are overlapping ... it should also blend together
    /// like a transition the timing based on how long the overlap section
    /// is."* A fact about two clips on one row, so it belongs to the
    /// placement and is worked out by the compiler — not to the clip, whose
    /// own fades ([`AudioClipData::fade_in`]) are in the file's frames and
    /// go with it wherever it is put. Both apply; see [`auto_gain`](Self::auto_gain).
    pub crossfade_in: Sample,
    /// The same, from the **back**: the overlap with the clip after it.
    pub crossfade_out: Sample,
    /// How far into its cycle the block begins, in song samples — the
    /// compiled form of [`AudioClipData::loop_phase`]. Zero for a clip that
    /// begins where its content does.
    pub phase: Sample,
    /// The clip's time map, where the tempo it is read at is not the even
    /// one: `(position in the pass, reference position)` pairs in order,
    /// both in song samples, from an implied `(0, 0)`, and carried on past
    /// the last at its slope. The player reads the file at the reference
    /// position where it would otherwise read at the position — so a clip
    /// that follows its block reaches each tempo change's share of its file
    /// at that change, and a clip at its own speed is read as if at the
    /// tempo it belongs to ([`AudioClipData::tempo`]). Empty is the even
    /// read (board report #60: *"they do not change their stretching in real
    /// time to reflect the tempo like fl studio does"*).
    pub warp: Vec<(Sample, f64)>,
    /// A **repeating** clip's beat clock: `(song samples from the block's
    /// front, beat position)` pairs in order from an implied `(0, 0)`, the
    /// beat position counted in samples at the tempo of the block's front —
    /// so [`repeat`](Self::repeat) and [`phase`](Self::phase), which are in
    /// the same units, are lengths in **beats**. Empty where the tempo does
    /// not change inside the block, and then a beat position is a song
    /// sample.
    ///
    /// Ty, 2026-12-04: *"looped clips should handle [a tempo automation]
    /// fine how the user would expect it to"*. A pass measured in song
    /// samples kept the length it had at the block's front; under a lane
    /// slowing the song every bar grew and the passes did not, so a one-bar
    /// drum loop drifted off its bars. Wrapped on this clock, pass five
    /// starts on bar five whatever the tempo did in between.
    pub beats: Vec<(Sample, f64)>,
    /// A lane on the clip's gain, compiled: `(song sample, linear gain)` in
    /// order, read between points in a straight line and held past the
    /// ends. Empty is no lane — the knob's value stands (board report #54).
    pub gain_curve: Vec<(Sample, f32)>,
    /// The same for its pan, -1 (left) to 1 (right).
    pub pan_curve: Vec<(Sample, f32)>,
    /// Lanes on its filter blocks' knobs (board report #63).
    pub filter_curves: Vec<ClipFilterCurve>,
    pub data: AudioClipData,
}

/// A piecewise-linear map from an implied `(0, 0)` through `points`, carried
/// past the last at its slope: the value at `x`, and the slope there.
fn map_at(points: &[(Sample, f64)], x: f64) -> (f64, f64) {
    let mut from = (0.0, 0.0);
    let mut slope = 1.0;
    for &(at, to) in points {
        let at = at as f64;
        slope = (to - from.1) / (at - from.0).max(1.0);
        if x < at {
            return (from.1 + slope * (x - from.0), slope);
        }
        from = (at, to);
    }
    (from.1 + slope * (x - from.0), slope)
}

/// `curve` read at `at`: a straight line between points, held past either
/// end. `None` for no curve.
fn curve_at(curve: &[(Sample, f32)], at: Sample) -> Option<f32> {
    let (first, last) = (curve.first()?, curve.last()?);
    if at <= first.0 {
        return Some(first.1);
    }
    if at >= last.0 {
        return Some(last.1);
    }
    let i = curve.partition_point(|p| p.0 <= at);
    let (a, b) = (curve[i - 1], curve[i]);
    let t = (at - a.0) as f64 / (b.0 - a.0).max(1) as f64;
    Some(a.1 + (b.1 - a.1) * t as f32)
}

impl AudioPlacement {
    /// How long one pass of its content lasts, in song samples: the repeat,
    /// or the whole block.
    pub fn pass(&self) -> Sample {
        if self.repeat > 0 {
            self.repeat
        } else if self.beats.is_empty() {
            self.frames()
        } else {
            self.beat_position(self.frames() as f64).round() as Sample
        }
    }

    /// Where `offset` song samples from the block's front fall on its
    /// [beat clock](Self::beats).
    pub fn beat_position(&self, offset: f64) -> f64 {
        if self.beats.is_empty() {
            offset
        } else {
            map_at(&self.beats, offset).0
        }
    }

    /// How fast the beat clock runs at `offset`, against song time: one
    /// at the tempo of the block's front, a half where the song is at half
    /// that tempo.
    pub fn beat_speed(&self, offset: f64) -> f64 {
        if self.beats.is_empty() {
            1.0
        } else {
            map_at(&self.beats, offset).1
        }
    }

    /// Where the file is read for `position` samples into a pass, as a
    /// position at the even rate — the [`warp`](Self::warp) read, or
    /// `position` itself without one.
    pub fn reference_position(&self, position: Sample) -> f64 {
        self.reference_at(position as f64)
    }

    /// [`reference_position`](Self::reference_position) between samples.
    pub fn reference_at(&self, position: f64) -> f64 {
        if self.warp.is_empty() {
            position
        } else {
            map_at(&self.warp, position).0
        }
    }

    /// How far through one pass of its file a clip is at `position`, 0..1
    /// for a clip that follows its block.
    pub fn content_fraction(&self, position: Sample) -> f64 {
        self.reference_position(position) / self.pass().max(1) as f64
    }

    /// How fast the reference moves at `position`: above one where the clip
    /// is gone through faster than the even rate, below where slower. One
    /// without a warp.
    pub fn warp_speed(&self, position: Sample) -> f64 {
        self.warp_speed_at(position as f64)
    }

    /// [`warp_speed`](Self::warp_speed) between samples.
    pub fn warp_speed_at(&self, position: f64) -> f64 {
        if self.warp.is_empty() {
            1.0
        } else {
            map_at(&self.warp, position).1
        }
    }

    /// The gain a lane on the clip asks for at song sample `at`, or `None`
    /// with no lane.
    pub fn gain_at(&self, at: Sample) -> Option<f32> {
        curve_at(&self.gain_curve, at)
    }

    /// The pan a lane on the clip asks for at song sample `at`, or `None`.
    pub fn pan_at(&self, at: Sample) -> Option<f32> {
        curve_at(&self.pan_curve, at)
    }

    /// How long it sounds for.
    pub fn frames(&self) -> Sample {
        (self.range.end - self.range.start).max(0)
    }

    /// The automatic crossfade's gain at song sample `at`: rising over
    /// [`crossfade_in`](Self::crossfade_in), falling over
    /// [`crossfade_out`](Self::crossfade_out), one in between — and nothing
    /// outside the block.
    ///
    /// **Equal power**: a sine on the way in, so that against the cosine the
    /// clip before it is leaving on, the two sum to constant power at every
    /// sample. They are two different recordings, and a linear blend of
    /// uncorrelated material dips three decibels in the middle — a crossfade
    /// you can hear as a dip is not a transition.
    ///
    /// Measured against the **whole block**, not a loop's pass: a one-bar
    /// loop dragged over the end of another clip fades in once, at the
    /// front, rather than stuttering in at every repeat. A fade longer than
    /// the block is the block — a clip dropped wholly inside another fades
    /// in over all of itself.
    pub fn auto_gain(&self, at: Sample) -> f32 {
        if at < self.range.start || at >= self.range.end {
            return 0.0;
        }
        let frames = self.frames();
        let offset = at - self.range.start;
        let mut gain = 1.0f64;
        let fade_in = self.crossfade_in.clamp(0, frames);
        if fade_in > 0 && offset < fade_in {
            gain *= (offset as f64 / fade_in as f64 * std::f64::consts::FRAC_PI_2).sin();
        }
        let fade_out = self.crossfade_out.clamp(0, frames);
        if fade_out > 0 {
            let left = frames - offset;
            if left <= fade_out {
                gain *= (left as f64 / fade_out as f64 * std::f64::consts::FRAC_PI_2).sin();
            }
        }
        gain as f32
    }

    /// Where in the clip's own time the song sample `at` falls, or `None` if it
    /// falls outside the block entirely.
    ///
    /// The repeat is applied here rather than in the player, so *"which frame
    /// of the clip is this"* has one answer that the waveform and the sound can
    /// both be measured against.
    pub fn position(&self, at: Sample) -> Option<Sample> {
        if self.beats.is_empty() {
            if at < self.range.start || at >= self.range.end {
                return None;
            }
            let offset = at - self.range.start + self.phase;
            return Some(if self.repeat > 0 {
                offset.rem_euclid(self.repeat)
            } else {
                offset
            });
        }
        self.position_at(at).map(|p| p.floor() as Sample)
    }

    /// [`position`](Self::position) between samples: where a repeating
    /// clip's [beat clock](Self::beats) puts song sample `at` in its pass.
    /// The player reads this rather than the whole sample, because under a
    /// changing tempo the pass moves at a rate that is not one.
    pub fn position_at(&self, at: Sample) -> Option<f64> {
        if at < self.range.start || at >= self.range.end {
            return None;
        }
        let offset = self.beat_position((at - self.range.start) as f64) + self.phase as f64;
        Some(if self.repeat > 0 {
            offset.rem_euclid(self.repeat as f64)
        } else {
            offset
        })
    }
}
