use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};

use fontelle_types::{AudioPlacement, CompiledTimeline, PPQN, Sample, Tick, TimedEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TransportState {
    Stopped = 0,
    Playing = 1,
    Recording = 2,
    Rendering = 3,
    /// The click is counting in and the playhead is standing still on the
    /// marker — see [`Transport::set_count_in`]. Never stored: it is what the
    /// reader tells the nodes about a step, while the transport itself says
    /// `Playing` or `Recording`.
    CountingIn = 4,
}

impl TransportState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Playing,
            2 => Self::Recording,
            3 => Self::Rendering,
            4 => Self::CountingIn,
            _ => Self::Stopped,
        }
    }

    /// Whether the graph runs at all. Everything except `Stopped` does: a
    /// recording pass still plays the rest of the arrangement back to the
    /// person performing over it, and an offline render is playback that
    /// isn't in real time.
    pub fn is_processing(self) -> bool {
        !matches!(self, Self::Stopped)
    }
}

/// Read by the RT thread, written by the model thread — an atomic struct, no lock
/// (TDD §6.3). When `Stopped`, the graph is not processed: the callback fills
/// silence and returns immediately, which is what delivers the near-zero idle-CPU
/// target. This must be designed in from the start, not optimised in later.
///
/// **Who writes what matters more than it looks.** The playhead is written by
/// the *RT* side, once per block, because that is the only place that knows
/// where playback actually got to. A seek is therefore not a write to the
/// playhead — it is a **request**, carried by `seek_request` plus a generation
/// counter, which the RT side applies and then publishes the result of. Having
/// both sides store into one position field means the next block silently
/// overwrites the seek before anything acts on it, and the bug shows up as a
/// transport that ignores roughly half the clicks on it.
///
/// The generation counter, rather than a comparison against the current
/// position, is also what makes "seek to where we already are" a real seek:
/// re-cueing to the point you are stopped at is an ordinary thing to ask for.
pub struct Transport {
    state: AtomicU8,
    /// Published by the RT side (see the type docs), read by everyone.
    position_sample: AtomicI64,
    seek_request: AtomicI64,
    seek_generation: AtomicU64,
    loop_start_tick: AtomicI64,
    loop_end_tick: AtomicI64,
    loop_start_sample: AtomicI64,
    loop_end_sample: AtomicI64,
    looping: AtomicU8,
    /// Whether a plugin's own editor is open — somebody is at its controls,
    /// and the audio thread has to keep running the graph for their words
    /// to reach it. Written by the window, read by the callback every block
    /// for [`crate::IdleGate::set_attended`]. On the transport because the
    /// transport is already the shared state the callback is driven by.
    attended: AtomicBool,
    /// How many callers on the main thread are waiting on the graph to run —
    /// see [`summon`](Self::summon).
    summoned: std::sync::atomic::AtomicU32,
    /// How many renders are playing the studio's plugins — see
    /// [`hold`](Self::hold).
    held: std::sync::atomic::AtomicU32,
    /// Frames of count-in still to run before the song rolls. Written by the
    /// window before it starts the transport, counted down by the reader.
    count_in: AtomicI64,
    /// Analyze Musically's preview, whose listen is a reason to run the
    /// graph — see [`wake_for_preview`](Self::wake_for_preview). Set once,
    /// read lock-free by the callback.
    preview: std::sync::OnceLock<std::sync::Arc<crate::StudyPlayer>>,
}

