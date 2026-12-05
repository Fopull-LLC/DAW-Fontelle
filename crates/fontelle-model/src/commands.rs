//! The command set the first usable version needs (TDD §10.6).
//!
//! Every one of these is inverse-based rather than snapshot-based, and the
//! test that matters is in `tests/commands.rs`: apply a command, apply its
//! inverse, and the serialised document is exactly where it started —
//! including the ids, which is what [`crate::Arena`] exists for.
//!
//! Three rules hold throughout:
//!
//! - **A command that cannot do its whole job does nothing.** Half an edit is
//!   worse than a refused one, because its inverse then does not describe it.
//! - **Nothing is clamped.** A drag that would push a note off the keyboard or
//!   behind the start of its clip is refused: clamping is not invertible, so
//!   undo would put the note where the clamp left it rather than where it was.
//!   Bounding the gesture is the caller's job, and the caller is the one that
//!   knows what the pointer is doing.
//! - **A creating command remembers what it created**, and puts it back under
//!   the same id on a redo. Anything else breaks the command above it in the
//!   history.

use fontelle_types::{
    ChannelId, ClipId, LaneId, MarkerId, MixerTrackId, NoteId, PersistentId, PrefabId, Tick,
};

use crate::arena::Arena;
use crate::channel::Channel;
use crate::clip::{Clip, ClipSource};
use crate::command::{Command, CommandError};
use crate::lane::Lane;
use crate::mixer::{MixerTrack, Send};
use crate::note::{Note, NoteData, NoteHome, NoteProperty};
use crate::prefab::{Prefab, PrefabLink};
use crate::project::Project;

/// The inverse of a command that has not been applied yet.
///
/// `invert` can be called at any time by the type system's reckoning, but only
/// means something after `apply` has recorded what to undo. Rather than
/// silently doing nothing — which would look like a successful undo that lost
/// an edit — this says so.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NotApplied(std::borrow::Cow<'static, str>);

impl NotApplied {
    pub(crate) fn new(what: &'static str) -> Self {
        Self(std::borrow::Cow::Borrowed(what))
    }
}

/// Where the insert or send an edit is aimed at is now (`docs/collab-plan.md`
/// §5.2, §18 F90).
///
/// The window names an insert by its place in the chain, and a place is only
/// a name while nobody else is moving things: on a shared song another
/// person's insert can land in front of it, and "slot 2" is then the
/// neighbour. So a command learns the id of what it found there the first
/// time it is applied — on the machine whose rows the place was counted
/// against — and every later apply (a redo, the other end of a wire) looks
/// for **that** insert: at its place if it is still there, wherever it went
/// if it moved, and refused only if it is gone.
///
/// It used to refuse whenever the place held another — never the neighbour,
/// which was right, but also never the insert it meant: Ty's friend switched
/// off his EQ while Ty dragged the delay above it, the switch was refused and
/// "taken back", and he switched it off again. Following the id is neither a
/// clamp nor a guess (INVARIANT 9): it is the same insert.
fn locate(
    ids: impl Iterator<Item = PersistentId>,
    index: usize,
    expected: &mut Option<PersistentId>,
    what: &str,
) -> Result<usize, CommandError> {
    let ids: Vec<PersistentId> = ids.collect();
    match *expected {
        None => {
            let found = ids
                .get(index)
                .ok_or_else(|| CommandError(format!("no {what} {index} on that track")))?;
            *expected = Some(*found);
            Ok(index)
        }
        Some(id) if ids.get(index) == Some(&id) => Ok(index),
        Some(id) => ids
            .iter()
            .position(|other| *other == id)
            .ok_or_else(|| CommandError(format!("that {what} has been taken away"))),
    }
}

/// The insert on `track` this edit names — see [`locate`].
fn insert_mut<'a>(
    doc: &'a mut Project,
    track: MixerTrackId,
    index: usize,
    expected: &mut Option<PersistentId>,
) -> Result<&'a mut crate::EffectSlot, CommandError> {
    let inserts = &mut doc
        .mixer
        .tracks
        .get_mut(track)
        .ok_or_else(|| CommandError(format!("no mixer track {track:?}")))?
        .inserts;
    let at = locate(
        inserts.iter().map(|slot| slot.id),
        index,
        expected,
        "insert",
    )?;
    Ok(&mut inserts[at])
}

/// The send on `track` this edit names — see [`locate`].
fn send_mut<'a>(
    doc: &'a mut Project,
    track: MixerTrackId,
    index: usize,
    expected: &mut Option<PersistentId>,
) -> Result<&'a mut Send, CommandError> {
    let sends = &mut doc
        .mixer
        .tracks
        .get_mut(track)
        .ok_or_else(|| CommandError("no such send".into()))?
        .sends;
    let at = locate(sends.iter().map(|send| send.id), index, expected, "send")?;
    Ok(&mut sends[at])
}

impl Command for NotApplied {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::NotApplied(self.clone())
    }

    fn apply(&mut self, _doc: &mut Project) -> Result<(), CommandError> {
        Err(CommandError(format!(
            "cannot undo {}: it has not been applied",
            self.0
        )))
    }
    fn invert(&self) -> Box<dyn Command> {
        Box::new(self.clone())
    }
    fn label(&self) -> &str {
        &self.0
    }
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

fn no_clip(clip: ClipId) -> CommandError {
    CommandError(format!("no clip {clip:?} in this project"))
}

/// The notes a command addressed at `home` edits.
///
/// **The one place** the difference between a clip and a prefab is resolved
/// for writing, which is why every note command goes through it: a second
/// reading of `NoteHome` is a second chance to get "editing an instance edits
/// the prefab" wrong.
pub(crate) fn notes_of(
    doc: &mut Project,
    home: crate::note::NoteHome,
) -> Result<&mut crate::note::NoteData, CommandError> {
    use crate::note::NoteHome;
    let source = match home {
        NoteHome::Clip(clip) => match doc.clips.get_mut(clip) {
            Some(clip) => &mut clip.source,
            None => return Err(no_clip(clip)),
        },
        NoteHome::Prefab(prefab) => match doc.prefabs.get_mut(prefab) {
            Some(prefab) => &mut prefab.source,
            None => {
                return Err(CommandError(format!(
                    "no prefab {prefab:?} in this project"
                )));
            }
        },
    };
    match source {
        ClipSource::Notes(data) => Ok(data),
        _ => Err(CommandError(format!("{home:?} does not hold notes"))),
    }
}

// --- Channels --------------------------------------------------------------

/// Adds an instrument channel **and a mixer track for it**, as one entry.
///
/// One command rather than two, because choosing an instrument is one action:
/// needing two presses of Ctrl+Z to take it back would be a bug report.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddChannel {
    name: String,
    patch_data: Option<fontelle_types::PatchData>,
    /// Which of the three instruments it is — see
    /// [`fontelle_types::InstrumentKind`]. `None` leaves it unsaid, which is
    /// what every caller that predates the choice wants.
    instrument: Option<fontelle_types::InstrumentKind>,
    pan: f32,
    /// Which track the channel plays through. `None` — the master — is what a
    /// new channel gets; the MIDI importer is the one caller that asks for a
    /// track, because a file with sixteen parts really does want sixteen
    /// strips carrying their own CC7.
    route: Option<MixerTrackId>,
    created: Option<ChannelId>,
    label: String,
}

impl AddChannel {
    pub fn new(name: impl Into<String>, patch_data: Option<fontelle_types::PatchData>) -> Self {
        let name = name.into();
        Self {
            label: format!("Add channel \"{name}\""),
            name,
            patch_data,
            instrument: None,
            pan: 0.0,
            route: None,
            created: None,
        }
    }

    /// Says which of the three instruments the channel is — see
    /// [`fontelle_types::InstrumentKind`].
    pub fn of_kind(mut self, kind: fontelle_types::InstrumentKind) -> Self {
        self.instrument = Some(kind);
        self
    }

    pub fn with_pan(mut self, pan: f32) -> Self {
        self.pan = pan;
        self
    }

    /// Puts the channel on a track that already exists rather than on the
    /// master. The importer's; nothing in the UI needs it, because routing is
    /// its own command and its own undo entry.
    pub fn routed_to(mut self, track: Option<MixerTrackId>) -> Self {
        self.route = track;
        self
    }

    /// The id, once this has been applied.
    pub fn channel(&self) -> Option<ChannelId> {
        self.created
    }
}

impl Command for AddChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if let Some(track) = self.route
            && !doc.mixer.tracks.contains_key(track)
        {
            return Err(CommandError(format!("no mixer track {track:?}")));
        }
        // No mixer track is minted here any more: a strip is a destination
        // somebody builds (see `AddMixerTrack`), and a new channel plays
        // through the master until it is pointed somewhere else.
        let channel = Channel {
            preset: None,
            name: self.name.clone(),
            color: [0x4f, 0x8f, 0xd0, 0xff],
            mixer_track: self.route,
            patch_data: self.patch_data.clone(),
            plugin: None,
            instrument: self.instrument,
            pan: self.pan,
            muted: false,
            soloed: false,
            named_keys: false,
            ab: Default::default(),
            gain_db: 0.0,
            vocal: None,
            vocal_style: Default::default(),
        };

        match self.created {
            // A redo: the same id, or the commands stacked above this one are
            // pointing at nothing.
            Some(channel_id) => {
                if !doc.channels.insert_at(channel_id, channel) {
                    return Err(CommandError("that channel id is taken".into()));
                }
            }
            None => self.created = Some(doc.channels.insert(channel)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.created {
            Some(channel) => Box::new(RemoveChannel::new(channel)),
            None => Box::new(NotApplied::new("adding a channel")),
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len() + self.label.len()
    }
}

/// What a channel took with it, so the inverse can put all of it back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemovedChannel {
    channel: Channel,
    /// The clips that played this channel. Left behind they would be orphans:
    /// silent, and invisible to a user trying to work out why.
    clips: Vec<(ClipId, Clip)>,
    /// The inserts that were listening to its notes, by track and slot.
    listeners: Vec<(MixerTrackId, usize)>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveChannel {
    channel: ChannelId,
    removed: Option<RemovedChannel>,
}

impl RemoveChannel {
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            removed: None,
        }
    }
}

impl Command for RemoveChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(channel) = doc.channels.remove(self.channel) else {
            return Err(CommandError(format!(
                "no channel {:?} in this project",
                self.channel
            )));
        };

        let clip_ids: Vec<ClipId> = doc
            .clips
            .iter()
            .filter(|(_, clip)| match &clip.source {
                ClipSource::Notes(data) => data.channel == self.channel,
                _ => false,
            })
            .map(|(id, _)| id)
            .collect();
        let clips: Vec<(ClipId, Clip)> = clip_ids
            .into_iter()
            .filter_map(|id| doc.clips.remove(id).map(|clip| (id, clip)))
            .collect();

        // Every insert that was listening to this channel's notes lets go of
        // it (`docs/tune-plan.md` §5.1). An edge to a channel that is gone is
        // either silent or a panic, and both are worse than the edge going
        // with what it named — the same rule `RemoveMixerTrack` applies to the
        // sends that fed it. Recorded so the undo puts them back, which is
        // what makes this an undo rather than "a channel called the same
        // thing".
        let mut listeners = Vec::new();
        for (track, strip) in doc.mixer.tracks.iter_mut() {
            for (index, slot) in strip.inserts.iter_mut().enumerate() {
                if slot.notes == Some(self.channel) {
                    slot.notes = None;
                    listeners.push((track, index));
                }
            }
        }

        // The channel's mixer track is **left alone**. It is a destination
        // somebody built and other channels may be playing through it; before
        // routing was a thing the user could see, deleting a channel taking
        // "its" strip with it was the only coherent reading, and now it is
        // simply wrong.
        self.removed = Some(RemovedChannel {
            channel,
            clips,
            listeners,
        });
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(removed) => Box::new(RestoreChannel {
                id: self.channel,
                channel: removed.channel.clone(),
                clips: removed.clips.clone(),
                listeners: removed.listeners.clone(),
            }),
            None => Box::new(NotApplied::new("removing a channel")),
        }
    }

    fn label(&self) -> &str {
        "Delete channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self
                .removed
                .as_ref()
                .map(|r| r.clips.len() * std::mem::size_of::<Clip>())
                .unwrap_or(0)
    }
}

/// The inverse half of [`RemoveChannel`]. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreChannel {
    id: ChannelId,
    channel: Channel,
    clips: Vec<(ClipId, Clip)>,
    /// The inserts that were listening to it — see [`RemoveChannel`].
    listeners: Vec<(MixerTrackId, usize)>,
}

impl Command for RestoreChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.channels.insert_at(self.id, self.channel.clone()) {
            return Err(CommandError("that channel id is taken".into()));
        }
        for (id, clip) in &self.clips {
            if !doc.clips.insert_at(*id, clip.clone()) {
                return Err(CommandError("that clip id is taken".into()));
            }
        }
        for (track, index) in &self.listeners {
            if let Some(strip) = doc.mixer.tracks.get_mut(*track)
                && let Some(slot) = strip.inserts.get_mut(*index)
            {
                slot.notes = Some(self.id);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveChannel::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.clips.len() * std::mem::size_of::<Clip>()
    }
}

/// What one note source kept when a channel was deleted from it: the notes
/// taken out, and the home it had when it was moved onto another channel.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ThinnedNotes {
    notes: Vec<(NoteId, Note)>,
    home: Option<ChannelId>,
}

/// What [`DeleteChannel`] took, so its inverse can put all of it back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DeletedChannel {
    channel: Channel,
    /// Clips that held nothing but the channel, gone whole.
    clips: Vec<(ClipId, Clip)>,
    /// Clips that stayed, and what came out of each.
    kept: Vec<(ClipId, ThinnedNotes)>,
    /// Prefabs, the same.
    prefabs: Vec<(PrefabId, ThinnedNotes)>,
    listeners: Vec<(MixerTrackId, usize)>,
}

/// Deletes a channel, taking its **notes** out of every clip rather than
/// every clip it was drawn with.
///
/// [`RemoveChannel`] took a clip whose home was the channel whatever else was
/// in it — Ty's clip, drawn with one instrument and written with another,
/// went with the first: *"play a different instrument in that same clip and
/// remove the first one"*. Here a clip goes only if nothing but the channel
/// was in it (or it was empty and drawn with it, as before); one that keeps
/// other notes is moved onto the channel it is now about
/// ([`ClipChannels::face`](crate::ClipChannels::face)), so what plays, what
/// the block says and what a click selects all follow what is left. Prefabs
/// lose the channel's notes the same way; a place goes when its prefab has
/// nothing else.
///
/// A new command rather than a change to `RemoveChannel`, whose stored form
/// is in undo stacks and on the wire already: an older peer's delete still
/// lands as it always did.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DeleteChannel {
    channel: ChannelId,
    removed: Option<DeletedChannel>,
}

impl DeleteChannel {
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            removed: None,
        }
    }
}

/// Takes `gone`'s notes out of `data`, and moves its home off `gone` when
/// what is left plays something in `rack`. `None` when nothing changed.
fn thin_notes(data: &mut NoteData, gone: ChannelId, rack: &[ChannelId]) -> Option<ThinnedNotes> {
    let taken: Vec<NoteId> = data
        .notes
        .iter()
        .filter(|(_, note)| note.channel_or(data.channel) == gone)
        .map(|(id, _)| id)
        .collect();
    let notes: Vec<(NoteId, Note)> = taken
        .into_iter()
        .filter_map(|id| data.notes.remove(id).map(|note| (id, note)))
        .collect();
    let mut home = None;
    if data.channel == gone
        && !data.notes.is_empty()
        && let Some(face) = crate::ClipChannels::of(data, rack).face()
    {
        home = Some(data.channel);
        data.channel = face;
    }
    (!notes.is_empty() || home.is_some()).then_some(ThinnedNotes { notes, home })
}

/// The inverse of [`thin_notes`].
fn unthin_notes(data: &mut NoteData, thinned: &ThinnedNotes) -> Result<(), CommandError> {
    if let Some(home) = thinned.home {
        data.channel = home;
    }
    for (id, note) in &thinned.notes {
        if !data.notes.insert_at(*id, note.clone()) {
            return Err(CommandError("that note id is taken".into()));
        }
    }
    Ok(())
}

impl Command for DeleteChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::DeleteChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let gone = self.channel;
        let Some(channel) = doc.channels.remove(gone) else {
            return Err(CommandError(format!("no channel {gone:?} in this project")));
        };
        let rack: Vec<ChannelId> = doc.channels.keys().collect();

        // Prefabs first: a place is judged by what its prefab still holds.
        let mut prefabs = Vec::new();
        let mut empty_prefabs = Vec::new();
        for (id, prefab) in doc.prefabs.iter_mut() {
            if let ClipSource::Notes(data) = &mut prefab.source {
                if let Some(thinned) = thin_notes(data, gone, &rack) {
                    prefabs.push((id, thinned));
                }
                if data.notes.is_empty() && data.channel == gone {
                    empty_prefabs.push(id);
                }
            }
        }

        let mut clips = Vec::new();
        let mut kept = Vec::new();
        let ids: Vec<ClipId> = doc.clips.keys().collect();
        for id in ids {
            let clip = &doc.clips[id];
            let ClipSource::Notes(data) = &clip.source else {
                continue;
            };
            let held_gone = data
                .notes
                .values()
                .any(|note| note.channel_or(data.channel) == gone);
            let held_other = data
                .notes
                .values()
                .any(|note| note.channel_or(data.channel) != gone);
            // A place plays its prefab: it goes when the prefab is left with
            // nothing and was the channel's, the way an empty clip drawn with
            // the channel goes.
            let place_empty = clip
                .prefab_link
                .as_ref()
                .is_some_and(|link| empty_prefabs.contains(&link.prefab));
            let goes = if clip.prefab_link.is_some() && !place_empty {
                false
            } else {
                !held_other && (held_gone || data.channel == gone)
            };
            if goes {
                if let Some(clip) = doc.clips.remove(id) {
                    clips.push((id, clip));
                }
                continue;
            }
            let Some(ClipSource::Notes(data)) = doc.clips.get_mut(id).map(|c| &mut c.source) else {
                continue;
            };
            let thinned = thin_notes(data, gone, &rack).or_else(|| {
                // A place's own (empty) source names the prefab's home: it
                // follows the prefab onto the channel that is left.
                let link = doc.clips[id].prefab_link.as_ref()?;
                let ClipSource::Notes(prefab) = &doc.prefabs.get(link.prefab)?.source else {
                    return None;
                };
                let face = prefab.channel;
                let ClipSource::Notes(data) = &mut doc.clips.get_mut(id)?.source else {
                    return None;
                };
                (data.channel == gone && face != gone).then(|| {
                    data.channel = face;
                    ThinnedNotes {
                        notes: Vec::new(),
                        home: Some(gone),
                    }
                })
            });
            if let Some(thinned) = thinned {
                kept.push((id, thinned));
            }
        }

        let mut listeners = Vec::new();
        for (track, strip) in doc.mixer.tracks.iter_mut() {
            for (index, slot) in strip.inserts.iter_mut().enumerate() {
                if slot.notes == Some(gone) {
                    slot.notes = None;
                    listeners.push((track, index));
                }
            }
        }

        self.removed = Some(DeletedChannel {
            channel,
            clips,
            kept,
            prefabs,
            listeners,
        });
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(removed) => Box::new(RestoreDeletedChannel {
                id: self.channel,
                removed: removed.clone(),
            }),
            None => Box::new(NotApplied::new("deleting a channel")),
        }
    }

    fn label(&self) -> &str {
        "Delete channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.removed.as_ref().map_or(0, |r| {
                r.clips.len() * std::mem::size_of::<Clip>()
                    + (r.kept.iter().map(|(_, t)| t.notes.len()).sum::<usize>()
                        + r.prefabs.iter().map(|(_, t)| t.notes.len()).sum::<usize>())
                        * std::mem::size_of::<Note>()
            })
    }
}

/// The inverse half of [`DeleteChannel`]. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreDeletedChannel {
    id: ChannelId,
    removed: DeletedChannel,
}

impl Command for RestoreDeletedChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreDeletedChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let removed = &self.removed;
        if !doc.channels.insert_at(self.id, removed.channel.clone()) {
            return Err(CommandError("that channel id is taken".into()));
        }
        for (id, thinned) in &removed.prefabs {
            if let Some(ClipSource::Notes(data)) = doc.prefabs.get_mut(*id).map(|p| &mut p.source) {
                unthin_notes(data, thinned)?;
            }
        }
        for (id, thinned) in &removed.kept {
            if let Some(ClipSource::Notes(data)) = doc.clips.get_mut(*id).map(|c| &mut c.source) {
                unthin_notes(data, thinned)?;
            }
        }
        for (id, clip) in &removed.clips {
            if !doc.clips.insert_at(*id, clip.clone()) {
                return Err(CommandError("that clip id is taken".into()));
            }
        }
        for (track, index) in &removed.listeners {
            if let Some(strip) = doc.mixer.tracks.get_mut(*track)
                && let Some(slot) = strip.inserts.get_mut(*index)
            {
                slot.notes = Some(self.id);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(DeleteChannel::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.removed.clips.len() * std::mem::size_of::<Clip>()
    }
}

/// Copies a channel's **instrument**, and nothing else.
///
/// *"stuff like being able to right click and duplicate too, for instruments in
/// the channel rack for example."* The whole of it is one command and therefore
/// one Ctrl+Z: a duplicate that took four presses to take back is one nobody
/// tries twice.
///
/// # What a duplicate is not
///
/// > *"whenever i duplicate an instrument right now it duplicates the track i
/// > have clips of that instrument on which is weird since were kind of trying
/// > to separate the idea that instruments are tied to tracks. make it so
/// > duplicating an instrument literally just makes a new instrument that has
/// > the exact same params so it sounds the same but it shouldnt have the same
/// > notes and everything written in it and shouldnt affect the arrangement at
/// > all that all needs to be authored by the user."*
///
/// It used to copy the clips that played the channel, onto a row of its own.
/// That was coherent while a clip *was* one instrument's track. It stopped
/// being coherent the moment a clip could hold several instruments at once
/// (see [`Note::channel`](crate::Note::channel)) — and what it cost was a
/// duplicate you had to clean up before you could use it: a row you did not
/// ask for, and a copy of every part you had written, playing at the same time
/// as the original.
///
/// So: the **parameters** are what is copied, because "sounds the same" is
/// what somebody duplicating an instrument is asking for. Where it plays is
/// authored, like every other clip in the arrangement.
///
/// It does **not** copy the mixer track either — it points at the same one. A
/// track is a destination somebody built (see [`AddMixerTrack`]), and a second
/// strip appearing per duplicate is exactly the mistake `AddChannel` used to
/// make.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DuplicateChannel {
    source: ChannelId,
    /// Everything this minted, kept so a redo re-uses the same ids.
    made: Option<Made>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Made {
    channel: ChannelId,
}

impl DuplicateChannel {
    pub fn new(source: ChannelId) -> Self {
        Self { source, made: None }
    }

    /// The copy, once this has been applied.
    pub fn channel(&self) -> Option<ChannelId> {
        self.made.as_ref().map(|made| made.channel)
    }
}

impl Command for DuplicateChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::DuplicateChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(original) = doc.channels.get(self.source).cloned() else {
            return Err(CommandError(format!("no channel {:?}", self.source)));
        };
        let mut copy = original.clone();
        copy.name = copy_name(&original.name);

        // The patch comes across by `Clone`, which is the whole of "the exact
        // same params": a `Channel` owns its `patch_data`, so the copy's
        // instrument is its own to edit and editing it leaves the original
        // alone. Nothing is read out of `doc.clips` at all — see this
        // command's own docs for why that is the point rather than an
        // omission.
        let channel = match &self.made {
            Some(made) => {
                if !doc.channels.insert_at(made.channel, copy) {
                    return Err(CommandError("that channel id is taken".into()));
                }
                made.channel
            }
            None => doc.channels.insert(copy),
        };

        self.made = Some(Made { channel });
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.made {
            // `RemoveChannel` takes a channel's clips with it — the copy has
            // none, so this takes back exactly what was added. No lane to
            // remove either, because none was made.
            Some(made) => Box::new(RemoveChannel::new(made.channel)),
            None => Box::new(NotApplied::new("duplicating a channel")),
        }
    }

    fn label(&self) -> &str {
        "Duplicate channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// `"Keys"` becomes `"Keys copy"`, and `"Keys copy"` becomes `"Keys copy 2"` —
/// so duplicating the duplicate does not give two rows with the same name.
fn copy_name(name: &str) -> String {
    let Some(stem) = name.strip_suffix(" copy") else {
        // "Keys copy 2" -> "Keys copy 3"
        if let Some((head, tail)) = name.rsplit_once(' ')
            && let Ok(n) = tail.parse::<u32>()
            && head.ends_with(" copy")
        {
            return format!("{head} {}", n + 1);
        }
        return format!("{name} copy");
    };
    format!("{stem} copy 2")
}

// --- Lanes: the arrangement's rows ------------------------------------------

/// Makes a lane (TDD §10.3).
///
/// A lane is visual only — no routing, no instrument, no audio identity — so
/// there is nothing to decide here beyond its name. It is a command all the
/// same, because everything that changes the document is (INVARIANT 9) and
/// because a row added by mistake has to come off again.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddLane {
    name: String,
    /// Where in the stack it goes, counted the way the arrangement counts
    /// rows. `None` is the bottom.
    ///
    /// *"when i right click a lane in the arrangement i want the option to add
    /// a lane above or a lane below the lane i right clicked on right now
    /// theyre all going to the end."* Above and below are the same command
    /// with the index differing by one, which is why this is a position rather
    /// than a direction and a neighbour.
    at: Option<usize>,
    created: Option<LaneId>,
}

impl AddLane {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            at: None,
            created: None,
        }
    }

    /// A row put at `index` in the stack, pushing whatever is there and
    /// everything under it down one.
    ///
    /// Past the end is the end — a menu built against a list that has since
    /// changed must not fail, it must do the obvious thing.
    pub fn at(name: impl Into<String>, index: usize) -> Self {
        Self {
            name: name.into(),
            at: Some(index),
            created: None,
        }
    }

    /// The lane this made, once it has been applied.
    pub fn id(&self) -> Option<LaneId> {
        self.created
    }
}

/// Moves one row up or down the stack (TDD §10.1).
///
/// By **position**, not by id, because that is what the gesture is: "put this
/// row above the one above it". The two rows swap their
/// [`order`](crate::Lane::order) and nothing else moves — in particular the
/// lanes themselves stay where they are in the arena, so every clip that names
/// one still names the same row. Swapping the lanes' *contents* instead would
/// leave every clip pointing at the wrong row, which is what
/// `moving_a_row_takes_its_clips_with_it` checks.
///
/// A move off either end is a no-op rather than an error: the menu greys them,
/// and a command that failed would make a keyboard shortcut for it something
/// somebody has to handle.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveLane {
    from: usize,
    delta: isize,
}

impl MoveLane {
    pub fn new(from: usize, delta: isize) -> Self {
        Self { from, delta }
    }

    pub fn up(from: usize) -> Self {
        Self::new(from, -1)
    }

    pub fn down(from: usize) -> Self {
        Self::new(from, 1)
    }
}

impl Command for MoveLane {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveLane(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let ids = doc.lane_ids();
        let Some(to) = self.from.checked_add_signed(self.delta) else {
            return Ok(());
        };
        if self.from >= ids.len() || to >= ids.len() {
            return Ok(());
        }
        // Renumbered densely from the order they are *in* before anything is
        // swapped, so a project whose rows all carry the default still ends up
        // with a total order rather than a pile of ties.
        for (position, id) in ids.iter().enumerate() {
            if let Some(lane) = doc.lanes.get_mut(*id) {
                lane.order = position as u32;
            }
        }
        if let Some(lane) = doc.lanes.get_mut(ids[self.from]) {
            lane.order = to as u32;
        }
        if let Some(lane) = doc.lanes.get_mut(ids[to]) {
            lane.order = self.from as u32;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        // The row is at `to` now, and putting it back is the same distance the
        // other way.
        Box::new(MoveLane::new(
            self.from.saturating_add_signed(self.delta),
            -self.delta,
        ))
    }

    fn label(&self) -> &str {
        if self.delta < 0 {
            "move lane up"
        } else {
            "move lane down"
        }
    }

    /// Repeated presses of "move up" **do not** coalesce into one history
    /// entry.
    ///
    /// A rename does, because the thing being undone is "the name I typed" and
    /// nobody wants Ctrl+Z per letter. A move is a step, and each one is a
    /// place somebody might want to come back to.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// What a lane looks like when nothing has said otherwise. The same numbers
/// `blank_project` uses, in one place rather than three.
fn a_lane(name: String) -> Lane {
    Lane {
        name,
        height: 32.0,
        color: [0x4f, 0x8f, 0xd0, 0xff],
        muted: false,
        locked: false,
        soloed: false,
        order: 0,
    }
}

/// Makes room for `count` new rows in the stack and hands back the order the
/// first of them takes; the rest follow it one at a time.
///
/// `at` is **a position in the stack**, counted the way the arrangement counts
/// rows, and everything from there down moves towards the bottom to make the
/// room. The rows are moved by their `order` and never by their ids: a clip
/// names a lane id, so renumbering the arena would move somebody's music to
/// another row (`MoveLane` keeps ids still for the same reason). Past the end
/// is the end — a menu built against a list that has since changed must not
/// fail, it must do the obvious thing.
///
/// `None` is **past the bottom of the stack**, which is where a row added from
/// the empty space under the arrangement is looking for it — and not wherever
/// a default of zero would sort it once the rows have been reordered.
///
/// One function for the three commands that make rows (`AddLane`,
/// `AddAudioClip`, `ImportParts`), because *"it always goes on a new lane at
/// the very bottom"* was three copies of the bottom and none of the position.
pub(crate) fn open_rows(doc: &mut Project, at: Option<usize>, count: usize) -> u32 {
    match at {
        Some(index) => {
            let mut order: Vec<(LaneId, u32)> = doc
                .lanes
                .iter()
                .map(|(id, lane)| (id, lane.order))
                .collect();
            order.sort_by_key(|(_, order)| *order);
            let index = index.min(order.len());
            // Renumbered from zero rather than nudged, so a stack whose orders
            // have gaps or duplicates in it comes out of this with neither.
            for (position, (id, _)) in order.iter().enumerate() {
                let moved = if position < index {
                    position
                } else {
                    position + count
                };
                if let Some(lane) = doc.lanes.get_mut(*id) {
                    lane.order = moved as u32;
                }
            }
            index as u32
        }
        None => doc
            .lanes
            .values()
            .map(|lane| lane.order)
            .max()
            .map_or(0, |highest| highest.saturating_add(1)),
    }
}

impl Command for AddLane {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddLane(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let mut lane = a_lane(self.name.clone());
        lane.order = open_rows(doc, self.at, 1);
        match self.created {
            // The same id on a redo, or the clips a later command moved onto
            // this lane would be pointing at nothing.
            Some(id) => {
                if !doc.lanes.insert_at(id, lane) {
                    return Err(CommandError("that lane id is taken".into()));
                }
            }
            None => self.created = Some(doc.lanes.insert(lane)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.created {
            Some(id) => Box::new(RemoveLane::new(id)),
            None => Box::new(NotApplied::new("adding a lane")),
        }
    }

    fn label(&self) -> &str {
        "Add lane"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len()
    }
}

/// Deletes a lane **and the clips on it**.
///
/// A clip names its lane, so a lane removed on its own would leave clips
/// nothing can draw and nothing can reach. The same reading `RemoveChannel`
/// gives, and the inverse puts both halves back under their own ids.
///
/// **The last lane stays.** An arrangement with no rows has nowhere to draw a
/// clip and no way back to having one, since every "add" in the window puts
/// something *on* a lane.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveLane {
    lane: LaneId,
    removed: Option<(Lane, Vec<(ClipId, Clip)>)>,
}

impl RemoveLane {
    pub fn new(lane: LaneId) -> Self {
        Self {
            lane,
            removed: None,
        }
    }
}

impl Command for RemoveLane {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveLane(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.lanes.contains_key(self.lane) {
            return Err(CommandError(format!(
                "no lane {:?} in this project",
                self.lane
            )));
        }
        if doc.lanes.len() <= 1 {
            return Err(CommandError(
                "an arrangement has to keep one row to draw on".into(),
            ));
        }
        let clip_ids: Vec<ClipId> = doc
            .clips
            .iter()
            .filter(|(_, clip)| clip.lane == self.lane)
            .map(|(id, _)| id)
            .collect();
        let clips: Vec<(ClipId, Clip)> = clip_ids
            .into_iter()
            .filter_map(|id| doc.clips.remove(id).map(|clip| (id, clip)))
            .collect();
        let lane = doc
            .lanes
            .remove(self.lane)
            .ok_or_else(|| CommandError("that lane went away".into()))?;
        self.removed = Some((lane, clips));
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some((lane, clips)) => Box::new(RestoreLane {
                id: self.lane,
                lane: lane.clone(),
                clips: clips.clone(),
            }),
            None => Box::new(NotApplied::new("removing a lane")),
        }
    }

    fn label(&self) -> &str {
        "Delete lane"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self
                .removed
                .as_ref()
                .map_or(0, |(_, clips)| clips.len() * std::mem::size_of::<Clip>())
    }
}

/// The inverse half of [`RemoveLane`]. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreLane {
    id: LaneId,
    lane: Lane,
    clips: Vec<(ClipId, Clip)>,
}

impl Command for RestoreLane {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreLane(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.lanes.insert_at(self.id, self.lane.clone()) {
            return Err(CommandError("that lane id is taken".into()));
        }
        for (id, clip) in &self.clips {
            if !doc.clips.insert_at(*id, clip.clone()) {
                return Err(CommandError("that clip id is taken".into()));
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveLane::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore lane"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.clips.len() * std::mem::size_of::<Clip>()
    }
}

/// Renames a lane. Coalescing, like every other rename here: typing is one
/// gesture and one undo entry.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenameLane {
    lane: LaneId,
    name: String,
    previous: Option<String>,
}

impl RenameLane {
    pub fn new(lane: LaneId, name: impl Into<String>) -> Self {
        Self {
            lane,
            name: name.into(),
            previous: None,
        }
    }
}

impl Command for RenameLane {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenameLane(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let lane = doc
            .lanes
            .get_mut(self.lane)
            .ok_or_else(|| CommandError(format!("no lane {:?}", self.lane)))?;
        let previous = std::mem::replace(&mut lane.name, self.name.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RenameLane::new(self.lane, previous.clone())),
            None => Box::new(NotApplied::new("renaming a lane")),
        }
    }

