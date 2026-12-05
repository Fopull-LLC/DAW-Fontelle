use fontelle_types::{ChannelId, ClipId, LaneId, MarkerId, PPQN, PrefabId, Sample, Tick};

use crate::arena::Arena;

use crate::channel::Channel;
use crate::clip::{Clip, ClipSource};
use crate::lane::Lane;
use crate::mixer::Mixer;
use crate::prefab::Prefab;

/// What a bundle says about itself, as opposed to the song inside it.
///
/// **None of this is the song.** Two machines sharing one song keep two of
/// these, and they differ by design — the joiner's copy may be called
/// "Song (2)" in its own *Shared* folder, and each side counts its own saves
/// — so none of it is in [`Project::sync_hash`] and no edit carries it
/// (`docs/collab-plan.md` §5.6).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    pub created: String, // ISO-8601; kept as a plain string to avoid a chrono dep here
    pub app_version: String,
    pub format_version: u32,
    /// Never repeated. Minted when a project is created; carried by every
    /// copy a join makes; a Save As mints a new one and records where it came
    /// from in [`forked_from`](Self::forked_from). A format-0 project is given
    /// one derived from its birth by the migration (`storage.rs`).
    ///
    /// The folder name is a label; this is the identity. What a join looks
    /// for on the joiner's disk (§4.2).
    pub id: fontelle_types::PersistentId,
    #[serde(default)]
    pub forked_from: Option<fontelle_types::PersistentId>,
    /// Bumped on every save the person makes (not the autosave). What the
    /// join prompt compares to say which copy is newer (§4.3).
    #[serde(default)]
    pub saved_revision: u64,
    #[serde(default)]
    pub saved_at: String,
    #[serde(default)]
    pub saved_by: String,
    /// The `saved_revision` this copy and the peer named here last agreed on,
    /// written by both sides when a shared session ends. Without it a join
    /// cannot tell a copy that is *behind* from one that has *diverged*
    /// (§4.5).
    #[serde(default)]
    pub shared_revision: Option<(fontelle_types::PersistentId, u64)>,
}

impl ProjectMeta {
    /// Marks a save by `by`: one more revision, now, and who.
    pub fn stamp_save(&mut self, by: &str) {
        self.saved_revision += 1;
        self.saved_at = crate::storage::now_iso8601();
        self.saved_by = by.to_string();
    }

    /// Makes this a new song that remembers the one it came from — what a
    /// Save As does (§15, decision 2). "Song" and "Song v2" are then two
    /// songs, and sharing one never offers to replace the other. What it
    /// agreed with a peer was agreed by the parent, so that goes.
    pub fn fork(&mut self) {
        self.forked_from = Some(self.id);
        self.id = fontelle_types::PersistentId::new();
        self.shared_revision = None;
    }
}

/// One constant-tempo stretch of the timeline, in force from `start_tick`
/// until the next segment begins.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TempoSegment {
    pub start_tick: Tick,
    pub bpm: f64,
}

/// The slowest tempo the map will hold.
///
/// A malformed file can carry a tempo of zero, and dividing by it gives an
/// infinite sample position that poisons every conversion after it — including
/// the ones for notes before the bad segment, once a prefix sum has picked it
/// up. Clamping is the only behaviour that keeps a bad file playable.
const MIN_BPM: f64 = 0.01;

/// Piecewise tick -> BPM function with a cached prefix-sum table, so both
/// directions of tick/sample conversion are O(log n) (TDD §6.2). Automatable —
/// the tempo map is itself a compiled artefact of tempo automation, not an
/// independent structure kept in sync by hand.
///
/// **Scope cut:** every segment is constant. TDD §6.2 also asks for
/// interpolated ramps, and those are a bounded addition rather than a
/// redesign: with BPM linear in tick the elapsed time over a ramp is
/// `(1/m) * ln(b1 / b0)` where `m` is the slope in BPM per tick, and its
/// inverse is `(b0/m) * (exp(m * t) - 1)`. They are not built because nothing
/// can create one yet — MIDI carries only constant tempo events, and tempo
/// automation (§12) does not exist. A time-signature track is likewise still
/// missing.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(from = "TempoMapData", into = "TempoMapData")]
pub struct TempoMap {
    /// Sorted by `start_tick`, always non-empty, and the first always starts
    /// at or before tick 0 — see `from_segments`.
    segments: Vec<TempoSegment>,
    /// Seconds elapsed at each segment's `start_tick`, so a conversion is a
    /// binary search plus one multiply rather than a walk from the beginning.
    ///
    /// In seconds rather than samples because the sample rate is a runtime
    /// property: changing it rescales every answer without rebuilding this.
    prefix_seconds: Vec<f64>,
    /// Not project data — the runtime audio device's rate. Kept here (rather
    /// than threaded through every call site) because both conversion
    /// directions need it and this is the one piece of state both share.
    sample_rate_hz: f64,
}