impl Transport {
    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(TransportState::Stopped as u8),
            position_sample: AtomicI64::new(0),
            seek_request: AtomicI64::new(0),
            seek_generation: AtomicU64::new(0),
            loop_start_tick: AtomicI64::new(0),
            loop_end_tick: AtomicI64::new(0),
            loop_start_sample: AtomicI64::new(0),
            loop_end_sample: AtomicI64::new(0),
            looping: AtomicU8::new(0),
            attended: AtomicBool::new(false),
            summoned: std::sync::atomic::AtomicU32::new(0),
            held: std::sync::atomic::AtomicU32::new(0),
            count_in: AtomicI64::new(0),
            preview: std::sync::OnceLock::new(),
        }
    }

    /// Lets Analyze Musically's preview keep the graph running while the
    /// song is stopped, for exactly as long as it plays.
    ///
    /// > *"the playhead inside analyze musically only moves when the
    /// > arrangement playhead is moving ... they should have no
    /// > correlation"*
    ///
    /// The callback runs no graph on a stopped transport unless the
    /// [`IdleGate`](crate::IdleGate) has a reason, and a listen started in
    /// the window was none of its reasons: the player's node sat
    /// unprocessed, silent, its playhead frozen, until the song rolled and
    /// carried it along. Read straight off the player's own flag, which the
    /// window raises on play and the node lowers when it runs out, so there
    /// is nothing to keep in step. A transport takes one player for its
    /// life; a second call is ignored.
    pub fn wake_for_preview(&self, player: std::sync::Arc<crate::StudyPlayer>) {
        let _ = self.preview.set(player);
    }

    /// Counts in for `frames` before the song rolls, the next time it rolls.
    ///
    /// > *"just put the playhead on the same spot frozen and count in, then
    /// > play it from there."*
    ///
    /// The playhead stands still on wherever it was put while the reader runs
    /// the graph for exactly `frames` — the click counting, the input
    /// monitored, none of the song — and then it rolls **from that same
    /// place**. Set it before starting the transport; a stop forgets it.
    pub fn set_count_in(&self, frames: Sample) {
        self.count_in.store(frames.max(0), Ordering::Release);
    }

    /// Whether a count-in is still running (or armed and not yet started).
    pub fn is_counting_in(&self) -> bool {
        self.count_in.load(Ordering::Acquire) > 0
    }

    /// Whether the graph has to run although the transport is stopped and
    /// nothing sounds: a plugin's own editor is open, the main thread has
    /// [summoned](Self::summon) it, or Analyze Musically is playing its
    /// preview ([`wake_for_preview`](Self::wake_for_preview)).
    pub fn is_attended(&self) -> bool {
        self.attended.load(Ordering::Relaxed)
            || self.summoned.load(Ordering::Acquire) > 0
            || self.preview.get().is_some_and(|p| p.playing())
    }

    /// Asks the audio thread to run the graph until [`dismiss`](Self::dismiss),
    /// whatever the transport is doing.
    ///
    /// > *"sometimes they'll just revert back to the init preset when working
    /// > on a saved project"*
    ///
    /// A stopped transport with nothing sounding costs nothing because the
    /// callback does not run the graph — and a plugin does some of its work
    /// only when it is run. Surge XT takes a state or a preset on its **next
    /// block**; a processor the main thread asks back is given up at the top
    /// of one. With the graph asleep neither ever happened: a preset chosen
    /// while stopped sat in the plugin's queue, and a save read the patch
    /// from before it.
    ///
    /// Counted rather than a flag, so two callers do not cancel each other,
    /// and apart from [`set_attended`](Self::set_attended), which the window
    /// rewrites every frame.
    pub fn summon(&self) {
        self.summoned.fetch_add(1, Ordering::AcqRel);
    }

    /// Stops the live graph while a render plays the studio's own plugins.
    ///
    /// > *"most times it just renders with nothing"* — and a sweep of every
    /// > installed instrument, in which padthv1 died when a render made a
    /// > second instance of it beside the one that was playing.
    ///
    /// A render plays the instances the studio has, so the device's callback
    /// hands its graph's plugin processors back to their bays and plays
    /// silence until every holder has [`release`](Self::release)d — what an
    /// export does in every DAW that renders with the same plugins. The
    /// song's position and state are left alone.
    pub fn hold(&self) {
        self.held.fetch_add(1, Ordering::AcqRel);
    }

    /// Takes one [`hold`](Self::hold) back.
    pub fn release(&self) {
        let mut seen = self.held.load(Ordering::Acquire);
        while seen > 0 {
            match self.held.compare_exchange_weak(
                seen,
                seen - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(now) => seen = now,
            }
        }
    }

    /// **RT.** Whether a render is playing the studio's plugins.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire) > 0
    }

    /// Takes one [`summon`](Self::summon) back.
    pub fn dismiss(&self) {
        // A loop rather than `fetch_update`, which newer compilers have
        // renamed and older ones do not know by its new name.
        let mut seen = self.summoned.load(Ordering::Acquire);
        while seen > 0 {
            match self.summoned.compare_exchange_weak(
                seen,
                seen - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(now) => seen = now,
            }
        }
    }

    /// Says whether a plugin's own editor is open. See the field.
    pub fn set_attended(&self, on: bool) {
        self.attended.store(on, Ordering::Relaxed);
    }

    pub fn state(&self) -> TransportState {
        TransportState::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn set_state(&self, state: TransportState) {
        self.state.store(state as u8, Ordering::Release);
    }

    pub fn play(&self) {
        self.set_state(TransportState::Playing);
    }

    pub fn stop(&self) {
        // A stop during a count-in calls it off: the next play is a play.
        self.count_in.store(0, Ordering::Release);
        self.set_state(TransportState::Stopped);
    }

    pub fn is_playing(&self) -> bool {
        self.state().is_processing()
    }

    /// Where playback actually is, as last published by the RT side. This is
    /// what a playhead should be drawn from.
    pub fn position_sample(&self) -> Sample {
        self.position_sample.load(Ordering::Acquire)
    }

    /// Asks the RT side to move the playhead. Takes effect at the top of the
    /// next block; `position_sample` keeps reporting where playback is until
    /// then. Negative targets land on the start of the song.
    pub fn seek(&self, sample: Sample) {
        self.seek_request.store(sample, Ordering::Relaxed);
        // Release *after* the value, so an RT thread that observes the new
        // generation is guaranteed to see the request that goes with it.
        self.seek_generation.fetch_add(1, Ordering::Release);
    }

    /// RT side: the pending seek, if there is one this caller hasn't applied.
    /// `seen` is the caller's own record of what it has already handled.
    pub fn take_seek(&self, seen: &mut u64) -> Option<Sample> {
        let generation = self.seek_generation.load(Ordering::Acquire);
        if generation == *seen {
            return None;
        }
        *seen = generation;
        Some(self.seek_request.load(Ordering::Relaxed))
    }

    /// RT side: publishes where playback got to.
    pub fn publish_position(&self, sample: Sample) {
        self.position_sample.store(sample, Ordering::Release);
    }

    pub fn loop_range_tick(&self) -> (Tick, Tick) {
        (
            self.loop_start_tick.load(Ordering::Acquire),
            self.loop_end_tick.load(Ordering::Acquire),
        )
    }

    /// The same range the RT side actually loops on.
    pub fn loop_range_sample(&self) -> (Sample, Sample) {
        (
            self.loop_start_sample.load(Ordering::Acquire),
            self.loop_end_sample.load(Ordering::Acquire),
        )
    }

    /// Loop points are ticks (TDD §6.1) and the RT thread needs samples, so
    /// both go in together.
    ///
    /// The resolution happens here, on the model thread, rather than in the
    /// callback: `TempoMap` lives in the document, the model thread may be
    /// editing it, and INVARIANT 5 says the conversion goes through the map
    /// rather than by ad-hoc arithmetic. Publishing both halves in one call is
    /// also what stops them drifting apart after a tempo edit — a loop whose
    /// ticks and samples disagree is a loop that lands somewhere else than the
    /// bar line drawn on screen.
    pub fn set_loop_range(&self, ticks: (Tick, Tick), samples: (Sample, Sample)) {
        self.loop_start_tick.store(ticks.0, Ordering::Release);
        self.loop_end_tick.store(ticks.1, Ordering::Release);
        self.loop_start_sample.store(samples.0, Ordering::Release);
        self.loop_end_sample.store(samples.1, Ordering::Release);
    }

    pub fn is_looping(&self) -> bool {
        self.looping.load(Ordering::Acquire) != 0
    }

    pub fn set_looping(&self, looping: bool) {
        self.looping.store(looping as u8, Ordering::Release);
    }
}