    fn label(&self) -> &str {
        "Rename lane"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<RenameLane>() else {
            return false;
        };
        if next.lane != self.lane {
            return false;
        }
        self.name = next.name.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + self.previous.as_ref().map_or(0, |p| p.len())
    }
}

// --- Mixer tracks, and what plays through them ------------------------------

/// Makes a mixer track (TDD §13.1).
///
/// Its own command because a strip is a **destination somebody builds**, not
/// something that appears when a soundfont is loaded. That distinction is the
/// whole of the routing model: `AddChannel` used to mint one per channel, so a
/// project with twenty instruments had twenty strips nobody asked for and no
/// way to say "these four go to the drum bus".
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddMixerTrack {
    name: String,
    created: Option<MixerTrackId>,
    label: String,
    /// The colour it was given, chosen the first time it is applied and kept
    /// — so the peer this edit is sent to, and a redo here, give the track
    /// the same colour rather than whichever is free by then.
    #[serde(default)]
    color: Option<[u8; 4]>,
}

impl AddMixerTrack {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            label: format!("Add mixer track \"{name}\""),
            name,
            created: None,
            color: None,
        }
    }

    /// The id, once this has been applied.
    pub fn track(&self) -> Option<MixerTrackId> {
        self.created
    }
}

impl Command for AddMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let mut track = MixerTrack::new(self.name.clone());
        track.color = *self
            .color
            .get_or_insert_with(|| doc.mixer.next_track_color());
        // Into the master, which is the only destination that is always there.
        track.output = doc.mixer.master;
        // At the end of the row, whatever has been dragged where since.
        track.order = doc.mixer.next_order();
        match self.created {
            Some(id) => {
                if !doc.mixer.tracks.insert_at(id, track) {
                    return Err(CommandError("that mixer track id is taken".into()));
                }
            }
            None => self.created = Some(doc.mixer.tracks.insert(track)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.created {
            Some(id) => Box::new(RemoveMixerTrack::new(id)),
            None => Box::new(NotApplied::new("adding a mixer track")),
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len() + self.label.len()
    }
}

/// What a deleted track took with it, so the inverse can put all of it back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemovedTrack {
    track: MixerTrack,
    /// The channels that were playing through it.
    channels: Vec<ChannelId>,
    /// And the tracks that were feeding it.
    feeders: Vec<MixerTrackId>,
    /// The sends that pointed at it, and where each sat in its own track's
    /// list — `(track, index, the send itself)`.
    ///
    /// Kept whole rather than remade on undo: a send carries a level somebody
    /// set, and restoring a deleted reverb bus with every send to it wide open
    /// would be a worse surprise than the deletion was.
    senders: Vec<(MixerTrackId, usize, crate::mixer::Send)>,
}

/// Deletes a mixer track, sending everything that pointed at it back to the
/// master.
///
/// Back to the master rather than nowhere: a channel pointing at a track that
/// does not exist is silent for a reason nobody can see in the panel, and a
/// track routed into thin air is a bus you cannot hear. Audible-and-wrong is a
/// state a person can fix; silent-and-wrong is one they have to debug.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveMixerTrack {
    id: MixerTrackId,
    removed: Option<RemovedTrack>,
}

impl RemoveMixerTrack {
    pub fn new(id: MixerTrackId) -> Self {
        Self { id, removed: None }
    }
}

impl Command for RemoveMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // Every project has a master (TDD §13.1) and `realise` refuses to
        // build a graph without one, so this is not a thing to allow and then
        // report later.
        if doc.mixer.master == Some(self.id) {
            return Err(CommandError(
                "the master track is where everything arrives — it cannot be deleted".into(),
            ));
        }
        let Some(track) = doc.mixer.tracks.remove(self.id) else {
            return Err(CommandError(format!("no mixer track {:?}", self.id)));
        };

        let channels: Vec<ChannelId> = doc
            .channels
            .iter()
            .filter(|(_, channel)| channel.mixer_track == Some(self.id))
            .map(|(id, _)| id)
            .collect();
        for id in &channels {
            doc.channels[*id].mixer_track = None;
        }

        let feeders: Vec<MixerTrackId> = doc
            .mixer
            .tracks
            .iter()
            .filter(|(_, other)| other.output == Some(self.id))
            .map(|(id, _)| id)
            .collect();
        for id in &feeders {
            doc.mixer.tracks[*id].output = doc.mixer.master;
        }

        // A send at a track that is not there is either silent or a panic, and
        // both are worse than the send going with the bus it fed. Recorded
        // back to front so restoring them by `insert` puts each one back at
        // its own index.
        let mut senders = Vec::new();
        for (id, other) in doc.mixer.tracks.iter() {
            for (index, send) in other.sends.iter().enumerate() {
                if send.target == self.id {
                    senders.push((id, index, *send));
                }
            }
        }
        for (id, index, _) in senders.iter().rev() {
            doc.mixer.tracks[*id].sends.remove(*index);
        }

        self.removed = Some(RemovedTrack {
            track,
            channels,
            feeders,
            senders,
        });
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(removed) => Box::new(RestoreMixerTrack {
                id: self.id,
                removed: removed.clone(),
            }),
            None => Box::new(NotApplied::new("deleting a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Delete mixer track"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The inverse half of [`RemoveMixerTrack`]. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreMixerTrack {
    id: MixerTrackId,
    removed: RemovedTrack,
}

impl Command for RestoreMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc
            .mixer
            .tracks
            .insert_at(self.id, self.removed.track.clone())
        {
            return Err(CommandError("that mixer track id is taken".into()));
        }
        // Everything that was pointing at it goes back, which is what makes
        // this an undo rather than "a track called the same thing".
        for channel in &self.removed.channels {
            if let Some(channel) = doc.channels.get_mut(*channel) {
                channel.mixer_track = Some(self.id);
            }
        }
        for track in &self.removed.feeders {
            if let Some(track) = doc.mixer.tracks.get_mut(*track) {
                track.output = Some(self.id);
            }
        }
        // Forwards, so each send goes back to the index it came from.
        for (track, index, send) in &self.removed.senders {
            if let Some(track) = doc.mixer.tracks.get_mut(*track) {
                let at = (*index).min(track.sends.len());
                track.sends.insert(at, *send);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveMixerTrack::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore mixer track"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves a mixer track along the row, from one place to another — the
/// strip dragged by its body, or *Move left* / *Move right* on its menu.
///
/// > *"please make it so you can right click and duplicate mixer tracks and
/// > easily reorder them."*
///
/// Places, not ids, like [`MoveLane`]: counted along
/// [`Mixer::ordered_tracks`](crate::Mixer::ordered_tracks), which the master
/// is not in, so nothing can take the master's place. A move off either end
/// is a no-op rather than an error, for `MoveLane`'s reason.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveMixerTrack {
    from: usize,
    to: usize,
    /// Every track's order before the move. A move renumbers the row densely,
    /// and an old song's tracks all carry the default: undo puts back those
    /// numbers, not a dense row that merely looks the same.
    #[serde(default)]
    previous: Option<Vec<(MixerTrackId, u32)>>,
}

impl MoveMixerTrack {
    pub fn new(from: usize, to: usize) -> Self {
        Self {
            from,
            to,
            previous: None,
        }
    }
}

impl Command for MoveMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let mut ids = doc.mixer.ordered_tracks();
        self.previous = Some(mixer_orders(doc));
        if self.from >= ids.len() || self.to >= ids.len() || self.from == self.to {
            return Ok(());
        }
        let id = ids.remove(self.from);
        ids.insert(self.to, id);
        doc.mixer.renumber(&ids);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetMixerOrder::new(previous.clone())),
            None => Box::new(NotApplied::new("moving a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Move mixer track"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Every track's order but the master's, as `(track, order)`.
fn mixer_orders(doc: &Project) -> Vec<(MixerTrackId, u32)> {
    doc.mixer
        .tracks
        .iter()
        .filter(|(id, _)| Some(*id) != doc.mixer.master)
        .map(|(id, track)| (id, track.order))
        .collect()
}

/// Writes tracks' orders back as they were: the inverse half of
/// [`MoveMixerTrack`] and [`DuplicateMixerTrack`]. Not a user-facing command.
/// A track named here that is gone is passed over.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetMixerOrder {
    orders: Vec<(MixerTrackId, u32)>,
    #[serde(default)]
    previous: Option<Vec<(MixerTrackId, u32)>>,
}

impl SetMixerOrder {
    pub fn new(orders: Vec<(MixerTrackId, u32)>) -> Self {
        Self {
            orders,
            previous: None,
        }
    }
}

impl Command for SetMixerOrder {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetMixerOrder(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        self.previous = Some(mixer_orders(doc));
        for (id, order) in &self.orders {
            if let Some(track) = doc.mixer.tracks.get_mut(*id) {
                track.order = *order;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetMixerOrder::new(previous.clone())),
            None => Box::new(NotApplied::new("reordering the mixer")),
        }
    }

    fn label(&self) -> &str {
        "Move mixer track"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + (self.orders.len() + self.previous.as_ref().map_or(0, Vec::len))
                * std::mem::size_of::<(MixerTrackId, u32)>()
    }
}

/// A second track that sounds like the first: its level, balance, inserts
/// with their settings, sends and output, on a strip of its own right beside
/// it, named `"… copy"`.
///
/// What it does **not** take is what feeds the original — the channels and
/// tracks routed into it stay where they are. A copy of a bus that stole its
/// sources would be a move, and an empty strip to route into is what a
/// duplicate is for ("the same chain, for the other guitar").
///
/// Every insert and send gets an id of its own: an insert is addressed by its
/// id (`EffectSlot::id`), and two answering to one would be a knob that turns
/// both. The copy is kept whole once made, so a redo — and the far end of a
/// shared song — inserts exactly that track rather than minting new ids.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DuplicateMixerTrack {
    source: MixerTrackId,
    made: Option<(MixerTrackId, Box<MixerTrack>)>,
    /// The others' orders before the copy was squeezed in beside its
    /// original — see [`MoveMixerTrack`]'s field of the same name.
    #[serde(default)]
    previous: Option<Vec<(MixerTrackId, u32)>>,
}

impl DuplicateMixerTrack {
    pub fn new(source: MixerTrackId) -> Self {
        Self {
            source,
            made: None,
            previous: None,
        }
    }

    /// The copy, once this has been applied.
    pub fn track(&self) -> Option<MixerTrackId> {
        self.made.as_ref().map(|(id, _)| *id)
    }
}

impl Command for DuplicateMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::DuplicateMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if doc.mixer.master == Some(self.source) {
            return Err(CommandError(
                "the master is where everything arrives — there is only one".into(),
            ));
        }
        let Some(original) = doc.mixer.tracks.get(self.source) else {
            return Err(CommandError(format!("no mixer track {:?}", self.source)));
        };
        let copy = match &self.made {
            Some((_, copy)) => (**copy).clone(),
            None => {
                let mut copy = original.clone();
                copy.name = copy_name(&original.name);
                for insert in &mut copy.inserts {
                    insert.id = fontelle_types::PersistentId::new();
                }
                for send in &mut copy.sends {
                    send.id = fontelle_types::PersistentId::new();
                }
                copy
            }
        };
        self.previous = Some(mixer_orders(doc));
        let id = match &self.made {
            Some((id, _)) => {
                if !doc.mixer.tracks.insert_at(*id, copy.clone()) {
                    return Err(CommandError("that mixer track id is taken".into()));
                }
                *id
            }
            None => doc.mixer.tracks.insert(copy.clone()),
        };
        // Right after the original, whatever order the rest are in.
        let mut ids: Vec<MixerTrackId> = doc
            .mixer
            .ordered_tracks()
            .into_iter()
            .filter(|other| *other != id)
            .collect();
        let at = ids
            .iter()
            .position(|other| *other == self.source)
            .map_or(ids.len(), |at| at + 1);
        ids.insert(at, id);
        doc.mixer.renumber(&ids);
        // Kept with its order written, so the copy this carries is the one
        // in the document.
        let placed = doc.mixer.tracks[id].clone();
        self.made = Some((id, Box::new(placed)));
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match (&self.made, &self.previous) {
            // Nothing points at a copy, so a delete takes back exactly what
            // was added; then the others' numbers as they were.
            (Some((id, _)), Some(previous)) => Box::new(Compound::new(
                "Duplicate mixer track",
                vec![
                    Box::new(RemoveMixerTrack::new(*id)),
                    Box::new(SetMixerOrder::new(previous.clone())),
                ],
            )),
            _ => Box::new(NotApplied::new("duplicating a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Duplicate mixer track"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.made.as_ref().map_or(0, |(_, track)| {
                std::mem::size_of::<MixerTrack>() + track.name.len()
            })
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenameMixerTrack {
    id: MixerTrackId,
    name: String,
    previous: Option<String>,
}

impl RenameMixerTrack {
    pub fn new(id: MixerTrackId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            previous: None,
        }
    }
}

impl Command for RenameMixerTrack {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenameMixerTrack(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.id)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.id)))?;
        let previous = std::mem::replace(&mut track.name, self.name.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RenameMixerTrack::new(self.id, previous.clone())),
            None => Box::new(NotApplied::new("renaming a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Rename mixer track"
    }

    /// Typing is one gesture. The same reason `RenameChannel` coalesces.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<RenameMixerTrack>() else {
            return false;
        };
        if next.id != self.id {
            return false;
        }
        self.name = next.name.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + self.previous.as_ref().map_or(0, |p| p.len())
    }
}

/// Recolours a mixer track — and so its route chips and the glow of what
/// feeds it (`docs/ux-routing-and-learning-plan.md` §4).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetMixerTrackColor {
    id: MixerTrackId,
    color: [u8; 4],
    #[serde(default)]
    previous: Option<[u8; 4]>,
}

impl SetMixerTrackColor {
    pub fn new(id: MixerTrackId, color: [u8; 4]) -> Self {
        Self {
            id,
            color,
            previous: None,
        }
    }
}

impl Command for SetMixerTrackColor {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetMixerTrackColor(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.id)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.id)))?;
        let previous = std::mem::replace(&mut track.color, self.color);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetMixerTrackColor::new(self.id, previous)),
            None => Box::new(NotApplied::new("recolouring a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Recolour mixer track"
    }

    /// Trying colours one after another is one choice.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetMixerTrackColor>() else {
            return false;
        };
        if next.id != self.id {
            return false;
        }
        self.color = next.color;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Points a mixer track's output at another track, or back at the master
/// (TDD §13.2).
///
/// `None` is the master, for the same reason [`SetChannelRoute`] spells it
/// that way: a track that names the master by id stops being routed to the
/// master the moment somebody makes a different one.
///
/// # The check is the point
///
/// §13.2 requires the routing graph to be validated acyclic on **every**
/// mutation — reject the command, never let a feedback loop reach the graph
/// compiler. So this writes the field, asks [`Mixer::has_cycle`], and puts it
/// back if the answer is yes. Tentative-then-check rather than a bespoke
/// reachability walk, because `has_cycle` already reads `output` *and* `sends`
/// and a second implementation is somewhere for the two to disagree — which
/// would mean a loop that one of them permits.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetTrackOutput {
    track: MixerTrackId,
    output: Option<MixerTrackId>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<MixerTrackId>>,
}

impl SetTrackOutput {
    pub fn new(track: MixerTrackId, output: Option<MixerTrackId>) -> Self {
        Self {
            track,
            output,
            previous: None,
        }
    }
}

impl Command for SetTrackOutput {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetTrackOutput(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // The master is where everything arrives. Giving it an output is
        // either a loop or a second master, and neither is a thing this
        // document can mean.
        if doc.mixer.master == Some(self.track) {
            return Err(CommandError("the master's output is the speakers".into()));
        }
        // Checked before the write, like `SetChannelRoute`: a track pointing
        // at one that is not there feeds the master by accident rather than by
        // decision, which only ever shows up as a mix being wrong.
        if let Some(output) = self.output
            && !doc.mixer.tracks.contains_key(output)
        {
            return Err(CommandError(format!("no mixer track {output:?}")));
        }
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let previous = std::mem::replace(&mut track.output, self.output);
        if doc.mixer.has_cycle() {
            doc.mixer.tracks[self.track].output = previous;
            return Err(CommandError(
                "that routing would feed a track back into itself".into(),
            ));
        }
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetTrackOutput::new(self.track, previous)),
            None => Box::new(NotApplied::new("routing a mixer track")),
        }
    }

    fn label(&self) -> &str {
        "Route mixer track"
    }

    /// Picking from a menu is one decision each time, not a gesture: two
    /// choices made a second apart are two things to be able to take back.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The level a new send starts at.
///
/// **Silence.** A send that arrived wide open would change the mix the moment
/// it was made, which is the opposite of what making one is for: you add a
/// reverb send and then bring it up until you can hear it.
pub const NEW_SEND_DB: f32 = -60.0;

/// Takes a copy of one track's signal into another (TDD §13.2).
///
/// # A send is not an output
///
/// Routing a track's *output* into a reverb sends all of it and nothing stays
/// dry. A send takes a copy at a level and leaves the dry signal on its own
/// path, which is what a reverb bus is and why both exist.
///
/// §13.2 requires the routing graph to be validated acyclic on every
/// mutation, and it is explicit that both edge kinds count: a cycle through a
/// send is the same feedback loop as one through an output, "just harder to
/// see in the UI". So this checks with [`Mixer::has_cycle`], the same way
/// [`SetTrackOutput`] does and for the same reason — one implementation of
/// what a loop is.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddSend {
    track: MixerTrackId,
    target: MixerTrackId,
    /// Where it landed, so the inverse can take exactly this one off.
    index: Option<usize>,
    /// The id the send was given, so a redo — or the other end of a wire —
    /// makes the same send rather than a new one.
    made: Option<PersistentId>,
}

impl AddSend {
    pub fn new(track: MixerTrackId, target: MixerTrackId) -> Self {
        Self {
            track,
            target,
            index: None,
            made: None,
        }
    }
}

impl Command for AddSend {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddSend(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.mixer.tracks.contains_key(self.target) {
            return Err(CommandError(format!("no mixer track {:?}", self.target)));
        }
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let index = self
            .index
            .unwrap_or(track.sends.len())
            .min(track.sends.len());
        track.sends.insert(
            index,
            Send {
                id: *self.made.get_or_insert_with(PersistentId::new),
                target: self.target,
                level_db: NEW_SEND_DB,
                pan: 0.0,
                // Post-fader, which is what a reverb send wants: pull the
                // fader down and the reverb follows it rather than being left
                // ringing over a part that is no longer there.
                pre_fader: false,
            },
        );
        if doc.mixer.has_cycle() {
            doc.mixer.tracks[self.track].sends.remove(index);
            return Err(CommandError(
                "that send would feed a track back into itself".into(),
            ));
        }
        self.index = Some(index);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.index {
            Some(index) => Box::new(RemoveSend {
                slot: self.made,
                ..RemoveSend::new(self.track, index)
            }),
            None => Box::new(NotApplied::new("adding a send")),
        }
    }

    fn label(&self) -> &str {
        "Add send"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Takes one off, keeping it so undo puts it back where it was set.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveSend {
    track: MixerTrackId,
    index: usize,
    removed: Option<Send>,
    /// Which send was at `index` — see [`claim`].
    slot: Option<PersistentId>,
}

impl RemoveSend {
    pub fn new(track: MixerTrackId, index: usize) -> Self {
        Self {
            track,
            index,
            removed: None,
            slot: None,
        }
    }
}

impl Command for RemoveSend {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveSend(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        self.index = locate(
            track.sends.iter().map(|send| send.id),
            self.index,
            &mut self.slot,
            "send",
        )?;
        let removed = track.sends.remove(self.index);
        self.removed.get_or_insert(removed);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.removed {
            Some(send) => Box::new(RestoreSend {
                track: self.track,
                index: self.index,
                send,
            }),
            None => Box::new(NotApplied::new("deleting a send")),
        }
    }

    fn label(&self) -> &str {
        "Delete send"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Puts a deleted send back at its own index, with the level it was set to.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreSend {
    track: MixerTrackId,
    index: usize,
    send: Send,
}

impl Command for RestoreSend {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreSend(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let at = self.index.min(track.sends.len());
        track.sends.insert(at, self.send);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveSend {
            slot: Some(self.send.id),
            ..RemoveSend::new(self.track, self.index)
        })
    }

    fn label(&self) -> &str {
        "Restore send"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// How much of a track goes down one of its sends.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetSendLevel {
    track: MixerTrackId,
    index: usize,
    /// Which send was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    level_db: f32,
    previous: Option<f32>,
}

impl SetSendLevel {
    pub fn new(track: MixerTrackId, index: usize, level_db: f32) -> Self {
        Self {
            track,
            index,
            slot: None,
            level_db,
            previous: None,
        }
    }
}

impl Command for SetSendLevel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetSendLevel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let send = send_mut(doc, self.track, self.index, &mut self.slot)?;
        let previous = std::mem::replace(&mut send.level_db, self.level_db);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetSendLevel {
                slot: self.slot,
                ..SetSendLevel::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("setting a send level")),
        }
    }

    fn label(&self) -> &str {
        "Send level"
    }

    /// Dragging is one gesture. The same rule a fader follows — sixty entries
    /// for one drag is an undo stack nobody can use.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetSendLevel>() else {
            return false;
        };
        if next.track != self.track || next.index != self.index {
            return false;
        }
        self.level_db = next.level_db;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Whether a send is taken before the fader or after it.
///
/// The difference is audible and is the reason the switch exists: a post-fader
/// send follows the fader down, and a pre-fader one does not — which is what a
/// cue mix wants and what a reverb send does not.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetSendPreFader {
    track: MixerTrackId,
    index: usize,
    /// Which send was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    pre_fader: bool,
    previous: Option<bool>,
}

impl SetSendPreFader {
    pub fn new(track: MixerTrackId, index: usize, pre_fader: bool) -> Self {
        Self {
            track,
            index,
            slot: None,
            pre_fader,
            previous: None,
        }
    }
}

impl Command for SetSendPreFader {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetSendPreFader(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let send = send_mut(doc, self.track, self.index, &mut self.slot)?;
        let previous = std::mem::replace(&mut send.pre_fader, self.pre_fader);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetSendPreFader {
                slot: self.slot,
                ..SetSendPreFader::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("switching a send pre-fader")),
        }
    }

    fn label(&self) -> &str {
        "Send tap point"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Points a channel at a mixer track, or back at the master.
///
/// `None` is the master. See [`Channel::mixer_track`] for why that is a
/// `None` rather than the master's own id.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetChannelRoute {
    channel: ChannelId,
    track: Option<MixerTrackId>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<MixerTrackId>>,
}

impl SetChannelRoute {
    pub fn new(channel: ChannelId, track: Option<MixerTrackId>) -> Self {
        Self {
            channel,
            track,
            previous: None,
        }
    }
}

impl Command for SetChannelRoute {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetChannelRoute(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // Checked before the write, not after: a channel pointing at a track
        // that is not there plays into the master by accident rather than by
        // decision, which is a bug that only shows up as a mix being wrong.
        if let Some(track) = self.track
            && !doc.mixer.tracks.contains_key(track)
        {
            return Err(CommandError(format!("no mixer track {track:?}")));
        }
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError(format!("no channel {:?}", self.channel)))?;
        let previous = std::mem::replace(&mut channel.mixer_track, self.track);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetChannelRoute::new(self.channel, previous)),
            None => Box::new(NotApplied::new("routing a channel")),
        }
    }

    fn label(&self) -> &str {
        "Route channel"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Puts an instrument on a channel, or takes it off.
///
/// Separate from [`AddChannel`] because replacing the instrument on a channel
/// that already has notes on it is an ordinary edit — and one worth being able
/// to take back, since the patch it replaces is the user's own edited copy of
/// a soundfont's defaults, not something re-derivable from the file.
/// Says which of the three instruments a channel is (TDD §7,
/// [`fontelle_types::InstrumentKind`]).
///
/// **Only the label**, not the patch. Changing a channel from a synth to a
/// sampler is two things — what it *is*, and what it plays — and they are two
/// commands so that putting a soundfont on a channel can set the first without
/// disturbing the second's undo entry. `Session::set_channel_kind` runs them
/// together in a `Compound` when both should move, which is what makes
/// choosing a kind one press of Ctrl+Z.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetChannelKind {
    channel: ChannelId,
    kind: fontelle_types::InstrumentKind,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::InstrumentKind>>,
    /// The preset the channel said it was loaded from, before. A preset is
    /// for one kind of instrument, so choosing another kind is the moment it
    /// stops applying — and a channel that kept saying "Grand Piano" over
    /// the Init patch read as *edited* on the bar rather than as fresh
    /// (`tests/preset_bar.rs`, once a new project named its preset).
    #[serde(with = "crate::wire::nested")]
    previous_preset: Option<Option<fontelle_types::PresetRef>>,
}

impl SetChannelKind {
    pub fn new(channel: ChannelId, kind: fontelle_types::InstrumentKind) -> Self {
        Self {
            channel,
            kind,
            previous: None,
            previous_preset: None,
        }
    }
}

impl Command for SetChannelKind {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetChannelKind(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(channel) = doc.channels.get_mut(self.channel) else {
            return Err(CommandError("that channel is not there".into()));
        };
        let previous = channel.instrument.replace(self.kind);
        self.previous.get_or_insert(previous);
        // The same kind again leaves the patch alone (see `set_channel_kind`),
        // so it leaves the preset alone too.
        if previous != Some(self.kind) {
            let preset = channel.preset.take();
            self.previous_preset.get_or_insert(preset);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            // Back to whatever it said, **including nothing at all**: a project
            // written before the field existed must undo to that rather than to
            // a guess, or an undo would be a migration nobody asked for.
            Some(previous) => Box::new(RestoreChannelKind {
                channel: self.channel,
                kind: previous,
                preset: self.previous_preset.clone(),
            }),
            None => Box::new(NotApplied::new("choosing an instrument")),
        }
    }

    fn label(&self) -> &str {
        "Choose instrument"
    }

    /// **Never merges.** Choosing an instrument is a press, not a drag, and
    /// two of them in a row are two things somebody did.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// [`SetChannelKind`]'s inverse, which can also put back "not said".
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreChannelKind {
    channel: ChannelId,
    kind: Option<fontelle_types::InstrumentKind>,
    /// The preset ref to put back, when the kind change took one.
    #[serde(with = "crate::wire::nested")]
    preset: Option<Option<fontelle_types::PresetRef>>,
}

impl Command for RestoreChannelKind {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreChannelKind(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(channel) = doc.channels.get_mut(self.channel) else {
            return Err(CommandError("that channel is not there".into()));
        };
        channel.instrument = self.kind;
        if let Some(preset) = &self.preset {
            channel.preset = preset.clone();
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("choosing an instrument"))
    }

    fn label(&self) -> &str {
        "Choose instrument"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetChannelPatch {
    channel: ChannelId,
    patch_data: Option<fontelle_types::PatchData>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::PatchData>>,
}

impl SetChannelPatch {
    pub fn new(channel: ChannelId, patch_data: Option<fontelle_types::PatchData>) -> Self {
        Self {
            channel,
            patch_data,
            previous: None,
        }
    }
}

impl Command for SetChannelPatch {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetChannelPatch(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError(format!("no channel {:?}", self.channel)))?;
        let previous = std::mem::replace(&mut channel.patch_data, self.patch_data.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetChannelPatch::new(self.channel, previous.clone())),
            None => Box::new(NotApplied::new("choosing an instrument")),
        }
    }

    fn label(&self) -> &str {
        match self.patch_data {
            Some(_) => "Choose instrument",
            None => "Clear instrument",
        }
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetChannelPatch>() else {
            return false;
        };
        if next.channel != self.channel {
            return false;
        }
        // The instrument editor writes the whole patch on every step of a knob
        // drag (§7.2's "every parameter is the user's"), so without this one
        // drag would leave forty entries on the history and one Ctrl+Z would go
        // back a pixel. The new patch, the old `previous`: one drag, one entry,
        // one undo back to where the drag started.
        //
        // Choosing an instrument from the browser is not caught by this: it
        // goes through a `Compound` and breaks the gesture on either side.
        self.patch_data = next.patch_data.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        // A patch body is a JSON tree of unknown size; charging a flat kilobyte
        // is closer than charging nothing, and the ceiling only needs to be
        // approximately right to stop a history eating the heap.
        std::mem::size_of::<Self>() + 1024
    }
}

/// A channel's name, which is what the rack shows.
///
/// It merges with itself so typing a name is one undo rather than one per
/// keystroke, and so is swapping a channel's soundfont twice in a row.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenameChannel {
    channel: ChannelId,
    name: String,
    /// The name before this ran. `None` until applied, which is how `invert`
    /// knows it has nothing to say yet, and what makes a merge keep the
    /// *original* name to go back to.
    previous: Option<String>,
}

impl RenameChannel {
    pub fn new(channel: ChannelId, name: impl Into<String>) -> Self {
        Self {
            channel,
            name: name.into(),
            previous: None,
        }
    }
}

impl Command for RenameChannel {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenameChannel(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError(format!("no channel {:?}", self.channel)))?;
        let previous = std::mem::replace(&mut channel.name, self.name.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RenameChannel::new(self.channel, previous.clone())),
            None => Box::new(NotApplied::new("renaming a channel")),
        }
    }

    fn label(&self) -> &str {
        "Rename channel"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<RenameChannel>() else {
            return false;
        };
        if next.channel != self.channel {
            return false;
        }
        self.name = next.name.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.len()
            + self.previous.as_ref().map_or(0, |p| p.len())
    }
}

/// Several commands that are one thing a person did.
///
/// Choosing an instrument is a patch *and* a channel name; a compound makes
/// that one entry in the history, so one Ctrl+Z takes back one gesture. §10.6
/// is about merging repeats of the same command; this is the other half — two
/// different commands that arrived together.
///
/// **All or nothing.** If a part fails, the parts that already ran are undone
/// before the error comes back: half a compound is exactly the state its own
/// inverse cannot describe.
pub struct Compound {
    label: String,
    parts: Vec<Box<dyn Command>>,
    applied: bool,
}