/// What a `TempoMap` actually saves: its segments, and nothing derived.
///
/// The prefix table and the sample rate are both reconstructed on load — one
/// because a cache that can disagree with its source is a bug waiting to
/// happen, the other because it belongs to the audio device rather than to the
/// document.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct TempoMapData {
    segments: Vec<TempoSegment>,
}

impl From<TempoMapData> for TempoMap {
    fn from(data: TempoMapData) -> Self {
        Self::from_segments(data.segments, default_sample_rate_hz())
    }
}

impl From<TempoMap> for TempoMapData {
    fn from(map: TempoMap) -> Self {
        Self {
            segments: map.segments,
        }
    }
}

fn default_sample_rate_hz() -> f64 {
    48_000.0
}

/// How long one tick lasts at `bpm`.
fn seconds_per_tick(bpm: f64) -> f64 {
    60.0 / (bpm * PPQN as f64)
}

impl TempoMap {
    /// A map with one constant tempo for the whole project.
    pub fn new(bpm: f64, sample_rate_hz: f64) -> Self {
        Self::from_segments(vec![TempoSegment { start_tick: 0, bpm }], sample_rate_hz)
    }

    /// Builds a map from tempo changes in any order.
    ///
    /// They arrive in file order rather than musical order — a MIDI file may
    /// put tempo events in any track — so they are sorted here, and where two
    /// land on the same tick the last one wins, which is what a sequencer
    /// writing over its own event does. A file with no tempo at tick 0 has its
    /// first segment reach back to cover the opening rather than leaving the
    /// bars before it undefined.
    pub fn from_segments(mut segments: Vec<TempoSegment>, sample_rate_hz: f64) -> Self {
        segments.retain(|s| s.bpm.is_finite());
        for segment in &mut segments {
            segment.bpm = segment.bpm.max(MIN_BPM);
        }
        segments.sort_by_key(|s| s.start_tick);
        segments.dedup_by_key(|s| s.start_tick);

        match segments.first_mut() {
            Some(first) if first.start_tick > 0 => first.start_tick = 0,
            Some(_) => {}
            None => segments.push(TempoSegment {
                start_tick: 0,
                bpm: 120.0,
            }),
        }

        let mut prefix_seconds = Vec::with_capacity(segments.len());
        let mut elapsed = 0.0;
        let mut previous: Option<&TempoSegment> = None;
        for segment in &segments {
            if let Some(previous) = previous {
                elapsed += (segment.start_tick - previous.start_tick) as f64
                    * seconds_per_tick(previous.bpm);
            }
            prefix_seconds.push(elapsed);
            previous = Some(segment);
        }

        Self {
            segments,
            prefix_seconds,
            sample_rate_hz,
        }
    }

    /// The tempo changes, in order. Always at least one, always starting at
    /// tick 0.
    pub fn segments(&self) -> &[TempoSegment] {
        &self.segments
    }

    /// Points the map at a different audio device rate. The prefix table is in
    /// seconds, so nothing has to be rebuilt.
    pub fn set_sample_rate(&mut self, sample_rate_hz: f64) {
        self.sample_rate_hz = sample_rate_hz;
    }

    pub fn sample_rate_hz(&self) -> f64 {
        self.sample_rate_hz
    }

    /// The index of the segment in force at `tick`. A segment owns its own
    /// start, and ticks before the first one use it too — a count-in runs
    /// backwards at the opening tempo rather than collapsing onto the downbeat.
    fn segment_at(&self, tick: Tick) -> usize {
        match self.segments.binary_search_by_key(&tick, |s| s.start_tick) {
            Ok(index) => index,
            Err(0) => 0,
            Err(index) => index - 1,
        }
    }

    /// Where `tick` falls, in seconds from the top — unrounded, which is what
    /// anything placed in seconds (a sung phrase) wants: a sample index is
    /// only right for one rate.
    pub fn tick_to_seconds(&self, tick: Tick) -> f64 {
        let index = self.segment_at(tick);
        let segment = &self.segments[index];
        self.prefix_seconds[index]
            + (tick - segment.start_tick) as f64 * seconds_per_tick(segment.bpm)
    }

    pub fn tick_to_sample(&self, tick: Tick) -> Sample {
        let index = self.segment_at(tick);
        let segment = &self.segments[index];
        let seconds = self.prefix_seconds[index]
            + (tick - segment.start_tick) as f64 * seconds_per_tick(segment.bpm);
        (seconds * self.sample_rate_hz).round() as Sample
    }