impl Default for Transport {
    fn default() -> Self {
        Self::new()
    }
}

/// A cheap-to-copy read of `Transport`, handed to nodes through `ProcessContext`
/// once per block rather than re-touching the atomics per sample.
#[derive(Debug, Clone, Copy)]
pub struct TransportSnapshot {
    pub state: TransportState,
    pub position_sample: Sample,
    /// The tempo in force **here**, at `position_sample`.
    ///
    /// One number rather than a map, because that is all a node ever wants and
    /// all this crate is allowed to know: a `TempoMap` belongs to
    /// `fontelle-model` and INVARIANT 4 runs the other way. It is read off the
    /// compiled timeline's tempo table, which the sequencer builds in samples
    /// for exactly this.
    ///
    /// Never zero — see [`CompiledTimeline::bpm_at`](fontelle_types::CompiledTimeline::bpm_at)
    /// — because what reads it divides by it.
    pub bpm: f32,
    /// **Where the song is**, in ticks (INVARIANT 5), at `position_sample`.
    ///
    /// Beside the tempo rather than instead of it, because they answer
    /// different questions and a node usually wants only one of them: the
    /// tempo is *how long a beat lasts* and this is *which beat it is*. A
    /// delay never needs this; anything whose pattern has to land on beat 4
    /// of every bar needs nothing else (`docs/disgusting-beat-plan.md` §3.4).
    ///
    /// Read off the compiled timeline's own table, which is where the
    /// sequencer wrote it — a node working it out from `position_sample` and
    /// `bpm` would be integrating the tempo *here* over the whole song, and
    /// one tempo change puts that out for the rest of the piece.
    ///
    /// **Fractional, and it has to be.** A whole tick is twenty-five samples
    /// at 120 bpm and 48 kHz, and this is rebuilt once a block, so a rounded
    /// answer is a staircase with treads the audio thread can hear: a node
    /// that turns the song's position into a read position takes every tread
    /// as a jump. DisgustingBeat's first release buzzed at the block rate on
    /// every sloped curve for exactly this reason — see
    /// [`CompiledTimeline::tick_at_exact`](fontelle_types::CompiledTimeline::tick_at_exact).
    /// Anything that wants *which* tick rounds this itself.
    pub position_tick: f64,
    /// How far the song moves per sample from here, in ticks.
    ///
    /// The tempo inside a span is constant, so a node walks a block with this
    /// rather than asking again per sample. A tempo change inside a block
    /// lands on the next block's snapshot, which is what every tempo-reading
    /// node in this program already assumes of `bpm`.
    pub ticks_per_sample: f64,
    /// The bar the block starts in: its signature, where it starts and the
    /// next one does, read off the song's meter (Ty, 2026-10-19: *"the
    /// metronome absolutely needs to match the correct signature you are
    /// in"*). What a plugin is told and a pattern locks to.
    pub bar: fontelle_types::BarHere,
    /// The beats that fall inside this block, and how hard: what the click
    /// plays. Worked out here, where the meter and the tempo table both are,
    /// so a click lands on its tick whatever the tempo does.
    pub clicks: Clicks,
    /// The tempo and bar size at the top of the song, which a latency
    /// measured in beats is sized by — once, for the whole song.
    pub opening_bpm: f32,
    pub song_bar: fontelle_types::BarSize,
}

/// The most beats one block can hold: a block of 512 frames at 48 kHz is
/// ten milliseconds, and sixty-fourths at 300 bpm are twelve and a half.
pub const MAX_CLICKS: usize = 16;

/// The beats inside one block: where each falls, in frames from the block's
/// start, and how hard it is. A fixed array, so a snapshot stays a copy and
/// the audio thread never allocates for it (INVARIANT 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clicks {
    at: [(u32, fontelle_types::Accent); MAX_CLICKS],
    len: u8,
}

impl Default for Clicks {
    fn default() -> Self {
        Self {
            at: [(0, fontelle_types::Accent::Beat); MAX_CLICKS],
            len: 0,
        }
    }
}