impl Compound {
    pub fn new(label: impl Into<String>, parts: Vec<Box<dyn Command>>) -> Self {
        Self {
            label: label.into(),
            parts,
            applied: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// Its parts, in the order they were applied — how a caller that amended
    /// a gesture (`History::amend`) finds what the last step minted.
    pub fn parts(&self) -> &[Box<dyn Command>] {
        &self.parts
    }

    /// Parts that have **already been applied**, joined after the fact — what
    /// [`History::amend`](crate::History::amend) makes of an entry and the
    /// command that follows it.
    pub(crate) fn already_applied(label: String, parts: Vec<Box<dyn Command>>) -> Self {
        Self {
            label,
            parts,
            applied: true,
        }
    }

    /// A compound as it arrives off a wire: its parts are edits, each made
    /// back into the command it was.
    pub(crate) fn from_edits(label: String, parts: Vec<crate::wire::Edit>, applied: bool) -> Self {
        Self {
            label,
            parts: parts
                .into_iter()
                .map(crate::wire::Edit::into_command)
                .collect(),
            applied,
        }
    }
}

impl Command for Compound {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::Compound {
            label: self.label.clone(),
            parts: self.parts.iter().map(|part| part.to_edit()).collect(),
            applied: self.applied,
        }
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        for index in 0..self.parts.len() {
            if let Err(e) = self.parts[index].apply(doc) {
                // Back out, newest first, so the document is where it started.
                // The inverses cannot themselves be checked here — if one of
                // them fails there is nothing left to try — so the first error
                // is the one reported.
                for done in (0..index).rev() {
                    let _ = self.parts[done].invert().apply(doc);
                }
                return Err(e);
            }
        }
        self.applied = true;
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if !self.applied {
            return Box::new(NotApplied::new("a compound edit"));
        }
        Box::new(Compound::new(
            self.label.clone(),
            // Reverse order: the last thing done is the first thing undone.
            self.parts.iter().rev().map(|part| part.invert()).collect(),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.label.len()
            + self.parts.iter().map(|p| p.memory_cost()).sum::<usize>()
    }
}

// --- Notes -----------------------------------------------------------------

fn note_count_label(verb: &str, count: usize) -> String {
    match count {
        1 => format!("{verb} a note"),
        n => format!("{verb} {n} notes"),
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddNotes {
    home: NoteHome,
    notes: Vec<Note>,
    ids: Vec<NoteId>,
    label: String,
}

impl AddNotes {
    pub fn new(home: impl Into<NoteHome>, notes: Vec<Note>) -> Self {
        Self {
            label: note_count_label("Draw", notes.len()),
            home: home.into(),
            notes,
            ids: Vec::new(),
        }
    }

    /// The ids, once this has been applied.
    pub fn ids(&self) -> &[NoteId] {
        &self.ids
    }
}

impl Command for AddNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        if self.ids.is_empty() {
            self.ids = self
                .notes
                .iter()
                .map(|note| data.notes.insert(note.clone()))
                .collect();
        } else {
            for (id, note) in self.ids.iter().zip(&self.notes) {
                if !data.notes.insert_at(*id, note.clone()) {
                    return Err(CommandError("that note id is taken".into()));
                }
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.ids.is_empty() {
            return Box::new(NotApplied::new("drawing notes"));
        }
        Box::new(RemoveNotes::new(self.home, self.ids.clone()))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.notes.len() * std::mem::size_of::<Note>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.label.len()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveNotes {
    home: NoteHome,
    ids: Vec<NoteId>,
    removed: Vec<(NoteId, Note)>,
    label: String,
}

impl RemoveNotes {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>) -> Self {
        Self {
            label: note_count_label("Delete", ids.len()),
            home: home.into(),
            ids,
            removed: Vec::new(),
        }
    }
}

impl Command for RemoveNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        // Checked before anything is taken out, so a selection with one stale
        // id does not leave the rest half-deleted.
        if let Some(missing) = self.ids.iter().find(|id| !data.notes.contains_key(**id)) {
            return Err(CommandError(format!("no note {missing:?} in this clip")));
        }
        self.removed = self
            .ids
            .iter()
            .filter_map(|id| data.notes.remove(*id).map(|note| (*id, note)))
            .collect();
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.removed.is_empty() && !self.ids.is_empty() {
            return Box::new(NotApplied::new("deleting notes"));
        }
        Box::new(RestoreNotes {
            home: self.home,
            notes: self.removed.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.removed.len() * std::mem::size_of::<(NoteId, Note)>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.label.len()
    }
}

/// The inverse half of [`RemoveNotes`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreNotes {
    home: NoteHome,
    notes: Vec<(NoteId, Note)>,
}

impl Command for RestoreNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        for (id, note) in &self.notes {
            if !data.notes.insert_at(*id, note.clone()) {
                return Err(CommandError("that note id is taken".into()));
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveNotes::new(
            self.home,
            self.notes.iter().map(|(id, _)| *id).collect(),
        ))
    }

    fn label(&self) -> &str {
        "Restore notes"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.notes.len() * std::mem::size_of::<(NoteId, Note)>()
    }
}

/// Moves notes by a **delta**, which is what makes a drag both mergeable and
/// exactly invertible: coalescing is adding, and undoing is negating.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveNotes {
    home: NoteHome,
    ids: Vec<NoteId>,
    tick_delta: Tick,
    key_delta: i16,
    label: String,
}

impl MoveNotes {
    pub fn new(
        home: impl Into<NoteHome>,
        ids: Vec<NoteId>,
        tick_delta: Tick,
        key_delta: i16,
    ) -> Self {
        Self {
            label: note_count_label("Move", ids.len()),
            home: home.into(),
            ids,
            tick_delta,
            key_delta,
        }
    }
}

impl Command for MoveNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let (tick_delta, key_delta) = (self.tick_delta, self.key_delta);
        let data = notes_of(doc, self.home)?;
        // Every note checked before any note moves.
        for id in &self.ids {
            let Some(note) = data.notes.get(*id) else {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            };
            let start = note.start + tick_delta;
            let key = note.key as i32 + key_delta as i32;
            if start < 0 {
                return Err(CommandError(
                    "that would move a note before its clip".into(),
                ));
            }
            if !(0..=127).contains(&key) {
                return Err(CommandError(
                    "that would move a note off the keyboard".into(),
                ));
            }
        }
        for id in &self.ids {
            if let Some(note) = data.notes.get_mut(*id) {
                note.start += tick_delta;
                note.key = (note.key as i32 + key_delta as i32) as u8;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(MoveNotes::new(
            self.home,
            self.ids.clone(),
            -self.tick_delta,
            -self.key_delta,
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<MoveNotes>() else {
            return false;
        };
        if next.home != self.home || next.ids != self.ids {
            return false;
        }
        self.tick_delta += next.tick_delta;
        self.key_delta += next.key_delta;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.label.len()
    }
}

/// Lengthens or shortens notes by a delta, on the same terms as [`MoveNotes`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResizeNotes {
    home: NoteHome,
    ids: Vec<NoteId>,
    length_delta: Tick,
    label: String,
}

impl ResizeNotes {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, length_delta: Tick) -> Self {
        Self {
            label: note_count_label("Resize", ids.len()),
            home: home.into(),
            ids,
            length_delta,
        }
    }
}

impl Command for ResizeNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ResizeNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let delta = self.length_delta;
        let data = notes_of(doc, self.home)?;
        for id in &self.ids {
            let Some(note) = data.notes.get(*id) else {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            };
            // A note of zero length is a note-on and note-off on the same
            // sample, which the sequencer emits and the sampler cannot sound.
            if note.length + delta < 1 {
                return Err(CommandError("that would resize a note to nothing".into()));
            }
        }
        for id in &self.ids {
            if let Some(note) = data.notes.get_mut(*id) {
                note.length += delta;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(ResizeNotes::new(
            self.home,
            self.ids.clone(),
            -self.length_delta,
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<ResizeNotes>() else {
            return false;
        };
        if next.home != self.home || next.ids != self.ids {
            return false;
        }
        self.length_delta += next.length_delta;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.label.len()
    }
}

/// Sets the velocity of every named note to one value.
///
/// The piano roll's velocity lane (TDD §16.5's first note property lane), as a
/// command like everything else. Two things about it are not obvious:
///
/// - **The inverse is per note.** A selection dragged flat came from notes that
///   each had their own velocity, and an undo that restored one shared value
///   would be a second edit wearing an undo's clothes. So `previous` is a
///   parallel vector, captured on apply.
/// - **It merges with itself.** Dragging up the lane produces one of these per
///   mouse-move; without `merge_with` an undo would step back through the drag
///   a pixel at a time. Merging keeps the *original* `previous`, which is what
///   makes one undo go back to where the drag started.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteVelocity {
    home: NoteHome,
    ids: Vec<NoteId>,
    velocity: u8,
    /// Each note's velocity before this ran, in `ids` order. Empty until
    /// applied, which is also how `invert` knows it has nothing to say yet.
    previous: Vec<u8>,
    label: String,
}

impl SetNoteVelocity {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, velocity: u8) -> Self {
        Self {
            label: note_count_label("Set velocity of", ids.len()),
            home: home.into(),
            ids,
            velocity,
            previous: Vec::new(),
        }
    }
}

impl Command for SetNoteVelocity {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteVelocity(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        // Checked before anything is written: a command that half-applies is
        // one whose inverse cannot put the document back.
        for id in &self.ids {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
        }
        // Only on the first apply. A redo must restore the same `previous` the
        // original run captured, not whatever is there the second time round.
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|n| n.velocity))
                .collect();
        }
        for id in &self.ids {
            if let Some(note) = data.notes.get_mut(*id) {
                note.velocity = self.velocity;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("setting velocity"));
        }
        Box::new(RestoreNoteVelocities {
            home: self.home,
            ids: self.ids.clone(),
            velocities: self.previous.clone(),
            label: self.label.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetNoteVelocity>() else {
            return false;
        };
        if next.home != self.home || next.ids != self.ids {
            return false;
        }
        // The new value, the old `previous`: one drag, one entry, one undo back
        // to where it started.
        self.velocity = next.velocity;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.previous.len()
            + self.label.len()
    }
}

/// [`SetNoteVelocity`]'s inverse: each note back to its own value.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreNoteVelocities {
    home: NoteHome,
    ids: Vec<NoteId>,
    velocities: Vec<u8>,
    label: String,
}

impl Command for RestoreNoteVelocities {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreNoteVelocities(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        for (id, velocity) in self.ids.iter().zip(&self.velocities) {
            let Some(note) = data.notes.get_mut(*id) else {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            };
            note.velocity = *velocity;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        // Every note went back to its own value, so the forward direction is
        // only expressible as one-value-for-all when they agreed. They did,
        // because that is what `SetNoteVelocity` had just done.
        Box::new(SetNoteVelocity::new(
            self.home,
            self.ids.clone(),
            self.velocities.first().copied().unwrap_or(0),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.velocities.len()
            + self.label.len()
    }
}

/// One note property, set on a selection — the property lane's whole
/// vocabulary (§16.5), and the only way pan, tuning, release or the two free
/// modulation values can be edited at all (INVARIANT 9).
///
/// [`SetNoteVelocity`] is the same shape for the one property that had a
/// command before this, and everything its documentation says applies here:
/// the inverse is per note, and it merges with itself so a drag is one undo.
/// The one addition is that it merges **only with itself on the same
/// property** — cycling the lane mid-gesture must not fold a pan edit into a
/// velocity one.
/// Marks notes as **slide notes**, or unmarks them.
///
/// Its own command rather than a `NoteProperty`, because a slide is not a
/// *value* a note carries — it changes what the note **is**. A property lane
/// draws a bar per note and a slide has no height; and the compiler treats a
/// slide as a bend rather than as a note at all, which no amount of a value
/// could express. See `Note::slide`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteSlide {
    home: NoteHome,
    ids: Vec<NoteId>,
    slide: bool,
    /// Each note's flag before this ran, in `ids` order. Empty until applied.
    previous: Vec<bool>,
    label: String,
}

impl SetNoteSlide {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, slide: bool) -> Self {
        Self {
            label: note_count_label(if slide { "Slide" } else { "Unslide" }, ids.len()),
            home: home.into(),
            ids,
            slide,
            previous: Vec::new(),
        }
    }
}

impl Command for SetNoteSlide {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteSlide(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slide = self.slide;
        let first = self.previous.is_empty();
        let mut previous = Vec::new();
        let data = notes_of(doc, self.home)?;
        for id in &self.ids {
            let Some(note) = data.notes.get_mut(*id) else {
                continue;
            };
            previous.push(note.slide);
            note.slide = slide;
        }
        // Only the first apply records what was there: a redo re-runs this
        // from a document the inverse has already moved.
        if first {
            self.previous = previous;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("marking a slide"));
        }
        Box::new(RestoreNoteSlides {
            home: self.home,
            ids: self.ids.clone(),
            previous: self.previous.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.ids.len() * std::mem::size_of::<NoteId>()
    }
}

/// The inverse half of [`SetNoteSlide`]: puts each note's own flag back.
///
/// Its own command rather than a second `SetNoteSlide`, because a selection
/// that was half slides has no single value to set back to.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreNoteSlides {
    home: NoteHome,
    ids: Vec<NoteId>,
    previous: Vec<bool>,
}

impl Command for RestoreNoteSlides {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreNoteSlides(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        for (id, was) in self.ids.iter().zip(self.previous.iter()) {
            if let Some(note) = data.notes.get_mut(*id) {
                note.slide = *was;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("restoring slides"))
    }

    fn label(&self) -> &str {
        "Restore slides"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.ids.len() * std::mem::size_of::<NoteId>()
    }
}

/// Gives one note its [path](crate::Note::path) — the points it holds and
/// slides through after it starts — or takes it away with an empty one.
///
/// One note, one path: what a drag of a point or the S-gesture that drew the
/// note leaves behind. Its own inverse, because a path has nothing in it a
/// second `SetNotePath` cannot put back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNotePath {
    home: NoteHome,
    id: NoteId,
    path: Vec<crate::PathPoint>,
    /// The note's new length, when the edit sets one: drawing a path moves
    /// the note's end with the pointer.
    #[serde(default)]
    length: Option<Tick>,
    /// The note's length and path before this ran. `None` until applied.
    previous: Option<(Tick, Vec<crate::PathPoint>)>,
}

impl SetNotePath {
    pub fn new(home: impl Into<NoteHome>, id: NoteId, path: Vec<crate::PathPoint>) -> Self {
        Self {
            home: home.into(),
            id,
            path,
            length: None,
            previous: None,
        }
    }

    /// The note's length as well, set in the same edit.
    pub fn with_length(mut self, length: Tick) -> Self {
        self.length = Some(length);
        self
    }
}

impl Command for SetNotePath {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNotePath(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        let Some(note) = data.notes.get_mut(self.id) else {
            return Err(CommandError("that note is gone".into()));
        };
        if self.length.is_some_and(|length| length < 1) {
            return Err(CommandError("a note has a length".into()));
        }
        // Time order is what every reader of a path assumes; a stable sort,
        // so two points at one tick — a step — keep the order they were
        // placed in.
        let mut path = self.path.clone();
        path.sort_by_key(|point| point.at);
        let was = (note.length, std::mem::replace(&mut note.path, path));
        if let Some(length) = self.length {
            note.length = length;
        }
        // Only the first apply records what was there: a redo re-runs this
        // from a document the inverse has already moved back.
        if self.previous.is_none() {
            self.previous = Some(was);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some((length, path)) => {
                Box::new(SetNotePath::new(self.home, self.id, path.clone()).with_length(*length))
            }
            None => Box::new(NotApplied::new("shaping a note")),
        }
    }

    fn label(&self) -> &str {
        "Shape a note"
    }

    /// Every step of one drag on one note folds into the first: the new
    /// shape, the old `previous`.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetNotePath>() else {
            return false;
        };
        if next.home != self.home || next.id != self.id {
            return false;
        }
        self.path = next.path.clone();
        if next.length.is_some() {
            self.length = next.length;
        }
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.path.len() * std::mem::size_of::<crate::PathPoint>()
    }
}

/// Cuts notes in two — the piano roll's slice tool.
///
/// One command rather than "shorten this, add that", because a slice is **one
/// gesture**: a line drawn across a chord cuts every note it crosses, and
/// taking that back should be one press of Ctrl+Z rather than one per note.
///
/// Each cut is `(note, tick)`, in the clip's own ticks. A cut at or outside a
/// note's own edges is **skipped**, not refused: the line that produced it
/// crossed some notes usefully and some not, and a command that failed
/// outright would lose the good cuts along with the empty ones. A zero-length
/// note is a note-on and a note-off at the same sample — silence you can
/// neither see nor select.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SliceNotes {
    home: NoteHome,
    cuts: Vec<(NoteId, Tick)>,
    /// What each sliced note's length was, in the order the cuts ran, so the
    /// inverse can put the front halves back.
    previous: Vec<(NoteId, Tick)>,
    /// The ids of the second halves, minted on the first apply and re-used on
    /// a redo — the rule every creating command here follows, or the commands
    /// stacked above this one point at nothing.
    created: Vec<NoteId>,
    label: String,
}

impl SliceNotes {
    pub fn new(home: impl Into<NoteHome>, cuts: Vec<(NoteId, Tick)>) -> Self {
        Self {
            label: note_count_label("Cut", cuts.len()),
            home: home.into(),
            cuts,
            previous: Vec::new(),
            created: Vec::new(),
        }
    }

    /// The second halves, once this has been applied.
    pub fn created(&self) -> &[NoteId] {
        &self.created
    }
}

impl Command for SliceNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SliceNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let redo = !self.created.is_empty();
        let data = notes_of(doc, self.home)?;
        let mut previous = Vec::new();
        let mut created = Vec::new();

        for (id, at) in &self.cuts {
            let Some(note) = data.notes.get(*id) else {
                continue; // a selection can outlive the notes in it
            };
            // Strictly inside: a cut on an edge would make a note of nothing.
            if *at <= note.start || *at >= note.start + note.length {
                continue;
            }
            let mut tail = note.clone();
            tail.start = *at;
            tail.length = note.start + note.length - *at;
            let head_length = *at - note.start;
            // A note with a path goes on from where its pitch had got to.
            // The front half keeps its path whole — it plays it until its
            // new end, which is the cut — so putting its length back is
            // the whole of the undo.
            if note.has_path() {
                (tail.key, tail.path) = note.path_after(head_length);
            }

            // On a redo, the same id the first apply minted — so the
            // commands stacked above this one still point at something. The
            // cuts run in the same order every time, so position in `created`
            // is the same key both ways.
            let tail_id = match redo
                .then(|| self.created.get(created.len()).copied())
                .flatten()
            {
                Some(id) => {
                    if !data.notes.insert_at(id, tail) {
                        return Err(CommandError("that note id is taken".into()));
                    }
                    id
                }
                None => data.notes.insert(tail),
            };
            created.push(tail_id);

            // The front half last, so the read above is not fighting the write.
            if let Some(note) = data.notes.get_mut(*id) {
                previous.push((*id, note.length));
                note.length = head_length;
            }
        }

        // Only the first apply records what was there: a redo re-runs this
        // from a document the inverse has already moved back.
        if self.previous.is_empty() {
            self.previous = previous;
        }
        self.created = created;
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.created.is_empty() {
            return Box::new(NotApplied::new("cutting notes"));
        }
        Box::new(MergeSlices {
            home: self.home,
            restore: self.previous.clone(),
            remove: self.created.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.cuts.len() * std::mem::size_of::<(NoteId, Tick)>()
            + self.label.len()
    }
}

/// The inverse half of [`SliceNotes`]: takes the second halves away and puts
/// the first halves back to the length they were.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MergeSlices {
    home: NoteHome,
    restore: Vec<(NoteId, Tick)>,
    remove: Vec<NoteId>,
}

impl Command for MergeSlices {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MergeSlices(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let data = notes_of(doc, self.home)?;
        for id in &self.remove {
            data.notes.remove(*id);
        }
        for (id, length) in &self.restore {
            if let Some(note) = data.notes.get_mut(*id) {
                note.length = *length;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("merging slices"))
    }

    fn label(&self) -> &str {
        "Merge slices"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.remove.len() * std::mem::size_of::<NoteId>()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteProperty {
    home: NoteHome,
    ids: Vec<NoteId>,
    property: NoteProperty,
    value: i32,
    /// Each note's value before this ran, in `ids` order. Empty until applied,
    /// which is also how `invert` knows it has nothing to say yet.
    previous: Vec<i32>,
    label: String,
}

impl SetNoteProperty {
    pub fn new(
        home: impl Into<NoteHome>,
        ids: Vec<NoteId>,
        property: NoteProperty,
        value: i32,
    ) -> Self {
        Self {
            label: note_count_label(&format!("Set {} of", property.label()), ids.len()),
            home: home.into(),
            ids,
            property,
            value,
            previous: Vec::new(),
        }
    }

    pub fn property(&self) -> NoteProperty {
        self.property
    }
}

impl Command for SetNoteProperty {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteProperty(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let property = self.property;
        let data = notes_of(doc, self.home)?;
        // Checked before anything is written: a command that half-applies is
        // one whose inverse cannot put the document back.
        for id in &self.ids {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
        }
        // Only on the first apply. A redo must restore the same `previous` the
        // original run captured, not whatever is there the second time round.
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|n| property.get(n)))
                .collect();
        }
        for id in &self.ids {
            if let Some(note) = data.notes.get_mut(*id) {
                property.set(note, self.value);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("setting a note property"));
        }
        Box::new(RestoreNoteProperties {
            home: self.home,
            ids: self.ids.clone(),
            property: self.property,
            values: self.previous.clone(),
            label: self.label.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetNoteProperty>() else {
            return false;
        };
        if next.home != self.home || next.ids != self.ids || next.property != self.property {
            return false;
        }
        // The new value, the old `previous`: one drag, one entry, one undo back
        // to where it started.
        self.value = next.value;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.previous.len() * std::mem::size_of::<i32>()
            + self.label.len()
    }
}

/// [`SetNoteProperty`]'s inverse: each note back to its own value.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreNoteProperties {
    home: NoteHome,
    ids: Vec<NoteId>,
    property: NoteProperty,
    values: Vec<i32>,
    label: String,
}

impl Command for RestoreNoteProperties {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreNoteProperties(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let property = self.property;
        let data = notes_of(doc, self.home)?;
        for (id, value) in self.ids.iter().zip(&self.values) {
            let Some(note) = data.notes.get_mut(*id) else {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            };
            property.set(note, *value);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        // Every note went back to its own value, so the forward direction is
        // only expressible as one-value-for-all when they agreed. They did,
        // because that is what `SetNoteProperty` had just done.
        Box::new(SetNoteProperty::new(
            self.home,
            self.ids.clone(),
            self.property,
            self.values.first().copied().unwrap_or(0),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.values.len() * std::mem::size_of::<i32>()
            + self.label.len()
    }
}

/// Moves every named note's property by the **same amount**, each from wherever
/// it already was.
///
/// The difference from [`SetNoteProperty`] is the whole point of it: that one
/// writes one value over every note, which flattens exactly the differences
/// somebody adjusting a phrase is adjusting. *"Everything I have selected, ten
/// louder"* keeps the shape and moves it.
///
/// Clamped rather than refused at the ends, because a held stepper means "as
/// far as it goes" and not "an error" — which is why the inverse cannot be
/// "the other way by the same amount": once three notes have all been clamped
/// to 127 their differences are gone from the document. It restores the value
/// each note actually had, like [`SetNoteProperty`]'s does.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NudgeNoteProperty {
    home: NoteHome,
    ids: Vec<NoteId>,
    property: NoteProperty,
    delta: i32,
    /// Each note's value before the **first** apply, in `ids` order.
    previous: Vec<i32>,
    label: String,
}

impl NudgeNoteProperty {
    pub fn new(
        home: impl Into<NoteHome>,
        ids: Vec<NoteId>,
        property: NoteProperty,
        delta: i32,
    ) -> Self {
        Self {
            label: note_count_label(&format!("Nudge {} of", property.label()), ids.len()),
            home: home.into(),
            ids,
            property,
            delta,
            previous: Vec::new(),
        }
    }

    pub fn property(&self) -> NoteProperty {
        self.property
    }
}

impl Command for NudgeNoteProperty {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::NudgeNoteProperty(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let property = self.property;
        let data = notes_of(doc, self.home)?;
        // Checked before anything is written: a command that half-applies is
        // one whose inverse cannot put the document back.
        for id in &self.ids {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
        }
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|n| property.get(n)))
                .collect();
        }
        // From the values captured on the first apply rather than from
        // whatever is there now. Without that a **merged** run of nudges
        // would compound: four presses of +1 would move a note by 1, 2, 4, 8
        // as each re-application read the result of the last.
        for (id, was) in self.ids.iter().zip(&self.previous) {
            if let Some(note) = data.notes.get_mut(*id) {
                property.set(note, was.saturating_add(self.delta));
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("nudging a note property"));
        }
        Box::new(RestoreNoteProperties {
            home: self.home,
            ids: self.ids.clone(),
            property: self.property,
            values: self.previous.clone(),
            label: self.label.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<NudgeNoteProperty>() else {
            return false;
        };
        if next.home != self.home || next.ids != self.ids || next.property != self.property {
            return false;
        }
        // The deltas add and the captured `previous` stays: a held stepper is
        // one history entry, and one undo goes back to where the press began.
        self.delta += next.delta;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.previous.len() * std::mem::size_of::<i32>()
            + self.label.len()
    }
}

/// One value **per note** — what a randomizer produces.
///
/// [`SetNoteProperty`] cannot express it (one value for all) and
/// [`NudgeNoteProperty`] cannot either (one offset for all), and doing it as
/// N commands would be N undo entries for one press.
///
/// Deliberately **not** mergeable: rolling the dice again is a new answer to
/// the same question rather than the continuation of a gesture, and undo
/// should walk back through the rolls one at a time.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNotePropertyEach {
    home: NoteHome,
    ids: Vec<NoteId>,
    property: NoteProperty,
    values: Vec<i32>,
    previous: Vec<i32>,
    label: String,
}

impl SetNotePropertyEach {
    pub fn new(
        home: impl Into<NoteHome>,
        ids: Vec<NoteId>,
        property: NoteProperty,
        values: Vec<i32>,
    ) -> Self {
        Self {
            label: note_count_label(&format!("Set {} of", property.label()), ids.len()),
            home: home.into(),
            ids,
            property,
            values,
            previous: Vec::new(),
        }
    }

    pub fn property(&self) -> NoteProperty {
        self.property
    }
}

impl Command for SetNotePropertyEach {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNotePropertyEach(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A list that does not line up with its notes would write the second
        // note's value onto the third — a scramble rather than an error, and
        // the sort of thing that is only noticed a week later.
        if self.values.len() != self.ids.len() {
            return Err(CommandError(format!(
                "{} values for {} notes",
                self.values.len(),
                self.ids.len()
            )));
        }
        let property = self.property;
        let data = notes_of(doc, self.home)?;
        for id in &self.ids {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
        }
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|n| property.get(n)))
                .collect();
        }
        for (id, value) in self.ids.iter().zip(&self.values) {
            if let Some(note) = data.notes.get_mut(*id) {
                // Clamped by `set`, so a value off the end of the range is
                // the end rather than a refusal.
                property.set(note, *value);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("setting a value on each note"));
        }
        Box::new(RestoreNoteProperties {
            home: self.home,
            ids: self.ids.clone(),
            property: self.property,
            values: self.previous.clone(),
            label: self.label.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + (self.values.len() + self.previous.len()) * std::mem::size_of::<i32>()
            + self.label.len()
    }
}

/// Writes a length onto each named note — one per note, in `ids` order.
///
/// **Absolute, not a delta**, which is what separates it from [`ResizeNotes`]:
/// the legato tool works out a length per note from where the note *after* it
/// starts (`tools::legato_lengths`), and a delta cannot say "these three
/// become a beat and that one becomes a sixteenth" in one edit. One edit
/// matters — a tool that left one history entry per note would need as many
/// presses of Ctrl+Z to take back.
///
/// Self-inverting: it holds the lengths it found, and undoing writes those.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteLengths {
    home: NoteHome,
    ids: Vec<NoteId>,
    lengths: Vec<Tick>,
    /// Each note's length before this ran, in `ids` order. Empty until
    /// applied, which is also how `invert` knows it has nothing to say yet.
    previous: Vec<Tick>,
    label: String,
}

impl SetNoteLengths {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, lengths: Vec<Tick>) -> Self {
        Self {
            label: note_count_label("Resize", ids.len()),
            home: home.into(),
            ids,
            lengths,
            previous: Vec::new(),
        }
    }
}

impl Command for SetNoteLengths {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteLengths(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A list that does not line up with its notes would write the second
        // note's length onto the third, the same scramble
        // `SetNotePropertyEach` refuses and for the same reason.
        if self.lengths.len() != self.ids.len() {
            return Err(CommandError(format!(
                "{} lengths for {} notes",
                self.lengths.len(),
                self.ids.len()
            )));
        }
        let data = notes_of(doc, self.home)?;
        // Every check before every write, so a list with one bad length in it
        // leaves the clip exactly as it was rather than half-written.
        for (id, length) in self.ids.iter().zip(&self.lengths) {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
            // A note of zero length is a note-on and note-off on the same
            // sample, which the sequencer emits and the sampler cannot sound.
            if *length < 1 {
                return Err(CommandError("that would resize a note to nothing".into()));
            }
        }
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|note| note.length))
                .collect();
        }
        for (id, length) in self.ids.iter().zip(&self.lengths) {
            if let Some(note) = data.notes.get_mut(*id) {
                note.length = *length;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("setting a length on each note"));
        }
        Box::new(SetNoteLengths::new(
            self.home,
            self.ids.clone(),
            self.previous.clone(),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    /// Never. One press of the tool is one edit; the next press is another
    /// thing somebody did and has its own place in the history.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + (self.lengths.len() + self.previous.len()) * std::mem::size_of::<Tick>()
            + self.label.len()
    }
}

/// Gives each note a key of its own, as one edit: what fitting notes to a
/// scale is, since each note moves by its own amount (a transpose moves
/// them all by one, and is `MoveNotes`).
///
/// Self-inverting, like [`SetNoteLengths`]: it holds the keys it found.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteKeys {
    home: NoteHome,
    ids: Vec<NoteId>,
    keys: Vec<u8>,
    previous: Vec<u8>,
    label: String,
}

impl SetNoteKeys {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, keys: Vec<u8>) -> Self {
        Self {
            label: note_count_label("Fit", ids.len()),
            home: home.into(),
            ids,
            keys,
            previous: Vec::new(),
        }
    }
}

impl Command for SetNoteKeys {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteKeys(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.keys.len() != self.ids.len() {
            return Err(CommandError(format!(
                "{} keys for {} notes",
                self.keys.len(),
                self.ids.len()
            )));
        }
        let data = notes_of(doc, self.home)?;
        // Every check before every write, as `SetNoteLengths` does.
        for (id, key) in self.ids.iter().zip(&self.keys) {
            if data.notes.get(*id).is_none() {
                return Err(CommandError(format!("no note {id:?} in this clip")));
            }
            if *key > 127 {
                return Err(CommandError(format!("key {key} is off the keyboard")));
            }
        }
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|note| note.key))
                .collect();
        }
        for (id, key) in self.ids.iter().zip(&self.keys) {
            if let Some(note) = data.notes.get_mut(*id) {
                note.key = *key;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("setting a key on each note"));
        }
        Box::new(SetNoteKeys::new(
            self.home,
            self.ids.clone(),
            self.previous.clone(),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.keys.len()
            + self.previous.len()
            + self.label.len()
    }
}

/// Mutes or unmutes notes, a flag each (`docs/roll-tools-plan.md` §4.3): a
/// muted note stays in the clip and is not played. One command, so the tool
/// that set a whole selection is one undo.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNoteMuted {
    home: NoteHome,
    ids: Vec<NoteId>,
    muted: Vec<bool>,
    previous: Vec<bool>,
    label: String,
}

impl SetNoteMuted {
    pub fn new(home: impl Into<NoteHome>, ids: Vec<NoteId>, muted: Vec<bool>) -> Self {
        let verb = if muted.iter().all(|m| *m) {
            "Mute"
        } else {
            "Unmute"
        };
        Self {
            label: note_count_label(verb, ids.len()),
            home: home.into(),
            ids,
            muted,
            previous: Vec::new(),
        }
    }
}

impl Command for SetNoteMuted {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNoteMuted(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.muted.len() != self.ids.len() {
            return Err(CommandError(format!(
                "{} flags for {} notes",
                self.muted.len(),
                self.ids.len()
            )));
        }
        let data = notes_of(doc, self.home)?;
        // Every check before every write, as `SetNoteKeys` does.
        if let Some(id) = self.ids.iter().find(|id| data.notes.get(**id).is_none()) {
            return Err(CommandError(format!("no note {id:?} in this clip")));
        }
        if self.previous.is_empty() {
            self.previous = self
                .ids
                .iter()
                .filter_map(|id| data.notes.get(*id).map(|note| note.muted))
                .collect();
        }
        for (id, muted) in self.ids.iter().zip(&self.muted) {
            if let Some(note) = data.notes.get_mut(*id) {
                note.muted = *muted;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.is_empty() {
            return Box::new(NotApplied::new("muting notes"));
        }
        Box::new(SetNoteMuted::new(
            self.home,
            self.ids.clone(),
            self.previous.clone(),
        ))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<NoteId>()
            + self.muted.len()
            + self.previous.len()
            + self.label.len()
    }
}

/// Sets the song's key ([`Project::key`]), or clears it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetKey {
    key: Option<fontelle_types::KeyScale>,
    /// `None` until applied; then the key it replaced, which may itself be
    /// none — hence the nested wire form (`docs/handoff.md`, collaboration
    /// (a)).
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::KeyScale>>,
}

impl SetKey {
    pub fn new(key: Option<fontelle_types::KeyScale>) -> Self {
        Self {
            key,
            previous: None,
        }
    }
}

impl Command for SetKey {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetKey(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A copy written, the old one kept: never a swap into `self`, whose
        // applied form is what crosses the wire (handoff, collaboration (c)).
        let previous = doc.key.clone();
        doc.key = self.key.clone();
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetKey::new(previous.clone())),
            None => Box::new(NotApplied::new("setting the key")),
        }
    }

    fn label(&self) -> &str {
        if self.key.is_some() {
            "Set the key"
        } else {
            "Clear the key"
        }
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Sets the time signature from bar `bar` on (Ty, 2026-10-18), or — with
/// `None` — takes the change at that bar away. A change already on that bar
/// is replaced, not doubled. Bar 0 is the song's own signature, which can be
/// set to anything a change can and never taken away.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetMeterChange {
    bar: u32,
    to: Option<fontelle_types::Signature>,
    /// `None` until applied; then what that bar had, which may be nothing.
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::Signature>>,
}

impl SetMeterChange {
    pub fn new(bar: u32, to: Option<fontelle_types::Signature>) -> Self {
        Self {
            bar,
            to,
            previous: None,
        }
    }
}

/// What bar `bar` has: the song's own signature at 0, a change or nothing
/// after.
fn meter_at(doc: &Project, bar: u32) -> Option<fontelle_types::Signature> {
    if bar == 0 {
        return Some(doc.signature());
    }
    doc.meter_changes
        .iter()
        .find(|c| c.bar == bar)
        .map(fontelle_types::MeterChange::signature)
}

/// Puts `to` on bar `bar`, or takes what is there away.
fn put_meter(doc: &mut Project, bar: u32, to: Option<&fontelle_types::Signature>) {
    if bar == 0 {
        if let Some(to) = to {
            doc.beats_per_bar = to.top;
            doc.beat_unit = to.bottom;
            doc.beat_groups = to.groups.clone();
        }
        return;
    }
    doc.meter_changes.retain(|c| c.bar != bar);
    if let Some(to) = to {
        doc.meter_changes
            .push(fontelle_types::MeterChange::at(bar, to));
        doc.meter_changes.sort_by_key(|c| c.bar);
    }
}