    pub fn sample_to_tick(&self, sample: Sample) -> Tick {
        let seconds = sample as f64 / self.sample_rate_hz;
        // The prefix table is ascending, so the same search works on it.
        let index = match self
            .prefix_seconds
            .binary_search_by(|s| s.partial_cmp(&seconds).unwrap_or(std::cmp::Ordering::Less))
        {
            Ok(index) => index,
            Err(0) => 0,
            Err(index) => index - 1,
        };
        let segment = &self.segments[index];
        let into_segment = (seconds - self.prefix_seconds[index]) / seconds_per_tick(segment.bpm);
        segment.start_tick + into_segment.round() as Tick
    }

    pub fn tempo_at(&self, tick: Tick) -> f64 {
        self.segments[self.segment_at(tick)].bpm
    }
}

impl Default for TempoMap {
    fn default() -> Self {
        Self::new(120.0, default_sample_rate_hz())
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Marker {
    pub name: String,
    pub tick: Tick,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ViewState {
    pub zoom: f32,
    pub scroll: f32,
}

/// 4/4 — what a project is in until somebody says otherwise, and what a file
/// written before the field existed was in.
fn default_beats_per_bar() -> u32 {
    4
}

fn default_beat_unit() -> u32 {
    4
}

fn is_quarter(unit: &u32) -> bool {
    *unit == 4
}

/// The whole document (TDD §10.1). Owned exclusively by the model thread; every
/// mutation goes through a `Command` (INVARIANT 9).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Project {
    pub meta: ProjectMeta,
    pub tempo_map: TempoMap,
    /// The song's own time signature's top: how many beats there are in a
    /// bar from bar 1. With [`beat_unit`](Self::beat_unit) and
    /// [`beat_groups`](Self::beat_groups) it is the signature
    /// [`signature`](Self::signature) answers; see `fontelle_types::meter`
    /// for why any bottom is a beat of whole ticks.
    ///
    /// Defaulted rather than required, so a project written before this field
    /// existed opens in the 4/4 it was made in.
    #[serde(default = "default_beats_per_bar")]
    pub beats_per_bar: u32,
    /// The song's own signature's bottom: the beat is 1/`beat_unit` of a
    /// whole note. Written only when it is not 4, so a song in quarters
    /// saves as it did before there was a choice.
    #[serde(default = "default_beat_unit", skip_serializing_if = "is_quarter")]
    pub beat_unit: u32,
    /// How the song's own beats are grouped (3+3+2), or empty for the
    /// signature's own grouping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beat_groups: Vec<u32>,
    /// Where the time signature changes (Ty, 2026-10-18): each holds from its
    /// bar until the next; [`signature`](Self::signature) is the song's own,
    /// from bar 1. Kept in bar order, one a bar
    /// ([`SetMeterChange`](crate::SetMeterChange)). Written only when there
    /// are some, so a song without saves exactly as it did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meter_changes: Vec<fontelle_types::MeterChange>,
    /// The song's key — a root and a scale — or `None` for none. What the
    /// piano roll dims rows against and fits notes to; the notes themselves
    /// are never changed by it except through a command that says so.
    ///
    /// Defaulted, so a project from before keys opens with none.
    #[serde(default)]
    pub key: Option<fontelle_types::KeyScale>,
    /// Where the key changes (board report #59): each holds from its bar
    /// until the next, and [`key`](Self::key) holds before the first. Kept
    /// in bar order, one a bar ([`SetKeyChange`](crate::SetKeyChange)), and
    /// written only when there are some, so a song without saves exactly as
    /// it did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_changes: Vec<fontelle_types::KeyChange>,
    pub channels: Arena<ChannelId, Channel>,
    pub mixer: Mixer,
    /// Visual only — TDD §10.3.
    pub lanes: Arena<LaneId, Lane>,
    pub clips: Arena<ClipId, Clip>,
    pub prefabs: Arena<PrefabId, Prefab>,
    // `assets: AssetTable` was here: an arena of `AssetRef`s that nothing
    // ever wrote or read. The files a song uses are the ones it names, and
    // `files()` is the one walk that finds them (`docs/collab-plan.md` §18,
    // F25); a second list every command had to keep in step with the first
    // would be one to drift. Older files still carry an empty one, which is
    // passed over on load.
    /// Named places on the timeline. An arena rather than a list since
    /// format 1, so an edit can name one — a list's positions shift under
    /// whoever else is adding markers (`docs/collab-plan.md` §5.2).
    pub markers: Arena<MarkerId, Marker>,
    /// The loop region, in ticks (TDD §6.3: "loop points are ticks").
    ///
    /// Document state rather than transport state: a project reopens to the
    /// section you were working on. The `Transport` holds the same range in
    /// samples as well, because the RT thread cannot run a `TempoMap` lookup
    /// against a map the model thread may be editing — the two halves are
    /// published together for exactly that reason.
    pub loop_range: Option<(Tick, Tick)>,
    pub view_state: ViewState,
    /// Rack-style or lane-style, and what lane-style keeps
    /// (`crate::lane_routing`). Defaulted: a project from before the modes
    /// is rack-style, which is what it was made in.
    #[serde(default)]
    pub lane_routing: crate::LaneRouting,
    /// What Analyze Musically was asked to do to pieces of audio: the
    /// pitch edits, by span of samples, and the renders they made
    /// (`docs/analyze-musically-plan.md` §3.9). Defaulted: a song from
    /// before studies has none, and needs no format bump to open.
    #[serde(default)]
    pub studies: Arena<fontelle_types::StudyId, fontelle_types::Study>,
    /// The vocal tracks frozen to audio, and their renders
    /// (`crate::FreezeVocal`). Defaulted and left out of the file when none
    /// is, so a song that never froze is written as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen: Vec<crate::FrozenVocal>,
}

impl Project {
    /// The oldest project format that can hold this song: **3** once a
    /// vocal part has expression (a note's voice, a lane, a singer's
    /// settings or state), **2** once it has a voice or a lyric in it, **1**
    /// otherwise.
    ///
    /// What a save stamps, rather than always the newest: a song with no
    /// vocal track in it is exactly what a format-1 build reads, and stamping
    /// it 2 would lock everybody who tried this build out of their own songs
    /// in the one they came from. A song that does sing is refused by such a
    /// build by version ("upgrade Fontelle") rather than half-read.
    pub fn format_needed(&self) -> u32 {
        let sings = self.channels.values().any(|c| {
            c.vocal.is_some() || c.instrument == Some(fontelle_types::InstrumentKind::Vocal)
        });
        let sources = self
            .clips
            .values()
            .map(|c| &c.source)
            .chain(self.prefabs.values().map(|p| &p.source));
        let words = sources.into_iter().any(|source| match source {
            crate::ClipSource::Notes(data) => data.notes.values().any(|n| !n.lyric.is_empty()),
            _ => false,
        });
        let sources = self
            .clips
            .values()
            .map(|c| &c.source)
            .chain(self.prefabs.values().map(|p| &p.source));
        let expression = sources.into_iter().any(|source| match source {
            crate::ClipSource::Notes(data) => {
                data.vocal.is_some() || data.notes.values().any(|n| n.voice.is_some())
            }
            _ => false,
        });
        // The instrument panel's settings are expression too: a format-2
        // build would open the song and sing it without them.
        let styled = self.channels.values().any(|c| !c.vocal_style.is_default());
        // A clip's filter stack (board report #63): a format-3 build would
        // open the song and play every clip unfiltered.
        let stacked = self
            .clips
            .values()
            .map(|c| &c.source)
            .chain(self.prefabs.values().map(|p| &p.source))
            .any(|source| matches!(source, crate::ClipSource::Audio(d) if !d.filters.is_empty()));
        // A soundfont's stack of layers (board report #64), in the same
        // format: a format-3 build would play every zone with no layer's
        // level, envelope or mute, and save the song back without them.
        // `groups` is only written when there are any.
        let layered = self.channels.values().any(|c| {
            c.patch_data.as_ref().is_some_and(|data| {
                data.body
                    .get("groups")
                    .and_then(|g| g.as_array())
                    .is_some_and(|g| !g.is_empty())
            })
        });
        if stacked || layered {
            4
        } else if expression || styled || !self.frozen.is_empty() {
            3
        } else if sings || words {
            2
        } else {
            1
        }
    }

    /// The lanes, **in the order the arrangement stacks them**.
    ///
    /// One answer to "what is row 3", here rather than in whatever draws the
    /// arrangement, because a command that moves a row and a canvas that draws
    /// one have to agree about which row is which — and two sorts is one to
    /// forget. See [`Lane::order`](crate::Lane::order).
    ///
    /// The sort is **stable**, which is what keeps a project written before
    /// rows could be ordered stacking the way it always did: every lane in it
    /// carries the same default, so the tie falls back to the arena's own
    /// order.
    pub fn lane_ids(&self) -> Vec<LaneId> {
        let mut ids: Vec<LaneId> = self.lanes.keys().collect();
        ids.sort_by_key(|id| self.lanes.get(*id).map_or(0, |lane| lane.order));
        ids
    }

    /// **What `clip` actually holds.**
    ///
    /// An ordinary clip holds its own notes and this hands them back. A clip
    /// that follows a prefab holds *nothing* — its notes are the prefab's, and
    /// there is exactly one copy of them — so this is the only correct way to
    /// ask a clip what it plays.
    ///
    /// # Read this before reaching for `clip.source`
    ///
    /// `Clip::source` is still there, still holds notes for every ordinary
    /// clip, and reads correctly for all of them. It is wrong **only** for the
    /// clips the prefab feature makes, which is exactly the shape of bug that
    /// ships: the code looks right, the tests that predate prefabs pass, and
    /// the failure is "my prefab instances are silent". The compiler
    /// (`fontelle-sequencer`), the piano roll and the arrangement's captions
    /// all come through here.
    ///
    /// `Cow`, and not a plain reference, because that is the shape the answer
    /// really has: mirroring borrows the prefab's own content and costs
    /// nothing, and an instance with overrides on it has to be *materialised*
    /// before it can be read (see [`prefab::resolve`](crate::resolve)).
    /// Borrowing today and cloning when there is something to apply keeps the
    /// hot path free without the signature having to change later.
    ///
    /// `None` only when `clip` is not in this project. A link naming a prefab
    /// that has gone reads as the clip's own (empty) source — a half-migrated
    /// or hand-edited file is a project that still opens.
    pub fn clip_source(&self, clip: ClipId) -> Option<std::borrow::Cow<'_, ClipSource>> {
        use std::borrow::Cow;
        let clip = self.clips.get(clip)?;
        let Some(link) = &clip.prefab_link else {
            return Some(Cow::Borrowed(&clip.source));
        };
        let Some(prefab) = self.prefabs.get(link.prefab) else {
            return Some(Cow::Borrowed(&clip.source));
        };
        // The common case by far, and the one worth not cloning for: a mirror
        // instance of a prefab that is not itself a variant *is* the prefab's
        // content, with nothing to apply over it.
        if prefab.base.is_none() && link.overrides.props.is_empty() {
            return Some(Cow::Borrowed(&prefab.source));
        }
        match crate::prefab::resolve(&self.prefabs, link.prefab, Some(link)) {
            Some(source) => Some(Cow::Owned(source)),
            None => Some(Cow::Borrowed(&clip.source)),
        }
    }

    /// **Where an edit to `clip` belongs.**
    ///
    /// > *"editing a prefab clip basically works like just editing a normal
    /// > clip except you dont have to only be selecting it in the
    /// > arrangement."*
    ///
    /// An ordinary clip answers itself. A clip that follows a prefab answers
    /// the *prefab*, which is what makes an edit made through one instance
    /// show up in every other one — the thing the whole feature is for.
    ///
    /// One function rather than a rule each caller applies, because "which of
    /// the two did you mean" is a question the piano roll, the arrangement and
    /// the keyboard shortcuts would each get to answer differently otherwise.
    ///
    /// `None` when `clip` is not in this project.
    pub fn note_home(&self, clip: ClipId) -> Option<crate::note::NoteHome> {
        use crate::note::NoteHome;
        let found = self.clips.get(clip)?;
        Some(match &found.prefab_link {
            // A link naming a prefab that has gone edits the clip itself:
            // there is nothing else it could edit, and refusing the edit would
            // make a corrupt file into a clip nobody can fix.
            Some(link) if self.prefabs.contains_key(link.prefab) => NoteHome::Prefab(link.prefab),
            _ => NoteHome::Clip(clip),
        })
    }

    /// A number that is the same on two machines exactly when they hold the
    /// same song (`docs/collab-plan.md` §5.6).
    ///
    /// Every edit a shared session sends carries the host's, and a joiner
    /// that disagrees once it has nothing pending knows its copy has drifted
    /// — which is the whole bug report, since the drift has no other symptom
    /// until somebody hears it.
    ///
    /// Four things are left out, because each is each machine's own:
    ///
    /// - **the view** — zoom and scroll live in the document and are yours;
    /// - **the meta** — the bundle's label, its id, its save stamps. The
    ///   joiner's copy may be "Song (2)" in its own *Shared* folder and counts
    ///   its own saves;
    /// - **where a file is** — every asset's `path` differs per machine by
    ///   design, and its `content_hash` is what names the bytes;
    /// - **what a plugin holds** — a plugin slot's `blob` and `params`. They
    ///   are read off the running plugin and written in outside any edit, at
    ///   a save or the minute's backup (§5.2 declares them local), and the
    ///   bytes are the plugin's own, which another build or another machine
    ///   writes differently for the same sound. Hashed, a knob turned in a
    ///   plugin's own window followed by a backup was a song nobody else
    ///   could reach by any edit, and every edit after it a drift — and the
    ///   fresh copy that answers a drift took the knob back. Which plugin a
    ///   slot holds, its name and its MPE switch are edits, and stay in.
    ///
    /// xxhash64 over the JSON the document saves as, keys sorted (a
    /// `serde_json::Value` map is ordered), so field order and machine cannot
    /// move it. **One thing can**: `OverrideMap`'s `HashSet`, which writes in
    /// whatever order it iterates. It is empty in every project today —
    /// nothing can create an override — and §18's F53 is the row that says
    /// what to do before anything does.
    /// The song's own signature, from bar 1.
    pub fn signature(&self) -> fontelle_types::Signature {
        fontelle_types::Signature::new(self.beats_per_bar, self.beat_unit)
            .with_groups(self.beat_groups.clone())
    }

    /// The song's meter: its own signature from bar 1, and its changes.
    pub fn meter(&self) -> fontelle_types::Meter {
        fontelle_types::Meter::with_song(&self.signature(), &self.meter_changes)
    }

    /// The key the song is in at bar `bar` (from 0): the last change at or
    /// before it, or the song's own key before any.
    pub fn key_at_bar(&self, bar: u32) -> Option<fontelle_types::KeyScale> {
        match self.key_changes.iter().rev().find(|c| c.bar <= bar) {
            Some(change) => change.key.clone(),
            None => self.key.clone(),
        }
    }

    /// [`key_at_bar`](Self::key_at_bar), at a tick, through the song's bars.
    pub fn key_at(&self, tick: fontelle_types::Tick) -> Option<fontelle_types::KeyScale> {
        if self.key_changes.is_empty() {
            return self.key.clone();
        }
        self.key_at_bar(self.meter().bar_at(tick.max(0)).0)
    }

    pub fn sync_hash(&self) -> u64 {
        let mut json = serde_json::to_value(self).expect("a project always writes");
        if let Some(song) = json.as_object_mut() {
            song.remove("meta");
            song.remove("view_state");
        }
        forget_paths(&mut json);
        forget_plugin_states(&mut json);
        let bytes = serde_json::to_vec(&json).expect("a JSON value always writes");
        twox_hash::XxHash64::oneshot(0, &bytes)
    }

    /// Every file the song names, in one fixed order: each audio clip's,
    /// each prefab's audio, then each channel's patch and its A/B slot's —
    /// the patch bodies read as the JSON they are (`docs/collab-plan.md`
    /// §7.1).
    ///
    /// What a song needs to be whole on another machine, and what a reopened
    /// song reads back; one walk, so the two cannot disagree about what a
    /// song uses.
    pub fn files(&self) -> Vec<fontelle_types::AssetRef> {
        let mut files = Vec::new();
        for clip in self.clips.values() {
            if let ClipSource::Audio(data) = &clip.source {
                files.push(data.asset.clone());
            }
        }
        for prefab in self.prefabs.values() {
            if let ClipSource::Audio(data) = &prefab.source {
                files.push(data.asset.clone());
            }
        }
        for channel in self.channels.values() {
            for patch in [&channel.patch_data, &channel.ab.other]
                .into_iter()
                .flatten()
            {
                files_in(&patch.body, &mut files);
            }
        }
        // Last, so every older song's walk is the same walk it always was.
        for study in self.studies.values() {
            files.push(study.original.clone());
            files.extend(study.rendered.clone());
            files.extend(study.takes.iter().map(|take| take.asset.clone()));
        }
        files
    }

    /// Every file reference in the song, to change — in [`files`](Self::files)'
    /// order. What moving a song's files into its bundle rewrites.
    pub fn each_file_mut(&mut self, mut f: impl FnMut(&mut fontelle_types::AssetRef)) {
        for clip in self.clips.values_mut() {
            if let ClipSource::Audio(data) = &mut clip.source {
                f(&mut data.asset);
            }
        }
        for prefab in self.prefabs.values_mut() {
            if let ClipSource::Audio(data) = &mut prefab.source {
                f(&mut data.asset);
            }
        }
        for channel in self.channels.values_mut() {
            let patches = [&mut channel.patch_data, &mut channel.ab.other];
            for patch in patches.into_iter().flatten() {
                files_in_mut(&mut patch.body, &mut f);
            }
        }
        for study in self.studies.values_mut() {
            f(&mut study.original);
            if let Some(rendered) = &mut study.rendered {
                f(rendered);
            }
            for take in &mut study.takes {
                f(&mut take.asset);
            }
        }
    }

    /// The prefabs, in a stable order for a list to draw.
    ///
    /// Arena order, which is insertion order — the order somebody made them
    /// in, which is the order the panel that lists them should show. Its own
    /// function for the same reason [`lane_ids`](Self::lane_ids) is: "prefab
    /// 3" has to mean the same thing to the list and to the click on it.
    pub fn prefab_ids(&self) -> Vec<PrefabId> {
        self.prefabs.keys().collect()
    }

    /// Every clip that follows `prefab`.
    ///
    /// What says whether deleting one is going to change the arrangement, and
    /// what a panel counts to say "used in 4 places".
    pub fn prefab_instances(&self, prefab: PrefabId) -> Vec<ClipId> {
        self.clips
            .iter()
            .filter(|(_, clip)| {
                clip.prefab_link
                    .as_ref()
                    .is_some_and(|link| link.prefab == prefab)
            })
            .map(|(id, _)| id)
            .collect()
    }

    /// A new, empty document — with a master mixer track, because every
    /// project has one (TDD §13.1) and a mixer with nothing to sum into is not
    /// a state any command should have to handle.
    pub fn new(name: impl Into<String>) -> Self {
        let mut mixer = Mixer::default();
        mixer.master = Some(mixer.tracks.insert(crate::mixer::MixerTrack::new("Master")));
        Self {
            meta: ProjectMeta {
                name: name.into(),
                created: String::new(),
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                format_version: crate::storage::PROJECT_FORMAT_VERSION,
                id: fontelle_types::PersistentId::new(),
                forked_from: None,
                saved_revision: 0,
                saved_at: String::new(),
                saved_by: String::new(),
                shared_revision: None,
            },
            tempo_map: TempoMap::default(),
            beats_per_bar: default_beats_per_bar(),
            beat_unit: default_beat_unit(),
            beat_groups: Vec::new(),
            meter_changes: Vec::new(),
            key_changes: Vec::new(),
            key: None,
            channels: Arena::default(),
            mixer,
            lanes: Arena::default(),
            clips: Arena::default(),
            prefabs: Arena::default(),
            markers: Arena::default(),
            loop_range: None,
            view_state: ViewState::default(),
            lane_routing: crate::LaneRouting::default(),
            studies: Arena::default(),
            frozen: Vec::new(),
        }
    }
}

/// Whether a JSON object is an `AssetRef` — the shape a patch body writes
/// one in, and the only way to find one in a body the model cannot read as
/// types.
fn is_asset(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    ["id", "path", "content_hash", "size", "kind"]
        .iter()
        .all(|key| map.contains_key(*key))
}

fn files_in(value: &serde_json::Value, out: &mut Vec<fontelle_types::AssetRef>) {
    match value {
        serde_json::Value::Object(map) if is_asset(map) => {
            if let Ok(asset) = serde_json::from_value(value.clone()) {
                out.push(asset);
            }
        }
        serde_json::Value::Object(map) => map.values().for_each(|v| files_in(v, out)),
        serde_json::Value::Array(items) => items.iter().for_each(|v| files_in(v, out)),
        _ => {}
    }
}

fn files_in_mut(value: &mut serde_json::Value, f: &mut impl FnMut(&mut fontelle_types::AssetRef)) {
    match value {
        serde_json::Value::Object(map) if is_asset(map) => {
            if let Ok(mut asset) = serde_json::from_value::<fontelle_types::AssetRef>(value.clone())
            {
                f(&mut asset);
                if let Ok(written) = serde_json::to_value(&asset) {
                    *value = written;
                }
            }
        }
        serde_json::Value::Object(map) => map.values_mut().for_each(|v| files_in_mut(v, f)),
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| files_in_mut(v, f)),
        _ => {}
    }
}