impl Clicks {
    /// One more, if there is room; a beat past the sixteenth in one block is
    /// one nobody could hear apart from its neighbours.
    pub fn push(&mut self, offset: u32, accent: fontelle_types::Accent) {
        if usize::from(self.len) < MAX_CLICKS {
            self.at[usize::from(self.len)] = (offset, accent);
            self.len += 1;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, fontelle_types::Accent)> + '_ {
        self.at[..usize::from(self.len)].iter().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// How big the song's own bar is.
fn song_bar(timeline: &CompiledTimeline) -> fontelle_types::BarSize {
    let (top, bottom) = timeline.meter.song_size();
    fontelle_types::BarSize::of(top, bottom)
}

/// The beats of `timeline`'s meter that fall in the song-time `range`.
///
/// By tick: the block covers `[tick_at(start), tick_at(end))`, half-open, so
/// a beat on a block boundary belongs to exactly one block — the next one —
/// and is never played twice or skipped. Its sample comes off the tempo
/// table.
fn clicks_in(timeline: &CompiledTimeline, range: &Range<Sample>) -> Clicks {
    let mut clicks = Clicks::default();
    if range.end <= range.start {
        return clicks;
    }
    let from = timeline.tick_at_exact(range.start).ceil() as i64;
    let to = timeline.tick_at_exact(range.end).ceil() as i64;
    let last = (range.end - range.start - 1) as f64;
    timeline.meter.each_beat(from..to, |tick, accent| {
        let at = timeline.sample_at_tick(tick as f64) - range.start as f64;
        clicks.push(at.round().clamp(0.0, last) as u32, accent);
    });
    clicks
}

/// The count-in's beats in `range`: one every beat of the bar the playhead
/// stands in, counted back from `playhead`, accented as that bar is — so the
/// count is the bar it leads into, 7/8 and its grouping included.
fn count_clicks(timeline: &CompiledTimeline, range: &Range<Sample>, playhead: Sample) -> Clicks {
    let mut clicks = Clicks::default();
    let tick = timeline.tick_at_exact(playhead).max(0.0);
    let here = timeline.meter.here(tick.floor() as i64);
    let beat_ticks = 4.0 * fontelle_types::PPQN as f64 / f64::from(here.bottom.max(1));
    let beat = beat_ticks
        / timeline
            .ticks_per_sample_at(playhead)
            .max(f64::MIN_POSITIVE);
    if beat < 1.0 || range.end <= range.start {
        return clicks;
    }
    let top = here.top.max(1);
    let nearest = ((playhead - range.end) as f64 / beat).floor().max(1.0) as u32;
    let farthest = ((playhead - range.start) as f64 / beat).ceil() as u32 + 1;
    // Farthest first, so they come out in the order they sound.
    for k in (nearest..=farthest).rev() {
        let at = playhead - (f64::from(k) * beat).round() as i64;
        if at < range.start || at >= range.end {
            continue;
        }
        let in_bar = (top - k % top) % top;
        clicks.push(
            (at - range.start) as u32,
            timeline.meter.accent(here.bar, in_bar),
        );
    }
    clicks
}

impl Default for TransportSnapshot {
    /// A stopped transport at the top of a song at the default tempo.
    ///
    /// It exists so that the places that build one by hand — most of them
    /// tests — can name the two or three fields they care about and let the
    /// musical ones be musical: 4/4, with nothing to click.
    fn default() -> Self {
        Self {
            state: TransportState::Stopped,
            position_sample: 0,
            bpm: fontelle_types::DEFAULT_BPM,
            position_tick: 0.0,
            ticks_per_sample: fontelle_types::DEFAULT_BPM as f64 / 60.0 * PPQN as f64
                / fontelle_types::DEFAULT_SAMPLE_RATE,
            bar: fontelle_types::BarHere::default(),
            clicks: Clicks::default(),
            opening_bpm: fontelle_types::DEFAULT_BPM,
            song_bar: fontelle_types::BarSize::default(),
        }
    }
}

/// What the caller should do with the next chunk of the buffer it is filling.
/// Returned by [`TransportReader::next_step`].
pub struct Step<'a> {
    /// Frames this step covers. Always at least one when the caller asked for
    /// at least one, so a driving loop always terminates.
    pub frames: usize,
    /// The song-time range to render. Empty when `process` is false.
    pub range: Range<Sample>,
    /// The timeline events falling in `range`. Empty when `process` is false.
    pub events: &'a [TimedEvent],
    /// Every audio clip on the timeline (TDD §15). **Not** narrowed to `range`
    /// the way `events` is: an event is a moment and can be cursored past, and
    /// a clip is a range that a block either falls inside or does not — so the
    /// player asks that question per placement, and there is nothing to
    /// advance. Empty when `process` is false.
    pub audio: &'a [AudioPlacement],
    pub snapshot: TransportSnapshot,
    /// The graph must be reset *before* this step: a stop, a seek, or a loop
    /// wrap has cut the audio off from what came before it.
    pub reset: bool,
    /// False means fill `frames` frames with silence and run no nodes.
    pub process: bool,
    /// Ramp this step up from silence: it starts where a seek jumped to.
    pub fade_in: bool,
    /// Ramp this step down to silence: a seek jumps at the next one.
    pub fade_out: bool,
}

/// The RT half of the transport: the piece that turns "what does `Transport`
/// say" into "what do I render this block".
///
/// It exists as a type of its own, rather than as code inside the audio
/// callback, for one reason: the callback can only be driven by a real sound
/// card, and every interesting transport behaviour — stop cutting the tails, a
/// seek rewinding the event cursor, a loop splitting a block at its seam — is
/// then testable only by ear. All of it lives here, and the callback is a loop
/// around `next_step`.
///
/// Everything it does is allocation-free and lock-free, so it runs where it
/// has to (INVARIANT 1).
pub struct TransportReader {
    position: Sample,
    event_cursor: usize,
    seen_seek: u64,
    processing: bool,
    /// A seek asked for while playing and not yet made — the newest wins.
    pending_seek: Option<Sample>,
    /// Frames played since the last jump while playing.
    since_seek: usize,
    /// The last step faded out ahead of a jump: the next one makes it.
    jumping: bool,
}

/// While playing, a seek lands at most this often, in frames — about 43 ms
/// at 48 kHz (board report #62: *"weird piercing screeching sound when
/// dragging time bar in large projects"*). A drag along the time bar seeks
/// on every pointer move; made every block, a slow drag replays the same
/// few milliseconds as a tone at the block rate.
pub const SEEK_SPACING_FRAMES: usize = 2_048;

/// The fade out before a jump while playing, and the fade in after it, in
/// frames: long enough that cutting every voice mid-wave is not a click.
pub const SEEK_FADE_FRAMES: usize = 128;

impl TransportReader {
    pub fn new() -> Self {
        Self {
            position: 0,
            event_cursor: 0,
            seen_seek: 0,
            processing: false,
            pending_seek: None,
            since_seek: SEEK_SPACING_FRAMES,
            jumping: false,
        }
    }

    /// Where this reader thinks playback is. `Transport::position_sample` is
    /// the published copy of the same thing.
    pub fn position(&self) -> Sample {
        self.position
    }