impl Command for SetMeterChange {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetMeterChange(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.bar == 0 && self.to.is_none() {
            return Err(CommandError(
                "bar 1 always has a signature: the song's own".into(),
            ));
        }
        if let Some(to) = &self.to {
            to.check()
                .map_err(|why| CommandError(format!("{} \u{2014} {why}", to.label())))?;
        }
        let previous = meter_at(doc, self.bar);
        // Kept without a grouping that is the signature's own anyway.
        let to = self.to.clone().map(|s| {
            let groups = s.groups.clone();
            s.with_groups(groups)
        });
        put_meter(doc, self.bar, to.as_ref());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetMeterChange::new(self.bar, previous.clone())),
            None => Box::new(NotApplied::new("changing the time signature")),
        }
    }

    fn label(&self) -> &str {
        if self.to.is_some() {
            "Change the time signature"
        } else {
            "Remove a time signature change"
        }
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves the time signature change at bar `from` to bar `to` (Ty,
/// 2026-10-19: *"they absolutely need to be moveable"*). A change already at
/// `to` is replaced by it, and one undo puts both back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveMeterChange {
    from: u32,
    to: u32,
    /// `None` until applied; then what `to` had, which may be nothing.
    #[serde(with = "crate::wire::nested")]
    displaced: Option<Option<fontelle_types::Signature>>,
}

impl MoveMeterChange {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            from,
            to,
            displaced: None,
        }
    }
}

impl Command for MoveMeterChange {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveMeterChange(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.from == 0 || self.to == 0 {
            return Err(CommandError(
                "bar 1's signature is the song's own and stays on bar 1".into(),
            ));
        }
        let moving = doc
            .meter_changes
            .iter()
            .find(|c| c.bar == self.from)
            .map(fontelle_types::MeterChange::signature)
            .ok_or_else(|| CommandError(format!("there is no change at bar {}", self.from + 1)))?;
        if self.from == self.to {
            self.displaced.get_or_insert(Some(moving));
            return Ok(());
        }
        let displaced = meter_at(doc, self.to);
        put_meter(doc, self.from, None);
        put_meter(doc, self.to, Some(&moving));
        self.displaced.get_or_insert(displaced);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.displaced {
            Some(displaced) if self.from != self.to => Box::new(Compound::new(
                "Move the time signature change back",
                vec![
                    Box::new(MoveMeterChange::new(self.to, self.from)),
                    Box::new(SetMeterChange::new(self.to, displaced.clone())),
                ],
            )),
            Some(_) => Box::new(Compound::new("Nothing moved", Vec::new())),
            None => Box::new(NotApplied::new("moving the time signature change")),
        }
    }

    fn label(&self) -> &str {
        "Move a time signature change"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// What one bar holds in the way of a key: nothing, or a change to a key
/// (which may itself be *no key*). Bar 0 always holds the song's own key.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum KeySlot {
    Empty,
    Key(Option<fontelle_types::KeyScale>),
}

fn key_slot_at(doc: &Project, bar: u32) -> KeySlot {
    if bar == 0 {
        return KeySlot::Key(doc.key.clone());
    }
    doc.key_changes
        .iter()
        .find(|c| c.bar == bar)
        .map_or(KeySlot::Empty, |c| KeySlot::Key(c.key.clone()))
}

fn put_key_slot(doc: &mut Project, bar: u32, slot: &KeySlot) {
    if bar == 0 {
        if let KeySlot::Key(key) = slot {
            doc.key = key.clone();
        }
        return;
    }
    doc.key_changes.retain(|c| c.bar != bar);
    if let KeySlot::Key(key) = slot {
        doc.key_changes
            .push(fontelle_types::KeyChange::new(bar, key.clone()));
        doc.key_changes.sort_by_key(|c| c.bar);
    }
}

/// Sets the key from bar `bar` on (board report #59), or takes the change
/// at that bar away. A change already on that bar is replaced, not doubled.
/// Bar 0 is the song's own key ([`Project::key`]), which can be set — to no
/// key, too — and never taken away.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetKeyChange {
    bar: u32,
    to: KeySlot,
    /// `None` until applied; then what that bar held.
    previous: Option<KeySlot>,
}

impl SetKeyChange {
    /// A change to `key` at `bar` — `None` for *no key from here*.
    pub fn put(bar: u32, key: Option<fontelle_types::KeyScale>) -> Self {
        Self {
            bar,
            to: KeySlot::Key(key),
            previous: None,
        }
    }

    /// The change at `bar` taken away.
    pub fn remove(bar: u32) -> Self {
        Self {
            bar,
            to: KeySlot::Empty,
            previous: None,
        }
    }

    fn slot(bar: u32, to: KeySlot) -> Self {
        Self {
            bar,
            to,
            previous: None,
        }
    }
}

impl Command for SetKeyChange {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetKeyChange(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.bar == 0 && self.to == KeySlot::Empty {
            return Err(CommandError(
                "bar 1's key is the song's own and cannot be taken away".into(),
            ));
        }
        let previous = key_slot_at(doc, self.bar);
        put_key_slot(doc, self.bar, &self.to);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetKeyChange::slot(self.bar, previous.clone())),
            None => Box::new(NotApplied::new("changing the key")),
        }
    }

    fn label(&self) -> &str {
        match self.to {
            KeySlot::Key(_) => "Change the key",
            KeySlot::Empty => "Remove a key change",
        }
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves the key change at bar `from` to bar `to`, as a signature change
/// moves. A change already at `to` is replaced by it, and one undo puts
/// both back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveKeyChange {
    from: u32,
    to: u32,
    /// `None` until applied; then what `to` held.
    displaced: Option<KeySlot>,
}

impl MoveKeyChange {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            from,
            to,
            displaced: None,
        }
    }
}

impl Command for MoveKeyChange {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveKeyChange(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.from == 0 || self.to == 0 {
            return Err(CommandError(
                "bar 1's key is the song's own and stays on bar 1".into(),
            ));
        }
        let moving = match key_slot_at(doc, self.from) {
            KeySlot::Empty => {
                return Err(CommandError(format!(
                    "there is no key change at bar {}",
                    self.from + 1
                )));
            }
            slot => slot,
        };
        if self.from == self.to {
            self.displaced.get_or_insert(moving);
            return Ok(());
        }
        let displaced = key_slot_at(doc, self.to);
        put_key_slot(doc, self.from, &KeySlot::Empty);
        put_key_slot(doc, self.to, &moving);
        self.displaced.get_or_insert(displaced);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.displaced {
            Some(displaced) if self.from != self.to => Box::new(Compound::new(
                "Move the key change back",
                vec![
                    Box::new(MoveKeyChange::new(self.to, self.from)),
                    Box::new(SetKeyChange::slot(self.to, displaced.clone())),
                ],
            )),
            Some(_) => Box::new(Compound::new("Nothing moved", Vec::new())),
            None => Box::new(NotApplied::new("moving the key change")),
        }
    }

    fn label(&self) -> &str {
        "Move a key change"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// --- Importing -------------------------------------------------------------

/// One part of a file being brought in: an instrument, a row, and its notes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportPart {
    /// What the file called it. What the channel, the strip and the
    /// arrangement row are all named — see `fontelle_assets::part_name` for
    /// where it comes from.
    pub name: String,
    /// Already on this project's grid, and relative to the clip's start.
    pub notes: Vec<Note>,
    /// Where the part sits in the stereo field, `-1.0`..=`1.0`.
    pub pan: f32,
    /// The part's level, on the strip made for it.
    pub volume_db: f32,
    pub color: [u8; 4],
}

/// What one part turned into, so the window can go and look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MadePart {
    pub channel: ChannelId,
    pub lane: LaneId,
    pub track: MixerTrackId,
    pub clip: ClipId,
}

/// Brings one audio file into the arrangement: a row, and a clip on it
/// (TDD §15).
///
/// **One command rather than a [`Compound`]** of `AddLane`/`AddClip`, for the
/// reason [`ImportParts`] is one: the clip has to name the lane this same
/// command is about to mint, and a `Compound` holds commands built before any
/// of them ran. Two entries in the history would be worse still — an undo that
/// leaves an empty row behind is not an undo.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddAudioClip {
    label: String,
    name: String,
    data: fontelle_types::AudioClipData,
    start: Tick,
    length: Tick,
    /// The row to drop onto, when the drop landed over one. `None` makes a new
    /// row past the bottom of the stack — the old behaviour, and what a drop
    /// into the empty space under the arrangement still does. `Some` puts the
    /// clip on the row the pointer was over, and makes no row of its own, so an
    /// undo takes only the clip back.
    onto: Option<LaneId>,
    /// Where in the stack the row this makes goes, when it makes one. `None`
    /// is past the bottom; `Some` is a position, and the rows from there down
    /// move to make room (see [`open_rows`]).
    ///
    /// > *"if i wasnt dragging however and imported some other way it should
    /// > go on a new lane added in between the lane in the middlemost of your
    /// > arrangement screen that way its cleanly visible for you."*
    ///
    /// The window works out which index that is; this only puts the row
    /// there.
    at: Option<usize>,
    /// What it made, kept so a **redo** puts everything back under the ids it
    /// minted the first time. Anything stacked above this entry names them.
    ///
    /// The `LaneId` is `None` when the clip was dropped onto a row that already
    /// existed — there was no row to make, and there is none to take back.
    made: Option<(Option<LaneId>, ClipId)>,
    /// What the row it makes is called, when that is not the file's name —
    /// see [`AddAudioClip::row_named`].
    #[serde(default)]
    row_name: Option<String>,
}

impl AddAudioClip {
    pub fn new(
        name: impl Into<String>,
        data: fontelle_types::AudioClipData,
        start: Tick,
        length: Tick,
    ) -> Self {
        let name = name.into();
        Self {
            label: format!("Import {name}"),
            name,
            data,
            start,
            length,
            onto: None,
            at: None,
            made: None,
            row_name: None,
        }
    }

    /// Names the row this makes, when it makes one.
    ///
    /// A render lands on a row called after the row it is a render of —
    /// "Lane 1 (rendered)" — and that name used to be written into the lane
    /// by hand once this had run, where neither an undo nor anybody sharing
    /// the song could see it (`docs/collab-plan.md` §5.2, F6).
    pub fn row_named(mut self, name: impl Into<String>) -> Self {
        self.row_name = Some(name.into());
        self
    }

    /// Drops the clip onto an existing row rather than a new one — the row the
    /// pointer was over. See [`AddAudioClip::onto`].
    pub fn on_lane(mut self, lane: LaneId) -> Self {
        self.onto = Some(lane);
        self
    }

    /// Makes the clip's row at `index` in the stack rather than past the
    /// bottom — the middle of the screen, for a sound that arrived with no
    /// position of its own. See [`AddAudioClip::at`].
    pub fn at_row(mut self, index: usize) -> Self {
        self.at = Some(index);
        self
    }

    /// The clip it made, once it has been applied.
    pub fn clip(&self) -> Option<ClipId> {
        self.made.map(|(_, clip)| clip)
    }

    /// And the row it made, if it made one — `None` when it dropped onto a row
    /// that was already there.
    pub fn lane(&self) -> Option<LaneId> {
        self.made.and_then(|(lane, _)| lane)
    }
}

impl Command for AddAudioClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddAudioClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A drop onto a row that is already there uses it — but only if it is
        // still there. A row removed between the drop and a redo falls back to
        // making one, which is better than refusing the redo.
        let onto = self.onto.filter(|lane| doc.lanes.get(*lane).is_some());

        let clip = Clip {
            name: None,
            lane: LaneId::default(),
            start: self.start,
            length: self.length,
            source: ClipSource::Audio(self.data.clone()),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        };

        // The row a new-row drop makes: where `at` says, and otherwise past
        // the bottom of the stack, so a file dropped onto a song does not
        // push what is already there down the arrangement. The room is opened
        // only when a row is actually going to be made — a drop onto an
        // existing row must not shuffle the stack.
        let at = self.at;
        let name = self.row_name.clone().unwrap_or_else(|| self.name.clone());
        let new_lane = |doc: &mut Project| Lane {
            name: name.clone(),
            height: DEFAULT_LANE_HEIGHT,
            color: AUDIO_LANE_COLOR,
            muted: false,
            locked: false,
            soloed: false,
            order: open_rows(doc, at, 1),
        };

        let (made_lane, clip_id) = match self.made {
            // A redo: put everything back under the ids it minted first time.
            Some((made_lane, clip_id)) => {
                if let Some(lane_id) = made_lane {
                    let lane = new_lane(doc);
                    if !doc.lanes.insert_at(lane_id, lane) {
                        return Err(CommandError("that row id is taken".into()));
                    }
                }
                let lane_id = made_lane.or(onto).unwrap_or_default();
                let mut clip = clip;
                clip.lane = lane_id;
                if !doc.clips.insert_at(clip_id, clip) {
                    if let Some(lane_id) = made_lane {
                        doc.lanes.remove(lane_id);
                    }
                    return Err(CommandError("that clip id is taken".into()));
                }
                (made_lane, clip_id)
            }
            // The first application.
            None => match onto {
                // Onto an existing row: no row is made.
                Some(lane_id) => {
                    let mut clip = clip;
                    clip.lane = lane_id;
                    (None, doc.clips.insert(clip))
                }
                // A row of its own.
                None => {
                    let lane = new_lane(doc);
                    let lane_id = doc.lanes.insert(lane);
                    let mut clip = clip;
                    clip.lane = lane_id;
                    (Some(lane_id), doc.clips.insert(clip))
                }
            },
        };
        self.made = Some((made_lane, clip_id));
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.made {
            // The row goes with the clip only when this command made the row;
            // a drop onto an existing row leaves it alone.
            Some((lane, clip)) => Box::new(RemoveAudioClip { lane, clip }),
            None => Box::new(NotApplied::new("importing a sound")),
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// What undoing an [`AddAudioClip`] does: the clip and the row it arrived on,
/// both gone.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveAudioClip {
    /// `None` when the drop landed on a row that was already there: the clip is
    /// undone, the row is not.
    lane: Option<LaneId>,
    clip: ClipId,
}

impl Command for RemoveAudioClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveAudioClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        doc.clips.remove(self.clip);
        if let Some(lane) = self.lane {
            doc.lanes.remove(lane);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        // Never reached: the history holds the `AddAudioClip` and re-applies
        // it for a redo, which is what puts the original ids back.
        Box::new(NotApplied::new("un-importing a sound"))
    }

    fn label(&self) -> &str {
        "Remove imported sound"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Which audio input a mixer track records from (TDD §15.4).
///
/// *"i click a input button that lets my select my mic input to feed to that
/// mixer track."* A command rather than a plain field write, because it is
/// written into the document and therefore has to be undoable and has to be
/// saved — the same reasoning that made the track's output one.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetTrackInput {
    track: MixerTrackId,
    input: Option<String>,
    #[serde(with = "crate::wire::nested")]
    before: Option<Option<String>>,
}

impl SetTrackInput {
    pub fn new(track: MixerTrackId, input: Option<String>) -> Self {
        Self {
            track,
            input,
            before: None,
        }
    }
}

impl Command for SetTrackInput {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetTrackInput(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(track) = doc.mixer.tracks.get_mut(self.track) else {
            return Err(CommandError("that mixer track is not there".into()));
        };
        if self.before.is_none() {
            self.before = Some(track.input.clone());
        }
        track.input = self.input.clone();
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.before {
            Some(input) => Box::new(SetTrackInput::new(self.track, input.clone())),
            None => Box::new(NotApplied::new("choosing an input")),
        }
    }

    fn label(&self) -> &str {
        "Choose input"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() * 2
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Sets every property of one audio clip at once (TDD §15.1).
///
/// **All of them together**, rather than a command per knob, and the reason is
/// §15.1's own: a clip *is* a reference plus a list of numbers, the editor
/// hands back a whole list, and a command per field would be twenty commands
/// that each have to agree about what "unchanged" means. Nothing is
/// destructive either way — the file is never touched, so the inverse is
/// simply the list that was there before.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetAudioClip {
    clip: ClipId,
    data: fontelle_types::AudioClipData,
    /// What was there, captured on the first apply so the inverse is the
    /// document's own answer rather than the caller's memory of it.
    before: Option<fontelle_types::AudioClipData>,
}

impl SetAudioClip {
    pub fn new(clip: ClipId, data: fontelle_types::AudioClipData) -> Self {
        Self {
            clip,
            data,
            before: None,
        }
    }
}

impl Command for SetAudioClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetAudioClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(CommandError("that clip is not there".into()));
        };
        let ClipSource::Audio(existing) = &mut clip.source else {
            // A stale id naming a note clip. Refusing is the only safe answer:
            // silently turning somebody's part into a take is the worst
            // outcome available here.
            return Err(CommandError("that clip is not audio".into()));
        };
        if self.before.is_none() {
            self.before = Some(existing.clone());
        }
        *existing = self.data.clone();
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.before {
            Some(data) => Box::new(SetAudioClip::new(self.clip, data.clone())),
            None => Box::new(NotApplied::new("changing a sound")),
        }
    }

    fn label(&self) -> &str {
        "Change sound"
    }

    /// A run of steps on one clip is one entry: stepping a cutoff ten times is
    /// one thing you did, and ten undos to get back is not an undo anybody
    /// wants. The gesture break on mouse-up is what stops the *next* thing
    /// merging into it.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetAudioClip>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        // The **later** value with the **earlier** `before`, which is what
        // makes one undo reach the start of the run.
        self.data = next.data.clone();
        true
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() * 2
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The colour a row made for an imported sound gets.
///
/// A different hue from the blue a note row opens on, so an arrangement of both
/// reads as two kinds of thing at a glance — which is the one question a
/// colour on a row answers.
const AUDIO_LANE_COLOR: [u8; 4] = [0x5f, 0xa8, 0x88, 0xff];

/// How tall a row arrives, matching the one `AddLane` makes.
const DEFAULT_LANE_HEIGHT: f32 = 32.0;

/// Brings a file's parts into the project that is **already open**.
///
/// `fontelle_assets::import_midi` builds a whole new `Project`, which is the
/// right shape for opening a `.mid` as a song and the wrong one for the thing
/// people actually do: dropping a file onto a piece they are working on.
///
/// **One command rather than a [`Compound`]** of `AddChannel`/`AddLane`/
/// `AddClip`, because those cannot be built in advance: the clip has to name
/// the channel id that the `AddChannel` beside it is going to mint, and a
/// `Compound` holds commands that were made before any of them ran. Being one
/// command is also what makes importing eight tracks one entry in the history
/// — eight presses of Ctrl+Z to undo one drop would be a bug report.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ImportParts {
    parts: Vec<ImportPart>,
    /// Where in the stack the rows go: a block starting at this index, and
    /// otherwise past the bottom. The same field, for the same report, as
    /// [`AddAudioClip::at`].
    at: Option<usize>,
    /// What it made, kept so a **redo** puts everything back under the ids it
    /// minted the first time. Without that, anything stacked above this entry
    /// would be pointing at nothing after an undo and a redo.
    made: Vec<MadePart>,
    label: String,
}

impl ImportParts {
    pub fn new(what: impl std::fmt::Display, parts: Vec<ImportPart>) -> Self {
        Self {
            label: format!("Import {what}"),
            // A part with no notes is a row that would arrive empty, which is
            // a thing to tidy up rather than a thing you asked for. MIDI
            // files are full of channels that carry only a program change.
            parts: parts
                .into_iter()
                .filter(|part| !part.notes.is_empty())
                .collect(),
            at: None,
            made: Vec::new(),
        }
    }

    /// Puts the parts' rows in at `index` in the stack, in the file's order,
    /// rather than past the bottom. See [`ImportParts::at`].
    pub fn at_row(mut self, index: usize) -> Self {
        self.at = Some(index);
        self
    }

    /// What this made, once it has been applied. Empty before that.
    pub fn made(&self) -> &[MadePart] {
        &self.made
    }
}

impl Command for ImportParts {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ImportParts(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if self.parts.is_empty() {
            return Err(CommandError(
                "there is nothing in that file to import".into(),
            ));
        }
        // Where `at` says, as one block, and otherwise past the bottom of the
        // stack so a file dropped onto a song does not push what is already
        // there down the arrangement.
        let mut order = open_rows(doc, self.at, self.parts.len());

        // A redo re-uses the ids of the first run; a first run mints them.
        let redoing = !self.made.is_empty();
        let mut made = Vec::with_capacity(self.parts.len());

        for (index, part) in self.parts.iter().enumerate() {
            let previous = redoing.then(|| self.made[index]);

            let mut track = MixerTrack::new(part.name.clone());
            track.gain_db = part.volume_db;
            track.output = doc.mixer.master;
            track.order = doc.mixer.next_order();
            let track_id = match previous {
                Some(ids) => {
                    if !doc.mixer.tracks.insert_at(ids.track, track) {
                        return Err(CommandError("that mixer track id is taken".into()));
                    }
                    ids.track
                }
                None => doc.mixer.tracks.insert(track),
            };

            let channel = Channel {
                preset: None,
                name: part.name.clone(),
                color: part.color,
                // A `.mid` part is notes and a program number: what plays it
                // is a soundfont, which is what the importer loads onto it.
                instrument: Some(fontelle_types::InstrumentKind::SoundFont),
                // A file's parts really do each want a strip: it carries a
                // level per part, and that is a fader.
                mixer_track: Some(track_id),
                patch_data: None,
                plugin: None,
                pan: part.pan,
                muted: false,
                soloed: false,
                named_keys: false,
                ab: Default::default(),
                gain_db: 0.0,
                vocal: None,
                vocal_style: Default::default(),
            };
            let channel_id = match previous {
                Some(ids) => {
                    if !doc.channels.insert_at(ids.channel, channel) {
                        return Err(CommandError("that channel id is taken".into()));
                    }
                    ids.channel
                }
                None => doc.channels.insert(channel),
            };

            let lane = Lane {
                name: part.name.clone(),
                height: 32.0,
                color: part.color,
                muted: false,
                locked: false,
                soloed: false,
                order,
            };
            order = order.saturating_add(1);
            let lane_id = match previous {
                Some(ids) => {
                    if !doc.lanes.insert_at(ids.lane, lane) {
                        return Err(CommandError("that lane id is taken".into()));
                    }
                    ids.lane
                }
                None => doc.lanes.insert(lane),
            };

            let mut notes = Arena::default();
            let mut length = 0;
            for note in &part.notes {
                length = length.max(note.start + note.length);
                notes.insert(note.clone());
            }
            let clip = Clip {
                name: None,
                lane: lane_id,
                start: 0,
                length,
                source: ClipSource::Notes(NoteData {
                    channel: channel_id,
                    notes,
                    vocal: None,
                }),
                prefab_link: None,
                color: None,
                muted: false,
                loop_length: None,
            };
            let clip_id = match previous {
                Some(ids) => {
                    if !doc.clips.insert_at(ids.clip, clip) {
                        return Err(CommandError("that clip id is taken".into()));
                    }
                    ids.clip
                }
                None => doc.clips.insert(clip),
            };

            made.push(MadePart {
                channel: channel_id,
                lane: lane_id,
                track: track_id,
                clip: clip_id,
            });
        }

        self.made = made;
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.made.is_empty() {
            return Box::new(NotApplied::new("importing a file"));
        }
        Box::new(UnimportParts {
            made: self.made.clone(),
            label: self.label.clone(),
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.label.len()
            + self
                .parts
                .iter()
                .map(|part| part.name.len() + part.notes.len() * std::mem::size_of::<Note>())
                .sum::<usize>()
    }
}

/// [`ImportParts`]'s inverse: everything it made, taken back out.
///
/// **Newest first**, so a clip is gone before the lane it names is.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UnimportParts {
    made: Vec<MadePart>,
    label: String,
}

impl Command for UnimportParts {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::UnimportParts(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        for ids in self.made.iter().rev() {
            doc.clips.remove(ids.clip);
            doc.lanes.remove(ids.lane);
            doc.channels.remove(ids.channel);
            doc.mixer.tracks.remove(ids.track);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        // Not expressible as an `ImportParts` — the parts themselves are
        // gone. Redoing an undone import goes through `History::redo`, which
        // re-applies the original command rather than inverting this one.
        Box::new(NotApplied::new("taking an import back out"))
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.made.len() * std::mem::size_of::<MadePart>()
            + self.label.len()
    }
}

// --- Clips -----------------------------------------------------------------

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddClip {
    clip: Clip,
    created: Option<ClipId>,
    /// A row to make for the clip, named and coloured, at the bottom of the
    /// stack — see [`AddClip::on_new_row`].
    row: Option<(String, [u8; 4])>,
    /// The row it made, so a redo makes the same one.
    made_row: Option<LaneId>,
    /// Where in the stack that row goes; `None` is the bottom. See
    /// [`AddClip::on_new_row_at`].
    #[serde(default)]
    row_at: Option<usize>,
}

impl AddClip {
    pub fn new(clip: Clip) -> Self {
        Self {
            clip,
            created: None,
            row: None,
            made_row: None,
            row_at: None,
        }
    }

    /// [`on_new_row`](Self::on_new_row), with the row at `index` in the
    /// stack: what Analyze Musically's *Notes under the audio* makes, one row
    /// under the clip it listened to, as one command and one undo.
    pub fn on_new_row_at(
        clip: Clip,
        name: impl Into<String>,
        color: [u8; 4],
        index: usize,
    ) -> Self {
        Self {
            row_at: Some(index),
            ..Self::on_new_row(clip, name, color)
        }
    }

    /// The clip on a row of its own, made for it: one command and one undo
    /// for both.
    ///
    /// An automation clip is put on a new row (§12.4), and that row used to
    /// be a bare insert beside the command — off the undo stack, so taking
    /// the clip back left an empty row behind, and never sent to anybody
    /// sharing the song (`docs/collab-plan.md` §5.2, F5). The clip's own
    /// `lane` is ignored.
    pub fn on_new_row(clip: Clip, name: impl Into<String>, color: [u8; 4]) -> Self {
        Self {
            row: Some((name.into(), color)),
            ..Self::new(clip)
        }
    }

    pub fn id(&self) -> Option<ClipId> {
        self.created
    }
}

impl Command for AddClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let mut clip = self.clip.clone();
        if let Some((name, color)) = &self.row {
            let mut lane = a_lane(name.clone());
            lane.color = *color;
            lane.order = open_rows(doc, self.row_at, 1);
            let row = match self.made_row {
                Some(id) => {
                    if !doc.lanes.insert_at(id, lane) {
                        return Err(CommandError("that lane id is taken".into()));
                    }
                    id
                }
                None => *self.made_row.insert(doc.lanes.insert(lane)),
            };
            clip.lane = row;
        }
        match self.created {
            Some(id) => {
                if !doc.clips.insert_at(id, clip) {
                    if let Some(row) = self.made_row {
                        doc.lanes.remove(row);
                    }
                    return Err(CommandError("that clip id is taken".into()));
                }
            }
            None => self.created = Some(doc.clips.insert(clip)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match (self.created, self.made_row) {
            // The row goes, and the clip on it with it.
            (Some(_), Some(row)) => Box::new(RemoveLane::new(row)),
            (Some(id), None) => Box::new(RemoveClip::new(id)),
            _ => Box::new(NotApplied::new("adding a clip")),
        }
    }

    fn label(&self) -> &str {
        "Add clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveClip {
    clip: ClipId,
    removed: Option<Clip>,
    /// The studies of this clip it left standalone, for the undo to link
    /// back (`docs/analyze-musically-plan.md` §3.9).
    #[serde(default)]
    orphaned: Vec<fontelle_types::StudyId>,
}

impl RemoveClip {
    pub fn new(clip: ClipId) -> Self {
        Self {
            clip,
            removed: None,
            orphaned: Vec::new(),
        }
    }
}

impl Command for RemoveClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        match doc.clips.remove(self.clip) {
            Some(clip) => {
                self.removed = Some(clip);
                // A study of the clip outlives it, standalone: never a
                // dangling id, never lost.
                self.orphaned.clear();
                for (id, study) in doc.studies.iter_mut() {
                    if study.source == fontelle_types::StudySource::Clip(self.clip) {
                        study.source = fontelle_types::StudySource::Standalone;
                        self.orphaned.push(id);
                    }
                }
                Ok(())
            }
            None => Err(no_clip(self.clip)),
        }
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(clip) => Box::new(RestoreClip {
                id: self.clip,
                clip: clip.clone(),
                studies: self.orphaned.clone(),
            }),
            None => Box::new(NotApplied::new("deleting a clip")),
        }
    }

    fn label(&self) -> &str {
        "Delete clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

/// The inverse half of [`RemoveClip`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreClip {
    id: ClipId,
    clip: Clip,
    /// Studies to link back to the clip: the ones its removal left
    /// standalone.
    #[serde(default)]
    studies: Vec<fontelle_types::StudyId>,
}

impl Command for RestoreClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.clips.insert_at(self.id, self.clip.clone()) {
            return Err(CommandError("that clip id is taken".into()));
        }
        for id in &self.studies {
            if let Some(study) = doc.studies.get_mut(*id) {
                study.source = fontelle_types::StudySource::Clip(self.id);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveClip::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

/// Moves a clip along the timeline and, optionally, onto another lane.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveClip {
    clip: ClipId,
    tick_delta: Tick,
    lane: Option<LaneId>,
    previous_lane: Option<LaneId>,
}

impl MoveClip {
    pub fn new(clip: ClipId, tick_delta: Tick, lane: Option<LaneId>) -> Self {
        Self {
            clip,
            tick_delta,
            lane,
            previous_lane: None,
        }
    }
}

impl Command for MoveClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if let Some(lane) = self.lane
            && !doc.lanes.contains_key(lane)
        {
            return Err(CommandError(format!("no lane {lane:?} in this project")));
        }
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        if clip.start + self.tick_delta < 0 {
            return Err(CommandError(
                "that would move a clip before the start".into(),
            ));
        }
        clip.start += self.tick_delta;
        if let Some(lane) = self.lane {
            self.previous_lane = Some(clip.lane);
            clip.lane = lane;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(MoveClip::new(
            self.clip,
            -self.tick_delta,
            self.previous_lane,
        ))
    }

    fn label(&self) -> &str {
        "Move clip"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<MoveClip>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        self.tick_delta += next.tick_delta;
        // The lane the drag started from is the one to go back to, so an
        // absorbed lane change keeps the *first* previous lane.
        if next.lane.is_some() {
            if self.lane.is_none() {
                self.previous_lane = next.previous_lane;
            }
            self.lane = next.lane;
        }
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves several clips at once, the same distance along and each onto a
/// row of its own choosing — a drag of a selection on the arrangement.
///
/// > *"when moving multiple clips at the same time it freezes for a bit and
/// > when i try to undo its not one action its a tonnn of tiny actions."*
///
/// The drag was one [`MoveClip`] per clip per pointer step, and those
/// alternate on the history: clip A's step met clip B's, not its own, so
/// none of them ever folded, and every step of every clip was an undo entry
/// and a recompile of the song. One command per step for the whole
/// selection, folding into the step before it while the selection is the
/// same, is one entry and one recompile per step.
///
/// All or nothing: a step that would put any clip before the start moves
/// none, so the selection keeps its shape against the left edge.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveClips {
    clips: Vec<ClipId>,
    tick_delta: Tick,
    /// The row each clip goes to, `None` for where it is.
    lanes: Vec<Option<LaneId>>,
    /// The row each was on before the first step that moved it to another.
    #[serde(default)]
    previous_lanes: Vec<Option<LaneId>>,
}

impl MoveClips {
    pub fn new(clips: Vec<ClipId>, tick_delta: Tick, mut lanes: Vec<Option<LaneId>>) -> Self {
        lanes.resize(clips.len(), None);
        Self {
            clips,
            tick_delta,
            lanes,
            previous_lanes: Vec::new(),
        }
    }
}

impl Command for MoveClips {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveClips(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        for (clip, lane) in self.clips.iter().zip(&self.lanes) {
            if let Some(lane) = lane
                && !doc.lanes.contains_key(*lane)
            {
                return Err(CommandError(format!("no lane {lane:?} in this project")));
            }
            let Some(found) = doc.clips.get(*clip) else {
                return Err(no_clip(*clip));
            };
            if found.start + self.tick_delta < 0 {
                return Err(CommandError(
                    "that would move a clip before the start".into(),
                ));
            }
        }
        let mut previous = Vec::with_capacity(self.clips.len());
        for (clip, lane) in self.clips.iter().zip(&self.lanes) {
            let clip = &mut doc.clips[*clip];
            clip.start += self.tick_delta;
            previous.push(lane.map(|lane| std::mem::replace(&mut clip.lane, lane)));
        }
        if self.previous_lanes.is_empty() {
            self.previous_lanes = previous;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(MoveClips::new(
            self.clips.clone(),
            -self.tick_delta,
            self.previous_lanes.clone(),
        ))
    }

    fn label(&self) -> &str {
        "Move clips"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<MoveClips>() else {
            return false;
        };
        if next.clips != self.clips {
            return false;
        }
        self.tick_delta += next.tick_delta;
        // As `MoveClip`: the row the drag started from is the one to go back
        // to, so a clip's first change of row keeps its first previous one.
        for (index, lane) in next.lanes.iter().enumerate() {
            if lane.is_some() {
                if self.lanes[index].is_none() {
                    self.previous_lanes[index] = next.previous_lanes[index];
                }
                self.lanes[index] = *lane;
            }
        }
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.clips.len()
                * (std::mem::size_of::<ClipId>() + 2 * std::mem::size_of::<Option<LaneId>>())
    }
}

/// A clip's length, dragged by its right-hand edge on the arrangement.
///
/// A delta rather than a length, for the same reason [`MoveClip`] is: that is
/// what lets a drag coalesce into one history entry (§10.6). Clamped so a clip
/// can never reach zero length — a clip with no width is one nobody can grab
/// again, and the only way back would be an undo the user has no reason to
/// know they need.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResizeClip {
    clip: ClipId,
    tick_delta: Tick,
    /// What the length actually became, which is not `start + delta` when the
    /// clamp bit. The inverse is measured from this.
    applied: Option<Tick>,
    previous: Option<Tick>,
}

/// The shortest a clip may be dragged: a sixteenth, which is one cell of the
/// roll's default grid.
pub const MIN_CLIP_LENGTH: Tick = fontelle_types::PPQN / 4;

/// Makes a clip repeat its content, or stops it.
///
/// **Not a copy.** A copy makes new clips with their own notes; this is one
/// clip whose one set of notes plays again every `loop_length` until the clip
/// runs out — so editing bar 1 changes every repeat, which is the whole point
/// and the thing a copy can never give you. See [`Clip::loop_length`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetClipLoop {
    clip: ClipId,
    loop_length: Option<Tick>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<Tick>>,
    /// The whole clip as it was, when stopping the loop also moved where in
    /// its take it starts — the inverse has to put that back too.
    folded: Option<Clip>,
}

impl SetClipLoop {
    pub fn new(clip: ClipId, loop_length: Option<Tick>) -> Self {
        Self {
            clip,
            loop_length,
            previous: None,
            folded: None,
        }
    }
}

impl Command for SetClipLoop {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetClipLoop(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A period of nothing repeats for ever in no time at all, which is an
        // infinite loop in the compiler rather than a musical statement.
        if self.loop_length.is_some_and(|length| length <= 0) {
            return Err(CommandError(
                "a loop has to be some length — a period of zero repeats for ever".into(),
            ));
        }
        let tempo = &doc.tempo_map;
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        let before = clip.clone();
        let previous = std::mem::replace(&mut clip.loop_length, self.loop_length);
        self.previous.get_or_insert(previous);
        // **A take that stops looping part-way through its pass** — the right
        // half of a cut through a loop, dragged back inside one pass — goes on
        // beginning where it did. Its phase has nothing left to be a phase
        // of, so it becomes where in the take the clip starts.
        let period = previous.filter(|p| *p > 0);
        if self.loop_length.is_none()
            && let (Some(period), ClipSource::Audio(data)) = (period, &clip.source)
            && data.loop_phase != 0
            && data.loop_mode == fontelle_types::ClipLoopMode::Once
        {
            let phase = data.loop_phase.rem_euclid(period);
            let frames = match data.stretch {
                fontelle_types::ClipStretch::Off | fontelle_types::ClipStretch::IgnoreTempo => {
                    crate::trim::file_frames_over(tempo, data, clip.start, clip.start + phase)
                }
                fontelle_types::ClipStretch::Resample | fontelle_types::ClipStretch::Stretch => {
                    (phase as f64 / period as f64 * data.source_frames() as f64).round()
                        as fontelle_types::Sample
                }
            };
            if let ClipSource::Audio(data) = &mut clip.source {
                if data.reverse {
                    data.source_end = (data.source_end - frames).max(data.source_start);
                } else {
                    data.source_start = (data.source_start + frames).min(data.source_end);
                }
                data.loop_phase = 0;
            }
            crate::trim::fit_window(tempo, clip);
            self.folded.get_or_insert(before);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if let Some(before) = &self.folded {
            return Box::new(ReplaceClip {
                clip: self.clip,
                previous: before.clone(),
                replaced: None,
            });
        }
        match self.previous {
            Some(previous) => Box::new(SetClipLoop::new(self.clip, previous)),
            None => Box::new(NotApplied::new("looping a clip")),
        }
    }

    fn label(&self) -> &str {
        "Loop clip"
    }

    /// Dragging a loop out is one gesture, so it is one undo entry — the same
    /// rule every dragged value on the arrangement follows.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetClipLoop>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        self.loop_length = next.loop_length;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

impl ResizeClip {
    pub fn new(clip: ClipId, tick_delta: Tick) -> Self {
        Self {
            clip,
            tick_delta,
            applied: None,
            previous: None,
        }
    }
}

impl Command for ResizeClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ResizeClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        let previous = clip.length;
        clip.length = (previous + self.tick_delta).max(MIN_CLIP_LENGTH);
        // A window onto a take shows more of it, or less — and its trim, and
        // the fade-out on that edge, go with the edge. See `crate::trim`.
        crate::trim::fit_window(&doc.tempo_map, clip);
        self.previous.get_or_insert(previous);
        self.applied = Some(clip.length);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match (self.previous, self.applied) {
            (Some(previous), Some(applied)) => {
                Box::new(ResizeClip::new(self.clip, previous - applied))
            }
            _ => Box::new(NotApplied::new("resizing a clip")),
        }
    }