/// Blanks every asset's `path`, wherever it sits in the document: an asset
/// is an object with a `path` beside a `content_hash`, and it is the hash
/// that names the file (§5.6).
fn forget_paths(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if map.contains_key("content_hash") && map.contains_key("path") {
                map.insert("path".into(), serde_json::Value::Null);
            }
            map.values_mut().for_each(forget_paths);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(forget_paths),
        _ => {}
    }
}

/// Takes what a plugin holds out of every plugin slot — a channel's
/// `plugin`, an insert's `plugin` — for [`Project::sync_hash`].
fn forget_plugin_states(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (field, inner) in map.iter_mut() {
                if field == "plugin"
                    && let serde_json::Value::Object(state) = inner
                    && state.contains_key("key")
                {
                    state.remove("blob");
                    state.remove("params");
                    // Who makes it is what the adding machine's scan said,
                    // carried for a machine without it (F91); not the song.
                    state.remove("vendor");
                }
                forget_plugin_states(inner);
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(forget_plugin_states),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quarter_note_at_120bpm_48khz_is_exactly_half_a_second() {
        let map = TempoMap::new(120.0, 48_000.0);
        assert_eq!(map.tick_to_sample(PPQN), 24_000);
    }

    #[test]
    fn tick_zero_is_sample_zero() {
        let map = TempoMap::new(120.0, 48_000.0);
        assert_eq!(map.tick_to_sample(0), 0);
    }

    #[test]
    fn round_trip_is_exact_across_many_ticks_at_120bpm_48khz() {
        // At this particular (bpm, sample_rate) pair, samples-per-tick is an
        // exact integer (25), so the round trip has no rounding error to
        // paper over — a stronger claim than "close enough" property tests
        // usually get to make.
        let map = TempoMap::new(120.0, 48_000.0);
        for tick in (0..100_000).step_by(37) {
            assert_eq!(map.sample_to_tick(map.tick_to_sample(tick)), tick);
        }
    }

    #[test]
    fn tempo_at_returns_the_constant_bpm_regardless_of_tick() {
        let map = TempoMap::new(140.0, 44_100.0);
        assert_eq!(map.tempo_at(0), 140.0);
        assert_eq!(map.tempo_at(1_000_000), 140.0);
    }

    // --- Piecewise tempo ----------------------------------------------------

    /// 120 bpm for the first bar, then 60 bpm. At 48 kHz a quarter note is
    /// 24 000 samples at the first tempo and 48 000 at the second, so every
    /// number below is exact.
    fn two_tempo_map() -> TempoMap {
        TempoMap::from_segments(
            vec![
                TempoSegment {
                    start_tick: 0,
                    bpm: 120.0,
                },
                TempoSegment {
                    start_tick: PPQN * 4,
                    bpm: 60.0,
                },
            ],
            48_000.0,
        )
    }

    #[test]
    fn a_tempo_change_shifts_everything_after_it() {
        let map = two_tempo_map();
        // Before the change: unchanged.
        assert_eq!(map.tick_to_sample(PPQN), 24_000);
        // Exactly at it: four quarter notes at 120 bpm.
        assert_eq!(map.tick_to_sample(PPQN * 4), 96_000);
        // One quarter note past it, now at half the speed.
        assert_eq!(map.tick_to_sample(PPQN * 5), 96_000 + 48_000);
        // Reading the file's first tempo and holding it — what the importer
        // used to do — would put this at 120 000 instead, and every note after
        // the change would drift further out.
        assert_ne!(map.tick_to_sample(PPQN * 5), 120_000);
    }

    #[test]
    fn sample_to_tick_inverts_tick_to_sample_across_a_change() {
        let map = two_tempo_map();
        for tick in (0..PPQN * 12).step_by(37) {
            assert_eq!(
                map.sample_to_tick(map.tick_to_sample(tick)),
                tick,
                "round trip failed at tick {tick}"
            );
        }
    }

    #[test]
    fn tempo_at_reports_the_segment_in_force() {
        let map = two_tempo_map();
        assert_eq!(map.tempo_at(0), 120.0);
        assert_eq!(map.tempo_at(PPQN * 4 - 1), 120.0);
        assert_eq!(map.tempo_at(PPQN * 4), 60.0, "a segment owns its own start");
        assert_eq!(map.tempo_at(PPQN * 400), 60.0);
    }

    #[test]
    fn segments_are_sorted_and_the_project_always_starts_somewhere() {
        // A MIDI file may put its tempo events in any track, so they arrive in
        // file order rather than musical order — and it need not have one at
        // tick 0 at all.
        let map = TempoMap::from_segments(
            vec![
                TempoSegment {
                    start_tick: PPQN * 8,
                    bpm: 90.0,
                },
                TempoSegment {
                    start_tick: PPQN * 2,
                    bpm: 150.0,
                },
            ],
            48_000.0,
        );
        assert_eq!(
            map.tempo_at(0),
            150.0,
            "with nothing at tick 0, the first segment reaches back to it              rather than leaving the opening bars undefined"
        );
        assert_eq!(map.tempo_at(PPQN * 8), 90.0);
        assert!(map.tick_to_sample(PPQN * 8) < map.tick_to_sample(PPQN * 9));
    }

    #[test]
    fn a_tempo_of_zero_cannot_stop_time() {
        // A malformed file can carry one, and dividing by it produces an
        // infinite sample position that poisons every conversion after it.
        let map = TempoMap::from_segments(
            vec![TempoSegment {
                start_tick: 0,
                bpm: 0.0,
            }],
            48_000.0,
        );
        assert!(map.tempo_at(0) > 0.0);
        assert!(map.tick_to_sample(PPQN).is_positive());
    }

    #[test]
    fn changing_the_sample_rate_rescales_every_segment() {
        let mut map = two_tempo_map();
        map.set_sample_rate(96_000.0);
        assert_eq!(map.tick_to_sample(PPQN * 5), (96_000 + 48_000) * 2);
    }

    #[test]
    fn negative_ticks_run_backwards_at_the_opening_tempo() {
        // A count-in sits before tick 0, and it has to land somewhere sensible
        // rather than clamping every pre-roll note onto the downbeat.
        let map = two_tempo_map();
        assert_eq!(map.tick_to_sample(-PPQN), -24_000);
    }
}