    /// Decides the next chunk of at most `max_block` frames, out of the
    /// `frames_remaining` the caller still has to fill.
    ///
    /// Called in a loop until the caller's buffer is full — a callback is
    /// usually one step, and becomes two when a loop seam falls inside it.
    ///
    /// `awake` is the caller's answer to "does the graph have to run even
    /// though the transport is stopped" — see [`crate::IdleGate`]. It produces
    /// an *audition* step: the graph runs, but the playhead does not move and
    /// the timeline contributes nothing, because nothing is playing back. That
    /// is what makes a keyboard audible with the transport stopped without
    /// making the song creep forward under it.
    /// Repositions the event cursor into `timeline` for the current playhead.
    ///
    /// Called when a **new** timeline has been published mid-playback: the old
    /// cursor is an index into a `Vec` that no longer exists, and carrying it
    /// across the swap either replays events already played or skips ones that
    /// have not been. A binary search, once, only when something changed —
    /// which is why [`crate::TimelineSource::has_update`] is asked separately.
    pub fn retarget(&mut self, timeline: &CompiledTimeline) {
        self.event_cursor = timeline.cursor_at(self.position);
    }

    pub fn next_step<'t>(
        &mut self,
        transport: &Transport,
        timeline: &'t CompiledTimeline,
        frames_remaining: usize,
        max_block: usize,
        awake: bool,
    ) -> Step<'t> {
        let state = transport.state();
        let mut reset = false;

        // A seek is applied whether or not the transport is running: moving
        // the playhead while stopped is what cueing up a section *is*. While
        // playing it is spaced out and faded (`SEEK_SPACING_FRAMES`).
        if let Some(target) = transport.take_seek(&mut self.seen_seek) {
            self.pending_seek = Some(target.max(0));
        }
        let process = state.is_processing();
        let (mut fade_in, mut fade_out) = (false, false);
        let playing_on = process && self.processing;
        if let Some(target) = self.pending_seek {
            if !playing_on || self.jumping {
                // Stopped, just starting, or the fade out is done: jump.
                self.position = target;
                self.event_cursor = timeline.cursor_at(self.position);
                self.pending_seek = None;
                self.since_seek = 0;
                reset = true;
                fade_in = playing_on;
                self.jumping = false;
            } else if self.since_seek >= SEEK_SPACING_FRAMES {
                // First a fade out where it is; the jump is the next step.
                fade_out = true;
                self.jumping = true;
            }
        }
        // The transition, not the state: resetting the graph on every idle
        // block is exactly the per-block work stopping was meant to avoid.
        if self.processing && !process {
            reset = true;
        }
        self.processing = process;

        if !process {
            transport.publish_position(self.position);
            let snapshot = TransportSnapshot {
                state,
                position_sample: self.position,
                bpm: timeline.bpm_at(self.position),
                position_tick: timeline.tick_at_exact(self.position),
                ticks_per_sample: timeline.ticks_per_sample_at(self.position),
                bar: timeline.meter.here(timeline.tick_at(self.position)),
                clicks: Clicks::default(),
                opening_bpm: timeline.bpm_at(0),
                song_bar: song_bar(timeline),
            };
            if awake {
                // Audition: run the graph over a block's worth of time without
                // moving the playhead, and hand it no timeline events — the
                // song is stopped, and only what is being played live should
                // sound. The range repeats rather than advances, which is
                // exactly right: nodes take their frame count from its length
                // and none of them cares where a stopped playhead sits.
                let frames = frames_remaining.min(max_block).max(1);
                return Step {
                    frames,
                    range: self.position..self.position + frames as i64,
                    events: &[],
                    // Nor any clips: the song is stopped and only what is
                    // played live should sound.
                    audio: &[],
                    snapshot,
                    reset,
                    process: true,
                    fade_in: false,
                    fade_out: false,
                };
            }
            return Step {
                // Silence is not chunked. A block size is what the graph
                // renders in; zeroing a buffer has no such constraint, and
                // walking a stopped callback in 128-frame steps is per-block
                // work in exactly the state that is supposed to have none
                // (TDD §6.3).
                frames: frames_remaining.max(1),
                range: self.position..self.position,
                events: &[],
                audio: &[],
                snapshot,
                reset,
                process: false,
                fade_in: false,
                fade_out: false,
            };
        }

        let frames = frames_remaining.min(max_block).max(1);
        let frames = if fade_out {
            frames.min(SEEK_FADE_FRAMES)
        } else {
            frames
        };

        // **The count-in.** The graph runs — the click is a node, and so is
        // whatever the input is being monitored through — but the playhead
        // stays where it is and the song contributes nothing. Its nodes are
        // told `CountingIn`, and a range that runs **up to** the playhead,
        // so the click can count the beats that are left.
        let left = transport.count_in.load(Ordering::Acquire);
        if left > 0 {
            let frames = frames.min(left as usize);
            transport
                .count_in
                .fetch_sub(frames as i64, Ordering::AcqRel);
            transport.publish_position(self.position);
            let start = self.position - left;
            let range = start..start + frames as i64;
            return Step {
                frames,
                range: range.clone(),
                events: &[],
                audio: &[],
                snapshot: TransportSnapshot {
                    state: TransportState::CountingIn,
                    position_sample: self.position,
                    bpm: timeline.bpm_at(self.position),
                    position_tick: timeline.tick_at_exact(self.position),
                    ticks_per_sample: timeline.ticks_per_sample_at(self.position),
                    bar: timeline.meter.here(timeline.tick_at(self.position)),
                    clicks: count_clicks(timeline, &range, self.position),
                    opening_bpm: timeline.bpm_at(0),
                    song_bar: song_bar(timeline),
                },
                reset,
                process: true,
                fade_in,
                fade_out,
            };
        }

        // An empty or inverted range is what a half-finished drag produces,
        // and it has no honest interpretation: clamping to it yields
        // zero-frame steps, which spin the audio callback forever.
        let (loop_start, loop_end) = transport.loop_range_sample();
        let looping = transport.is_looping() && loop_end > loop_start;

        if looping && self.position >= loop_end {
            // Lazily, at the top of the step that would have run past the
            // seam, so the wrap and a seek share one code path. A playhead
            // that was outside the loop when looping was switched on is
            // pulled into it here too.
            self.position = loop_start;
            self.event_cursor = timeline.cursor_at(loop_start);
            // A hard cut, like a seek: a note still sounding at the seam has
            // its note-off on the far side of it, so carrying voices across
            // leaves them stuck for as long as the loop runs. Crossfading the
            // seam instead is a real refinement and a later one.
            reset = true;
        }