    fn label(&self) -> &str {
        "Resize clip"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<ResizeClip>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        // The new end, the old start: one drag, one entry, one undo back to
        // the length it had before the drag began.
        self.tick_delta += next.tick_delta;
        self.applied = next.applied;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Names a clip, or takes its name off (`None`, or a name of nothing but
/// spaces): it is captioned with what it plays again.
///
/// Ty: *"there should be a name on each clip ... click that name to open a
/// little menu ... renaming it"*. Coalescing, like every other rename here:
/// typing is one gesture and one undo entry.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenameClip {
    clip: ClipId,
    name: Option<String>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<String>>,
}

impl RenameClip {
    pub fn new(clip: ClipId, name: Option<String>) -> Self {
        Self {
            clip,
            name: name
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty()),
            previous: None,
        }
    }
}

impl Command for RenameClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenameClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let clip = doc
            .clips
            .get_mut(self.clip)
            .ok_or_else(|| no_clip(self.clip))?;
        let previous = std::mem::replace(&mut clip.name, self.name.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RenameClip::new(self.clip, previous.clone())),
            None => Box::new(NotApplied::new("renaming a clip")),
        }
    }

    fn label(&self) -> &str {
        "Rename clip"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<RenameClip>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        self.name = next.name.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.as_ref().map_or(0, String::len)
            + self
                .previous
                .as_ref()
                .and_then(Option::as_ref)
                .map_or(0, String::len)
    }
}

/// The right-hand edges of **several** clips, dragged together — and, when
/// the drag is a Shift-drag, each clip made to loop at its own period first.
///
/// Ty: *"if you have multiple clips selected, some looping and some not, and
/// then youre holding shift and drag the end of the clips out ... it would
/// basically be like if you dragged each one out manually. however whenever i
/// do this, it chops everything up into the same loop time and then squishes
/// it weirdly."* One period had been measured for the whole selection and set
/// on every clip. Here each clip carries its own (`loops`), and a clip that
/// already loops carries none and keeps the loop it has.
///
/// **One command for the drag**, as [`MoveClips`] is for a move: a
/// [`ResizeClip`] per clip alternated on the history and never folded, so a
/// drag of three clips was three entries a step. Every later step of the same
/// selection folds into the first, and one undo puts every clip back as it
/// was — its length, its loop, and the trim the edge carried
/// ([`crate::trim::fit_window`]).
///
/// The same delta on every end, each clamped on its own at
/// [`MIN_CLIP_LENGTH`], which is what dragging each one by hand would do.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResizeClips {
    clips: Vec<ClipId>,
    tick_delta: Tick,
    /// Per clip, the period to start looping at before growing — a
    /// Shift-drag's first step — or `None` to leave its loop alone.
    #[serde(default)]
    loops: Vec<Option<Tick>>,
    /// Every clip as it was before the first step, for the inverse.
    #[serde(default)]
    previous: Vec<Clip>,
}

impl ResizeClips {
    pub fn new(clips: Vec<ClipId>, tick_delta: Tick) -> Self {
        Self {
            clips,
            tick_delta,
            loops: Vec::new(),
            previous: Vec::new(),
        }
    }

    /// Makes the clips loop first: `loops[i]` is the period `clips[i]` loops
    /// at, `None` for one left as it is.
    pub fn with_loops(mut self, loops: Vec<Option<Tick>>) -> Self {
        self.loops = loops;
        self
    }
}

impl Command for ResizeClips {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ResizeClips(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // All or nothing: checked before anything moves.
        for (index, clip) in self.clips.iter().enumerate() {
            if !doc.clips.contains_key(*clip) {
                return Err(no_clip(*clip));
            }
            if self
                .loops
                .get(index)
                .copied()
                .flatten()
                .is_some_and(|p| p <= 0)
            {
                return Err(CommandError(
                    "a loop has to be some length — a period of zero repeats for ever".into(),
                ));
            }
        }
        let previous: Vec<Clip> = self.clips.iter().map(|id| doc.clips[*id].clone()).collect();
        let tempo = doc.tempo_map.clone();
        for (index, id) in self.clips.iter().enumerate() {
            let clip = &mut doc.clips[*id];
            if let Some(period) = self.loops.get(index).copied().flatten() {
                clip.loop_length = Some(period);
            }
            clip.length = (clip.length + self.tick_delta).max(MIN_CLIP_LENGTH);
            crate::trim::fit_window(&tempo, clip);
        }
        if self.previous.is_empty() {
            self.previous = previous;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        if self.previous.len() != self.clips.len() {
            return Box::new(NotApplied::new("resizing clips"));
        }
        Box::new(Compound::new(
            self.label(),
            self.clips
                .iter()
                .zip(&self.previous)
                .map(|(clip, previous)| {
                    Box::new(ReplaceClip {
                        clip: *clip,
                        previous: previous.clone(),
                        replaced: None,
                    }) as Box<dyn Command>
                })
                .collect(),
        ))
    }

    fn label(&self) -> &str {
        match (self.loops.iter().any(Option::is_some), self.clips.len()) {
            (true, 1) => "Loop clip",
            (true, _) => "Loop clips",
            (false, 1) => "Resize clip",
            (false, _) => "Resize clips",
        }
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<ResizeClips>() else {
            return false;
        };
        if next.clips != self.clips {
            return false;
        }
        self.tick_delta += next.tick_delta;
        // A later step that set a period (none does today) is still a period
        // set; one that set none leaves the first step's.
        if next.loops.iter().any(Option::is_some) {
            self.loops.resize(self.clips.len(), None);
            for (mine, theirs) in self.loops.iter_mut().zip(&next.loops) {
                if theirs.is_some() {
                    *mine = *theirs;
                }
            }
        }
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.clips.len()
                * (std::mem::size_of::<ClipId>()
                    + std::mem::size_of::<Option<Tick>>()
                    + std::mem::size_of::<Clip>())
    }
}

/// An audio clip's **front**, dragged by its left-hand edge.
///
/// > *"i cant even drag in clips from the left too."*
///
/// The block's end stays where it is and its start moves, and the sound under
/// the rest of the block does not move with it: dragged in, the front of the
/// take is hidden; dragged back out, it comes back, as far as the take goes
/// (`crate::trim::clamp_front`). How that is written down depends on what
/// the block is:
///
/// - a **window** onto its take moves where in the file it starts;
/// - a **stretched** clip moves it by the same share of its trim as of its
///   block, which is what stretching means;
/// - a **repeating** one moves where in its cycle it begins
///   (`AudioClipData::loop_phase`), since it has no one place in the file.
///
/// A **part** trims too (Ty, 2026-12-04: *"make it so you can do the same
/// from the left as well"*): its notes move back by what the front moved,
/// so each stays where it was in the song, and those the edge passed sit at
/// ticks before the clip's zero — kept, and not played
/// (`fontelle_sequencer::compile`), the way a note past the end is. A looping
/// part's pattern turns round by the same amount instead, so the passes go
/// on sounding where they did. A prefab's instance is refused: its notes
/// are every instance's, and moving them would move all of them.
///
/// And a **stretched** take's front stretches it, the end held still and the
/// whole take kept — the right edge's rule for a clip that follows its
/// block, mirrored; there is no start of the take for it to stop at.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TrimClipStart {
    clip: ClipId,
    tick_delta: Tick,
    /// The clip as it was, so the inverse puts it back exactly.
    previous: Option<Clip>,
}

impl TrimClipStart {
    pub fn new(clip: ClipId, tick_delta: Tick) -> Self {
        Self {
            clip,
            tick_delta,
            previous: None,
        }
    }
}

impl TrimClipStart {
    /// The front of a part: moved by `tick_delta`, never before the song or
    /// within [`MIN_CLIP_LENGTH`] of the end, its notes moved back by as much.
    fn trim_part(&mut self, doc: &mut Project, original: Clip) -> Result<(), CommandError> {
        let end = original.start + original.length;
        let front = (original.start + self.tick_delta)
            .max(0)
            .min((end - MIN_CLIP_LENGTH).max(original.start));
        let moved = front - original.start;
        let mut clip = original.clone();
        if let ClipSource::Notes(data) = &mut clip.source {
            let period = original.loop_length.filter(|p| *p > 0);
            for note in data.notes.values_mut() {
                note.start = match period {
                    // Inside the pattern a note keeps its place; the pattern
                    // turns, so each pass sounds where it did.
                    Some(period) if (0..period).contains(&note.start) => {
                        (note.start - moved).rem_euclid(period)
                    }
                    _ => note.start - moved,
                };
            }
        }
        clip.start = front;
        clip.length = end - front;
        self.previous.get_or_insert(original);
        doc.clips
            .get_mut(self.clip)
            .map(|slot| *slot = clip)
            .ok_or_else(|| no_clip(self.clip))
    }
}

impl Command for TrimClipStart {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::TrimClipStart(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(original) = doc.clips.get(self.clip).cloned() else {
            return Err(no_clip(self.clip));
        };
        match &original.source {
            ClipSource::Audio(_) => {}
            ClipSource::Notes(_) if original.prefab_link.is_none() => {
                return self.trim_part(doc, original);
            }
            ClipSource::Notes(_) => {
                return Err(CommandError(
                    "a prefab's front cannot be trimmed: its notes are every instance's — \
                     make this one unique first"
                        .into(),
                ));
            }
            ClipSource::Automation(_) => {
                return Err(CommandError(
                    "an automation clip's front cannot be trimmed".into(),
                ));
            }
        }
        let tempo = &doc.tempo_map;
        let front = crate::trim::clamp_front(
            tempo,
            &original,
            original.start + self.tick_delta,
            MIN_CLIP_LENGTH,
        );
        let moved = front - original.start;
        let mut clip = original.clone();
        let window = crate::trim::is_window(&original);
        let repeats = crate::trim::repeats(&original);
        if let ClipSource::Audio(data) = &mut clip.source {
            if data.stretch.follows_block() && !repeats {
                // Stretched from the front: the take is untouched and fills
                // the new block, as it does when the right edge moves.
            } else if repeats {
                data.loop_phase += moved;
                if let Some(period) = original.loop_length.filter(|p| *p > 0) {
                    data.loop_phase = data.loop_phase.rem_euclid(period);
                }
                data.loop_phase = data.loop_phase.max(0);
            } else {
                let frames = if window {
                    crate::trim::file_frames_over(tempo, data, original.start, front)
                } else {
                    crate::trim::proportional_frames(&original, data, moved)
                };
                if data.reverse {
                    let mut end = data.source_end - frames;
                    if data.file_frames > 0 {
                        end = end.min(data.file_frames);
                    }
                    data.source_end = end.max(data.source_start);
                } else {
                    data.source_start = (data.source_start + frames).clamp(0, data.source_end);
                }
            }
        }
        clip.start = front;
        clip.length = original.start + original.length - front;
        self.previous.get_or_insert(original);
        doc.clips
            .get_mut(self.clip)
            .map(|slot| *slot = clip)
            .ok_or_else(|| no_clip(self.clip))
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(ReplaceClip {
                clip: self.clip,
                previous: previous.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("trimming a clip")),
        }
    }

    fn label(&self) -> &str {
        "Trim clip"
    }

    /// One drag, one undo — measured from where the drag began.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<TrimClipStart>() else {
            return false;
        };
        if next.clip != self.clip {
            return false;
        }
        self.tick_delta += next.tick_delta;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

/// Puts one clip back exactly as it was — the inverse of an edit that changed
/// several of its fields at once. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReplaceClip {
    clip: ClipId,
    previous: Clip,
    /// What it was replaced over, so this is itself undoable.
    replaced: Option<Clip>,
}

impl ReplaceClip {
    /// Sets one clip whole: its place, its length and what it plays at once
    /// — Render to clip with a trim moves all three (Analyze Musically).
    pub fn new(clip: ClipId, value: Clip) -> Self {
        Self {
            clip,
            previous: value,
            replaced: None,
        }
    }
}

impl Command for ReplaceClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ReplaceClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(slot) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        let was = std::mem::replace(slot, self.previous.clone());
        self.replaced.get_or_insert(was);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.replaced {
            Some(replaced) => Box::new(ReplaceClip {
                clip: self.clip,
                previous: replaced.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("restoring a clip")),
        }
    }

    fn label(&self) -> &str {
        "Trim clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + 2 * std::mem::size_of::<Clip>()
    }
}

/// Copies a clip, notes and all, `tick_offset` further along the same lane.
///
/// The copy's notes keep the ids they had inside the original clip, because a
/// clip owns its own note arena — two clips holding a note with the same id is
/// no more a collision than two files holding a line 1.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DuplicateClip {
    source: ClipId,
    tick_offset: Tick,
    created: Option<ClipId>,
}

impl DuplicateClip {
    pub fn new(source: ClipId, tick_offset: Tick) -> Self {
        Self {
            source,
            tick_offset,
            created: None,
        }
    }

    pub fn id(&self) -> Option<ClipId> {
        self.created
    }
}

impl Command for DuplicateClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::DuplicateClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(source) = doc.clips.get(self.source) else {
            return Err(no_clip(self.source));
        };
        let mut copy = source.clone();
        copy.start += self.tick_offset;
        if copy.start < 0 {
            return Err(CommandError(
                "that would place a copy before the start".into(),
            ));
        }
        match self.created {
            Some(id) => {
                if !doc.clips.insert_at(id, copy) {
                    return Err(CommandError("that clip id is taken".into()));
                }
            }
            None => self.created = Some(doc.clips.insert(copy)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.created {
            Some(id) => Box::new(RemoveClip::new(id)),
            None => Box::new(NotApplied::new("duplicating a clip")),
        }
    }

    fn label(&self) -> &str {
        "Duplicate clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Sets several audio clips' properties as one edit — [`SetAudioClip`] over
/// a selection.
///
/// > *"selecting multiple clips and then doing edits like changing the track,
/// > changing the volume, pan, etc. all need to apply to every selected clip
/// > in the selection not just the one you double clicked to open its audio
/// > menu"* (2026-10-18)
///
/// One command rather than one per clip, for the undo: a knob dragged over
/// three clips is a run of steps on all three, and [`SetAudioClip`]s run one
/// after another never merge (each meets a different clip on top of the
/// history), so the drag would be a hundred entries. This merges a step on the
/// **same set** of clips, as the single one merges a step on the same clip.
///
/// All or nothing: a set naming a clip that is gone, or one that is not
/// audio, changes none of them.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetAudioClips {
    items: Vec<(ClipId, fontelle_types::AudioClipData)>,
    /// What each was, captured on the first apply, in `items`' order.
    before: Option<Vec<fontelle_types::AudioClipData>>,
}

impl SetAudioClips {
    pub fn new(items: Vec<(ClipId, fontelle_types::AudioClipData)>) -> Self {
        Self {
            items,
            before: None,
        }
    }
}

impl Command for SetAudioClips {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetAudioClips(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // Every clip checked before any is written.
        let mut before = Vec::with_capacity(self.items.len());
        for (id, _) in &self.items {
            match doc.clips.get(*id).map(|clip| &clip.source) {
                Some(ClipSource::Audio(data)) => before.push(data.clone()),
                Some(_) => return Err(CommandError("that clip is not audio".into())),
                None => return Err(CommandError("that clip is not there".into())),
            }
        }
        for (id, data) in &self.items {
            if let Some(clip) = doc.clips.get_mut(*id)
                && let ClipSource::Audio(existing) = &mut clip.source
            {
                *existing = data.clone();
            }
        }
        if self.before.is_none() {
            self.before = Some(before);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.before {
            Some(before) => Box::new(SetAudioClips::new(
                self.items
                    .iter()
                    .zip(before)
                    .map(|((id, _), data)| (*id, data.clone()))
                    .collect(),
            )),
            None => Box::new(NotApplied::new("changing sounds")),
        }
    }

    fn label(&self) -> &str {
        "Change sounds"
    }

    /// The later values with the earlier `before`, when it is the same clips
    /// in the same order — the next step of the same drag.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetAudioClips>() else {
            return false;
        };
        if next.items.len() != self.items.len()
            || next
                .items
                .iter()
                .zip(&self.items)
                .any(|((a, _), (b, _))| a != b)
        {
            return false;
        }
        self.items = next.items.clone();
        true
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.items.len() * std::mem::size_of::<fontelle_types::AudioClipData>() * 2
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// --- Single values ---------------------------------------------------------

/// Cuts a clip in two at a song tick — the arrangement's cut tool (`C`).
///
/// *"theres no tool for cutting up clips in the arrangement right now (should be
/// c key) should work like the same tool in fl studio and correctly split up
/// looped clips and everything taking into account all edge cases cleanly."*
///
/// One command, so a cut is one Ctrl+Z. The left half is the clip you cut — it
/// keeps its id, so anything pointing at it (the roll's open clip, a selection)
/// still points at something — and the right half is a new clip beginning at
/// the cut.
///
/// # The edge cases, spelled out
///
/// - **A cut on either edge, or outside, is not a cut.** It would make a clip
///   of nothing. It is not an error either: a cut tool swept across a row
///   crosses gaps, and the gaps are not mistakes.
/// - **The cut moves the edge, not the notes.** The left half keeps every
///   note it had; its new end is what stops the ones past the cut sounding,
///   so growing it back out plays them again. A note lying across the cut
///   also begins the right half, part-way through.
/// - **A looped clip stays two looped clips.** Looping is one set of notes
///   played again every period (see [`crate::Clip::loop_length`]), so both
///   halves keep the period. If the cut lands part-way through a pass, the
///   right half's content is **rotated** to the phase the loop was at — a
///   second half that restarted the pattern would be a cut you can hear.
/// - **An automation clip** cuts by its points, each half keeping the ones
///   that fall in it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SplitClip {
    clip: ClipId,
    /// In **song** ticks, not the clip's own: the arrangement is where the cut
    /// is aimed, and the clip's start is what turns one into the other.
    at: Tick,
    /// What the left half looked like before, so the inverse can put the one
    /// clip back exactly as it was.
    previous: Option<Clip>,
    /// The right half, minted once and re-used on a redo.
    created: Option<ClipId>,
}

impl SplitClip {
    pub fn new(clip: ClipId, at: Tick) -> Self {
        Self {
            clip,
            at,
            previous: None,
            created: None,
        }
    }

    /// The right-hand half, once this has been applied and it made one.
    pub fn created(&self) -> Option<ClipId> {
        self.created
    }
}

impl Command for SplitClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SplitClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(original) = doc.clips.get(self.clip).cloned() else {
            return Err(CommandError(format!("no clip {:?}", self.clip)));
        };
        // Strictly inside. `<=` and `>=` rather than `<` and `>` because a cut
        // on an edge would leave a clip of zero length, which is a clip you
        // cannot see, cannot grab and cannot delete.
        if self.at <= original.start || self.at >= original.start + original.length {
            self.created = None;
            return Ok(());
        }
        let offset = self.at - original.start;

        let mut left = original.clone();
        left.length = offset;
        let mut right = original.clone();
        right.start = self.at;
        right.length = original.length - offset;

        match (&original.source, &mut left.source, &mut right.source) {
            (ClipSource::Notes(source), ClipSource::Notes(head), ClipSource::Notes(tail)) => {
                let (front, back) =
                    split_notes(source, offset, original.length, original.loop_length);
                head.notes = front;
                tail.notes = back;
                // A vocal part's lanes are in the clip's own ticks: the second
                // half's start where its notes now start (a loop's by the
                // phase the cut fell on, as its notes are rotated).
                let shift = original
                    .loop_length
                    .filter(|p| *p > 0)
                    .map_or(offset, |p| offset.rem_euclid(p));
                tail.vocal = source
                    .vocal
                    .as_ref()
                    .map(|part| Box::new(part.shifted(-shift)));
                // **The piece you cut off stops being a loop.** Reported from
                // using the window: *"we should do more of what garage band
                // does where you split the cut section from the rest of the
                // loops so the rest remains a looped clip and the first part
                // is just a cut clip of what you made."*
                //
                // Its notes are the repeats written out over the whole of
                // what the loop was (see `split_notes`), so it plays exactly
                // what it did — which is the other half of
                // the same report: *"without making any edits the user didnt
                // intend to make themselves"*. Left as a loop it would be a
                // second thing that repeats when you drag its edge, which is
                // not what somebody who cut a piece off asked for.
                left.loop_length = None;
            }
            // An audio clip is cut by moving **where in the file each half
            // starts**, which is the only thing there is to move: leaving both
            // halves pointing at the front would give you the same audio
            // twice, quietly, with the picture agreeing with it.
            //
            // The seam is found the way the *player* finds it, and not by
            // dividing the source range in proportion to the block. Proportion
            // is right exactly when the clip is the same length as its audio;
            // a one-shot on a long block would have its seam put somewhere it
            // never plays.
            //
            // Two things used to be missed here, and either one puts the seam
            // past the end of the file, where it clamps and hands one half the
            // whole take and the other half nothing:
            //
            // - **A clip the arrangement repeats** has no single seam in the
            //   file at all: a blade in the third pass is two and a half takes
            //   into a take that is one long. Such a clip is not cut in the
            //   file — see the first branch.
            // - **How fast it reads.** A clip in `ClipStretch::Resample` fits
            //   its file to its block, so its seam is a proportion of that
            //   block; one in `ClipStretch::Off` reads at the file's own rate
            //   times its speed — and *not* its pitch, which with stretch off
            //   moves what is heard and nothing about time. That is exactly
            //   `AudioClipData::read_ratio` and `time_rate`, which is what the
            //   player asks, so this asks them too rather than repeating the
            //   arithmetic and drifting from it.
            (ClipSource::Audio(source), ClipSource::Audio(head), ClipSource::Audio(tail)) => {
                if crate::trim::repeats(&original) {
                    // **A loop is cut in the arrangement, not in the file.**
                    // Both halves keep the whole take and go on repeating it,
                    // and each half's own block truncates its last pass.
                    //
                    // Trimming them to the blade is the tempting answer and
                    // the wrong one: a trimmed half still repeats every
                    // period, so every pass after the first would play the
                    // shortened range and then sit silent for the rest of the
                    // period — one right frame at the blade bought with a hole
                    // in every bar. Exact when the cut lands on a seam, which
                    // is what the snapped grid gives you.
                    //
                    // **And a cut mid-pass keeps the pass's phase.** The right
                    // half begins `offset` further into the cycle than the
                    // clip did (`AudioClipData::loop_phase`) — it used to
                    // start the take over at the blade, which is the report's
                    // *"it actually moves the start of the audio clip to where
                    // i cut it"*.
                    tail.loop_phase = source.loop_phase + offset;
                    if let Some(period) = original.loop_length.filter(|p| *p > 0) {
                        tail.loop_phase = tail.loop_phase.rem_euclid(period);
                    }
                } else {
                    let device_rate = doc.tempo_map.sample_rate_hz().max(1.0);
                    let block_start = doc.tempo_map.tick_to_sample(original.start);
                    let into_block = (doc.tempo_map.tick_to_sample(self.at) - block_start).max(0);
                    // The block, in song frames — the span the player fits a
                    // following clip's file to, and the one it hands
                    // `read_ratio`.
                    let pass = doc
                        .tempo_map
                        .tick_to_sample(original.start + original.length)
                        - block_start;
                    let ratio = source.read_ratio(source.sample_rate, device_rate, pass);
                    let seam = (into_block as f64 * ratio * source.time_rate()).round() as Tick;
                    let seam = seam.clamp(0, source.source_frames());
                    if source.reverse {
                        // A reversed clip plays from its far end back, so the
                        // **first** half is the last `seam` frames of the range.
                        head.source_start = source.source_end - seam;
                        tail.source_end = source.source_end - seam;
                    } else {
                        head.source_end = source.source_start + seam;
                        tail.source_start = source.source_start + seam;
                    }
                }
                // **Both halves go on repeating**, which is where audio parts
                // company with notes. A note clip's front half stops looping
                // because `split_notes` writes its repeats out and it plays
                // them anyway; there is nothing to write out for a take, so a
                // front half that stopped looping would play the file once and
                // then sit silent for the passes it used to play — the cut
                // changing the sound, which is the thing a cut may not do.
                //
                // **The fades are dealt out, not copied.** *"when cutting a
                // clip with a clip fade it should not apply the same clip
                // fade to the new split clip only on the part that was on
                // the edge it was on if theres enough room for it otherwise
                // squish it to fit."* A fade belongs to an edge of the sound:
                // the fade in stays with the head, the fade out with the
                // tail, and the other half gets none — a tail that faded in
                // at the blade is a dip in the middle of the take that was
                // not there before the cut. A fade longer than the half it
                // lands on is squeezed to the half, its bend kept; the player
                // measures each from its own end of the range, so "the
                // half's frames" is the most it can be.
                head.fade_out = fontelle_types::Fade::default();
                head.fade_in.frames = head.fade_in.frames.min(head.source_frames());
                tail.fade_in = fontelle_types::Fade::default();
                tail.fade_out.frames = tail.fade_out.frames.min(tail.source_frames());
                // **The back half leaves its lanes behind, keeping where they
                // were.** Ty: *"the second clip should no longer be affected
                // by the automation since it's no longer part of that original
                // clip … it should just set its value to the value that the
                // volume would be at that split point."* The lanes name the
                // front half (it keeps the id), so the back half is already
                // out of their reach; what it needs is the value they had at
                // the blade as its own knob, so the cut is close to silent
                // and each half can be edited without the other.
                clip_knobs_at(doc, self.clip, self.at, tail);
            }
            (
                ClipSource::Automation(source),
                ClipSource::Automation(head),
                ClipSource::Automation(tail),
            ) => {
                head.points = Arena::default();
                tail.points = Arena::default();
                // **The value the curve actually has where the cut lands**,
                // read before the points are dealt out — after that, neither
                // half has both sides of the seam to interpolate between.
                //
                // Without this a ramp cut in the middle *steps*: the head ends
                // at its last point and holds, the tail begins at its first,
                // and the two halves do not sound like the clip they came
                // from. A note lying across the cut is cut in two for exactly
                // the same reason.
                let seam = source.value_at(offset);
                // The shape of the segment the cut falls *inside*, so the
                // curve either side of the new point keeps the bend it had.
                // `curve` describes the segment following its point, so this
                // is the last point at or before the cut.
                let (curve, tension) = source
                    .points
                    .values()
                    .filter(|point| point.tick <= offset)
                    .max_by_key(|point| point.tick)
                    .map_or((crate::automation::CurveShape::Linear, 0.0), |point| {
                        (point.curve, point.tension)
                    });

                let mut tail_starts_on_a_point = false;
                for point in source.points.values() {
                    if point.tick < offset {
                        head.points.insert(*point);
                    } else {
                        let mut moved = *point;
                        moved.tick -= offset;
                        tail_starts_on_a_point |= moved.tick == 0;
                        tail.points.insert(moved);
                    }
                }

                if let Some(value) = seam {
                    // The head ends *on* the seam. Nothing can already be
                    // there: only points strictly before the cut came here.
                    head.points.insert(crate::automation::AutomationPoint {
                        tick: offset,
                        value,
                        curve,
                        tension,
                    });
                    // And the tail starts on it — unless a point already sat
                    // exactly on the cut, in which case that *is* the seam and
                    // a second one there would be two points at one tick.
                    if !tail_starts_on_a_point {
                        tail.points.insert(crate::automation::AutomationPoint {
                            tick: 0,
                            value,
                            curve,
                            tension,
                        });
                    }
                }
            }
            // An audio clip has nothing to divide yet (§15); the two halves
            // are the extent, which is already set above.
            _ => {}
        }

        self.previous.get_or_insert(original);
        doc.clips
            .get_mut(self.clip)
            .map(|clip| *clip = left)
            .ok_or_else(|| CommandError("that clip went away".into()))?;
        match self.created {
            Some(id) => {
                if !doc.clips.insert_at(id, right) {
                    return Err(CommandError("that clip id is taken".into()));
                }
            }
            None => self.created = Some(doc.clips.insert(right)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match (&self.previous, self.created) {
            (Some(previous), Some(created)) => Box::new(UnsplitClip {
                clip: self.clip,
                previous: previous.clone(),
                created,
            }),
            // A cut that missed changed nothing, so its inverse is nothing —
            // and it has to be a real command rather than a refusal, because
            // the history will run it.
            (_, None) => Box::new(Compound::new("Undo cut", Vec::new())),
            _ => Box::new(NotApplied::new("cutting a clip")),
        }
    }

    fn label(&self) -> &str {
        "Cut clip"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

/// Writes what clip `from`'s own lanes (gain, pan, each filter block's knobs)
/// read at song tick `at` into `data`'s knobs, and says whether any did. A
/// knob with no lane there keeps its value. The maps are the ones the
/// sequencer's `clip_curve` uses, so the value set is the value heard.
///
/// A cut uses it to give the back half its knobs; the clip window uses it to
/// show the knobs turning with their lanes (#54, as #61 for the others).
pub fn clip_knobs_at(
    doc: &Project,
    from: ClipId,
    at: Tick,
    data: &mut fontelle_types::AudioClipData,
) -> bool {
    use fontelle_types::{ClipFilterParam, ParamTarget};
    let read = |target: ParamTarget| crate::automation_at(doc, &target.address(), at);
    let mut any = false;
    if let Some(v) = read(ParamTarget::ClipGain(from)) {
        any = true;
        let span = fontelle_types::MAX_CLIP_GAIN_DB - fontelle_types::MIN_CLIP_GAIN_DB;
        data.gain_db = fontelle_types::MIN_CLIP_GAIN_DB + v.clamp(0.0, 1.0) as f32 * span;
    }
    if let Some(v) = read(ParamTarget::ClipPan(from)) {
        any = true;
        data.pan = (v as f32 * 2.0 - 1.0).clamp(-1.0, 1.0);
    }
    for block in &mut data.filters {
        for param in ClipFilterParam::ALL {
            let target = ParamTarget::ClipFilter {
                clip: from,
                block: block.id,
                param,
            };
            if let Some(v) = read(target) {
                any = true;
                param.set(&mut block.filter, v as f32);
            }
        }
    }
    any
}

/// The inverse half of [`SplitClip`]: the right half goes, the left one is put
/// back as it was. Not a user-facing command.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct UnsplitClip {
    clip: ClipId,
    previous: Clip,
    created: ClipId,
}

impl Command for UnsplitClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::UnsplitClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        doc.clips.remove(self.created);
        doc.clips
            .get_mut(self.clip)
            .map(|clip| *clip = self.previous.clone())
            .ok_or_else(|| CommandError("that clip went away".into()))
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("undoing a cut"))
    }

    fn label(&self) -> &str {
        "Undo cut"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<Clip>()
    }
}

/// Divides a clip's notes at `offset` — in the clip's own ticks — into the
/// notes of the two halves.
///
/// `period` is the clip's loop length, and it changes what the second half
/// *is*. Without one, the notes simply belong to the side they fall on and a
/// note across the cut is split. With one, the content repeats every `period`,
/// so the second half plays the same pattern **rotated** to the phase the cut
/// landed on: a cut two beats into a one-bar loop leaves a half whose first
/// note is whatever was on beat three.
/// A looped clip's passes written out as real notes, over `length` ticks.
///
/// What the clip **sounds like**, by the compiler's own rules, so a clip that
/// stops being a loop keeps playing what it played: a note starting at or past
/// the period is content the loop does not contain and is left out, and a note
/// still ringing at the end is cut there, exactly as
/// `fontelle_sequencer::compile` does it. Two answers to "what does this loop
/// play" would be a place for them to disagree, and the disagreement is a cut
/// that changes the song.
fn flatten_loop(source: &NoteData, period: Tick, length: Tick) -> Arena<NoteId, Note> {
    let mut out = Arena::default();
    if period <= 0 || length <= 0 {
        return out;
    }
    let mut base = 0;
    while base < length {
        for note in source.notes.values() {
            if note.start >= period {
                continue;
            }
            let start = base + note.start;
            if start >= length {
                continue;
            }
            // Cut at the end of its pass as well as at the end, as the
            // compiler cuts it: written out, a note longer than the period
            // would otherwise ring over the next pass's start.
            let mut copy = note.clone();
            copy.start = start;
            copy.length = note.length.min(length - start).min(base + period - start);
            if copy.length > 0 {
                out.insert(copy);
            }
        }
        base += period;
    }
    out
}

///
/// **The front keeps everything** — a cut sets the size of a clip, not its
/// contents:
///
/// > *"cutting a clip shouldnt remove all the notes outside of the cut
/// > section from the clip, just cutting the actual size of the clip not the
/// > contents"* (2026-10-18)
///
/// The front half's length is the window that stops what lies past the cut
/// sounding (`fontelle_sequencer::compile` cuts every clip at its end), so
/// dragging its end back out plays what was there. The back half begins at
/// the cut and holds the notes from there on; a note clip has no offset into
/// its own notes, so what lay before the cut stays with the front.
fn split_notes(
    source: &NoteData,
    offset: Tick,
    length: Tick,
    period: Option<Tick>,
) -> (Arena<NoteId, Note>, Arena<NoteId, Note>) {
    let front;
    let mut back = Arena::default();

    match period.filter(|p| *p > 0) {
        // A loop. The **front** is the passes written out — it is a plain clip
        // now (see `SplitClip::apply`), so the pattern alone would go silent
        // after its first pass, and going silent is an edit nobody asked for.
        // Every pass the loop played is written, not only the ones before the
        // cut. The **back** is still the loop, turned round to the point in
        // the pattern the cut fell on, so it carries on saying what it was
        // saying.
        Some(period) => {
            front = flatten_loop(source, period, length);
            let phase = offset.rem_euclid(period);
            for note in source.notes.values() {
                if phase == 0 {
                    back.insert(note.clone());
                    continue;
                }
                if note.start >= phase {
                    let mut moved = note.clone();
                    moved.start -= phase;
                    back.insert(moved);
                } else if note.start + note.length > phase {
                    // It is sounding when the second half begins, so the
                    // second half starts part-way through it.
                    let mut tail = note.clone();
                    tail.length = note.start + note.length - phase;
                    tail.start = 0;
                    back.insert(tail);
                    // And the head of it comes round again at the end of the
                    // pattern, where it always was.
                    let mut head = note.clone();
                    head.start = note.start + period - phase;
                    back.insert(head);
                } else {
                    let mut moved = note.clone();
                    moved.start = note.start + period - phase;
                    back.insert(moved);
                }
            }
        }
        // Not a loop: the front is the clip as it was, and the back the notes
        // from the cut on — one lying across the cut begins the back half
        // part-way through, struck again where the cut is.
        None => {
            front = source.notes.clone();
            for note in source.notes.values() {
                if note.start >= offset {
                    let mut moved = note.clone();
                    moved.start -= offset;
                    back.insert(moved);
                } else if note.start + note.length > offset {
                    let mut tail = note.clone();
                    tail.start = 0;
                    tail.length = note.start + note.length - offset;
                    back.insert(tail);
                }
            }
        }
    }
    (front, back)
}

/// A continuous value one command can set.
///
/// One command over a typed address rather than four near-identical structs:
/// the only thing that differs between them is where the value lives, and
/// keeping numbers and flags apart is what makes it impossible to write a
/// boolean into a fader.
///
/// TDD §8.2 wants this addressed by `ParamAddress` eventually — one scheme for
/// automation, MIDI learn, plugin parameters, presets and undo. That needs the
/// `PersistentId` half of §10.2, which nothing in `Project` carries yet, so
/// these are typed for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NumberTarget {
    TrackGainDb(MixerTrackId),
    TrackPan(MixerTrackId),
    ChannelPan(ChannelId),
    /// The channel's own level, which is **not** its mixer track's — see
    /// [`crate::Channel::gain_db`].
    ChannelGainDb(ChannelId),
    /// The tempo in force at the start of the piece. Later tempo changes are
    /// left alone: an imported file's curve must survive somebody nudging the
    /// BPM box.
    Tempo,
    /// How many beats there are in a bar — `Project::beats_per_bar`.
    ///
    /// A whole number carried in the `f64` every other target uses, rounded on
    /// the way in and clamped to a bar a person could count. A second command
    /// type for one integer would duplicate the gesture coalescing that makes
    /// a dragged value one undo entry, which is the whole of what this command
    /// is for.
    BeatsPerBar,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetNumber {
    target: NumberTarget,
    value: f64,
    previous: Option<f64>,
    label: String,
    /// The takes a tempo change pinned to the tempo they were heard at, so
    /// its undo can take the pins away again and the song is what it was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned: Vec<fontelle_types::ClipId>,
    /// On an undo of a tempo change: the takes whose pins it takes away.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unpin: Vec<fontelle_types::ClipId>,
}

impl SetNumber {
    /// What it sets.
    pub fn target(&self) -> NumberTarget {
        self.target
    }

    pub fn new(target: NumberTarget, value: f64) -> Self {
        Self {
            label: match target {
                NumberTarget::TrackGainDb(_) => "Set level",
                NumberTarget::TrackPan(_) => "Set track pan",
                NumberTarget::ChannelPan(_) => "Set pan",
                NumberTarget::ChannelGainDb(_) => "Set level",
                NumberTarget::Tempo => "Set tempo",
                NumberTarget::BeatsPerBar => "Set time signature",
            }
            .to_string(),
            target,
            value,
            previous: None,
            pinned: Vec::new(),
            unpin: Vec::new(),
        }
    }
}

impl Command for SetNumber {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetNumber(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let previous = match self.target {
            NumberTarget::TrackGainDb(id) => {
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.gain_db, self.value as f32) as f64
            }
            NumberTarget::TrackPan(id) => {
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.pan, self.value as f32) as f64
            }
            NumberTarget::ChannelPan(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?;
                std::mem::replace(&mut channel.pan, self.value as f32) as f64
            }
            NumberTarget::ChannelGainDb(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?;
                std::mem::replace(&mut channel.gain_db, self.value as f32) as f64
            }
            NumberTarget::Tempo => {
                // Every clip at its own speed that has not said which tempo
                // it belongs to belongs to the one it is heard at now: pinned
                // before the box moves, so it follows the song from here
                // rather than playing at its file's rate against new bars
                // (Ty, 2026-12-04: *"change the tempo and make sure
                // everything lines up right"*). Harmless to an undo: put
                // back, the box is the tempo each was pinned at.
                let before = doc.tempo_map.clone();
                if self.unpin.is_empty() {
                    let first = self.previous.is_none();
                    for (id, clip) in doc.clips.iter_mut() {
                        let start = clip.start;
                        if let ClipSource::Audio(data) = &mut clip.source
                            && data.stretch == fontelle_types::ClipStretch::Off
                            && data.tempo.is_none()
                        {
                            data.tempo = Some(before.tempo_at(start));
                            if first {
                                self.pinned.push(id);
                            }
                        }
                    }
                } else {
                    for id in &self.unpin {
                        if let Some(clip) = doc.clips.get_mut(*id)
                            && let ClipSource::Audio(data) = &mut clip.source
                        {
                            data.tempo = None;
                        }
                    }
                }
                let previous = doc.tempo_map.tempo_at(0);
                let mut segments = doc.tempo_map.segments().to_vec();
                segments[0].bpm = self.value;
                let rate = doc.tempo_map.sample_rate_hz();
                doc.tempo_map = crate::project::TempoMap::from_segments(segments, rate);
                previous
            }
            NumberTarget::BeatsPerBar => {
                // Clamped here rather than trusted from the caller: this is
                // the only way into the field, and a bar of zero beats divides
                // by zero in every grid that counts by it.
                let beats =
                    (self.value.round() as i64).clamp(1, i64::from(fontelle_types::MAX_TOP)) as u32;
                std::mem::replace(&mut doc.beats_per_bar, beats) as f64
            }
        };
        // Only the *first* apply records what was there. A coalesced gesture
        // is one entry whose inverse has to reach back past every step of it,
        // and a redo re-runs this from a document the inverse already moved.
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetNumber {
                unpin: self.pinned.clone(),
                ..SetNumber::new(self.target, previous)
            }),
            None => Box::new(NotApplied::new("setting a value")),
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetNumber>() else {
            return false;
        };
        if next.target != self.target {
            return false;
        }
        // Keep the earliest `previous` and the latest value: the merged entry
        // has to undo the whole gesture.
        self.value = next.value;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.label.len()
    }
}

/// A boolean one command can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FlagTarget {
    TrackMute(MixerTrackId),
    TrackSolo(MixerTrackId),
    /// Whether the track's output is connected at all (see
    /// `MixerTrack::output_on`).
    ///
    /// A **routing** switch and not a third mute: the track's sends still
    /// carry, which is how a track feeding only a reverb is built — and it is
    /// what *"if i chose to not route it to master, i wont be hearing my own
    /// input but it will still be recording"* asks for.
    TrackOutputOn(MixerTrackId),
    ClipMuted(ClipId),
    /// A sequencer mute, not a mixer operation (TDD §10.3).
    LaneMuted(LaneId),
    /// The channel rack's own mute. Also a sequencer mute, and it **has** to
    /// be: since a channel plays through the master by default, a rack switch
    /// that reached for the mixer track would silence the whole song.
    ChannelMuted(ChannelId),
    /// And its solo. The mixer keeps its own, over tracks; the two answer
    /// different questions and a project may want both.
    ChannelSoloed(ChannelId),
    /// Draw the roll's key strip as a list of names rather than as a keyboard
    /// — a per-channel view, saved with the song (TDD §16.4).
    ChannelNamedKeys(ChannelId),
    /// A row's solo (`Lane::soloed`). Last, so the names already on the wire
    /// keep their places.
    LaneSoloed(LaneId),
    /// A plugin channel's MPE switch (`PluginState::mpe`): each note on a
    /// channel of its own, so a note path's slide bends that note alone.
    /// After the solo, for the same reason the solo is last.
    ChannelPluginMpe(ChannelId),
    /// Whether a track's input is heard (`MixerTrack::monitor`). Last, for
    /// the reason the MPE switch is.
    TrackMonitor(MixerTrackId),
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetFlag {
    target: FlagTarget,
    value: bool,
    previous: Option<bool>,
}

impl SetFlag {
    /// What it sets.
    pub fn target(&self) -> FlagTarget {
        self.target
    }

    pub fn new(target: FlagTarget, value: bool) -> Self {
        Self {
            target,
            value,
            previous: None,
        }
    }
}

impl Command for SetFlag {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetFlag(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let previous = match self.target {
            FlagTarget::TrackMute(id) => {
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.mute, self.value)
            }
            FlagTarget::TrackSolo(id) => {
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.solo, self.value)
            }
            FlagTarget::TrackMonitor(id) => {
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.monitor, self.value)
            }
            FlagTarget::TrackOutputOn(id) => {
                // The master's output is the speakers. Switching it off is
                // silence with no control anywhere that explains it — the same
                // reason `SetTrackOutput` refuses to give it a destination.
                if doc.mixer.master == Some(id) {
                    return Err(CommandError("the master's output is the speakers".into()));
                }
                let track = doc
                    .mixer
                    .tracks
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no mixer track {id:?}")))?;
                std::mem::replace(&mut track.output_on, self.value)
            }
            FlagTarget::ClipMuted(id) => {
                let clip = doc.clips.get_mut(id).ok_or_else(|| no_clip(id))?;
                std::mem::replace(&mut clip.muted, self.value)
            }
            FlagTarget::LaneSoloed(id) => {
                let lane = doc
                    .lanes
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no lane {id:?}")))?;
                std::mem::replace(&mut lane.soloed, self.value)
            }
            FlagTarget::LaneMuted(id) => {
                let lane = doc
                    .lanes
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no lane {id:?}")))?;
                std::mem::replace(&mut lane.muted, self.value)
            }
            FlagTarget::ChannelMuted(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?;
                std::mem::replace(&mut channel.muted, self.value)
            }
            FlagTarget::ChannelSoloed(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?;
                std::mem::replace(&mut channel.soloed, self.value)
            }
            FlagTarget::ChannelNamedKeys(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?;
                std::mem::replace(&mut channel.named_keys, self.value)
            }
            FlagTarget::ChannelPluginMpe(id) => {
                let plugin = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError(format!("no channel {id:?}")))?
                    .plugin
                    .as_mut()
                    .ok_or_else(|| CommandError("that channel plays no plugin".into()))?;
                std::mem::replace(&mut plugin.mpe, self.value)
            }
        };
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetFlag::new(self.target, previous)),
            None => Box::new(NotApplied::new("setting a switch")),
        }
    }

    fn label(&self) -> &str {
        match (self.target, self.value) {
            (FlagTarget::TrackSolo(_), true) => "Solo",
            (FlagTarget::TrackSolo(_), false) => "Unsolo",
            (FlagTarget::TrackMonitor(_), true) => "Monitor input",
            (FlagTarget::TrackMonitor(_), false) => "Stop monitoring input",
            (FlagTarget::TrackOutputOn(_), true) => "Route mixer track",
            (FlagTarget::TrackOutputOn(_), false) => "Unroute mixer track",
            (_, true) => "Mute",
            (_, false) => "Unmute",
        }
    }

    /// Never. A toggle is not a drag, and merging two presses would swallow
    /// one of them.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Sets, or clears, the loop region.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetLoopRange {
    range: Option<(Tick, Tick)>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<(Tick, Tick)>>,
}

impl SetLoopRange {
    pub fn new(range: Option<(Tick, Tick)>) -> Self {
        Self {
            range,
            previous: None,
        }
    }
}

impl Command for SetLoopRange {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetLoopRange(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if let Some((from, to)) = self.range
            && to <= from
        {
            return Err(CommandError("a loop has to end after it starts".into()));
        }
        let previous = std::mem::replace(&mut doc.loop_range, self.range);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetLoopRange::new(previous)),
            None => Box::new(NotApplied::new("setting the loop")),
        }
    }

    fn label(&self) -> &str {
        match self.range {
            Some(_) => "Set loop",
            None => "Clear loop",
        }
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetLoopRange>() else {
            return false;
        };
        self.range = next.range;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// ============================================================ track presets

/// Recalls a whole mixer track's chain — its level, its placement, its
/// polarity and every insert on it — as **one** thing.
///
/// One command rather than a fader move and six `AddInsert`s, for the reason
/// every "apply a preset" in this program is one command: loading a vocal
/// chain is one thing a person did, and an undo that took six presses to get
/// back to where they were would be an undo nobody uses.
///
/// What it does **not** touch is the interesting half, and
/// [`fontelle_types::TrackChain`] carries the reasoning: not the name, not the
/// sends, not the routing, not the input. A chain describes a *sound*; those
/// four describe *this project's wiring*, and a preset that quietly repointed
/// somebody's reverb send would be a worse failure than one that carried less.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ApplyTrackChain {
    track: MixerTrackId,
    chain: fontelle_types::TrackChain,
    /// Everything it replaced, for the undo — taken on the first apply and
    /// kept, so a redo puts back what the *first* apply found.
    previous: Option<(f32, f32, bool, Vec<crate::mixer::EffectSlot>)>,
    /// The ids the chain's inserts were given, so a redo — or the other end
    /// of a wire — makes the same inserts rather than new ones.
    made: Vec<PersistentId>,
}

impl ApplyTrackChain {
    pub fn new(track: MixerTrackId, chain: fontelle_types::TrackChain) -> Self {
        Self {
            track,
            chain,
            previous: None,
            made: Vec::new(),
        }
    }
}

impl Command for ApplyTrackChain {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ApplyTrackChain(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let previous = (
            track.gain_db,
            track.pan,
            track.phase_invert,
            std::mem::take(&mut track.inserts),
        );
        track.gain_db = self.chain.gain_db;
        track.pan = self.chain.pan;
        track.phase_invert = self.chain.phase_invert;
        while self.made.len() < self.chain.inserts.len() {
            self.made.push(PersistentId::new());
        }
        track.inserts = self
            .chain
            .inserts
            .iter()
            .zip(&self.made)
            .map(|(insert, id)| crate::mixer::EffectSlot {
                id: *id,
                preset: insert.preset.clone(),
                config: insert.config,
                plugin: None,
                bypassed: insert.bypassed,
                key: None,
                // A saved chain carries no routing edges — a key and a note
                // source both name *this project's* tracks and channels, and
                // an id from the project it was saved in means nothing here.
                // The sidechain is re-pointed by hand, which is the same
                // gesture it took to make in the first place.
                notes: None,
                // A saved chain carries the pad but not what was written on
                // it: a track preset is a set of effects, and somebody
                // else's lyrics arriving with their vocal chain would be a
                // preset that brought a document with it.
                notepad: (insert.config.kind() == fontelle_types::EffectKind::Notepad)
                    .then(fontelle_types::NotepadPages::new),
                // The curves *are* the effect, so unlike the pad's words they
                // travel with the chain — see `TrackInsert::disgusting_beat`.
                // A chain saved before DisgustingBeat, or one whose slot is
                // not a DisgustingBeat, gets a fresh flat bank so the slot is
                // still drawable.
                disgusting_beat: match (&insert.disgusting_beat, insert.config.kind()) {
                    (Some(bank), fontelle_types::EffectKind::DisgustingBeat) => Some(bank.clone()),
                    (_, fontelle_types::EffectKind::DisgustingBeat) => {
                        Some(Box::new(fontelle_types::DisgustingBeatBank::new()))
                    }
                    _ => None,
                },
            })
            .collect();
        self.previous.get_or_insert(previous);
        Ok(())
    }

    /// The inverse is **the rack it replaced**, slot for slot.
    ///
    /// It used to be the same command pointed at what was there before, as a
    /// chain — and a chain is a *sound*, so it carries no plugin, no key, no
    /// note source and no notepad words. Undoing a track preset therefore
    /// took away every plugin insert, sidechain and page of lyrics the preset
    /// had replaced; found by the collaboration wire test, whose inverse has
    /// to put the song back exactly (`docs/collab-plan.md` §18, F51).
    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some((gain_db, pan, phase_invert, inserts)) => Box::new(RestoreTrackChain {
                track: self.track,
                gain_db: *gain_db,
                pan: *pan,
                phase_invert: *phase_invert,
                inserts: inserts.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("loading a track preset")),
        }
    }

    fn label(&self) -> &str {
        "Track preset"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.chain.inserts.len() * std::mem::size_of::<crate::mixer::EffectSlot>()
            + self.previous.as_ref().map_or(0, |(_, _, _, slots)| {
                slots.len() * std::mem::size_of::<crate::mixer::EffectSlot>()
            })
    }
}

/// [`ApplyTrackChain`]'s inverse: a strip's level, pan, phase and whole
/// rack, exactly as they were.
///
/// **It writes a copy of what it holds and remembers what it replaced**, like
/// every other command. It used to swap its own fields with the document's,
/// which made its own inverse the same command again — and made its applied
/// form carry the *old* state, so an edit sent to another machine after it was
/// applied put that machine back where this one had just left
/// (`docs/collab-plan.md` §18, F54).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreTrackChain {
    track: MixerTrackId,
    gain_db: f32,
    pan: f32,
    phase_invert: bool,
    inserts: Vec<crate::mixer::EffectSlot>,
    replaced: Option<(f32, f32, bool, Vec<crate::mixer::EffectSlot>)>,
}

impl Command for RestoreTrackChain {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreTrackChain(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let replaced = (
            std::mem::replace(&mut track.gain_db, self.gain_db),
            std::mem::replace(&mut track.pan, self.pan),
            std::mem::replace(&mut track.phase_invert, self.phase_invert),
            std::mem::replace(&mut track.inserts, self.inserts.clone()),
        );
        self.replaced.get_or_insert(replaced);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.replaced {
            Some((gain_db, pan, phase_invert, inserts)) => Box::new(RestoreTrackChain {
                track: self.track,
                gain_db: *gain_db,
                pan: *pan,
                phase_invert: *phase_invert,
                inserts: inserts.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("undoing a track preset")),
        }
    }

    fn label(&self) -> &str {
        "Track preset"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.inserts.len() * std::mem::size_of::<crate::mixer::EffectSlot>()
    }
}

// ============================================================ insert chains

/// Puts an effect on the end of a track's insert chain (TDD §13.4).
///
/// The end, not the middle: a chain is an order and the order is the sound, so
/// an effect that inserted itself part-way would rearrange a mix that was
/// already balanced. Moving it up is [`MoveInsert`]'s job and a separate
/// gesture.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddInsert {
    track: MixerTrackId,
    config: fontelle_types::EffectConfig,
    /// Where it landed, so the undo knows which one to take away.
    added: Option<usize>,
    /// The id the insert was given, so a redo — or the other end of a wire —
    /// makes the same insert rather than a new one.
    made: Option<PersistentId>,
}

impl AddInsert {
    pub fn new(track: MixerTrackId, kind: fontelle_types::EffectKind) -> Self {
        Self::with_config(track, fontelle_types::EffectConfig::new(kind))
    }

    /// The same, with the new insert **already set**.
    ///
    /// One command rather than an add and a write, so that adding an effect
    /// is one history entry however it was set up. The studio uses it for the
    /// notepad, which opens in the theme last chosen
    /// (`docs/effects-catalogue.md` §2.8).
    pub fn with_config(track: MixerTrackId, config: fontelle_types::EffectConfig) -> Self {
        Self {
            track,
            config,
            added: None,
            made: None,
        }
    }
}

impl Command for AddInsert {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddInsert(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let mut slot = crate::EffectSlot::new(self.config.kind());
        slot.config = self.config;
        slot.id = *self.made.get_or_insert(slot.id);
        track.inserts.push(slot);
        self.added = Some(track.inserts.len() - 1);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.added {
            Some(index) => Box::new(RemoveInsert {
                slot: self.made,
                ..RemoveInsert::new(self.track, index)
            }),
            None => Box::new(NotApplied::new("adding an effect")),
        }
    }

    fn label(&self) -> &str {
        "Add effect"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Takes one effect off a chain, keeping it for the undo.
///
/// The whole slot, not its kind: an undo that put back a fresh EQ where a
/// tuned one used to be would be a command that lost work while claiming not
/// to. And at the index it came from, because the order is the sound.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveInsert {
    track: MixerTrackId,
    index: usize,
    removed: Option<crate::EffectSlot>,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
}

impl RemoveInsert {
    pub fn new(track: MixerTrackId, index: usize) -> Self {
        Self {
            track,
            index,
            removed: None,
            slot: None,
        }
    }
}

impl Command for RemoveInsert {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveInsert(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        self.index = locate(
            track.inserts.iter().map(|slot| slot.id),
            self.index,
            &mut self.slot,
            "insert",
        )?;
        let removed = track.inserts.remove(self.index);
        self.removed.get_or_insert(removed);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(slot) => Box::new(RestoreInsert {
                track: self.track,
                index: self.index,
                slot: slot.clone(),
            }),
            None => Box::new(NotApplied::new("removing an effect")),
        }
    }

    fn label(&self) -> &str {
        "Remove effect"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The undo of a [`RemoveInsert`]: this exact effect, back where it was.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreInsert {
    track: MixerTrackId,
    index: usize,
    slot: crate::EffectSlot,
}

impl RestoreInsert {
    pub fn new(track: MixerTrackId, index: usize, slot: crate::EffectSlot) -> Self {
        Self { track, index, slot }
    }
}

impl Command for RestoreInsert {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreInsert(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let index = self.index.min(track.inserts.len());
        track.inserts.insert(index, self.slot.clone());
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveInsert {
            slot: Some(self.slot.id),
            ..RemoveInsert::new(self.track, self.index)
        })
    }

    fn label(&self) -> &str {
        "Restore effect"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Drags one effect to another place in the chain.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveInsert {
    track: MixerTrackId,
    from: usize,
    to: usize,
    /// Which insert was at `from` — see [`claim`].
    slot: Option<PersistentId>,
}

impl MoveInsert {
    pub fn new(track: MixerTrackId, from: usize, to: usize) -> Self {
        Self {
            track,
            from,
            to,
            slot: None,
        }
    }
}

impl Command for MoveInsert {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveInsert(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let len = track.inserts.len();
        if self.from >= len || self.to >= len {
            return Err(CommandError("no such insert".to_string()));
        }
        // Refused rather than accepted as a no-op: a drag that ended where it
        // started is not an edit, and letting it through would put an entry in
        // the history that undoes to the same thing.
        if self.from == self.to {
            return Err(CommandError("that is where it already is".to_string()));
        }
        self.from = locate(
            track.inserts.iter().map(|slot| slot.id),
            self.from,
            &mut self.slot,
            "insert",
        )?;
        if self.from == self.to {
            return Err(CommandError("that is where it already is".to_string()));
        }
        let slot = track.inserts.remove(self.from);
        track.inserts.insert(self.to, slot);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(MoveInsert {
            slot: self.slot,
            ..MoveInsert::new(self.track, self.to, self.from)
        })
    }

    fn label(&self) -> &str {
        "Reorder effects"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Switches one insert out of the chain, or back into it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetInsertBypassed {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    bypassed: bool,
    previous: Option<bool>,
}

impl SetInsertBypassed {
    pub fn new(track: MixerTrackId, index: usize, bypassed: bool) -> Self {
        Self {
            track,
            index,
            slot: None,
            bypassed,
            previous: None,
        }
    }
}

impl Command for SetInsertBypassed {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetInsertBypassed(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        let previous = std::mem::replace(&mut slot.bypassed, self.bypassed);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetInsertBypassed {
                slot: self.slot,
                ..SetInsertBypassed::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("bypassing an effect")),
        }
    }

    fn label(&self) -> &str {
        "Bypass effect"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves one parameter of one insert, by its stable id (INVARIANT 7).
///
/// The generic one: `SetEqBand` writes a whole band because an EQ's window
/// draws a band as a thing, and this writes a **single number** because every
/// other effect's window is a grid of knobs read straight off
/// [`EffectConfig::specs`](fontelle_types::EffectConfig::specs). An effect
/// added later needs no command of its own.
///
/// Normalised, 0..1, for the reason automation is: the taper between a dial's
/// fraction and a value in decibels or seconds is a property of the parameter,
/// and `EffectConfig` already owns it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetInsertParam {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    param: String,
    value: f32,
    previous: Option<f32>,
}

impl SetInsertParam {
    pub fn new(track: MixerTrackId, index: usize, param: impl Into<String>, value: f32) -> Self {
        Self {
            track,
            index,
            slot: None,
            param: param.into(),
            value,
            previous: None,
        }
    }
}

impl Command for SetInsertParam {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetInsertParam(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        // A parameter this effect does not have is refused rather than
        // silently ignored: unlike a *patch* address, which may legitimately
        // come from a later build's project file, this comes from a panel that
        // read `specs()` a moment ago.
        let previous = slot
            .config
            .normalised(&self.param)
            .ok_or_else(|| CommandError(format!("no parameter {}", self.param)))?;
        slot.config.set_normalised(&self.param, self.value);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetInsertParam {
                slot: self.slot,
                ..SetInsertParam::new(self.track, self.index, self.param.clone(), previous)
            }),
            None => Box::new(NotApplied::new("turning an effect's knob")),
        }
    }

    fn label(&self) -> &str {
        "Effect parameter"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetInsertParam>() else {
            return false;
        };
        // Per control: the same parameter of the same slot on the same track.
        // Two knobs dragged one after the other are two things a person did.
        if next.track != self.track || next.index != self.index || next.param != self.param {
            return false;
        }
        // Keeps the *first* previous value, so undoing the drag goes back to
        // before it started rather than to its middle.
        self.value = next.value;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.param.len()
    }
}

/// Points one insert at a **channel's notes** — the melody to force, or the
/// scale to allow (`docs/tune-plan.md` §5.1).
///
/// [`SetInsertKey`]'s sibling, and the differences are the interesting part.
/// A key is an edge in the audio graph and can close a loop, so that command
/// writes the change and takes it back if the graph would feed itself. Notes
/// carry no sound: the listening node reads the source node's events out of
/// the block both are handed, so nothing has to be scheduled before anything
/// else and there is no cycle to refuse.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetInsertNotes {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    notes: Option<ChannelId>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<ChannelId>>,
}

impl SetInsertNotes {
    pub fn new(track: MixerTrackId, index: usize, notes: Option<ChannelId>) -> Self {
        Self {
            track,
            index,
            slot: None,
            notes,
            previous: None,
        }
    }
}

impl Command for SetInsertNotes {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetInsertNotes(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if let Some(channel) = self.notes
            && !doc.channels.contains_key(channel)
        {
            return Err(CommandError(format!("no channel {channel:?}")));
        }
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        // A plugin slot takes none: a plugin's MIDI input is the host's to
        // route, and this build does not route it — see
        // `EffectSlot::effective_notes`.
        if slot.is_plugin() || !slot.config.kind().takes_notes() {
            return Err(CommandError(format!(
                "{} has no use for notes",
                slot.label()
            )));
        }
        let previous = slot.notes;
        slot.notes = self.notes;
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetInsertNotes {
                slot: self.slot,
                ..SetInsertNotes::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("pointing an effect at a channel")),
        }
    }

    fn label(&self) -> &str {
        "Effect notes"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Points one insert's detector at another track — the external sidechain
/// (`docs/effects-catalogue.md` §2.1, TDD §13.4).
///
/// A **routing** command rather than a parameter one, and it checks what every
/// other routing command checks: a key is an edge in the same graph `output`
/// and `sends` are edges in, so one that closed a loop is refused here rather
/// than handed to a compiler that cannot order it (§13.2).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetInsertKey {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    key: Option<MixerTrackId>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<MixerTrackId>>,
}

impl SetInsertKey {
    pub fn new(track: MixerTrackId, index: usize, key: Option<MixerTrackId>) -> Self {
        Self {
            track,
            index,
            slot: None,
            key,
            previous: None,
        }
    }
}

impl Command for SetInsertKey {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetInsertKey(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // A track keying itself is the degenerate loop, and it is worth its
        // own message: it is the one somebody reaches for by accident when
        // what they wanted was the ordinary internal detector, which is what
        // `None` already is.
        if self.key == Some(self.track) {
            return Err(CommandError(
                "an insert cannot be keyed from the track it is on — that is what no key means"
                    .to_string(),
            ));
        }
        if let Some(key) = self.key
            && !doc.mixer.tracks.contains_key(key)
        {
            return Err(CommandError(format!("no mixer track {key:?}")));
        }
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        // A plugin slot may always be keyed: whether the plugin has a
        // sidechain port is the host's to know — see
        // `EffectSlot::effective_key`.
        if !slot.is_plugin() && !slot.config.kind().takes_key() {
            return Err(CommandError(format!(
                "{:?} has no detector to key",
                slot.config.kind()
            )));
        }
        let previous = slot.key;
        slot.key = self.key;
        // Written and then checked, because a cycle is a property of the whole
        // graph and not of this edge: the cheapest correct test is to make the
        // change and take it back. The same shape `SetTrackOutput` uses.
        if doc.mixer.has_cycle() {
            let track = doc.mixer.tracks.get_mut(self.track).expect("just read");
            track.inserts[self.index].key = previous;
            return Err(CommandError(
                "that key would make the routing graph feed itself".to_string(),
            ));
        }
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetInsertKey {
                slot: self.slot,
                ..SetInsertKey::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("keying an effect")),
        }
    }

    fn label(&self) -> &str {
        "Effect key"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// `SetInsertPreset` was here.
//
// It wrote the knobs a named constructor-preset stood for, and a chip row
// above the panel drew the names. `docs/flopsynth-plan.md` §P.9 replaced it
// with [`ApplyPreset`], which does the same thing for **every** device from a
// file rather than for three effects from a `match` — same one undo entry,
// same reasoning, and now the drum machine and the synthesiser get it too.
//
// [`RestoreInsertConfig`] stays: it is what an undo of one needs, and
// `ApplyPreset` is not the only thing that writes a whole config.

/// Puts one insert's whole parameter set back where it was.
///
/// The inverse of [`SetInsertPreset`], and not something the window offers on
/// its own: there is no gesture that means "set every knob at once" except
/// choosing a preset, and undoing that is what this is.
///
/// **It writes a copy of what it holds and remembers what it replaced**, like
/// every other command. It used to swap its own fields with the document's,
/// which made its own inverse the same command again — and made its applied
/// form carry the *old* state, so an edit sent to another machine after it was
/// applied put that machine back where this one had just left
/// (`docs/collab-plan.md` §18, F54).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreInsertConfig {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    config: fontelle_types::EffectConfig,
    replaced: Option<fontelle_types::EffectConfig>,
}

impl RestoreInsertConfig {
    /// Sets the insert at `index` on `track` to `config`, whole — for a
    /// setting that is not a parameter, such as the study an Analyze
    /// Musically insert records into.
    pub fn new(track: MixerTrackId, index: usize, config: fontelle_types::EffectConfig) -> Self {
        Self {
            track,
            index,
            slot: None,
            config,
            replaced: None,
        }
    }
}

impl Command for RestoreInsertConfig {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreInsertConfig(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        // A kind that has changed under this is a slot that was removed and
        // replaced, which is a different insert wearing the same number.
        if slot.config.kind() != self.config.kind() {
            return Err(CommandError(format!(
                "insert {} is a {:?}, not a {:?}",
                self.index,
                slot.config.kind(),
                self.config.kind()
            )));
        }
        let replaced = std::mem::replace(&mut slot.config, self.config);
        self.replaced.get_or_insert(replaced);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.replaced {
            Some(config) => Box::new(RestoreInsertConfig {
                track: self.track,
                index: self.index,
                slot: self.slot,
                config,
                replaced: None,
            }),
            None => Box::new(NotApplied::new("restoring an effect")),
        }
    }

    fn label(&self) -> &str {
        "Effect preset"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves one insert's wet/dry mix.
///
/// Its own command rather than a `SetEqBand` for the effect as a whole: the
/// mix belongs to every effect, not to the EQ, and a compressor blended back
/// under the dry track is the commonest use there is.
///
/// Merges with itself while the same insert's knob is being dragged — the rule
/// every continuous control in this document follows.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetInsertMix {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    mix: f32,
    previous: Option<f32>,
}

impl SetInsertMix {
    /// `mix` is a gain: 0 is the signal that went in, 1 is the effect.
    pub fn new(track: MixerTrackId, index: usize, mix: f32) -> Self {
        Self {
            track,
            index,
            slot: None,
            mix: mix.clamp(0.0, 1.0),
            previous: None,
        }
    }
}

impl Command for SetInsertMix {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetInsertMix(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        let previous = slot.config.mix();
        slot.config.set_mix(self.mix);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetInsertMix {
                slot: self.slot,
                ..SetInsertMix::new(self.track, self.index, previous)
            }),
            None => Box::new(NotApplied::new("mixing an effect")),
        }
    }

    fn label(&self) -> &str {
        "Effect mix"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetInsertMix>() else {
            return false;
        };
        // Per control: the same slot on the same track. Two knobs dragged one
        // after the other are two things a person did.
        if next.track != self.track || next.index != self.index {
            return false;
        }
        // Keeps the *first* previous value, so undoing the drag goes back to
        // before it started rather than to its middle.
        self.mix = next.mix;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// One thing done to a notepad's pages (`docs/effects-catalogue.md` §2.8).
///
/// One command for all four edits rather than four commands, because the
/// inverse of each of them is another edit of the same shape — see
/// [`NotepadPages::apply`](fontelle_types::NotepadPages::apply), which does
/// the work and hands back the undo. There is nothing here to keep in step
/// with it.
///
/// **A refused edit is not an entry.** Typing the same words again, turning to
/// the page you are on, taking away the last page: each of those is `Err`, so
/// the history never grows an entry that would undo to the state it is already
/// in.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EditNotepad {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    edit: fontelle_types::NotepadEdit,
    /// The edit that puts it back, learnt when this one was applied.
    undo: Option<fontelle_types::NotepadEdit>,
}

impl EditNotepad {
    pub fn new(track: MixerTrackId, index: usize, edit: fontelle_types::NotepadEdit) -> Self {
        Self {
            track,
            index,
            slot: None,
            edit,
            undo: None,
        }
    }

    /// The page a `Write` is about, so two of them can be told apart.
    fn written_page(&self) -> Option<usize> {
        match &self.edit {
            fontelle_types::NotepadEdit::Write { page, .. } => Some(*page),
            _ => None,
        }
    }
}

impl Command for EditNotepad {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::EditNotepad(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        let pad = slot
            .notepad
            .as_mut()
            .ok_or_else(|| CommandError(format!("insert {} is not a notepad", self.index)))?;
        let undo = pad
            .apply(&self.edit)
            .ok_or_else(|| CommandError("that edit changes nothing".to_string()))?;
        // The *first* one, so a coalesced run of typing undoes to before the
        // run rather than to its middle — `SetInsertMix` keeps its first
        // previous value for the same reason.
        self.undo.get_or_insert(undo);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.undo {
            Some(undo) => Box::new(EditNotepad {
                slot: self.slot,
                ..EditNotepad::new(self.track, self.index, undo.clone())
            }),
            None => Box::new(NotApplied::new("writing in a notepad")),
        }
    }

    fn label(&self) -> &str {
        self.edit.label()
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<EditNotepad>() else {
            return false;
        };
        if next.track != self.track || next.index != self.index {
            return false;
        }
        match (&self.edit, &next.edit) {
            // A run of typing on one page is one entry, until the window
            // breaks the gesture — which it does where a person would expect
            // a stop: a caret moved, a new line, a page turned.
            (
                fontelle_types::NotepadEdit::Write { .. },
                fontelle_types::NotepadEdit::Write { .. },
            ) if self.written_page() == next.written_page() => {}
            // And a walk through the pages is one entry, so holding the
            // arrow does not fill the history with page turns.
            (
                fontelle_types::NotepadEdit::Show { .. },
                fontelle_types::NotepadEdit::Show { .. },
            ) => {}
            _ => return false,
        }
        // The latest edit, so a redo re-applies where the run ended; the undo
        // is left at the first, which is where the run began.
        self.edit = next.edit.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.edit.memory_cost()
            + self
                .undo
                .as_ref()
                .map_or(0, fontelle_types::NotepadEdit::memory_cost)
    }
}

/// One thing done to a DisgustingBeat's curves
/// (`docs/disgusting-beat-plan.md` §6).
///
/// One command for all of them rather than one per edit, because the inverse
/// of each is another edit of the same shape — see
/// [`DisgustingBeatBank::apply`](fontelle_types::DisgustingBeatBank::apply),
/// which does the work and hands back the undo. `EditNotepad` above is the
/// same shape for the same reason, and there is nothing here to keep in step
/// with the algebra.
///
/// **A refused edit is not an entry.** Moving a point to where it already is,
/// switching a lane that is already on, removing the last point of a lane:
/// each is `None`, so the history never grows an entry that would undo to the
/// state it is already in.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EditLapse {
    track: MixerTrackId,
    index: usize,
    /// Which insert was at `index` — see [`claim`].
    slot: Option<PersistentId>,
    edit: fontelle_types::DisgustingBeatEdit,
    /// The edit that puts it back, learnt when this one was applied.
    undo: Option<fontelle_types::DisgustingBeatEdit>,
}

impl EditLapse {
    pub fn new(
        track: MixerTrackId,
        index: usize,
        edit: fontelle_types::DisgustingBeatEdit,
    ) -> Self {
        Self {
            track,
            index,
            slot: None,
            edit,
            undo: None,
        }
    }
}

impl Command for EditLapse {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::EditLapse(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.index, &mut self.slot)?;
        let bank = slot.disgusting_beat.as_mut().ok_or_else(|| {
            CommandError(format!("insert {} is not a DisgustingBeat", self.index))
        })?;
        let undo = bank
            .apply(&self.edit)
            .ok_or_else(|| CommandError("that edit changes nothing".to_string()))?;
        // The *first* one, so a coalesced drag undoes to before the drag
        // rather than to its middle — `EditNotepad` keeps its first for the
        // same reason.
        self.undo.get_or_insert(undo);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.undo {
            Some(undo) => Box::new(EditLapse {
                slot: self.slot,
                ..EditLapse::new(self.track, self.index, undo.clone())
            }),
            None => Box::new(NotApplied::new("drawing a curve")),
        }
    }