        let frames = if looping {
            frames.min((loop_end - self.position) as usize)
        } else {
            frames
        };

        let range = self.position..self.position + frames as i64;
        let events = timeline.events_for_block(&mut self.event_cursor, range.clone());
        self.position = range.end;
        transport.publish_position(self.position);
        self.since_seek = self.since_seek.saturating_add(frames);

        Step {
            frames,
            snapshot: TransportSnapshot {
                state,
                // The block's *start*: what a node asks "where am I" about is
                // the audio it is being asked to render, not where the
                // playhead will be once it has.
                position_sample: range.start,
                // And the tempo there, for the same reason: a delay synced to
                // the song is asking how long a beat is *in this block*.
                bpm: timeline.bpm_at(range.start),
                // And where in the song that is, which is a different
                // question (§3.4 of `docs/disgusting-beat-plan.md`) and the one a
                // pattern locked to the bar is asking.
                position_tick: timeline.tick_at_exact(range.start),
                ticks_per_sample: timeline.ticks_per_sample_at(range.start),
                bar: timeline.meter.here(timeline.tick_at(range.start)),
                clicks: clicks_in(timeline, &range),
                opening_bpm: timeline.bpm_at(0),
                song_bar: song_bar(timeline),
            },
            range,
            events,
            audio: &timeline.audio,
            reset,
            process: true,
            fade_in,
            fade_out,
        }
    }
}

impl Default for TransportReader {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fontelle_types::{CompiledTimeline, EventPayload, NodeId, TimedEvent};

    const BLOCK: usize = 128;

    fn note_on(sample: Sample) -> TimedEvent {
        TimedEvent {
            sample,
            target: NodeId::default(),
            payload: EventPayload::NoteOn {
                key: 60,
                velocity: 100,
                pan: 0,
                fine_pitch: 0,
                release: 0,
                mod_x: 0,
                mod_y: 0,
                voice_context: 0,
            },
        }
    }

    fn timeline(samples: &[Sample]) -> CompiledTimeline {
        CompiledTimeline {
            events: samples.iter().copied().map(note_on).collect(),
            index: Vec::new(),
            tempo: Vec::new(),
            audio: Vec::new(),
            ..Default::default()
        }
    }

    fn playing() -> Transport {
        let transport = Transport::new();
        transport.set_state(TransportState::Playing);
        transport
    }

    #[test]
    fn a_new_transport_is_stopped_at_the_start_of_the_song() {
        let transport = Transport::new();
        assert_eq!(transport.state(), TransportState::Stopped);
        assert_eq!(transport.position_sample(), 0);
    }

    #[test]
    fn a_seek_is_a_request_the_rt_side_observes_exactly_once() {
        let transport = Transport::new();
        let mut seen = 0;
        assert_eq!(
            transport.take_seek(&mut seen),
            None,
            "nothing asked for yet"
        );

        transport.seek(48_000);
        assert_eq!(transport.take_seek(&mut seen), Some(48_000));
        assert_eq!(
            transport.take_seek(&mut seen),
            None,
            "a seek already applied must not be applied again every block"
        );
    }

    #[test]
    fn seeking_to_where_the_playhead_already_is_still_seeks() {
        // The generation counter, not the value, is what makes a seek a seek:
        // stopping at bar 5 and pressing "go to bar 5" is a real request to
        // re-cue, and comparing positions would swallow it.
        let transport = Transport::new();
        let mut seen = 0;
        transport.seek(0);
        assert_eq!(transport.take_seek(&mut seen), Some(0));
    }

    #[test]
    fn the_playhead_is_published_by_the_rt_side_and_a_seek_does_not_write_it() {
        // Two writers to one atomic is the bug this shape exists to prevent:
        // the RT thread advances the playhead every block, so if `seek` wrote
        // the same field the next block would overwrite it before anything
        // acted on it.
        let transport = Transport::new();
        transport.publish_position(1_000);
        assert_eq!(transport.position_sample(), 1_000);

        transport.seek(0);
        assert_eq!(
            transport.position_sample(),
            1_000,
            "the playhead still reads where playback actually is until the RT side applies the seek"
        );
    }

    #[test]
    fn a_stopped_transport_produces_silence_and_does_not_advance() {
        let transport = Transport::new();
        let timeline = timeline(&[0, 100]);
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            !step.process,
            "TDD §6.3: stopped means the graph is not processed"
        );
        assert_eq!(
            step.frames, BLOCK,
            "the callback still has a buffer to fill"
        );
        assert!(step.events.is_empty());

        reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(
            transport.position_sample(),
            0,
            "a stopped playhead stays where it is"
        );
    }

    #[test]
    fn silence_is_served_whole_rather_than_walked_in_blocks() {
        let transport = Transport::new();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, 4 * BLOCK, BLOCK, false);
        assert_eq!(
            step.frames,
            4 * BLOCK,
            "a stopped callback is one memset, not four trips round the driving loop"
        );
    }

    #[test]
    fn stopping_resets_the_graph_once_and_not_every_block_afterwards() {
        let transport = playing();
        let timeline = timeline(&[0]);
        let mut reader = TransportReader::new();
        reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);

        transport.set_state(TransportState::Stopped);
        let stop = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(stop.reset, "voices sounding at the stop must be cut");

        let idle = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            !idle.reset,
            "resetting every idle block is work the near-zero idle CPU target cannot afford"
        );
    }

    #[test]
    fn playing_walks_the_timeline_in_block_sized_steps() {
        let transport = playing();
        let timeline = timeline(&[0, 200]);
        let mut reader = TransportReader::new();

        let first = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(first.process);
        assert_eq!(first.range, 0..BLOCK as Sample);
        assert_eq!(first.events.len(), 1, "the event at 0");
        assert_eq!(transport.position_sample(), BLOCK as Sample);

        let second = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(second.range, BLOCK as Sample..2 * BLOCK as Sample);
        assert_eq!(second.events.len(), 1, "the event at 200");
    }

    #[test]
    fn a_short_callback_is_served_in_one_step_not_padded_to_a_full_block() {
        let transport = playing();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, 85, BLOCK, false);
        assert_eq!(step.frames, 85);
        assert_eq!(step.range, 0..85);
    }

    #[test]
    fn a_seek_forwards_skips_the_events_it_jumped_over() {
        let transport = playing();
        let timeline = timeline(&[0, 48_000]);
        let mut reader = TransportReader::new();

        transport.seek(47_990);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            step.reset,
            "the audio now belongs to a different part of the song"
        );
        assert_eq!(step.range.start, 47_990);
        assert_eq!(
            step.events.len(),
            1,
            "the event at 48000 falls in this block; the one at 0 was jumped over"
        );
        assert_eq!(step.events[0].sample, 48_000);
    }

    #[test]
    fn a_seek_backwards_replays_the_events_after_it() {
        // The event cursor only ever advanced. Seeking back to the start
        // would leave it past every event in the piece, so playback from bar 1
        // would be silent — the single most obvious way a first transport
        // implementation goes wrong.
        let transport = playing();
        let timeline = timeline(&[0, 200]);
        let mut reader = TransportReader::new();
        for _ in 0..4 {
            reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        }

        transport.seek(0);
        // While playing a jump is faded out first (`scrub_tests`), and made
        // on the step after.
        let out = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(out.fade_out);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(step.range.start, 0);
        assert_eq!(step.events.len(), 1, "the event at 0 plays again");
    }

    #[test]
    fn a_seek_is_applied_while_stopped_so_the_playhead_can_be_scrubbed() {
        let transport = Transport::new();
        let timeline = timeline(&[0, 200]);
        let mut reader = TransportReader::new();

        transport.seek(5_000);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(!step.process);
        assert_eq!(
            transport.position_sample(),
            5_000,
            "a stopped playhead still follows the seek — that is what scrubbing is"
        );

        transport.set_state(TransportState::Playing);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(
            step.range.start, 5_000,
            "play starts from where it was cued"
        );
    }

    #[test]
    fn a_negative_seek_lands_on_the_start_of_the_song() {
        let transport = playing();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        transport.seek(-4_800);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(step.range.start, 0);
    }

    #[test]
    fn a_loop_never_renders_past_its_end() {
        let transport = playing();
        transport.set_loop_range((0, 960), (0, 1_000));
        transport.set_looping(true);
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        for _ in 0..40 {
            let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
            assert!(
                step.frames > 0,
                "a zero-frame step would spin the callback forever"
            );
            assert!(
                step.range.end <= 1_000,
                "rendered {:?}, past the loop end",
                step.range
            );
        }
    }

    #[test]
    fn a_loop_splits_the_block_that_crosses_it_and_wraps_to_the_start() {
        let transport = playing();
        transport.set_loop_range((0, 96), (0, 100));
        transport.set_looping(true);
        let timeline = timeline(&[0]);
        let mut reader = TransportReader::new();

        let first = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(
            first.frames, 100,
            "clipped to the loop end, not the full block"
        );
        assert_eq!(first.events.len(), 1);

        let wrapped = reader.next_step(&transport, &timeline, BLOCK - 100, BLOCK, false);
        assert_eq!(
            wrapped.range.start, 0,
            "the rest of the callback comes from the loop start"
        );
        assert!(
            wrapped.reset,
            "a note still sounding at the seam has its note-off on the other side of it"
        );
        assert_eq!(
            wrapped.events.len(),
            1,
            "the event at 0 plays on every pass"
        );
    }

    #[test]
    fn playback_starting_before_the_loop_runs_into_it_rather_than_jumping() {
        // A lead-in. Pressing play from a bar before the loop and hearing the
        // bar before the loop is what every DAW does, and it is how you get a
        // running start into the section you are working on.
        let transport = playing();
        transport.set_loop_range((0, 96), (1_000, 2_000));
        transport.set_looping(true);
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(step.range, 0..BLOCK as Sample);
        assert!(
            !step.reset,
            "nothing has been cut off — this is ordinary playback"
        );
    }

    #[test]
    fn a_playhead_past_the_loop_end_is_pulled_back_into_it() {
        // Past the end is the case with no honest reading: the loop is on, so
        // that stretch of the song is not going to be reached by playing
        // forwards.
        let transport = playing();
        transport.seek(5_000);
        transport.set_loop_range((0, 96), (1_000, 2_000));
        transport.set_looping(true);
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(step.range.start, 1_000);
    }

    #[test]
    fn a_degenerate_loop_range_plays_straight_through() {
        // An empty or inverted range is what a half-finished drag in the UI
        // produces. Honouring it literally means either a zero-frame step
        // (which spins the audio callback forever) or silence with no
        // explanation.
        let transport = playing();
        transport.set_loop_range((960, 960), (1_000, 1_000));
        transport.set_looping(true);
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let first = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(first.range, 0..BLOCK as Sample);
        let second = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(
            second.range.start, BLOCK as Sample,
            "not stuck at the loop point"
        );
    }

    #[test]
    fn loop_points_are_ticks_and_samples_together() {
        // TDD §6.1: musical time is ticks, audio time is samples, and they are
        // never conflated. The RT thread cannot run a `TempoMap` lookup
        // against a map the model thread may be editing, so the resolution
        // happens off-thread and both forms are published in one call — which
        // is also what stops them drifting apart.
        let transport = Transport::new();
        transport.set_loop_range((960, 3_840), (24_000, 96_000));
        assert_eq!(transport.loop_range_tick(), (960, 3_840));
        assert_eq!(transport.loop_range_sample(), (24_000, 96_000));
    }

    #[test]
    fn recording_and_rendering_process_the_graph_and_only_stopped_does_not() {
        assert!(TransportState::Playing.is_processing());
        assert!(TransportState::Recording.is_processing());
        assert!(TransportState::Rendering.is_processing());
        assert!(!TransportState::Stopped.is_processing());
    }
}