    fn label(&self) -> &str {
        self.edit.label()
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<EditLapse>() else {
            return false;
        };
        if next.track != self.track || next.index != self.index {
            return false;
        }
        // A drag is one entry: the pointer makes an edit per motion event and
        // undoing sixty of them one at a time is not what anybody means by
        // "undo that drag". The window breaks the gesture on pointer-up, on a
        // tool change, on a lane change and on a scene change — the same
        // places the notepad breaks a run of typing.
        let same_lane = self.edit.target().is_some() && self.edit.target() == next.edit.target();
        let both_continuous = matches!(
            (&self.edit, &next.edit),
            (
                fontelle_types::DisgustingBeatEdit::MovePoint { .. },
                fontelle_types::DisgustingBeatEdit::MovePoint { .. }
            ) | (
                fontelle_types::DisgustingBeatEdit::Draw { .. },
                fontelle_types::DisgustingBeatEdit::Draw { .. }
            ) | (
                fontelle_types::DisgustingBeatEdit::SetTension { .. },
                fontelle_types::DisgustingBeatEdit::SetTension { .. }
            )
        );
        if !(same_lane && both_continuous) {
            return false;
        }
        // The latest edit, so a redo re-applies where the drag ended; the undo
        // is left at the first, which is where it began.
        self.edit = next.edit.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.edit.memory_cost()
            + self
                .undo
                .as_ref()
                .map_or(0, fontelle_types::DisgustingBeatEdit::memory_cost)
    }
}

/// Writes one band of one EQ.
///
/// A whole band rather than one field of one, because that is what the EQ
/// display edits: dragging a node moves its frequency and its gain together,
/// and two commands for one gesture would undo in halves.
///
/// Merges with itself while the same band of the same EQ is being dragged —
/// the rule every continuous control in this project follows, and the reason
/// moving a knob leaves one entry in the history rather than sixty.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetEqBand {
    track: MixerTrackId,
    insert: usize,
    /// Which insert was at `insert` — see [`claim`].
    slot: Option<PersistentId>,
    band: usize,
    value: fontelle_types::EqBand,
    previous: Option<fontelle_types::EqBand>,
}

impl SetEqBand {
    pub fn new(
        track: MixerTrackId,
        insert: usize,
        band: usize,
        value: fontelle_types::EqBand,
    ) -> Self {
        Self {
            track,
            insert,
            slot: None,
            band,
            value,
            previous: None,
        }
    }
}

impl Command for SetEqBand {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetEqBand(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let slot = insert_mut(doc, self.track, self.insert, &mut self.slot)?;
        let fontelle_types::EffectConfig::Eq(eq) = &mut slot.config else {
            return Err(CommandError("that insert is not an EQ".to_string()));
        };
        let band = eq
            .bands
            .get_mut(self.band)
            .ok_or_else(|| CommandError(format!("no band {}", self.band)))?;
        let previous = std::mem::replace(band, self.value);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            Some(previous) => Box::new(SetEqBand {
                slot: self.slot,
                ..SetEqBand::new(self.track, self.insert, self.band, previous)
            }),
            None => Box::new(NotApplied::new("editing an EQ band")),
        }
    }

    fn label(&self) -> &str {
        "Edit EQ"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetEqBand>() else {
            return false;
        };
        // Per control: the same band of the same EQ on the same track. Two
        // knobs dragged one after the other are two things a person did.
        if next.track != self.track || next.insert != self.insert || next.band != self.band {
            return false;
        }
        // The merged command keeps the *first* previous value, so undoing the
        // drag goes back to before it started rather than to its middle.
        self.value = next.value;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// ========================================================= automation points

/// The automation clip's points, or an error saying it is not one.
fn points_mut(
    doc: &mut Project,
    clip: ClipId,
) -> Result<&mut crate::Arena<fontelle_types::PointId, crate::AutomationPoint>, CommandError> {
    let clip = doc
        .clips
        .get_mut(clip)
        .ok_or_else(|| CommandError("no such clip".to_string()))?;
    match &mut clip.source {
        crate::ClipSource::Automation(data) => Ok(&mut data.points),
        _ => Err(CommandError("that clip is not automation".to_string())),
    }
}

/// Puts a point on an automation curve — a click on the editor.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddAutomationPoint {
    clip: ClipId,
    point: crate::AutomationPoint,
    created: Option<fontelle_types::PointId>,
}

impl AddAutomationPoint {
    pub fn new(clip: ClipId, point: crate::AutomationPoint) -> Self {
        Self {
            clip,
            point,
            created: None,
        }
    }

    /// The id the point got, so the drag that follows the click can move it.
    /// The same handshake drawing a note has.
    pub fn id(&self) -> Option<fontelle_types::PointId> {
        self.created
    }
}

impl Command for AddAutomationPoint {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddAutomationPoint(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // §12.1 stores values normalised. Refused at the door rather than
        // clamped silently, because a caller passing 1.5 has a bug and a
        // clamp would hide it — every gesture that produces one of these knows
        // the range it is drawing in.
        if !(0.0..=1.0).contains(&self.point.value) {
            return Err(CommandError(format!(
                "an automation value is 0..1, not {}",
                self.point.value
            )));
        }
        let point = self.point;
        let points = points_mut(doc, self.clip)?;
        match self.created {
            Some(id) => {
                if !points.insert_at(id, point) {
                    return Err(CommandError("that point id is taken".to_string()));
                }
            }
            None => self.created = Some(points.insert(point)),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.created {
            Some(id) => Box::new(RemoveAutomationPoints::new(self.clip, vec![id])),
            None => Box::new(NotApplied::new("adding an automation point")),
        }
    }

    fn label(&self) -> &str {
        "Add point"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Drags points about. **Deltas relative to the previous step of the same
/// drag**, which is what lets a whole gesture merge into one history entry.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MoveAutomationPoints {
    clip: ClipId,
    ids: Vec<fontelle_types::PointId>,
    tick_delta: Tick,
    value_delta: f64,
    /// Where each point was **before the drag began**.
    ///
    /// Positions rather than a running total of deltas, and the difference is
    /// not cosmetic: a drag is sixty commands merged into one, and summing
    /// sixty f64 deltas and then subtracting them leaves a point a rounding
    /// error away from where it started. This project's rule for a command is
    /// that applying it and inverting it puts the document back — exactly —
    /// and a total that is `0.4000000000000001` does not.
    previous: Option<Vec<(fontelle_types::PointId, Tick, f64)>>,
}

impl MoveAutomationPoints {
    pub fn new(
        clip: ClipId,
        ids: Vec<fontelle_types::PointId>,
        tick_delta: Tick,
        value_delta: f64,
    ) -> Self {
        Self {
            clip,
            ids,
            tick_delta,
            value_delta,
            previous: None,
        }
    }
}

impl Command for MoveAutomationPoints {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MoveAutomationPoints(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let (ids, tick_delta, value_delta) = (self.ids.clone(), self.tick_delta, self.value_delta);
        let points = points_mut(doc, self.clip)?;
        // Captured before anything moves, and only the first time this command
        // is applied — a merged drag keeps the positions the *first* step
        // started from.
        if self.previous.is_none() {
            self.previous = Some(
                ids.iter()
                    .filter_map(|id| points.get(*id).map(|p| (*id, p.tick, p.value)))
                    .collect(),
            );
        }
        // Clamped as a group, so a selection dragged into a wall keeps its
        // shape instead of collapsing against it — the same rule the roll's
        // note drag follows.
        let mut tick_delta = tick_delta;
        let mut value_delta = value_delta;
        for id in &ids {
            let Some(point) = points.get(*id) else {
                continue;
            };
            tick_delta = tick_delta.max(-point.tick);
            value_delta = value_delta.max(-point.value).min(1.0 - point.value);
        }
        for id in &ids {
            if let Some(point) = points.get_mut(*id) {
                point.tick += tick_delta;
                point.value = (point.value + value_delta).clamp(0.0, 1.0);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(PlaceAutomationPoints {
                clip: self.clip,
                points: previous.clone(),
            }),
            None => Box::new(NotApplied::new("moving automation points")),
        }
    }

    fn label(&self) -> &str {
        "Move points"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<MoveAutomationPoints>() else {
            return false;
        };
        if next.clip != self.clip || next.ids != self.ids {
            return false;
        }
        // Nothing to accumulate: this command already holds where the points
        // were before the drag started, which is what the whole merged gesture
        // undoes to.
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.len() * std::mem::size_of::<fontelle_types::PointId>()
    }
}

/// Puts named points at exact positions — the inverse of a drag.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PlaceAutomationPoints {
    clip: ClipId,
    points: Vec<(fontelle_types::PointId, Tick, f64)>,
}

impl Command for PlaceAutomationPoints {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::PlaceAutomationPoints(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let placing = self.points.clone();
        let points = points_mut(doc, self.clip)?;
        for (id, tick, value) in placing {
            if let Some(point) = points.get_mut(id) {
                point.tick = tick;
                point.value = value;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("placing automation points"))
    }

    fn label(&self) -> &str {
        "Move points"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Deletes points, keeping them for the undo — the same ids, because the
/// command above this one in the history names them.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveAutomationPoints {
    clip: ClipId,
    ids: Vec<fontelle_types::PointId>,
    removed: Option<Vec<(fontelle_types::PointId, crate::AutomationPoint)>>,
}

impl RemoveAutomationPoints {
    pub fn new(clip: ClipId, ids: Vec<fontelle_types::PointId>) -> Self {
        Self {
            clip,
            ids,
            removed: None,
        }
    }
}

impl Command for RemoveAutomationPoints {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveAutomationPoints(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let ids = self.ids.clone();
        let points = points_mut(doc, self.clip)?;
        let mut removed = Vec::new();
        for id in ids {
            if let Some(point) = points.remove(id) {
                removed.push((id, point));
            }
        }
        self.removed.get_or_insert(removed);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(points) => Box::new(RestoreAutomationPoints {
                clip: self.clip,
                points: points.clone(),
            }),
            None => Box::new(NotApplied::new("deleting automation points")),
        }
    }

    fn label(&self) -> &str {
        "Delete points"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The undo of a [`RemoveAutomationPoints`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreAutomationPoints {
    clip: ClipId,
    points: Vec<(fontelle_types::PointId, crate::AutomationPoint)>,
}

impl Command for RestoreAutomationPoints {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreAutomationPoints(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let restoring = self.points.clone();
        let points = points_mut(doc, self.clip)?;
        for (id, point) in restoring {
            points.insert_at(id, point);
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveAutomationPoints::new(
            self.clip,
            self.points.iter().map(|(id, _)| *id).collect(),
        ))
    }

    fn label(&self) -> &str {
        "Restore points"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Changes the shape of the segment *after* each named point (§12.1).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetPointCurve {
    clip: ClipId,
    ids: Vec<fontelle_types::PointId>,
    curve: crate::CurveShape,
    /// Each point's own shape, because two points in a selection may disagree
    /// and one restored value gets that wrong.
    previous: Option<Vec<(fontelle_types::PointId, crate::CurveShape)>>,
}

impl SetPointCurve {
    pub fn new(clip: ClipId, ids: Vec<fontelle_types::PointId>, curve: crate::CurveShape) -> Self {
        Self {
            clip,
            ids,
            curve,
            previous: None,
        }
    }
}

impl Command for SetPointCurve {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetPointCurve(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let (ids, curve) = (self.ids.clone(), self.curve);
        let points = points_mut(doc, self.clip)?;
        let mut previous = Vec::new();
        for id in ids {
            if let Some(point) = points.get_mut(id) {
                previous.push((id, point.curve));
                point.curve = curve;
            }
        }
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RestorePointCurves {
                clip: self.clip,
                previous: previous.clone(),
            }),
            None => Box::new(NotApplied::new("changing a curve shape")),
        }
    }

    fn label(&self) -> &str {
        "Curve shape"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The undo of a [`SetPointCurve`]: each point its own shape back.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestorePointCurves {
    clip: ClipId,
    previous: Vec<(fontelle_types::PointId, crate::CurveShape)>,
}

impl Command for RestorePointCurves {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestorePointCurves(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let previous = self.previous.clone();
        let points = points_mut(doc, self.clip)?;
        for (id, curve) in previous {
            if let Some(point) = points.get_mut(id) {
                point.curve = curve;
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("restoring curve shapes"))
    }

    fn label(&self) -> &str {
        "Restore curve shapes"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// ============================================================== hosted plugins

/// Puts a plugin somebody else wrote on the end of a track's insert chain
/// (TDD §8.4).
///
/// Its own command rather than an argument to [`AddInsert`], because the two
/// name different things: `AddInsert` names one of the effects that ship in
/// this binary, by a `Copy` enum the compiler checks, and this names a plugin
/// on the machine, by a string that may not resolve. Folding them together
/// would have meant one of the two lying about what it needs.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddPluginInsert {
    track: MixerTrackId,
    state: fontelle_types::PluginState,
    added: Option<usize>,
    /// The id the insert was given — [`AddInsert::made`]'s reason.
    made: Option<PersistentId>,
}

impl AddPluginInsert {
    pub fn new(track: MixerTrackId, state: fontelle_types::PluginState) -> Self {
        Self {
            track,
            state,
            added: None,
            made: None,
        }
    }
}

impl Command for AddPluginInsert {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddPluginInsert(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let track = doc
            .mixer
            .tracks
            .get_mut(self.track)
            .ok_or_else(|| CommandError(format!("no mixer track {:?}", self.track)))?;
        let mut slot = crate::EffectSlot::hosting(self.state.clone());
        slot.id = *self.made.get_or_insert(slot.id);
        track.inserts.push(slot);
        self.added = Some(track.inserts.len() - 1);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.added {
            Some(index) => Box::new(RemoveInsert {
                slot: self.made,
                ..RemoveInsert::new(self.track, index)
            }),
            None => Box::new(NotApplied::new("adding a plugin")),
        }
    }

    fn label(&self) -> &str {
        "Add plugin"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.state.name.len()
    }
}

/// Gives a channel a plugin to play, or takes it away.
///
/// Sets [`Channel::instrument`](crate::Channel::instrument) as well, for the
/// same reason [`SetChannelKind`] exists: what a channel *is* is stored rather
/// than derived, because an empty instrument cannot say what it was going to
/// be.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetChannelPlugin {
    channel: ChannelId,
    state: Option<fontelle_types::PluginState>,
    previous: Option<(
        Option<fontelle_types::PluginState>,
        Option<fontelle_types::InstrumentKind>,
    )>,
}

impl SetChannelPlugin {
    pub fn new(channel: ChannelId, state: Option<fontelle_types::PluginState>) -> Self {
        Self {
            channel,
            state,
            previous: None,
        }
    }
}

impl Command for SetChannelPlugin {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetChannelPlugin(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError(format!("no channel {:?}", self.channel)))?;
        let was = (channel.plugin.clone(), channel.instrument);
        channel.plugin = self.state.clone();
        // The patch is left where it is — see `Channel::plugin`. Changing your
        // mind about a plugin should give back the soundfont that was there.
        channel.instrument = self
            .state
            .is_some()
            .then_some(fontelle_types::InstrumentKind::Plugin)
            .or(if was.1 == Some(fontelle_types::InstrumentKind::Plugin) {
                None
            } else {
                was.1
            });
        self.previous.get_or_insert(was);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some((state, kind)) => Box::new(RestoreChannelPlugin {
                channel: self.channel,
                state: state.clone(),
                kind: *kind,
            }),
            None => Box::new(NotApplied::new("choosing a plugin")),
        }
    }

    fn label(&self) -> &str {
        "Choose plugin"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The undo of a [`SetChannelPlugin`]: exactly what was there, kind included.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreChannelPlugin {
    channel: ChannelId,
    state: Option<fontelle_types::PluginState>,
    kind: Option<fontelle_types::InstrumentKind>,
}

impl Command for RestoreChannelPlugin {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreChannelPlugin(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError(format!("no channel {:?}", self.channel)))?;
        channel.plugin = self.state.clone();
        channel.instrument = self.kind;
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(SetChannelPlugin::new(self.channel, self.state.clone()))
    }

    fn label(&self) -> &str {
        "Choose plugin"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Which plugin a [`SetPluginParam`] is about.
///
/// One command over two places rather than two commands, because the two
/// differ only in where the [`PluginState`](fontelle_types::PluginState) is
/// kept: an insert's parameters and an instrument's are the same kind of thing
/// set the same way, and a drag over either has to merge the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PluginTarget {
    Insert { track: MixerTrackId, slot: usize },
    Channel(ChannelId),
}

/// Moves one parameter of one hosted plugin, by the plugin's own id.
///
/// **Plain, not normalised**, which is the one place this differs from
/// [`SetInsertParam`]. A built-in effect's taper lives in `EffectConfig` and
/// the document can convert either way; a plugin's range is the plugin's, and
/// storing a fraction of a range that the plugin is entitled to widen in an
/// update is how a project comes back sounding different. CLAP's own advice to
/// hosts is to store plain values, and it is the same argument.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetPluginParam {
    target: PluginTarget,
    /// Which insert the target's place held, for an insert — see [`claim`].
    slot: Option<PersistentId>,
    id: u32,
    value: f64,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<f64>>,
}

impl SetPluginParam {
    pub fn insert(track: MixerTrackId, slot: usize, id: u32, value: f64) -> Self {
        Self {
            target: PluginTarget::Insert { track, slot },
            slot: None,
            id,
            value,
            previous: None,
        }
    }

    pub fn channel(channel: ChannelId, id: u32, value: f64) -> Self {
        Self {
            target: PluginTarget::Channel(channel),
            slot: None,
            id,
            value,
            previous: None,
        }
    }
}

/// The `PluginState` a target names, if it is a plugin at all.
fn plugin_state_mut<'a>(
    doc: &'a mut Project,
    target: PluginTarget,
    expected: &mut Option<PersistentId>,
) -> Result<&'a mut fontelle_types::PluginState, CommandError> {
    match target {
        PluginTarget::Insert { track, slot } => insert_mut(doc, track, slot, expected)?
            .plugin
            .as_mut()
            .ok_or_else(|| CommandError(format!("insert {slot} holds no plugin"))),
        PluginTarget::Channel(channel) => doc
            .channels
            .get_mut(channel)
            .and_then(|channel| channel.plugin.as_mut())
            .ok_or_else(|| CommandError(format!("channel {channel:?} plays no plugin"))),
    }
}

impl Command for SetPluginParam {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetPluginParam(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let state = plugin_state_mut(doc, self.target, &mut self.slot)?;
        let previous = state.param(self.id);
        state.set_param(self.id, self.value);
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.previous {
            // A parameter the document had never seen goes back to *not being
            // there* rather than to a number nobody chose — which is what
            // makes an undo of a first touch leave the plugin at its own
            // default.
            Some(previous) => Box::new(RestorePluginParam {
                target: self.target,
                slot: self.slot,
                id: self.id,
                value: previous,
            }),
            None => Box::new(NotApplied::new("turning a plugin's knob")),
        }
    }

    fn label(&self) -> &str {
        "Plugin parameter"
    }

    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<SetPluginParam>() else {
            return false;
        };
        if next.target != self.target || next.id != self.id {
            return false;
        }
        self.value = next.value;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The undo of a [`SetPluginParam`], including "it was not set at all".
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestorePluginParam {
    target: PluginTarget,
    slot: Option<PersistentId>,
    id: u32,
    value: Option<f64>,
}

impl Command for RestorePluginParam {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestorePluginParam(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let state = plugin_state_mut(doc, self.target, &mut self.slot)?;
        match self.value {
            Some(value) => state.set_param(self.id, value),
            None => state.params.retain(|param| param.id != self.id),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(NotApplied::new("turning a plugin's knob"))
    }

    fn label(&self) -> &str {
        "Plugin parameter"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// The song takes a plugin's whole state off the plugin: its blob and its
/// values, as one edit — and one undo, which gives the old state back.
///
/// > *"someone else in the session changing a preset in dexxed in a collab
/// > session didnt transfer that change over. if i leave and rejoin it
/// > updates it but not in realtime in the session"*
///
/// A preset picked, or a knob turned, in the plugin's **own window** changes
/// the plugin and not the song; the song read it back only at a save, outside
/// any edit, so nothing crossed to anybody sharing it (`docs/collab-plan.md`
/// G1). The studio sends this once the window has been quiet a moment.
///
/// Only over the plugin the slot holds: a state for another plugin is
/// refused, never a swap — that is [`SetChannelPlugin`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetPluginState {
    target: PluginTarget,
    /// Which insert the target's place held, for an insert — see [`claim`].
    slot: Option<PersistentId>,
    state: fontelle_types::PluginState,
    previous: Option<fontelle_types::PluginState>,
}

impl SetPluginState {
    pub fn channel(channel: ChannelId, state: fontelle_types::PluginState) -> Self {
        Self {
            target: PluginTarget::Channel(channel),
            slot: None,
            state,
            previous: None,
        }
    }

    pub fn insert(track: MixerTrackId, slot: usize, state: fontelle_types::PluginState) -> Self {
        Self {
            target: PluginTarget::Insert { track, slot },
            slot: None,
            state,
            previous: None,
        }
    }
}

impl Command for SetPluginState {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetPluginState(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let held = plugin_state_mut(doc, self.target, &mut self.slot)?;
        if held.key != self.state.key {
            return Err(CommandError(format!(
                "the slot holds {}, not {}",
                held.name, self.state.name
            )));
        }
        let was = std::mem::replace(held, self.state.clone());
        self.previous.get_or_insert(was);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetPluginState {
                target: self.target,
                slot: self.slot,
                state: previous.clone(),
                previous: Some(self.state.clone()),
            }),
            None => Box::new(NotApplied::new("a plugin's own window")),
        }
    }

    fn label(&self) -> &str {
        "Plugin window"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.state.blob.as_ref().map_or(0, String::len)
            + self
                .previous
                .as_ref()
                .and_then(|p| p.blob.as_ref())
                .map_or(0, String::len)
    }
}

// ---------------------------------------------------------------- presets

/// Which device a preset is being put on (`docs/flopsynth-plan.md` §P.5).
///
/// Two shapes rather than one address, because the two are addressed
/// differently everywhere else in this file too: a channel is a `ChannelId`,
/// an insert is a track and a position in its chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PresetTarget {
    Channel(ChannelId),
    Insert { track: MixerTrackId, index: usize },
}

/// What a device was before a preset landed on it, so an undo can put all of
/// it back at once.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum DeviceState {
    Channel {
        instrument: Option<fontelle_types::InstrumentKind>,
        patch_data: Option<fontelle_types::PatchData>,
        plugin: Option<fontelle_types::PluginState>,
        preset: Option<fontelle_types::PresetRef>,
        ab: crate::ChannelAb,
    },
    Insert {
        config: fontelle_types::EffectConfig,
        plugin: Option<fontelle_types::PluginState>,
        preset: Option<fontelle_types::PresetRef>,
        /// A DisgustingBeat's curves, which are its state as much as its knobs
        /// are — an undo of a preset load that put the knobs back and left the
        /// curves would put the device somewhere nobody had ever set it to.
        disgusting_beat: Option<Box<fontelle_types::DisgustingBeatBank>>,
    },
}

/// Loads a preset onto a device, whatever kind of device it is.
///
/// **One entry for the whole load**, which is the same argument
/// [`SetInsertPreset`] made for the constructor presets this replaces and the
/// reason the state and the name are written together: choosing a preset is
/// one thing a person did, and forty knobs plus a rename is not an undo stack
/// anybody can walk.
///
/// The two device kinds differ in exactly one way, deliberately. A **channel**
/// whose preset is for another instrument is *switched* to that instrument —
/// FL Studio's behaviour, and the only one that is not a lie, since a
/// Flopsynth patch under a kind that says soundfont plays nothing and explains
/// nothing. An **insert** is refused, because a slot's kind was chosen from
/// the "+ effect" menu and a reverb preset dropped on a gate is a mistake
/// rather than an instruction.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ApplyPreset {
    target: PresetTarget,
    preset: fontelle_types::Preset,
    /// Which bank this preset came out of.
    ///
    /// A field rather than something read off the preset, because the file
    /// does not say and cannot: the same bytes are a factory preset in the
    /// program's tree and a user preset in the user's bank. The bank stamps it
    /// on the entry it hands out, and whoever has an entry passes it here.
    origin: fontelle_types::PresetOrigin,
    previous: Option<DeviceState>,
    /// Which insert the target's place held, for an insert — see [`claim`].
    slot: Option<PersistentId>,
}

impl ApplyPreset {
    /// A factory preset, which is the safe default: `Save` is disabled on one,
    /// so a wrong guess here can only ever make the bar *ask* rather than
    /// silently overwrite a file.
    pub fn new(target: PresetTarget, preset: fontelle_types::Preset) -> Self {
        Self::from_bank(target, preset, fontelle_types::PresetOrigin::Factory)
    }

    /// A preset out of a named bank — what the browser and the bar use, since
    /// they are holding the entry that says which.
    pub fn from_bank(
        target: PresetTarget,
        preset: fontelle_types::Preset,
        origin: fontelle_types::PresetOrigin,
    ) -> Self {
        Self {
            target,
            preset,
            origin,
            previous: None,
            slot: None,
        }
    }
}

impl Command for ApplyPreset {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::ApplyPreset(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        use fontelle_types::{DeviceKind, InstrumentKind, PresetPayload};
        // Checked before anything is written, and in this order: a file from a
        // newer build may *look* consistent under this build's rules while
        // meaning something else.
        if self.preset.is_from_the_future() {
            return Err(CommandError(format!(
                "\"{}\" was written by a newer version of Fontelle",
                self.preset.name
            )));
        }
        if !self.preset.is_consistent() {
            return Err(CommandError(format!(
                "\"{}\" is not a preset for a {}",
                self.preset.name,
                self.preset.device.label()
            )));
        }
        let reference = fontelle_types::PresetRef::new(
            self.preset.name.clone(),
            self.preset.category.clone(),
            self.origin,
        );
        match self.target {
            PresetTarget::Channel(id) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError("that channel is not there".to_string()))?;
                let previous = DeviceState::Channel {
                    instrument: channel.instrument,
                    patch_data: channel.patch_data.clone(),
                    plugin: channel.plugin.clone(),
                    preset: channel.preset.clone(),
                    ab: channel.ab.clone(),
                };
                // A load starts the A/B pair over: a B from before the load
                // has nothing to do with what is playing now.
                channel.ab = crate::ChannelAb::default();
                match (&self.preset.device, &self.preset.payload) {
                    (DeviceKind::Instrument(kind), PresetPayload::Patch(patch)) => {
                        channel.instrument = Some(*kind);
                        channel.patch_data = Some(patch.clone());
                    }
                    // Both spellings of "this channel plays somebody else's
                    // plugin": the payload says which plugin, and the kind
                    // field says only that it is one.
                    (
                        DeviceKind::Instrument(InstrumentKind::Plugin),
                        PresetPayload::Plugin(state),
                    )
                    | (DeviceKind::Plugin(_), PresetPayload::Plugin(state)) => {
                        channel.instrument = Some(InstrumentKind::Plugin);
                        channel.plugin = Some(state.clone());
                    }
                    _ => {
                        return Err(CommandError(format!(
                            "\"{}\" is a preset for a {}, not for a channel",
                            self.preset.name,
                            self.preset.device.label()
                        )));
                    }
                }
                channel.preset = Some(reference);
                self.previous.get_or_insert(previous);
            }
            PresetTarget::Insert { track, index } => {
                let slot = insert_mut(doc, track, index, &mut self.slot)?;
                let previous = DeviceState::Insert {
                    config: slot.config,
                    plugin: slot.plugin.clone(),
                    preset: slot.preset.clone(),
                    disgusting_beat: slot.disgusting_beat.clone(),
                };
                match (&self.preset.device, &self.preset.payload) {
                    (DeviceKind::Effect(kind), PresetPayload::Effect(config)) => {
                        if slot.config.kind() != *kind {
                            return Err(CommandError(format!(
                                "insert {} is a {:?}, not a {:?}",
                                index,
                                slot.config.kind(),
                                kind
                            )));
                        }
                        let mut config = *config;
                        // An Analyze Musically insert's study is where its
                        // takes go, not a setting a preset carries: keep it.
                        if let (
                            fontelle_types::EffectConfig::Analyze(new),
                            fontelle_types::EffectConfig::Analyze(held),
                        ) = (&mut config, &slot.config)
                        {
                            new.study = held.study;
                        }
                        // Nor is a Master's measure of the song: a preset is
                        // how it sounds, the measure is what the song is.
                        if let (
                            fontelle_types::EffectConfig::Master(new),
                            fontelle_types::EffectConfig::Master(held),
                        ) = (&mut config, &slot.config)
                        {
                            new.song = held.song;
                        }
                        slot.config = config;
                    }
                    // DisgustingBeat's state is a config *and* a bank, so its
                    // preset carries both — `PresetPayload::DisgustingBeat`
                    // says why it is a variant of its own rather than a field
                    // on the one above.
                    (
                        DeviceKind::Effect(fontelle_types::EffectKind::DisgustingBeat),
                        PresetPayload::DisgustingBeat(disgusting_beat),
                    ) => {
                        if slot.config.kind() != fontelle_types::EffectKind::DisgustingBeat {
                            return Err(CommandError(format!(
                                "insert {} is a {:?}, not a DisgustingBeat",
                                index,
                                slot.config.kind()
                            )));
                        }
                        slot.config =
                            fontelle_types::EffectConfig::DisgustingBeat(disgusting_beat.config);
                        let mut bank = disgusting_beat.bank.clone();
                        bank.fill();
                        slot.disgusting_beat = Some(Box::new(bank));
                    }
                    (DeviceKind::Plugin(key), PresetPayload::Plugin(state)) => {
                        match &slot.plugin {
                            Some(held) if held.key == *key => {}
                            _ => {
                                return Err(CommandError(format!(
                                    "insert {index} is not holding {}",
                                    key.id
                                )));
                            }
                        }
                        slot.plugin = Some(state.clone());
                    }
                    _ => {
                        return Err(CommandError(format!(
                            "\"{}\" is a preset for a {}, not for an insert",
                            self.preset.name,
                            self.preset.device.label()
                        )));
                    }
                }
                slot.preset = Some(reference);
                self.previous.get_or_insert(previous);
            }
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RestoreDeviceState {
                target: self.target,
                slot: self.slot,
                state: previous.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("loading a preset")),
        }
    }

    fn label(&self) -> &str {
        "Load preset"
    }

    /// **Never.** Two presets tried one after the other are two things
    /// somebody did, and the first is somewhere they may want to go back to —
    /// [`SetInsertPreset`]'s reasoning, kept.
    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        // A patch body is a JSON tree of unknown size; `SetChannelPatch`
        // charges a flat kilobyte for the same reason and this carries two of
        // them (the preset and what it replaced).
        std::mem::size_of::<Self>() + 2048
    }
}

/// Switches a channel to the other slot of its A/B pair (`docs/
/// flopsynth-next.md` §3.2): what is playing goes into the slot it came
/// from, and the other slot's patch comes on — a copy of the same patch
/// the first time, since the other slot held nothing yet.
///
/// Its own inverse, but for that first copy: undoing the first switch
/// empties the other slot again rather than leaving a copy nobody made.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SwitchChannelAb {
    channel: ChannelId,
    /// Whether the switch filled an empty slot, so the inverse can empty it.
    filled: Option<bool>,
    /// Whether this is the inverse of a switch that filled the slot.
    empties: bool,
}

impl SwitchChannelAb {
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            filled: None,
            empties: false,
        }
    }
}

impl Command for SwitchChannelAb {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SwitchChannelAb(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError("that channel is not there".to_string()))?;
        let filled = channel.ab.other.is_none();
        if self.empties {
            // Going back over the first switch: what is playing is the copy,
            // and the slot it came from holds the original — put that back
            // and leave the other slot as empty as it was.
            channel.patch_data = channel.ab.other.take();
        } else {
            if filled {
                channel.ab.other = channel.patch_data.clone();
            }
            std::mem::swap(&mut channel.patch_data, &mut channel.ab.other);
        }
        channel.ab.on_b = !channel.ab.on_b;
        self.filled.get_or_insert(filled && !self.empties);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.filled {
            Some(filled) => Box::new(SwitchChannelAb {
                channel: self.channel,
                filled: None,
                empties: filled,
            }),
            None => Box::new(NotApplied::new("switching A/B")),
        }
    }

    fn label(&self) -> &str {
        "Switch A/B"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Copies the playing patch over the other slot of a channel's A/B pair,
/// without switching — "keep this one, and start the comparison here".
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CopyChannelAb {
    channel: ChannelId,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::PatchData>>,
}

impl CopyChannelAb {
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            previous: None,
        }
    }
}

impl Command for CopyChannelAb {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::CopyChannelAb(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError("that channel is not there".to_string()))?;
        let previous = std::mem::replace(&mut channel.ab.other, channel.patch_data.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RestoreChannelAbOther {
                channel: self.channel,
                other: previous.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("copying A/B")),
        }
    }

    fn label(&self) -> &str {
        "Copy A/B"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + 1024
    }
}

/// [`CopyChannelAb`]'s inverse: the other slot as it was.
///
/// **It writes a copy of what it holds and remembers what it replaced**, like
/// every other command. It used to swap its own fields with the document's,
/// which made its own inverse the same command again — and made its applied
/// form carry the *old* state, so an edit sent to another machine after it was
/// applied put that machine back where this one had just left
/// (`docs/collab-plan.md` §18, F54).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreChannelAbOther {
    channel: ChannelId,
    other: Option<fontelle_types::PatchData>,
    #[serde(with = "crate::wire::nested")]
    replaced: Option<Option<fontelle_types::PatchData>>,
}

impl Command for RestoreChannelAbOther {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreChannelAbOther(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let channel = doc
            .channels
            .get_mut(self.channel)
            .ok_or_else(|| CommandError("that channel is not there".to_string()))?;
        let replaced = std::mem::replace(&mut channel.ab.other, self.other.clone());
        self.replaced.get_or_insert(replaced);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.replaced {
            Some(other) => Box::new(RestoreChannelAbOther {
                channel: self.channel,
                other: other.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("undoing an A/B copy")),
        }
    }

    fn label(&self) -> &str {
        "Copy A/B"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + 1024
    }
}

/// Puts a device back exactly as it was before a preset landed on it.
///
/// [`ApplyPreset`]'s inverse, and not a gesture of its own: there is no way to
/// ask for "the instrument, the patch, the plugin and the name, all at once"
/// except by loading a preset, and undoing that is what this is.
///
/// **It writes a copy of what it holds and remembers what it replaced**, like
/// every other command. It used to swap its own fields with the document's,
/// which made its own inverse the same command again — and made its applied
/// form carry the *old* state, so an edit sent to another machine after it was
/// applied put that machine back where this one had just left
/// (`docs/collab-plan.md` §18, F54).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreDeviceState {
    target: PresetTarget,
    slot: Option<PersistentId>,
    state: DeviceState,
    replaced: Option<DeviceState>,
}

impl Command for RestoreDeviceState {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreDeviceState(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // Swapped into a copy, which then holds what was there.
        let mut state = self.state.clone();
        match (self.target, &mut state) {
            (
                PresetTarget::Channel(id),
                DeviceState::Channel {
                    instrument,
                    patch_data,
                    plugin,
                    preset,
                    ab,
                },
            ) => {
                let channel = doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError("that channel is not there".to_string()))?;
                std::mem::swap(&mut channel.instrument, instrument);
                std::mem::swap(&mut channel.patch_data, patch_data);
                std::mem::swap(&mut channel.plugin, plugin);
                std::mem::swap(&mut channel.preset, preset);
                std::mem::swap(&mut channel.ab, ab);
            }
            (
                PresetTarget::Insert { track, index },
                DeviceState::Insert {
                    config,
                    plugin,
                    preset,
                    disgusting_beat,
                },
            ) => {
                let slot = insert_mut(doc, track, index, &mut self.slot)?;
                std::mem::swap(&mut slot.config, config);
                std::mem::swap(&mut slot.plugin, plugin);
                std::mem::swap(&mut slot.preset, preset);
                std::mem::swap(&mut slot.disgusting_beat, disgusting_beat);
            }
            // A target and a state of different shapes cannot be built by
            // `ApplyPreset::invert`, which is the only thing that builds one.
            _ => {
                return Err(CommandError(
                    "that is not the device this undoes".to_string(),
                ));
            }
        }
        self.replaced.get_or_insert(state);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.replaced {
            Some(state) => Box::new(RestoreDeviceState {
                target: self.target,
                slot: self.slot,
                state: state.clone(),
                replaced: None,
            }),
            None => Box::new(NotApplied::new("undoing a preset")),
        }
    }

    fn label(&self) -> &str {
        "Load preset"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + 2048
    }
}

/// Writes what preset a device is now called, without touching its sound.
///
/// What a **save** runs once the file is on disk: the payload is already what
/// the file holds — that is what was written — so this must not write it
/// again. Undoing a save puts the old name back and leaves the file alone,
/// because undo is not a delete (§P.5).
///
/// Also what clears a name: `None` is a device that is no longer any preset.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SetPresetRef {
    target: PresetTarget,
    preset: Option<fontelle_types::PresetRef>,
    #[serde(with = "crate::wire::nested")]
    previous: Option<Option<fontelle_types::PresetRef>>,
    /// Which insert the target's place held, for an insert — see [`claim`].
    slot: Option<PersistentId>,
}

impl SetPresetRef {
    pub fn new(target: PresetTarget, preset: Option<fontelle_types::PresetRef>) -> Self {
        Self {
            target,
            preset,
            previous: None,
            slot: None,
        }
    }
}

impl Command for SetPresetRef {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::SetPresetRef(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let held = match self.target {
            PresetTarget::Channel(id) => {
                &mut doc
                    .channels
                    .get_mut(id)
                    .ok_or_else(|| CommandError("that channel is not there".to_string()))?
                    .preset
            }
            PresetTarget::Insert { track, index } => {
                &mut insert_mut(doc, track, index, &mut self.slot)?.preset
            }
        };
        let previous = std::mem::replace(held, self.preset.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(SetPresetRef {
                slot: self.slot,
                ..SetPresetRef::new(self.target, previous.clone())
            }),
            None => Box::new(NotApplied::new("naming a preset")),
        }
    }

    fn label(&self) -> &str {
        "Save preset"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

// --- Prefabs ---------------------------------------------------------------
//
// > *"the prefab system for having clips that you can basically draw into your
// > arrangement that making a change in that prefab clip affects all the clips
// > in the arrangement that are referencing that prefab."*
//
// Four commands, and the shape of the feature is in which four they are:
// making a prefab, putting a *place* down for one, taking one place off it,
// and deleting it. There is deliberately **no** "edit a prefab" command —
// editing one is the ordinary note commands with a `NoteHome::Prefab`, which
// is the whole reason `NoteHome` exists. A prefab that needed its own parallel
// edit set would be a prefab whose piano roll drifted from the arrangement's.

/// Makes a prefab: named content that is not on the arrangement.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddPrefab {
    name: String,
    source: ClipSource,
    made: Option<PrefabId>,
}

impl AddPrefab {
    pub fn new(name: impl Into<String>, source: ClipSource) -> Self {
        Self {
            name: name.into(),
            source,
            made: None,
        }
    }

    /// The prefab, once this has been applied.
    pub fn prefab(&self) -> Option<PrefabId> {
        self.made
    }
}

impl Command for AddPrefab {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddPrefab(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let prefab = Prefab {
            name: self.name.clone(),
            base: None,
            source: self.source.clone(),
            overrides: Default::default(),
        };
        let id = match self.made {
            Some(id) => {
                if !doc.prefabs.insert_at(id, prefab) {
                    return Err(CommandError("that prefab id is taken".into()));
                }
                id
            }
            None => doc.prefabs.insert(prefab),
        };
        self.made = Some(id);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.made {
            Some(id) => Box::new(RemovePrefab::new(id)),
            None => Box::new(NotApplied::new("making a prefab")),
        }
    }

    fn label(&self) -> &str {
        "Add prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len()
    }
}

/// Puts one **place** for `prefab` on the arrangement.
///
/// The clip it makes holds no notes of its own — see [`Project::clip_source`].
/// It carries an empty `ClipSource` of the right kind anyway, so that a clip
/// whose prefab is later deleted or detached has somewhere for its content to
/// be baked into rather than needing a different kind of clip made for it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddPrefabInstance {
    prefab: PrefabId,
    lane: LaneId,
    start: Tick,
    length: Tick,
    made: Option<ClipId>,
}

impl AddPrefabInstance {
    pub fn new(prefab: PrefabId, lane: LaneId, start: Tick, length: Tick) -> Self {
        Self {
            prefab,
            lane,
            start,
            length,
            made: None,
        }
    }

    /// The clip, once this has been applied.
    pub fn clip(&self) -> Option<ClipId> {
        self.made
    }
}

impl Command for AddPrefabInstance {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddPrefabInstance(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(prefab) = doc.prefabs.get(self.prefab) else {
            return Err(CommandError(format!(
                "no prefab {:?} in this project",
                self.prefab
            )));
        };
        if !doc.lanes.contains_key(self.lane) {
            return Err(CommandError(format!("no lane {:?}", self.lane)));
        }
        // Empty, and of the same kind as what it shows: a note prefab's places
        // are note clips, so every path that asks "is this a note clip" — the
        // roll, the compiler, the arrangement's caption — answers the same for
        // an instance as for what it stands in for.
        let source = match &prefab.source {
            ClipSource::Notes(data) => ClipSource::Notes(NoteData {
                channel: data.channel,
                notes: Arena::default(),
                vocal: None,
            }),
            ClipSource::Automation(data) => ClipSource::Automation(crate::AutomationData {
                target: data.target.clone(),
                points: Arena::default(),
            }),
            ClipSource::Audio(_) => {
                return Err(CommandError(
                    "an audio clip cannot be a prefab: what it plays is a file".into(),
                ));
            }
        };
        let clip = Clip {
            name: None,
            lane: self.lane,
            start: self.start,
            length: self.length.max(MIN_CLIP_LENGTH),
            source,
            prefab_link: Some(PrefabLink {
                prefab: self.prefab,
                overrides: Default::default(),
            }),
            color: None,
            muted: false,
            loop_length: None,
        };
        let id = match self.made {
            Some(id) => {
                if !doc.clips.insert_at(id, clip) {
                    return Err(CommandError("that clip id is taken".into()));
                }
                id
            }
            None => doc.clips.insert(clip),
        };
        self.made = Some(id);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.made {
            Some(id) => Box::new(RemoveClip::new(id)),
            None => Box::new(NotApplied::new("placing a prefab")),
        }
    }

    fn label(&self) -> &str {
        "Place prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenamePrefab {
    prefab: PrefabId,
    name: String,
    was: Option<String>,
}

impl RenamePrefab {
    pub fn new(prefab: PrefabId, name: impl Into<String>) -> Self {
        Self {
            prefab,
            name: name.into(),
            was: None,
        }
    }
}

impl Command for RenamePrefab {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenamePrefab(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(prefab) = doc.prefabs.get_mut(self.prefab) else {
            return Err(CommandError(format!("no prefab {:?}", self.prefab)));
        };
        if self.was.is_none() {
            self.was = Some(prefab.name.clone());
        }
        prefab.name = self.name.clone();
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.was {
            Some(was) => Box::new(RenamePrefab::new(self.prefab, was.clone())),
            None => Box::new(NotApplied::new("renaming a prefab")),
        }
    }

    fn label(&self) -> &str {
        "Rename prefab"
    }

    /// Coalesced per keystroke, like every other rename: a name somebody typed
    /// is one thing they did.
    fn merge_with(&mut self, next: &dyn Command) -> bool {
        let Some(next) = next.as_any().downcast_ref::<RenamePrefab>() else {
            return false;
        };
        if next.prefab != self.prefab {
            return false;
        }
        self.name = next.name.clone();
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len() + self.was.as_ref().map_or(0, |s| s.len())
    }
}

/// Takes one clip off its prefab, **keeping what it was playing**.
///
/// *"I want to change just this one."* The content is baked into the clip's own
/// source on the way out, so the arrangement sounds identical either side of
/// the press — a detach that emptied a clip would make "let me tweak this one"
/// a destructive operation, which is the opposite of what a prefab is for.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DetachPrefab {
    clip: ClipId,
    /// What the clip was before, kept whole so the inverse is exact: the link
    /// *and* the empty source it had, because putting the link back without
    /// clearing the baked notes would leave a clip that is an instance and
    /// carries a full copy of what it mirrors.
    was: Option<(PrefabLink, ClipSource)>,
}

impl DetachPrefab {
    pub fn new(clip: ClipId) -> Self {
        Self { clip, was: None }
    }
}

impl Command for DetachPrefab {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::DetachPrefab(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(resolved) = doc.clip_source(self.clip).map(|s| s.into_owned()) else {
            return Err(no_clip(self.clip));
        };
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        let Some(link) = clip.prefab_link.take() else {
            return Err(CommandError(format!(
                "clip {:?} does not follow a prefab",
                self.clip
            )));
        };
        if self.was.is_none() {
            self.was = Some((link, clip.source.clone()));
        }
        clip.source = resolved;
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.was {
            Some((link, source)) => Box::new(RestorePrefabLink {
                clip: self.clip,
                link: link.clone(),
                source: source.clone(),
            }),
            None => Box::new(NotApplied::new("detaching a prefab")),
        }
    }

    fn label(&self) -> &str {
        "Detach prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// [`DetachPrefab`]'s inverse: the link back on, and the baked content off.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestorePrefabLink {
    clip: ClipId,
    link: PrefabLink,
    source: ClipSource,
}

impl Command for RestorePrefabLink {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestorePrefabLink(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let Some(clip) = doc.clips.get_mut(self.clip) else {
            return Err(no_clip(self.clip));
        };
        clip.prefab_link = Some(self.link.clone());
        clip.source = self.source.clone();
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(DetachPrefab::new(self.clip))
    }

    fn label(&self) -> &str {
        "Follow prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Deletes a prefab, **baking it into every place it was showing**.
///
/// The arrangement sounds the same afterwards, and every clip that followed it
/// becomes an ordinary clip holding its own copy. The alternative — clips that
/// silently empty — is one press away from blanking eight bars of somebody's
/// song, and is the single worst thing this feature could do.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemovePrefab {
    prefab: PrefabId,
    /// The prefab itself, so a redo puts back the same one under the same id.
    was: Option<Prefab>,
    /// Every clip that was following it, so the inverse can hand each its link
    /// back and empty the copy it was given.
    detached: Vec<ClipId>,
}

impl RemovePrefab {
    pub fn new(prefab: PrefabId) -> Self {
        Self {
            prefab,
            was: None,
            detached: Vec::new(),
        }
    }
}

impl Command for RemovePrefab {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemovePrefab(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.prefabs.contains_key(self.prefab) {
            return Err(CommandError(format!("no prefab {:?}", self.prefab)));
        }
        // Baked before the prefab goes, because after it goes there is nothing
        // left to bake from. A command that cannot do its whole job does
        // nothing: the resolution happens first and into a buffer.
        let following: Vec<ClipId> = doc
            .clips
            .iter()
            .filter(|(_, clip)| {
                clip.prefab_link
                    .as_ref()
                    .is_some_and(|link| link.prefab == self.prefab)
            })
            .map(|(id, _)| id)
            .collect();
        let baked: Vec<(ClipId, ClipSource)> = following
            .iter()
            .filter_map(|id| doc.clip_source(*id).map(|s| (*id, s.into_owned())))
            .collect();

        for (id, source) in baked {
            if let Some(clip) = doc.clips.get_mut(id) {
                clip.prefab_link = None;
                clip.source = source;
            }
        }
        self.detached = following;
        let removed = doc.prefabs.remove(self.prefab);
        if self.was.is_none() {
            self.was = removed;
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.was {
            Some(was) => Box::new(RestorePrefab {
                prefab: self.prefab,
                was: was.clone(),
                detached: self.detached.clone(),
            }),
            None => Box::new(NotApplied::new("deleting a prefab")),
        }
    }

    fn label(&self) -> &str {
        "Delete prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.detached.len() * std::mem::size_of::<ClipId>()
    }
}

/// [`RemovePrefab`]'s inverse.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestorePrefab {
    prefab: PrefabId,
    was: Prefab,
    detached: Vec<ClipId>,
}

impl Command for RestorePrefab {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestorePrefab(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.prefabs.insert_at(self.prefab, self.was.clone()) {
            return Err(CommandError("that prefab id is taken".into()));
        }
        for id in &self.detached {
            let Some(clip) = doc.clips.get_mut(*id) else {
                continue;
            };
            // The link back, and the baked copy emptied again — an instance
            // that kept its copy would be a clip that is a mirror and also a
            // duplicate, which is the state this whole design exists to
            // prevent.
            clip.prefab_link = Some(PrefabLink {
                prefab: self.prefab,
                overrides: Default::default(),
            });
            clip.source = match &clip.source {
                ClipSource::Notes(data) => ClipSource::Notes(NoteData {
                    channel: data.channel,
                    notes: Arena::default(),
                    vocal: None,
                }),
                ClipSource::Automation(data) => ClipSource::Automation(crate::AutomationData {
                    target: data.target.clone(),
                    points: Arena::default(),
                }),
                other => other.clone(),
            };
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemovePrefab::new(self.prefab))
    }

    fn label(&self) -> &str {
        "Restore prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Turns a clip that has been written into a prefab, **in place**.
///
/// The clip keeps its id, its row, its start and its length; what changes is
/// that its notes stop being its own and become the prefab's, and it becomes
/// the first place that prefab is drawn.
///
/// Keeping the id is not a detail. It is what makes this a change to the block
/// you are looking at rather than a block that vanishes and a different one
/// appearing where it was — which matters to the roll (the clip it has open),
/// to the selection, and to every command above this one in the history.
///
/// One command rather than a `Compound`, because the second half needs the
/// first half's answer: the prefab's id does not exist until the prefab does.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MakePrefabFromClip {
    clip: ClipId,
    name: String,
    made: Option<PrefabId>,
}

impl MakePrefabFromClip {
    pub fn new(clip: ClipId, name: impl Into<String>) -> Self {
        Self {
            clip,
            name: name.into(),
            made: None,
        }
    }

    /// The prefab, once this has been applied.
    pub fn prefab(&self) -> Option<PrefabId> {
        self.made
    }
}

impl Command for MakePrefabFromClip {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::MakePrefabFromClip(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        // Everything checked before anything is written: a command that cannot
        // do its whole job does nothing.
        let Some(clip) = doc.clips.get(self.clip) else {
            return Err(no_clip(self.clip));
        };
        if clip.prefab_link.is_some() {
            return Err(CommandError(format!(
                "clip {:?} already follows a prefab",
                self.clip
            )));
        }
        let ClipSource::Notes(data) = &clip.source else {
            return Err(CommandError(
                "only a note clip can become a prefab: an audio clip is a file, and what \
                 would be shared is the file"
                    .into(),
            ));
        };
        let source = ClipSource::Notes(data.clone());
        let emptied = ClipSource::Notes(NoteData {
            channel: data.channel,
            notes: Arena::default(),
            vocal: None,
        });

        let prefab = Prefab {
            name: self.name.clone(),
            base: None,
            source,
            overrides: Default::default(),
        };
        let id = match self.made {
            Some(id) => {
                if !doc.prefabs.insert_at(id, prefab) {
                    return Err(CommandError("that prefab id is taken".into()));
                }
                id
            }
            None => doc.prefabs.insert(prefab),
        };
        if let Some(clip) = doc.clips.get_mut(self.clip) {
            clip.source = emptied;
            clip.prefab_link = Some(PrefabLink {
                prefab: id,
                overrides: Default::default(),
            });
        }
        self.made = Some(id);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.made {
            // Detach first — which bakes the content back into the clip it
            // came from — and only then delete the prefab. The other order
            // would work too (`RemovePrefab` bakes into every place), and this
            // one says what it means.
            Some(id) => Box::new(Compound::new(
                "Undo make prefab",
                vec![
                    Box::new(DetachPrefab::new(self.clip)),
                    Box::new(RemovePrefab::new(id)),
                ],
            )),
            None => Box::new(NotApplied::new("making a prefab from a clip")),
        }
    }

    fn label(&self) -> &str {
        "Make prefab"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len()
    }
}

// --- The song as a whole ------------------------------------------------------

/// Names the project.
///
/// The name is the bundle's label — the folder name wins, and a joiner's copy
/// of a shared song may be "Song (2)" — so the session applies this outside
/// the history and it never crosses a wire (`docs/collab-plan.md` §5.2,
/// §5.6). It is a command all the same, because everything that changes the
/// document is (INVARIANT 9), and before it was one the name was written from
/// four places in the session by hand.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RenameProject {
    name: String,
    previous: Option<String>,
}

impl RenameProject {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            previous: None,
        }
    }
}

impl Command for RenameProject {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RenameProject(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let previous = std::mem::replace(&mut doc.meta.name, self.name.clone());
        self.previous.get_or_insert(previous);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.previous {
            Some(previous) => Box::new(RenameProject::new(previous.clone())),
            None => Box::new(NotApplied::new("naming the project")),
        }
    }

    fn label(&self) -> &str {
        "Rename project"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.name.len()
    }
}

/// Puts a named marker on the timeline.
///
/// Markers are an arena since format 1 so that an edit can name one
/// (`docs/collab-plan.md` §5.2, F9). **No gesture makes one yet**: the
/// arrangement has no marker lane, and these exist so the document's markers
/// have commands before anything can reach them rather than after.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AddMarker {
    marker: crate::Marker,
    made: Option<MarkerId>,
}

impl AddMarker {
    pub fn new(name: impl Into<String>, tick: Tick) -> Self {
        Self {
            marker: crate::Marker {
                name: name.into(),
                tick,
            },
            made: None,
        }
    }

    /// The marker, once this has been applied.
    pub fn id(&self) -> Option<MarkerId> {
        self.made
    }
}

impl Command for AddMarker {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::AddMarker(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        match self.made {
            Some(id) => {
                if !doc.markers.insert_at(id, self.marker.clone()) {
                    return Err(CommandError("that marker id is taken".into()));
                }
            }
            None => self.made = Some(doc.markers.insert(self.marker.clone())),
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match self.made {
            Some(id) => Box::new(RemoveMarker::new(id)),
            None => Box::new(NotApplied::new("adding a marker")),
        }
    }

    fn label(&self) -> &str {
        "Add marker"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>() + self.marker.name.len()
    }
}

/// Takes a marker off the timeline, keeping it for the undo.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoveMarker {
    marker: MarkerId,
    removed: Option<crate::Marker>,
}

impl RemoveMarker {
    pub fn new(marker: MarkerId) -> Self {
        Self {
            marker,
            removed: None,
        }
    }
}

impl Command for RemoveMarker {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RemoveMarker(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let removed = doc
            .markers
            .remove(self.marker)
            .ok_or_else(|| CommandError("no such marker".into()))?;
        self.removed.get_or_insert(removed);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.removed {
            Some(marker) => Box::new(RestoreMarker {
                id: self.marker,
                marker: marker.clone(),
            }),
            None => Box::new(NotApplied::new("deleting a marker")),
        }
    }

    fn label(&self) -> &str {
        "Delete marker"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// [`RemoveMarker`]'s inverse: the marker, back under its own id.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreMarker {
    id: MarkerId,
    marker: crate::Marker,
}

impl Command for RestoreMarker {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreMarker(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        if !doc.markers.insert_at(self.id, self.marker.clone()) {
            return Err(CommandError("that marker id is taken".into()));
        }
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        Box::new(RemoveMarker::new(self.id))
    }

    fn label(&self) -> &str {
        "Restore marker"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

/// Moves where the song keeps some of its files: every reference to a file
/// at `from` now names `to`, with that file's hash and size.
///
/// What collecting a song into its bundle does before it is shared
/// (`docs/collab-plan.md` §7.1, F23): an imported sample referenced by its
/// place on somebody's desktop becomes `assets/<its hash>.wav` inside the
/// bundle, and a soundfont keeps its place but gains its real hash. Every
/// reference follows — an audio clip's, a prefab's, and the ones inside a
/// patch's own body — or a clip plays nothing and a sampler goes silent.
///
/// Like `RenameProject` this is not the song: where a file is kept is each
/// machine's own business. The session applies it outside the history.
///
/// It remembers **every** reference as it was, in the song's own walk order
/// ([`Project::files`]), rather than the reverse of each move: two copies of
/// one sound imported from two places collapse into one collected file, and
/// only the list can tell them apart again.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RelocateAssets {
    moves: Vec<(std::path::PathBuf, std::path::PathBuf, u64, u64)>,
    before: Option<Vec<fontelle_types::AssetRef>>,
}

impl RelocateAssets {
    /// Each move is `(from, to, hash, size)`.
    pub fn new(moves: Vec<(std::path::PathBuf, std::path::PathBuf, u64, u64)>) -> Self {
        Self {
            moves,
            before: None,
        }
    }
}

impl Command for RelocateAssets {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RelocateAssets(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let before = doc.files();
        doc.each_file_mut(|file| {
            if let Some((_, to, hash, size)) = self.moves.iter().find(|m| m.0 == file.path) {
                file.path = to.clone();
                file.content_hash = *hash;
                file.size = *size;
            }
        });
        self.before.get_or_insert(before);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.before {
            Some(files) => Box::new(RestoreAssets {
                files: files.clone(),
                before: None,
            }),
            None => Box::new(NotApplied::new("moving a song's files")),
        }
    }

    fn label(&self) -> &str {
        "Collect files"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.before.as_ref().map_or(0, |files| {
                files.len() * std::mem::size_of::<fontelle_types::AssetRef>()
            })
    }
}

/// [`RelocateAssets`]' inverse: every file reference in the song set back to
/// what it was, reference by reference in the song's walk order.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RestoreAssets {
    files: Vec<fontelle_types::AssetRef>,
    before: Option<Vec<fontelle_types::AssetRef>>,
}

impl Command for RestoreAssets {
    fn to_edit(&self) -> crate::wire::Edit {
        crate::wire::Edit::RestoreAssets(self.clone())
    }

    fn apply(&mut self, doc: &mut Project) -> Result<(), CommandError> {
        let before = doc.files();
        // A song with a different number of files is a different song: put
        // back into it, the list would land on the wrong references.
        if before.len() != self.files.len() {
            return Err(CommandError(
                "the song's files have changed since they were moved".into(),
            ));
        }
        let mut next = self.files.iter();
        doc.each_file_mut(|file| {
            if let Some(was) = next.next() {
                *file = was.clone();
            }
        });
        self.before.get_or_insert(before);
        Ok(())
    }

    fn invert(&self) -> Box<dyn Command> {
        match &self.before {
            Some(files) => Box::new(RestoreAssets {
                files: files.clone(),
                before: None,
            }),
            None => Box::new(NotApplied::new("putting a song's files back")),
        }
    }

    fn label(&self) -> &str {
        "Collect files"
    }

    fn merge_with(&mut self, _next: &dyn Command) -> bool {
        false
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn memory_cost(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.files.len() * std::mem::size_of::<fontelle_types::AssetRef>()
    }
}