#[cfg(test)]
mod audition_tests {
    use super::*;
    use fontelle_types::{CompiledTimeline, EventPayload, NodeId, TimedEvent};

    const BLOCK: usize = 128;

    fn timeline_with_a_note_at(sample: Sample) -> CompiledTimeline {
        CompiledTimeline {
            events: vec![TimedEvent {
                sample,
                target: NodeId::default(),
                payload: EventPayload::NoteOn {
                    key: 60,
                    velocity: 100,
                    pan: 0,
                    fine_pitch: 0,
                    release: 0,
                    mod_x: 0,
                    mod_y: 0,
                    voice_context: 0,
                },
            }],
            index: Vec::new(),
            tempo: Vec::new(),
            audio: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn an_awake_stopped_transport_runs_the_graph_over_a_real_block() {
        let transport = Transport::new();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, true);
        assert!(step.process, "somebody is playing; the graph has to run");
        assert_eq!(
            step.range.end - step.range.start,
            BLOCK as i64,
            "a block's worth of time, so nodes render a block's worth of audio"
        );
    }

    #[test]
    fn auditioning_does_not_move_the_playhead() {
        // Holding a chord down with the transport stopped must not walk the
        // song forward underneath it.
        let transport = Transport::new();
        transport.seek(50_000);
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        for _ in 0..10 {
            reader.next_step(&transport, &timeline, BLOCK, BLOCK, true);
        }
        assert_eq!(transport.position_sample(), 50_000);
    }

    #[test]
    fn auditioning_plays_nothing_from_the_timeline() {
        // The transport is stopped, so the song is not playing — only what is
        // being played live. A stopped transport that dribbled out the
        // arrangement's notes would be the worst of both states.
        let transport = Transport::new();
        let timeline = timeline_with_a_note_at(0);
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, true);
        assert!(step.process);
        assert!(step.events.is_empty());
    }

    #[test]
    fn auditioning_does_not_consume_the_events_playback_will_need() {
        // The audition path must leave the event cursor alone: pressing play
        // after noodling has to start the song from the top, not from
        // wherever the cursor was dragged to.
        let transport = Transport::new();
        let timeline = timeline_with_a_note_at(0);
        let mut reader = TransportReader::new();

        for _ in 0..4 {
            reader.next_step(&transport, &timeline, BLOCK, BLOCK, true);
        }

        transport.play();
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(step.events.len(), 1, "the note at 0 is still there to play");
    }

    #[test]
    fn a_stopped_transport_with_nothing_playing_still_runs_nothing() {
        let transport = Transport::new();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(!step.process, "TDD §6.3's idle path is still the default");
    }

    #[test]
    fn being_awake_makes_no_difference_once_the_transport_is_rolling() {
        let transport = Transport::new();
        transport.play();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();

        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, true);
        assert_eq!(step.range, 0..BLOCK as Sample, "ordinary playback");
    }
}

/// Board report #62 (Ty, 2026-12-03): *"weird piercing screeching sound when
/// dragging time bar in large projects"*. A drag along the time bar seeks
/// every pointer move; applied every block, a slow drag replays the same few
/// milliseconds over and over — a tone at the block rate — and every jump
/// cuts every voice mid-wave. So while playing a seek lands at most once per
/// [`SEEK_SPACING_FRAMES`], the newest wins, and each jump is a fade out
/// at the old place and a fade in at the new.
#[cfg(test)]
mod scrub_tests {
    use super::*;
    use fontelle_types::CompiledTimeline;

    const BLOCK: usize = 128;

    fn playing() -> Transport {
        let transport = Transport::new();
        transport.set_state(TransportState::Playing);
        transport
    }

    #[test]
    fn a_drag_of_seeks_while_playing_jumps_at_most_once_per_spacing() {
        let transport = playing();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();
        reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        let (mut resets, mut frames) = (0, 0);
        let mut last = 0;
        for i in 0..400 {
            last = 48_000 + i * 10;
            transport.seek(last);
            let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
            resets += usize::from(step.reset);
            frames += step.frames;
        }
        let allowed = frames / SEEK_SPACING_FRAMES + 2;
        assert!(
            resets <= allowed,
            "{resets} jumps in {frames} frames; at most {allowed}"
        );
        assert!(resets > 1, "the drag is still followed");
        // The drag stops: the place last asked for is where it lands.
        for _ in 0..(SEEK_SPACING_FRAMES / BLOCK + 4) {
            reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        }
        assert!(
            transport.position_sample() >= last,
            "the last seek landed: at {} after asking for {last}",
            transport.position_sample()
        );
    }

    #[test]
    fn a_jump_while_playing_fades_out_where_it_was_and_in_where_it_lands() {
        let transport = playing();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();
        for _ in 0..40 {
            reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        }
        let was = reader.position();
        transport.seek(96_000);
        let out = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            out.process && out.fade_out && !out.reset,
            "first a fade out"
        );
        assert_eq!(out.range.start, was, "at the old place");
        assert!(out.frames <= SEEK_FADE_FRAMES);
        let back = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            back.reset && back.fade_in && !back.fade_out,
            "then the jump, faded in"
        );
        assert_eq!(back.range.start, 96_000);
        let on = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(
            !on.fade_in && !on.fade_out && !on.reset,
            "then plain playback"
        );
    }

    #[test]
    fn a_seek_while_stopped_lands_at_once() {
        let transport = Transport::new();
        let timeline = CompiledTimeline::empty();
        let mut reader = TransportReader::new();
        transport.seek(1_000);
        let step = reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert!(!step.fade_out);
        assert_eq!(transport.position_sample(), 1_000);
        transport.seek(2_000);
        reader.next_step(&transport, &timeline, BLOCK, BLOCK, false);
        assert_eq!(
            transport.position_sample(),
            2_000,
            "cueing is never held back"
        );
    }
}
