//! The open studio, and everything that has to happen when it changes.
//!
//! `fontelle-app` is the one layer allowed to see the model, the engine and the
//! UI at once, so this is where the three meet: the window asks for an edit,
//! the edit becomes a `Command`, the command goes through `History`, and the
//! result is recompiled and published to the audio thread.
//!
//! Two invariants live or die here:
//!
//! - **INVARIANT 9** — every mutation is a command. There is no `&mut Project`
//!   reachable from the UI; [`Session::edit`] and the channel operations below
//!   are the whole surface.
//! - **INVARIANT 2** — the roll is a view. It sends [`RollEdit`] values and
//!   reads notes back; it never writes.
//!
//! # Two channels to the audio thread, not one
//!
//! Editing notes republishes the **timeline**. Choosing a soundfont, adding a
//! channel or muting one republishes the **graph** — a different thing, through
//! `fontelle_engine::graph_channel`, because the graph owns the instruments and
//! the timeline only points at them. Keeping them apart is what makes drawing a
//! note cost a timeline recompile and nothing else, and it is why adding a
//! channel no longer needs the audio device restarted.

mod study;
mod vocal_files;

use fontelle_model::wire::SingerOffer;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use fontelle_assets::{MidiChannels, import_fsc, import_midi, survey_midi};
use fontelle_engine::{GraphPublisher, TimelinePublisher};
use fontelle_model::{
    AddChannel, AddClip, AddNotes, Arena, Clip, ClipSource, Command, DuplicateClip, FlagTarget,
    History, ImportPart, ImportParts, MoveClip, MoveNotes, Note, NoteData, NumberTarget, Project,
    RemoveClip, RemoveNotes, ResizeNotes, SetFlag, SetNoteProperty, SetNumber,
};
use fontelle_types::{
    ChannelId, ClipId, EventPayload, LaneId, MixerTrackId, NodeId, NoteId, PPQN, Sample, Tick,
    TimedEvent,
};
use fontelle_ui::canvas::{ArrangeEdit, InstrumentView, PresetDevice, RollEdit};
use fontelle_ui::document::{
    ChannelInfo, ClipInfo, ClipKind, Created, CurvePoint, DocumentHost, ExportOptions, ExportRange,
    ExportTail, GhostFilter, GhostNote, JobPoll, JobProgress, LaneInfo, LibraryEntry, MixerStrip,
    PlayMode, RecentProject, StudioHost, UpdateStatus,
};

use crate::bank::{BankFilter, BankRow, FileBank, SoundfontBank, matches_names};
use crate::library::SampleLibrary;
use crate::projects::ProjectLibrary;
use crate::realise::{RealiseOptions, apply_mixer_controls, apply_send_controls, realise};
use crate::settings::Settings;
use crate::updates::Updater;

/// How long a clip a freshly added channel gets, in bars.
const NEW_CLIP_BARS: u32 = 8;

/// And how long a brand-new project is. The same eight: a new project is one
/// empty channel with one clip on it, and the two should agree.
const NEW_PROJECT_BARS: i64 = 8;

/// A bounce with everything it needs from the session already taken: a graph
/// and a timeline of its own, the stretch, and the file to write. So it can
/// run on a thread of its own while the window goes on drawing.
struct Bounce {
    timeline: fontelle_types::CompiledTimeline,
    graph: fontelle_engine::CompiledGraph,
    /// How many frames to render, from the song's zero.
    render_to: i64,
    /// The first frame kept. Rendered from zero and cut, because a note that
    /// starts before the stretch is still ringing inside it.
    from: i64,
    end: BounceEnd,
    /// The fewest frames the file may hold.
    floor: usize,
    path: PathBuf,
    sample_rate: u32,
    /// The vocal tracks' final takes to wait for before rendering, and the
    /// count of phrases sung so far for the progress card — `(done << 32) |
    /// total`, zero while there is nothing to wait for.
    vocals: Option<crate::vocal::VocalRenderPrep>,
    singing: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The leveling Masters in the graph, by insert: with any, the song is
    /// rendered twice — once to measure it, once at the one gain that
    /// measure sets (Ty, 2026-11-13: *"raise the average of the song until
    /// the average loudness is right"*). Each tap holds its measure after.
    masters: Vec<MasterInsert>,
    /// Only the measuring pass: no file.
    measure_only: bool,
}

/// One leveling Master insert in a render: where it is, its tap, and the
/// loudness it aims at.
#[derive(Clone)]
struct MasterInsert {
    key: (MixerTrackId, usize),
    tap: std::sync::Arc<fontelle_engine::MasterTap>,
    target: f32,
}

/// How far from its target a levelled render may come out before the
/// ceiling's take-back is made up and it is rendered once more, in LU.
const LEVEL_TOLERANCE_LU: f32 = 0.3;

/// Where a bounce's file ends.
enum BounceEnd {
    /// At the last sound after this frame, plus a breath — an export keeping
    /// its tail.
    Tail(i64),
    /// At this frame.
    At(i64),
}

/// What happens on the session's thread once a bounce's file is written.
/// The offer of Compatible plugin graphics' three answers, the one Enter
/// presses first and the one Escape presses last.
const GRAPHICS_TURN_ON: &str = "Turn on and restart";
/// The card a session somebody else ended leaves: save the copy, or carry
/// on with it as it is.
const SESSION_SAVE: &str = "Save";
const SESSION_KEEP_WORKING: &str = "Keep working";
/// The beta invitation's two answers; the second is what Enter and Escape
/// both press.
const BETA_INVITE_YES: &str = "Turn on beta updates";
const BETA_INVITE_NO: &str = "No thanks";
/// The host's card when somebody asks to join (*Ask before letting people
/// in*), in the order the card draws them: the last, Turn away, is what
/// Escape answers — the one that lets nobody in.
const KNOCK_ANSWERS: [&str; 3] = ["Let in", "Block", "Turn away"];
const GRAPHICS_NEVER: &str = "Don't ask again";
const GRAPHICS_NOT_NOW: &str = "Not now";

enum AfterBounce {
    /// An export: say where it went.
    Export,
    /// A row render: import the take onto a new row under row `index`,
    /// named after `name`. `before` is the rows there were, so the new one
    /// can be told from them.
    Row {
        index: usize,
        at: Sample,
        name: String,
        before: Vec<LaneId>,
    },
    /// A vocal track's render: a freeze, or a selection onto its row.
    Vocal(vocal_files::VocalAfter),
    /// The song measured for its Masters: keep the measures.
    Measure,
}

impl Bounce {
    /// How many times it may render the song: a measure is two passes, a
    /// levelled export up to three (see `run`).
    fn passes(&self) -> i64 {
        if self.masters.is_empty() {
            1
        } else if self.measure_only {
            2
        } else {
            3
        }
    }

    /// Renders and writes the file, telling `progress` the frames done.
    /// Returns how many samples clipped.
    fn run(mut self, progress: &mut dyn FnMut(i64)) -> Result<usize, String> {
        // An export of a song that sings waits for every phrase's final
        // take: a preview is for hearing an edit soon, not for a file.
        if let Some(vocals) = self.vocals.take() {
            let singing = std::sync::Arc::clone(&self.singing);
            vocals.wait_and_publish(&mut |done, total| {
                singing.store(
                    ((done as u64) << 32) | total as u64,
                    std::sync::atomic::Ordering::Relaxed,
                );
            })?;
        }
        // Leveling (Ty, 2026-11-13: *"raise the average of the song until
        // the average loudness is right"*): first the whole song through
        // at unity, measured as it is; then at the one gain that puts its
        // average on the target; and when the ceiling took enough of that
        // gain back to leave it short, once more with the shortfall made up
        // (up to `MAX_LOSS_MAKEUP_DB`). Each tap holds its final measure.
        let mut done = 0;
        let mut kept = None;
        if !self.masters.is_empty() {
            for master in &self.masters {
                master.tap.set_measuring(true);
            }
            crate::render_offline_reporting(
                &self.timeline,
                &mut self.graph,
                self.render_to,
                progress,
            );
            done += self.render_to;
            let mut any = false;
            for master in &self.masters {
                master.tap.set_measuring(false);
                let song = master.tap.song().map(|song| fontelle_types::MasterSong {
                    lufs: song.lufs,
                    loss_db: 0.0,
                });
                any |= song.is_some();
                master.tap.hold_song(song);
            }
            if any {
                for master in &self.masters {
                    master.tap.song_meter().clear();
                }
                self.graph.reset();
                let at = done;
                let rendered = crate::render_offline_reporting(
                    &self.timeline,
                    &mut self.graph,
                    self.render_to,
                    &mut |frames| progress(at + frames),
                );
                done += self.render_to;
                let mut short = false;
                for master in &self.masters {
                    let (Some(song), Some(out)) = (
                        master.tap.held_song(),
                        master.tap.song_meter().output_integrated(),
                    ) else {
                        continue;
                    };
                    // What came out, at the gain it was given.
                    let gain = master.target - song.lufs;
                    let shortfall = master.target - (out + gain);
                    if shortfall > LEVEL_TOLERANCE_LU {
                        short = true;
                        master.tap.hold_song(Some(fontelle_types::MasterSong {
                            loss_db: shortfall.min(fontelle_fx::MAX_LOSS_MAKEUP_DB),
                            ..song
                        }));
                    }
                }
                if short && !self.measure_only {
                    self.graph.reset();
                    let at = done;
                    kept = Some(crate::render_offline_reporting(
                        &self.timeline,
                        &mut self.graph,
                        self.render_to,
                        &mut |frames| progress(at + frames),
                    ));
                } else {
                    kept = Some(rendered);
                }
            }
            if self.measure_only {
                return Ok(0);
            }
            if kept.is_none() {
                self.graph.reset();
            }
        }
        let rendered = match kept {
            Some(rendered) => rendered,
            None => {
                let at = done;
                crate::render_offline_reporting(
                    &self.timeline,
                    &mut self.graph,
                    self.render_to,
                    &mut |frames| progress(at + frames),
                )
            }
        };
        let from = self.from.max(0) as usize;
        // Interleaved stereo, so a frame is two samples.
        let end = match self.end {
            BounceEnd::Tail(to) => crate::tail_end(&rendered, to as usize, self.sample_rate),
            BounceEnd::At(to) => to.max(0) as usize,
        }
        .max(from + self.floor)
        .min(rendered.len() / 2);
        let audio =
            &rendered[(from * 2).min(rendered.len())..(end * 2).max(from * 2).min(rendered.len())];
        crate::write_wav16(&self.path, audio, 2, self.sample_rate)
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// A bounce on its thread — see [`Session::poll_job`].
struct RunningJob {
    label: String,
    total: i64,
    done: std::sync::Arc<std::sync::atomic::AtomicI64>,
    path: PathBuf,
    then: AfterBounce,
    worker: std::thread::JoinHandle<Result<usize, String>>,
    /// The bounce's vocal count — see `Bounce::singing`.
    singing: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Its Masters, whose measures are kept once it is done.
    masters: Vec<MasterInsert>,
}

/// The rows a **Render selected lanes to audio** has still to bounce, run one
/// job at a time through [`Session::poll_job`].
///
/// Ty, 2026-12-11: *"right clicking a track while multi selecting a new
/// option [should] appear instead of just rendering one track to audio like
/// right now ... render selected tracks to audio."* Kept by [`LaneId`], not
/// by index: every render puts a new row under its own, which moves the
/// indices of every row below it.
struct RowQueue {
    /// Still to start, top first.
    lanes: std::collections::VecDeque<LaneId>,
    span: Option<(Tick, Tick)>,
    /// How many there were, for the bar's "2 of 3".
    total: usize,
    /// The name of the row whose job is running, for a skip's line.
    current: String,
    rendered: usize,
    /// Rows that did not render, by name, with why.
    skipped: Vec<(String, String)>,
}

/// What a render of several rows says when it is done — or, when none of them
/// rendered, why.
fn rows_said(rendered: usize, skipped: &[(String, String)]) -> Result<String, String> {
    if rendered == 0 {
        return Err(skipped
            .iter()
            .map(|(_, why)| why.clone())
            .find(|why| !why.contains("nothing"))
            .unwrap_or_else(|| "there is nothing on those rows to render".to_string()));
    }
    let mut said = if rendered == 1 {
        "Rendered 1 row to audio".to_string()
    } else {
        format!("Rendered {rendered} rows to audio")
    };
    if !skipped.is_empty() {
        let list: Vec<String> = skipped
            .iter()
            .map(|(name, why)| {
                if why.contains("nothing") {
                    format!("{name} (nothing on it)")
                } else {
                    format!("{name} ({why})")
                }
            })
            .collect();
        said.push_str(&format!(" \u{2014} skipped {}", list.join(", ")));
    }
    Ok(said)
}

/// `<stem>.wav` in `renders`, or `<stem> 2.wav` and so on when that is taken.
///
/// Bouncing twice to compare them is the ordinary thing to do, and a render
/// that silently replaced the one you were comparing against would be the
/// worst possible moment to find that out.
fn free_render_path(renders: &Path, stem: &str) -> PathBuf {
    let taken: Vec<String> = std::fs::read_dir(renders)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            Path::new(&e.file_name())
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .collect();
    let stem = crate::unique_name(stem, &taken.iter().map(String::as_str).collect::<Vec<_>>());
    renders.join(format!("{stem}.wav"))
}

/// How much silence a bounce keeps past the last note, so its release is not
/// cut off mid-ring. Two bars, which covers a long pad at a slow tempo.
const RELEASE_TAIL: Tick = PPQN * 8;

/// The most an export renders on past the end of its stretch when the
/// tail is kept, in seconds — long enough for any reverb or delay somebody
/// would keep, and the render is trimmed back to where the sound actually
/// stops (`fontelle_app::tail_end`), so this is a ceiling, not a length.
const EXPORT_TAIL_MAX_S: i64 = 12;

/// The voice context every audition carries.
///
/// The same one live MIDI uses, and deliberately not a clip's: a sequenced
/// note-off must never cut a note the *player* is holding, whether the player
/// is a keyboard or a mouse (TDD §11.4).
const AUDITION_VOICE_CONTEXT: u32 = u32::MAX;

/// How long a plugin's own window has to have been still before what it
/// changed is sent to everybody sharing the song — a knob dragged in it is one
/// edit, not one a frame.
pub const PLUGIN_WINDOW_QUIET: std::time::Duration = std::time::Duration::from_millis(400);

/// How long an input that would not open waits before it is tried again.
///
/// Long enough that a device that is really gone is not probed at frame
/// rate (`pw-dump` on PipeWire, a walk of every ALSA card without it); short
/// enough that one that was busy, suspended, or plugged in a moment after
/// the project opened starts working without anybody touching the menu.
pub const INPUT_RETRY: std::time::Duration = std::time::Duration::from_secs(3);

/// An input that would not open, and when it was last tried. See
/// [`Session::sync_audio_input`].
#[derive(Debug, Clone)]
pub struct InputFailure {
    pub name: String,
    pub tried: std::time::Instant,
}

impl InputFailure {
    /// Whether it is time to try the device again.
    pub fn due(&self, now: std::time::Instant, after: std::time::Duration) -> bool {
        now.duration_since(self.tried) >= after
    }
}

/// How soon a plugin silenced again after being opened again for it is left
/// silenced — see `Session::deal_with_silenced`.
const SILENCED_AGAIN: std::time::Duration = std::time::Duration::from_secs(10);

/// What sends one install ping: the body in, the status or why none out.
pub type PingSender = std::sync::Arc<dyn Fn(&str) -> Result<u16, String> + Send + Sync>;

pub struct Session {
    project: Project,
    history: History,
    library: SampleLibrary,
    channel_nodes: HashMap<ChannelId, NodeId>,
    /// Every automatable parameter in the running graph, by its address, and
    /// the node that owns it — see [`crate::Realised::param_nodes`].
    ///
    /// Kept beside `channel_nodes` and for the same reason: the timeline is
    /// recompiled on every edit, and both maps are what turns a document into
    /// events addressed at the right nodes. Replaced whenever the graph is.
    param_nodes: HashMap<fontelle_types::ParamAddress, NodeId>,
    /// Which node plays the audio clips routed to each mixer track — see
    /// [`crate::Realised::audio_nodes`]. Beside the two above and replaced with
    /// them, for the same reason.
    audio_nodes: HashMap<Option<MixerTrackId>, NodeId>,
    /// What the record button records (TDD §14.7, §15.4) — see
    /// `fontelle_ui::transport::RecordMode`. Window state rather than
    /// document state: which kind of thing you are about to capture is no more
    /// part of a song than which tool is selected is.
    record_mode: fontelle_ui::transport::RecordMode,
    /// The last formula applied to each layer's table (§4.3), for the
    /// prompt to seed with. Window state: a formula is how a frame was
    /// made, not what it is.
    wavetable_formulas: HashMap<usize, String>,
    /// The audio-input ring, while a capture stream is open, and what the
    /// device opened at. `None` is a session with no microphone attached,
    /// which is nearly all of them.
    input: Option<fontelle_engine::InputReader>,
    /// The take as it accumulates, drained off the ring by `pump`.
    input_take: fontelle_engine::InputCapture,
    input_rate: u32,
    /// The device the capture stream belongs to. Kept because dropping it
    /// closes the stream, and a stream closed the moment it was opened is a
    /// microphone that records nothing with no error anywhere.
    input_device: Option<fontelle_engine::AudioDevice>,
    /// Which input is open, and for which track — so `sync_audio_input` can
    /// tell "nothing changed" from "a different microphone" without asking the
    /// operating system once a frame.
    input_open: Option<(MixerTrackId, String)>,
    /// The last input that would not open, and when it was tried — so it is
    /// not retried on every frame, and *is* retried after
    /// [`INPUT_RETRY`], because a device that is busy, suspended or not
    /// plugged in yet is not a device that is gone. Cleared the moment the
    /// answer to "which input" changes, and by [`adopt`](Self::adopt).
    input_failed: Option<InputFailure>,
    /// How long a failed input waits before it is tried again. The constant,
    /// except in a test that cannot wait three seconds.
    input_retry: std::time::Duration,
    /// Whether what the ring delivers is being **kept**.
    ///
    /// The stream is open whenever a track names an input, because that is
    /// what monitoring is — but a take only accumulates while record is
    /// armed. Without this a microphone left plugged in would grow a take for
    /// as long as the window stayed open.
    capturing: bool,
    /// The ring that carries the input into the graph, and the node that plays
    /// it (TDD §15.4). `None` in every offline session — a bounce and a test
    /// have no microphone and no speakers.
    monitor: Option<std::sync::Arc<fontelle_engine::InputMonitor>>,
    /// The live end of every mixer track's fader and meter, as the graph that
    /// is currently playing sees them.
    ///
    /// Replaced wholesale by [`Session::rebuild_graph`], because the graph that
    /// owned the old set has been handed back to be freed. Between rebuilds
    /// this is how a fader is *heard* — see `fontelle_engine::TrackControls`
    /// for why writing the document alone is not enough.
    track_controls: HashMap<MixerTrackId, std::sync::Arc<fontelle_engine::TrackControls>>,
    /// One voice meter per channel — how many notes each instrument is
    /// actually playing (`docs/flopsynth-plan.md` §11, phase 6).
    ///
    /// Re-taken on every rebuild, like `track_controls`: a meter belongs to
    /// the node that writes it, and one left over from a graph that no longer
    /// exists would report a count that never moves.
    voice_meters: HashMap<ChannelId, std::sync::Arc<fontelle_engine::VoiceMeter>>,
    /// The live end of every insert in the running graph, keyed as the panel
    /// addresses one — see [`crate::Realised::effect_controls`]. Replaced
    /// wholesale on a rebuild, because a triple buffer's two ends cannot be
    /// re-paired; the document is the source of truth either way.
    effect_controls: HashMap<(MixerTrackId, usize), fontelle_engine::EffectControls>,
    /// One analyser tap per insert. **Kept across a rebuild** — see
    /// [`crate::Realised::spectrum_taps`].
    spectrum_taps: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::SpectrumTap>>,
    /// [`crate::Realised::scope_taps`].
    scope_taps: HashMap<ChannelId, std::sync::Arc<fontelle_engine::SpectrumTap>>,
    /// The pitch traces the corrector's windows read, kept across a rebuild
    /// for the same reason (`docs/tune-plan.md` §7.3).
    tune_taps: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::TuneTap>>,
    /// How the open DisgustingBeat's picture is being drawn on: which tool,
    /// what the drawing snaps to, how far the value axis reaches.
    ///
    /// Window state rather than the document's — a tool is how a picture is
    /// *looked at*, the rule `WaveTool` set — and on the session rather than
    /// in the window because it should survive closing and reopening the
    /// window inside one sitting.
    disgusting_beat_tool: fontelle_ui::canvas::DisgustingBeatTool,
    disgusting_beat_snap: fontelle_ui::canvas::DisgustingBeatSnap,
    disgusting_beat_zoom: f32,
    /// Which point has its shape menu open, if any — window state, like the
    /// tool beside it.
    disgusting_beat_menu: Option<fontelle_ui::canvas::DisgustingBeatMenu>,
    /// One memory picture per DisgustingBeat insert —
    /// `docs/disgusting-beat-plan.md` §7.2.
    disgusting_beat_taps:
        HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::DisgustingBeatTap>>,
    /// Each Master insert's reading, for its window's loudness strip.
    master_taps: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::MasterTap>>,
    /// Every Analyze Musically insert's capture, kept across rebuilds — see
    /// [`Session::analyze_capture`].
    analyze_captures:
        HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::AnalyzeCapture>>,
    /// And the writing end of each one's curves, which is what an edit
    /// publishes down so that a drag is heard before the next rebuild.
    disgusting_beat_controls:
        HashMap<(MixerTrackId, usize), fontelle_engine::DisgustingBeatControls>,
    /// Every plugin somebody else wrote that this session has open (TDD §8.4).
    ///
    /// **Kept across a rebuild**, and that is the whole reason it is a field
    /// rather than something `realise` makes: a plugin may be activated once,
    /// and the graph is rebuilt whenever anything structural changes. See
    /// [`crate::PluginRack`].
    plugins: crate::PluginRack,
    /// Whether the plugins a project names have been hosted since it was
    /// opened. The window's first graph is built before this session exists
    /// and without a rack, so a project that names a plugin has to be
    /// rebuilt once, on the first pump — after every builder has run and the
    /// settings' plugin folders are known. See [`Session::pump`].
    plugins_hosted: bool,
    /// What Discord is told, from a thread of its own; told the settings and
    /// the transport every [`Session::pump`].
    discord: crate::discord::DiscordPresence,
    /// Settings ▸ Appearance ▸ *Edit this theme…* was pressed and the window
    /// has not opened its editor yet.
    theme_editor_requested: bool,
    /// The transform behind the EQ's graph, and the scratch it reads into.
    ///
    /// One of each rather than one per insert: only one EQ window is open at a
    /// time, and an analyser holds a few kilobytes of window and scratch that
    /// would otherwise be allocated per insert and used by none of them.
    analyser: fontelle_dsp::SpectrumAnalyser,
    spectrum_scratch: Vec<f32>,
    /// The automation clip last opened from the arrangement, so its block can
    /// be marked as the one in hand.
    ///
    /// Session state, not document state: which clip you are looking at is not
    /// something a project sent to somebody else should arrive with, for the
    /// same reason the piano roll's open clip is not saved.
    automation_clip: Option<fontelle_types::ClipId>,
    /// The prefab picked out of the prefab list, when the roll is editing one
    /// rather than a clip on the arrangement (TDD §10.5).
    ///
    /// > *"you could also edit it just by selecting the prefab in the prefab
    /// > menu and then selecting the instrument you want to edit in the prefab
    /// > clip and then just editing the piano roll of it."*
    ///
    /// Session state like `automation_clip` and for the same reason: where you
    /// were looking is not something a project sent to somebody else should
    /// arrive with. Read only through [`note_target`](Session::note_target).
    prefab: Option<fontelle_types::PrefabId>,
    /// Which of the left-hand panel's two lists is showing. Session state, as
    /// above.
    rack_tab: fontelle_ui::document::RackTab,
    /// The live end of every send, keyed the way `realise` keys it. Kept for
    /// the reason `track_controls` is: a send level is dragged, and a drag has
    /// to be audible before the mouse comes up.
    send_controls: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::SendControls>>,
    /// What each automated parameter is *called*, by address.
    ///
    /// The caption is the panel's — "Master — band1.gain" is a sentence only
    /// the side holding the strip names can write — and the document stores
    /// only the address. This is where the two are put back together for the
    /// arrangement's blocks and lane headers. Session state, not the
    /// document's: it is re-derivable, and a file is not the place for a
    /// window's wording.
    automation_names: HashMap<fontelle_types::ParamAddress, String>,
    /// Which mixer strip the track-options column is about.
    ///
    /// The mixer's own selection, kept apart from `selected` — several
    /// channels may share one track (§13.1), so "the selected channel" does
    /// not name a strip.
    selected_track: usize,
    /// Where live MIDI is pointed — the selected channel's node. See
    /// [`Session::with_live_target`].
    live_target: Option<std::sync::Arc<fontelle_midi::LiveTarget>>,
    /// The cell every open MIDI device reads its input settings out of
    /// (TDD §14.3), when there is a hub to read it. `None` on every offline
    /// path — the settings are still edited and still written down, there is
    /// simply no keyboard listening.
    live_input: Option<std::sync::Arc<fontelle_midi::LiveMapping>>,
    /// The keys every open MIDI device is holding down, for the roll to light
    /// (TDD §14.1). `None` on every offline path, which has no keyboard to
    /// light — see [`Session::with_live_keys`].
    live_keys: Option<std::sync::Arc<fontelle_midi::LiveKeys>>,
    /// How many dropped notes the status line has already been told about
    /// (`live_input_notice`).
    ignored_notes_said: u64,
    /// The metronome the running graph is playing through. Kept across a
    /// rebuild — choosing a soundfont with the click on must not turn it off.
    metronome: Option<std::sync::Arc<fontelle_engine::Metronome>>,
    /// The master meter the transport bar reads. Kept across a rebuild for
    /// the same reason — see `with_master_meter`.
    master_meter: Option<std::sync::Arc<fontelle_engine::MasterMeter>>,
    /// Where live input is mirrored while the transport is recording, and what
    /// has been mirrored so far.
    ///
    /// Drained in [`pump`](StudioHost::pump) rather than at the end: the ring
    /// is bounded, and a take longer than it holds would otherwise lose its
    /// beginning. `take` is the whole performance, and it is emptied when a
    /// take is kept or thrown away.
    capture: Option<fontelle_engine::CaptureReader>,
    take: Vec<TimedEvent>,
    publisher: TimelinePublisher,
    /// The other half of the pair — see this module's own documentation.
    graphs: Option<GraphPublisher>,
    /// The transport the window is driving, when there is one.
    ///
    /// Held so the **time selection** can reach it: a loop is document state
    /// in ticks (§6.3) and the RT thread needs samples, and the conversion
    /// has to happen here because only this side has the tempo map. `None` on
    /// every offline path, where a loop is still edited and saved and there
    /// is simply nothing playing.
    transport: Option<std::sync::Arc<fontelle_engine::Transport>>,
    /// What pressing play plays. Session state, not the document's: it is how
    /// you are listening, not what the song is.
    play_mode: PlayMode,
    /// The tempo map the song actually plays by — the document's own, bent by
    /// whatever automation aims at the tempo (§12.3).
    ///
    /// Cached rather than derived per call, because **every** tick-to-sample
    /// conversion in the window goes through it — the playhead, both rulers,
    /// a loop range — and building it walks every clip in the project.
    /// Rebuilt in [`Session::republish`], which is the one thing every
    /// command already goes through.
    effective_tempo: fontelle_model::TempoMap,
    options: RealiseOptions,
    /// The clip the piano roll is showing, and the channel it belongs to.
    clip: ClipId,
    selected: usize,
    bundle: Option<PathBuf>,
    dirty: bool,
    /// Where a song never saved is backed up — see [`Session::autosave`].
    /// `None` keeps no such backup (a test, a bounce).
    untitled_backup: Option<PathBuf>,
    /// What the start menu offers back after a run that did not end
    /// cleanly — see [`crate::crashlog::recovery`]. Offered once.
    recovery: Option<crate::crashlog::Recovery>,
    /// The plugin the last run's crash report named, and the song it was
    /// in (`None` for a song never saved): held back, once, the next time
    /// that song opens — see [`Session::with_held_back`].
    hold_back_once: Option<(Option<PathBuf>, fontelle_types::PluginKey)>,
    /// When each slot's plugin was last opened again for playing what was not
    /// a number — see [`Session::deal_with_silenced`].
    silenced_reopened: HashMap<crate::PluginSlot, std::time::Instant>,
    /// The shared session this studio is in, hosting or joined
    /// (`docs/collab-plan.md`) — `None`, and nothing opened, until *Share* or
    /// *Join* is pressed.
    collab: Option<crate::collab::Collab>,
    /// A share the relay has not answered yet: registering a lobby waits on
    /// it for up to seconds, so it happens on a thread and lands here
    /// (`docs/collab-plan.md` §10.1).
    sharing: Option<std::sync::mpsc::Receiver<RelayAnswer>>,
    /// What the network calls to wake the window (F48), handed to every
    /// session's transport.
    wake: Option<fontelle_net::Wake>,
    /// Whether the window has been told why the last session ended.
    told_end: bool,
    /// The card a session somebody else ended leaves until it is answered:
    /// its lines, and whether it offers a save.
    end_card: Option<(Vec<String>, bool)>,
    /// What the session's own plumbing has to say, beside the collaboration's
    /// notices — a share the relay refused.
    session_notices: Vec<String>,
    /// The bounce running beside the window, if one is — see
    /// [`Session::poll_job`].
    job: Option<RunningJob>,
    /// The rows a render of a selection has still to do, while one runs.
    row_queue: Option<RowQueue>,
    /// **Analyze Musically**'s job (`docs/analyze-musically-plan.md`
    /// §3.10): its own slot, so an analysis never waits on a bounce or holds
    /// one up.
    analysis: Option<crate::analyze::OpenAnalysis>,
    /// The cache key of each span analysed this session, so a reopen reads
    /// the cache without hashing the audio again.
    analysis_keys: HashMap<(fontelle_types::AssetId, i64, i64), String>,
    /// Analyze Musically's preview player (plan §3.10): shared with a node
    /// on the master of every graph built, so a rebuild neither silences it
    /// nor moves its playhead.
    study_player: std::sync::Arc<fontelle_engine::StudyPlayer>,
    /// The vocal tracks: engines, phrases, the scheduler singing them and
    /// the players the graph reads (`crate::vocal`).
    vocal: crate::vocal::VocalSession,
    /// Notes an engine's window asked to have selected, for the roll.
    vocal_select: Option<Vec<NoteId>>,
    /// What the next bounce waits for before it renders: the vocal tracks'
    /// final takes. Set by `realise_for_render`, taken by the bounce.
    render_vocals: Option<crate::vocal::VocalRenderPrep>,
    /// What it plays for the clip open in the window.
    preview: Option<crate::analyze::Preview>,
    /// What the Analyze Musically window is open on (`session/study.rs`).
    analysis_target: Option<study::StudyTarget>,
    /// A study's render running off the window's thread (plan §3.7).
    render_job: Option<study::RenderJob>,
    /// The open study's recorder: an insert's capture or an input device.
    recorder: Option<study::Recorder>,
    /// "Listen to what's removed".
    listen_removed: bool,
    /// Take files written this session, deleted once nothing names them.
    take_files: Vec<PathBuf>,
    /// The Slice page's keyboard preview, for the last cuts asked about.
    slice_keys_memo: Option<(
        Vec<i64>,
        fontelle_ui::canvas::AnalyzeSliceLayout,
        Vec<fontelle_ui::canvas::AnalyzeSliceKey>,
    )>,
    /// A second reader of the open input device (§5 R4), for a study
    /// recording from the microphone a track already has open.
    input_tap: Option<fontelle_engine::InputTap>,
    /// Each take's waveform for the Record page, made once.
    take_peaks: std::cell::RefCell<HashMap<fontelle_types::AssetId, study::Peaks>>,
    /// The SoundFont suite's pictures of each recording (#64), worked out
    /// the first time the window shows one and kept: the view is rebuilt
    /// every frame. A sample's audio never changes under its id.
    suite_pictures: std::cell::RefCell<crate::suite::Pictures>,
    /// Bumped whenever anything the window's panels draw has changed. The
    /// window re-reads its lists on a change and not once a frame.
    revision: u64,

    // --- the soundfont bank (TDD §17.5) ---
    settings: Settings,
    /// Every preset on this machine: the factory tree in the binary and the
    /// user's own folder (`docs/flopsynth-plan.md` §P.4).
    ///
    /// On the session rather than beside it because the `*` rule needs it
    /// (§P.6): whether a device is dirty is *recognised* by comparing its
    /// state against the bank's copy of the file it came from, and that
    /// comparison happens wherever a bar is drawn.
    preset_bank: crate::preset_bank::PresetBank,
    /// Which device's presets the browser's Presets tab is showing (§P.8).
    ///
    /// The tab is the Sounds tab's shape with a different list in it: devices
    /// above, that device's presets below. This is the "open file".
    preset_device_open: Option<fontelle_types::DeviceKind>,
    /// Which insert has a window open, as the *window* knows it.
    ///
    /// Told rather than worked out, because which one is open is a fact about
    /// the window and not about the document — and the browser needs it: an
    /// effect preset clicked in the Presets tab lands in the insert you are
    /// looking at, and is refused when you are not looking at one (§P.8).
    open_insert: Option<(usize, usize)>,
    /// Where the settings are read from and written back to. `None` is the
    /// user's own config directory; a path is how a test keeps its hands off
    /// it, which is not a nicety — the first run of this crate's own studio
    /// tests wrote a soundfont folder in `/tmp` into the developer's real
    /// `~/.config/fontelle/settings.json`.
    settings_path: Option<PathBuf>,
    /// Where pressed links go instead of the browser — a test's, which must
    /// not open one. `None`, the browser.
    links_to: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
    /// This install's key pair for shared songs (`collab::identity`): read
    /// from beside the settings file, made there the first time; with no
    /// settings file, made for this session alone. `None` until first asked.
    identity: Option<crate::collab::Identity>,
    /// The password a share is to start with, typed before the relay has
    /// answered with a code. Never written anywhere.
    share_password: Option<String>,
    /// The look the window wears, from the theme library (`themes.rs`), and a
    /// count the window watches to know it changed.
    theme: fontelle_ui::Theme,
    theme_revision: u64,
    /// Whether the desktop asks for less motion (`desktop::reduce_motion`),
    /// read once at launch: with Effects never chosen, it starts the
    /// backdrops Still.
    reduce_motion: bool,
    /// Mesa's EGL vendor file, looked for once: without it the Compatible
    /// plugin graphics row says why it cannot be turned on.
    mesa_egl: Option<PathBuf>,
    /// The plugin whose window was just refused, while the offer to turn on
    /// Compatible plugin graphics is up (`settings::offer_compatible_graphics`).
    graphics_offer: Option<String>,
    /// Whether that offer has been made this session: "Not now" is until
    /// the next one.
    graphics_asked: bool,
    /// "Turn on and restart" was answered, and the window has not yet taken
    /// it (`StudioHost::take_restart_request`).
    restart_request: bool,
    /// Whether this launch is a newer version's first (`note_version`): the
    /// start menu says *Updated to* (hub card 0620).
    just_updated: bool,
    /// The settings rows that update added (`SettingRow::since`), for the
    /// window's offer to set them up. Empty unless `just_updated`.
    new_rows: Vec<crate::settings::SettingRow>,
    /// What sends the install ping — `curl`, given by `main`
    /// ([`with_ping_sender`](Session::with_ping_sender)). `None` sends
    /// nothing, so no test can count itself as an install.
    ping_sender: Option<PingSender>,
    /// How long after the notice the first launch's ping goes (hub card
    /// 0645: about a minute, or when the start menu is left).
    ping_grace: std::time::Duration,
    /// When this run's ping is due, once the notice has been said in it.
    ping_due_at: Option<std::time::Instant>,
    /// This run's first ping has been started: once a run is all it gets.
    /// Later sends that day carry only §9's news (`usage`).
    ping_started: bool,
    /// How far the person has got, for the ping (hub card 0646, §9).
    usage: crate::install_ping::Usage,
    /// The history's generation the last own edit was counted at.
    usage_generation: u64,
    /// A ping's thread is running: one request at a time.
    ping_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A send was refused (400 or 429): no more this run (§2).
    ping_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The bank's previews (§5.2): what *sounds like* answers from, read
    /// from beside the settings and filled by a worker the first time the
    /// Presets page asks. `preview_jobs` is the worker's channel while it
    /// runs; drained by `pump`, and the index saved when it is done.
    /// Behind a `RefCell`, like the bank's cache: the view is built from
    /// `&self`, and the first Presets page is what starts the worker.
    preview_index: std::cell::RefCell<crate::preview_index::PreviewIndex>,
    #[allow(clippy::type_complexity)]
    preview_jobs: std::cell::RefCell<
        Option<std::sync::mpsc::Receiver<(String, u64, fontelle_core::preview::Preview)>>,
    >,
    previews_started: std::cell::Cell<bool>,
    /// The last reversible settings action, kept so a toast's "Undo" can put it
    /// back: which plugin folder was removed, and from where in the list.
    settings_undo: Option<(usize, PathBuf)>,
    /// A note the last settings press left for the window to show as a transient
    /// banner, and whether it can be undone. Taken by `take_settings_toast`.
    settings_toast: Option<(String, bool)>,
    /// The output stream the studio plays through, shared with `main`, which
    /// stops it at exit. `None` in every offline session. Settings changes
    /// it while it plays — see [`Session::apply_audio_output`].
    output: Option<std::sync::Arc<std::sync::Mutex<fontelle_engine::AudioOutput>>>,
    /// The backends there are and the chosen one's devices, listed the first
    /// time the settings page asks and again when the backend changes: a
    /// device list asks every device, which is not something to do a frame.
    output_lists: std::cell::RefCell<Option<OutputLists>>,
    /// Whether the dropouts have been pointed out this run — once, and not
    /// again until the count is reset.
    dropouts_said: bool,
    /// The dropout counts last written to the log, and when: a line when
    /// they move, no more than every few seconds, so a bug report says
    /// whose clicks they were and when.
    audio_logged: (u64, u64, Option<std::time::Instant>),
    /// The folder the Import tab is browsing, and what is in it.
    ///
    /// One bank rather than two, rebuilt when the kind changes: only one of
    /// them is ever on screen, and two would mean two folder walks on every
    /// launch for a tab most sessions never open.
    import_bank: FileBank,
    /// Which kind the Import tab is showing.
    import_kind: fontelle_types::FolderKind,
    /// The row a sound that names no row of its own arrives on — the middle
    /// of the arrangement's screen, kept current by the window
    /// (`StudioHost::set_arrival_row`).
    arrival_row: usize,
    /// The lane the arrangement has selected — a click on its header — by
    /// id, so it follows the row through moves and is gone with it. New
    /// material with no row of its own lands here (`Landing::Arrival`).
    selected_lane: Option<fontelle_types::LaneId>,
    /// Lane-style's upkeep is due: a local edit landed, at this history
    /// generation and this moment, and the lanes have not been looked at
    /// since (`settle_lanes`).
    lanes_unsettled: Option<(u64, std::time::Instant)>,
    /// How many times the graph has been built — what a burst of somebody
    /// else's edits costs a shared song (`graph_builds`).
    graph_builds: u64,
    /// The plugins a shared song uses that are not installed here and have
    /// been said — `None` until the song's first look (F91).
    missing_plugins_said: Option<std::collections::BTreeSet<String>>,
    /// The singers this host last said its song uses, by engine and voice
    /// (F93): offered again only when that changes.
    singers_said: Option<Vec<(String, String)>>,
    /// A sent singer waiting on the person: its terms, and a yes or no.
    singer_question: Option<fontelle_model::wire::SingerNeed>,
    /// Sent singers asked about here, by hash: asked once.
    singers_answered: std::collections::BTreeSet<u64>,
    /// The question a stray clip raised in lane-style, while it stands.
    lane_question: Option<fontelle_model::LaneConflict>,
    /// The stray clips already known about — asked of, or there when the
    /// song was switched over — so each is asked about once.
    known_conflicts: Vec<ClipId>,
    /// A new song was made with no routing chosen for new songs yet: the
    /// first-song question is up (`docs/ux-routing-and-learning-plan.md` §1).
    routing_question: bool,
    /// The length of each sound the window has asked about while it was in
    /// the air (`StudioHost::sound_footprint`): frames and rate, by path, so
    /// a drag that crosses forty bars reads the header once.
    sound_lengths: std::collections::HashMap<PathBuf, Option<(u64, u32)>>,
    /// What the Import tab's search box holds. Its own, not the bank's: a
    /// query typed against soundfonts means nothing against MIDI files.
    import_query: String,
    /// A MIDI file waiting on the question *"all of it, or one part?"*.
    ///
    /// Session state and not the document's: it is a question in flight, and
    /// a project saved while one is open should not arrive with it.
    pending_import: Option<PendingImport>,
    /// Which of the browser's lists is on screen, so the search box knows
    /// which query it is editing. Mirrored from the window — see
    /// `StudioHost::set_browser_mode`.
    browser_mode: fontelle_ui::canvas::BrowserMode,
    bank: SoundfontBank,
    /// The projects folder and what is in it (TDD §17.1, §17.3). Live-session
    /// state, like the bank: where projects live is a setting, and the listing
    /// is a read of a folder that may change under us.
    projects: ProjectLibrary,
    /// The start menu's update check (`updates.rs`). Built switched off, and
    /// replaced through [`Session::with_updater`] by the one the launch
    /// decides on, so a session made for a test never touches the network.
    updater: Updater,
    /// Supporter Packs found at launch (`supporter_pack.rs`): their
    /// soundfonts are read-only shelves of the bank. Content only — nothing
    /// else in the session reads this.
    supporter_packs: Vec<crate::supporter_pack::SupporterPack>,
    query: String,
    /// Which soundfont is open, and what is inside it.
    ///
    /// The **path**, not a row number. The list under it moves — a search, a
    /// folder change, a rescan — and an index would name whatever happened to
    /// land in that slot afterwards. The row to highlight is worked out from
    /// the path when the panel asks (see `selected_file`).
    open_file: Option<PathBuf>,
    /// Whether the browser is looking inside **Flopsynth's factory bank**
    /// rather than inside a soundfont.
    ///
    /// The bank is a row in the Sounds tab and its presets are the rows under
    /// it, so a hundred and twenty-eight of them arrive through the list that
    /// already has a search, a virtualised draw, a click that puts one on the
    /// selected channel and a Ctrl+click that puts one on a new one. A second
    /// list of presets, eleven rows tall and hanging off the instrument panel,
    /// would be worse at every one of those — which is the argument
    /// `BrowserMode::Import` already makes for itself.
    flopsynth_open: bool,
    presets: Vec<fontelle_assets::PresetInfo>,
    /// Every preset in the whole collection, for searching across soundfonts
    /// rather than only inside the open one. Built lazily and in the
    /// background — see [`PresetIndex`].
    preset_index: PresetIndex,
    /// What each channel is playing, as the file it came from and the preset's
    /// own index inside that file — which is what the browser needs to say
    /// *which* instrument is on the channel you are looking at.
    ///
    /// Live-session state, not document state: a `PatchData` records the audio
    /// a patch points at (INVARIANT 8) and not the row of a browser it was
    /// picked from. A project reopened from disk therefore has no highlight
    /// until a preset is chosen again — the channel's *name* is the half of the
    /// answer that does survive, which is why it is set from the preset.
    /// Clips taken by `Ctrl+C`/`Ctrl+X` on the arrangement, whole.
    ///
    /// Real `Clip` values rather than the ids they came from, and that is the
    /// point of holding them here: a cut removes the source, so an id would
    /// name nothing by the time paste ran. The canvas cannot hold them —
    /// INVARIANT 2 — so it emits [`ArrangeEdit::Copy`] and this keeps them.
    ///
    /// Live-session state on purpose, like `channel_presets` and
    /// `patch_cache`: a clipboard is not part of the document.
    clip_clipboard: Vec<Clip>,
    channel_presets: HashMap<ChannelId, (PathBuf, usize)>,
    /// The selected channel's patch, deserialised.
    ///
    /// A cache, and a load-bearing one: the instrument editor reads it on every
    /// revision and a knob drag writes it sixty times a second, and
    /// `Patch::from_data` parses a JSON tree of every zone in the preset. Keyed
    /// by the channel so selecting another one drops it.
    patch_cache: Option<(ChannelId, fontelle_core::Patch)>,
    /// The **preview voice**: a sampler on the master that is not in the
    /// document — see `realise::Realised::preview_node`.
    preview_node: NodeId,
    /// What is loaded into it, if anything. Held because a graph rebuild has
    /// to put it back: the node is minted fresh every time.
    preview_patch: Option<fontelle_core::Patch>,
    /// Where the randomiser's coin is (`randomise_patch`); zero until the
    /// first press, which seeds it from the clock.
    random_state: u64,
    /// Whether live notes are going to the preview voice rather than to the
    /// selected channel. Set by the browser, cleared by anything that
    /// auditions the instrument you are actually working on.
    previewing: bool,
    /// Where each live note now sounding went, a key struck twice twice: its
    /// note-off goes there, whatever is selected or previewed since. See
    /// `audition_off`.
    live_aims: Vec<(u8, NodeId)>,
    /// Plugins whose own window changed something, and when it last did —
    /// see `share_plugin_windows`.
    plugin_windows_heard: HashMap<crate::PluginSlot, std::time::Instant>,
    /// When the open editors were last read for a change they did not say.
    plugin_windows_looked: std::time::Instant,
    message: Option<String>,

    /// Where an audition goes. `None` when the window was opened without a
    /// live-input channel, and then drawing a note is silent until playback
    /// reaches it.
    audition: Option<Box<dyn fontelle_types::EventSink>>,

    /// What the roll is shown: the open clip's notes on the selected
    /// channel. See `refresh_roll_notes`.
    roll_notes: Arena<NoteId, Note>,

    /// Each audio clip's block picture, kept from one revision to the next
    /// while what it shows has not changed — see [`audio_preview`]
    /// (Self::audio_preview). Behind a `RefCell` because the window reads
    /// clips through `&self`, and a cache that could only fill on a
    /// mutation would hand out blank blocks until the first edit.
    previews: std::cell::RefCell<HashMap<ClipId, CachedPreview>>,
    /// A paint stroke is in the hand: its next step joins the history entry
    /// its first made (`paint_step`). Let go of with the gesture.
    paint_stroke: bool,
}

/// One audio clip's block picture and what it was built from.
struct CachedPreview {
    key: PreviewKey,
    peaks: std::sync::Arc<[(f32, f32)]>,
    rms: std::sync::Arc<[f32]>,
}

/// Everything the picture depends on, and nothing it does not.
///
/// The clip's place on the song, its gain, its fades and its mixer track
/// are deliberately absent: a block being dragged along the arrangement is a
/// revision per pointer move, and rebuilding a fine picture of a long take
/// on each of them is a drag that stutters. The file's frame count is in it
/// so a picture built before the peaks arrived is rebuilt once they have.
#[derive(Clone, PartialEq)]
struct PreviewKey {
    asset: fontelle_types::AssetId,
    file_frames: usize,
    source_start: fontelle_types::Sample,
    source_end: fontelle_types::Sample,
    reverse: bool,
    loop_mode: fontelle_types::ClipLoopMode,
    stretch: fontelle_types::ClipStretch,
    /// `time_rate()`, by its bits: the picture covers a span that depends
    /// on it, and floats are compared exactly here on purpose — two rates
    /// that differ at all draw two pictures.
    time_rate: u64,
}

impl PreviewKey {
    fn of(data: &fontelle_types::AudioClipData, file_frames: usize) -> Self {
        Self {
            asset: data.asset.id,
            file_frames,
            source_start: data.source_start,
            source_end: data.source_end,
            reverse: data.reverse,
            loop_mode: data.loop_mode,
            stretch: data.stretch,
            time_rate: data.time_rate().to_bits(),
        }
    }
}

/// How many clip frames one bucket of an audio clip's block preview covers,
/// at most.
///
/// A summary of a summary: the peak file already holds the loudest and
/// quietest sample per 64 frames, and this resamples that onto buckets
/// covering the clip's own trimmed range. **Sized by the take, not by the
/// block**: it used to be a fixed 512 buckets across the clip however long,
/// which on a long take was the loudest sample in the better part of a
/// second, drawn from that second's start — *"it looks like i start talking
/// sooner than i actually do audibly"*. About three milliseconds at 48 kHz
/// is under a pixel at any zoom the arrangement reaches, so the picture
/// starts where the sound does; the canvas folds the buckets a column
/// covers, so a zoomed-out block reads the same picture rather than a
/// sample of it.
const PREVIEW_BUCKET_FRAMES: f64 = 128.0;

/// Fewest buckets a preview holds, so a clip a few hundred frames long is
/// still a picture rather than a handful of steps.
const PREVIEW_BUCKETS_MIN: usize = 512;

/// Most buckets a preview holds — half a megabyte of picture. An hour-long
/// take is a bucket per fifty milliseconds past this, which is a picture
/// nobody zooms far enough into to see the difference, and a bound on what a
/// project full of long takes costs to hold.
const PREVIEW_BUCKETS_MAX: usize = 1 << 16;

/// How strongly a first picture shows: enough to see, not enough to read
/// over.
const DEFAULT_PICTURE_STRENGTH: f32 = 0.35;

/// The most see-through the settings page makes a panel: past this the
/// words on it have nothing to sit on.
const MAX_SEE_THROUGH: f32 = 0.8;

/// The roundest a theme's corners go on the settings page's slider.
const MAX_CORNER_ROUNDING: f32 = 12.0;

/// How loud an oscillator comes on at when a sound is dropped onto it.
///
/// Under the Init patch's own first oscillator (−12 dB) rather than level
/// with it: a sound arriving at full strength on top of what is already
/// playing is a jump in level nobody asked for, and the layer's own knob is
/// right there.
const DROPPED_OSC_DB: f32 = -18.0;

impl Session {
    /// One settings row pressed — [`StudioHost::nudge_setting`]'s work,
    /// which is that and the toast.
    fn press_setting(&mut self, index: usize, delta: i32) {
        let rows = self.setting_rows();
        let Some(row) = rows.get(index) else {
            return;
        };
        // A folder row is a **button**, not a value to step: clicking it asks
        // for a folder. `SettingRow::nudge` deliberately does nothing to one
        // (a row that was both would change the row above it), so the branch
        // is here, at the one place a settings row is pressed.
        if let Some(kind) = row.folder() {
            self.import_kind = kind;
            self.import_query.clear();
            self.choose_import_dir();
            self.touch();
            return;
        }
        // A blocked person's row is its Unblock; the count over them is
        // words, and does nothing.
        if let crate::settings::SettingRow::Blocked(which) = *row {
            self.unblock(which);
            return;
        }
        if *row == crate::settings::SettingRow::BlockedPeople {
            return;
        }
        // The plugin buttons, for the same reason and by the same rule: a row
        // that opens a picker is not a value to step.
        if row.is_plugin_row() {
            match row {
                crate::settings::SettingRow::PluginFolder => self.choose_plugin_dir(),
                crate::settings::SettingRow::PluginDir(which) => self.remove_plugin_dir(*which),
                crate::settings::SettingRow::ImportFlFolders => self.import_fl_folders(),
                _ => <Self as StudioHost>::rescan_plugins(self),
            }
            self.touch();
            return;
        }
        // The editor is the window's; the session only says to open it.
        if *row == crate::settings::SettingRow::EditTheme {
            self.theme_editor_requested = true;
            self.touch();
            return;
        }
        // The Appearance buttons: a picker each, and the theme's.
        if matches!(
            row,
            crate::settings::SettingRow::Backdrop(_)
                | crate::settings::SettingRow::ImportTheme
                | crate::settings::SettingRow::SaveTheme
        ) {
            let row = *row;
            self.press_theme_row(row);
            return;
        }
        // The output's two buttons: open it again, and count afresh.
        if *row == crate::settings::SettingRow::OutputNow {
            self.apply_audio_output();
            return;
        }
        if *row == crate::settings::SettingRow::Dropouts {
            if let Some(Ok(output)) = self.output.as_ref().map(|o| o.lock()) {
                output.stats().clear_xruns();
            }
            self.dropouts_said = false;
            self.audio_logged = (0, 0, None);
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::DriverPanel {
            self.open_driver_panel();
            self.touch();
            return;
        }
        // An extension row is a button too: install it, or remove it.
        if let crate::settings::SettingRow::Extension(index) = *row {
            self.press_extension(index);
            self.touch();
            return;
        }
        // A switch, by the same rule: not a value to step, so it is flipped
        // here rather than in `nudge`, which only sees the MIDI half.
        if *row == crate::settings::SettingRow::BackdropsUnfocused {
            self.settings.backdrops_when_unfocused = !self.settings.backdrops_when_unfocused;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::DeselectFirst {
            self.settings.deselect_first = !self.settings.deselect_first;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::FollowPlayhead {
            let on = !self.settings.follow_playhead;
            self.set_follows_playhead(on);
            return;
        }
        if *row == crate::settings::SettingRow::SoundPlacedNotes {
            self.settings.sound_placed_notes = !self.settings.sound_placed_notes;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::DiscordStatus {
            self.settings.discord_status = !self.settings.discord_status;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::DiscordSongName {
            self.settings.discord_song_name = !self.settings.discord_song_name;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::HoldBackdrops {
            self.settings.hold_backdrops_while_playing =
                !self.settings.hold_backdrops_while_playing;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::CompatibleGraphics {
            if self.mesa_egl.is_none() {
                self.message = Some(
                    "Compatible plugin graphics needs Mesa's EGL, which is not installed"
                        .to_string(),
                );
                self.touch();
                return;
            }
            self.settings.compatible_plugin_graphics = !self.settings.compatible_plugin_graphics;
            self.message = Some(match self.save_settings() {
                Ok(()) => "Compatible plugin graphics applies after restart".to_string(),
                Err(e) => format!("could not write settings: {e}"),
            });
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::CheckForUpdates {
            self.settings.check_for_updates = !self.settings.check_for_updates;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::InstallPing {
            self.settings.install_ping = !self.settings.install_ping;
            if !self.settings.install_ping {
                // And whatever was waiting to be reported (§9).
                self.usage.forget();
                if let Some(path) = self.install_ping_path() {
                    crate::install_ping::forget(&path);
                }
            }
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        if *row == crate::settings::SettingRow::BetaUpdates {
            self.settings.beta_updates = !self.settings.beta_updates;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            // Asked again at once, so the start menu's line answers for the
            // channel just chosen rather than the one before it. A disabled
            // updater (the launch check is off) asks nothing.
            self.updater.set_channel(self.settings.update_channel());
            self.updater.check();
            self.touch();
            return;
        }
        let before = self.settings.midi_input;
        row.nudge(&mut self.settings.midi_input, delta);
        if self.settings.midi_input == before {
            // A heading, or a number already at its end. Neither is worth a
            // write to disk or a redraw.
            return;
        }
        self.write_input_settings();
    }

    /// Says something in the window's status line, once.
    ///
    /// The same one-line channel every edit reports through
    /// (`StudioHost::take_message`), for something the *process* has to say
    /// rather than a command — what happened to the last run
    /// ([`crate::crashlog`]) is the case it was added for. A crash report
    /// nobody is told about is a file nobody reads.
    pub fn announce(&mut self, said: impl Into<String>) {
        self.message = Some(said.into());
    }

    /// Says, as the studio opens, that an installed extension is older than
    /// this Fontelle needs, and where to update it: *"make sure it lets
    /// users know that its out of date if it is and they need to do that"*
    /// (Ty). After whatever the launch already said ([`announce`]), not
    /// instead of it — there is one line. Its row in Settings says so too,
    /// with an Update button.
    ///
    /// [`announce`]: Self::announce
    pub fn announce_extension_notices(&mut self) {
        if let Some(said) = crate::extensions::CATALOGUE.iter().find_map(|extension| {
            crate::extensions::notice(extension, &crate::extensions::state_here(extension))
        }) {
            self.message = Some(match self.message.take() {
                Some(before) => format!("{}. {said}", before.trim_end_matches('.')),
                None => said,
            });
        }
    }

    /// Hands the session a capture ring **that is being recorded**, and what
    /// the device it came from opened at (TDD §15.4).
    ///
    /// For a caller that owns a stream of its own rather than letting
    /// `sync_audio_input` open one — the offline recorder, and every test that
    /// pushes samples in by hand, because `AudioDevice` is the engine's and a
    /// session has no business holding a sound card.
    ///
    /// It arms as well as attaches, which is the difference between it and the
    /// path a microphone takes: a stream opened for **monitoring** is drained
    /// and thrown away until record is pressed, and a ring handed over by hand
    /// is one whose samples somebody means to keep.
    pub fn set_audio_input(
        &mut self,
        reader: fontelle_engine::InputReader,
        sample_rate: u32,
        channels: u16,
    ) {
        self.attach_audio_input(reader, sample_rate, channels);
        self.capturing = true;
        // Being handed a ring **is** the stream being open, so `input_open`
        // records which track and which device it belongs to. Without that,
        // `sync_audio_input` would see a track asking for an input it believed
        // nothing had opened and go looking for a sound card — which in a test
        // means throwing this ring away and finding no microphone.
        self.input_open = self.armed_track().zip(self.audio_input_wanted());
    }

    /// The same, without arming: what `sync_audio_input` uses when it opens a
    /// device because a track names one.
    fn attach_audio_input(
        &mut self,
        reader: fontelle_engine::InputReader,
        sample_rate: u32,
        channels: u16,
    ) {
        self.input = Some(reader);
        self.input_rate = sample_rate;
        self.input_take = fontelle_engine::InputCapture::new(channels);
    }

    /// Closes the capture. Whatever had been captured is thrown away — a take
    /// nobody kept is a take nobody wanted.
    pub fn clear_audio_input(&mut self) {
        self.input = None;
        self.input_take.clear();
        self.input_device = None;
        self.input_open = None;
        self.capturing = false;
        // The device closes the ring when it goes (`AudioDevice::drop`); a
        // ring handed in by hand (`set_audio_input`) has no device to do it,
        // and a ring left saying "a stream is open" keeps the graph awake for
        // a microphone nobody chose.
        if let Some(monitor) = &self.monitor {
            monitor.close();
        }
    }

    /// Opens, closes or re-points the input stream so that it matches what the
    /// document asks for (TDD §15.4).
    ///
    /// > *"i should be able to hear routed input playing even when song isnt
    /// > playing or im not recording."*
    ///
    /// Which means the device is open because a **track names an input**, not
    /// because record was pressed — the same rule FL follows, and the reason
    /// arming does not have to open anything. Called wherever that answer can
    /// change: choosing an input, and once a frame from [`Session::pump`], so
    /// that opening a project with an armed strip in it starts monitoring
    /// without anybody pressing anything.
    ///
    /// Cheap when nothing has changed, which is nearly always: two comparisons
    /// against `input_open`. A device that refuses to open is remembered in
    /// `input_failed` rather than retried sixty times a second — and tried
    /// again after [`INPUT_RETRY`], because:
    ///
    /// > *"when opening a project that has a track with an input set, you
    /// > have to change the input then change it back for it to actually
    /// > start capturing the sound"*
    ///
    /// which is what a memo with no expiry does to a device that was busy or
    /// suspended for the one moment the project opened. Choosing another
    /// input and choosing back was the only thing that cleared it.
    fn sync_audio_input(&mut self) {
        let wanted = self.armed_track().zip(self.audio_input_wanted());
        // The memo is keyed on the **name that failed**, not on what is open:
        // a failed open leaves nothing open, so comparing against that would
        // clear the memo on the very next frame and retry the same dead device
        // sixty times a second.
        if self.input_failed.as_ref().is_some_and(|failed| {
            Some(failed.name.as_str()) != wanted.as_ref().map(|(_, name)| name.as_str())
        }) {
            self.input_failed = None;
        }
        if wanted == self.input_open {
            return;
        }
        let track_changed =
            wanted.as_ref().map(|(id, _)| *id) != self.input_open.as_ref().map(|(id, _)| *id);
        let Some((track, name)) = wanted else {
            self.clear_audio_input();
            // The monitor node moves with the armed track, so the schedule
            // changes shape.
            self.rebuild_graph();
            return;
        };
        // The same device on a different strip: nothing to reopen, only the
        // node to move.
        if self
            .input_open
            .as_ref()
            .is_some_and(|(_, open)| *open == name)
        {
            self.input_open = Some((track, name));
            if track_changed {
                self.rebuild_graph();
            }
            return;
        }
        if self.input_failed.as_ref().is_some_and(|failed| {
            failed.name == name && !failed.due(std::time::Instant::now(), self.input_retry)
        }) {
            return;
        }
        // The old one first: a machine with one interface cannot open its
        // capture twice, and the failure would look like a broken input menu.
        // Dropping the device closes its stream and the monitor with it —
        // and the PipeWire stream is closed off this thread, see
        // `fontelle_engine::PipeWireInput`.
        self.input = None;
        self.input_device = None;
        self.input_open = None;

        let mut device = fontelle_engine::AudioDevice::default_host();
        if let Some(monitor) = &self.monitor {
            device = device.with_monitor(std::sync::Arc::clone(monitor));
        }
        // A second of audio at 48 kHz stereo, which is orders of magnitude
        // more than the gap between two drains. §15.4's ring, sized so a stall
        // in the window cannot cost a take.
        let (writer, reader) = fontelle_engine::input_capture_channel(96_000 * 2);
        // A second reader on the same stream, for Analyze Musically recording
        // from this microphone while the track has it (plan §5 R4).
        let (writer, tap) = writer.with_tap(96_000 * 2);
        self.input_tap = Some(tap);
        match device.start_input_stream(Some(&name), writer) {
            Ok((rate, channels)) => {
                // Attached, not armed: an open microphone is monitoring until
                // record says otherwise.
                self.attach_audio_input(reader, rate, channels);
                // The device is kept, or the stream is dropped and closed the
                // moment this returns.
                self.input_device = Some(device);
                self.input_open = Some((track, name));
            }
            Err(e) => {
                self.message = Some(format!("could not open \u{201c}{name}\u{201d}: {e}"));
                self.input_failed = Some(InputFailure {
                    name,
                    tried: std::time::Instant::now(),
                });
            }
        }
        self.rebuild_graph();
    }

    /// Turns whatever the input has captured into an audio clip on the
    /// arrangement, and says how many frames it kept (TDD §15.4).
    ///
    /// `at` is the song sample recording started at, so the take lands where it
    /// was played rather than at the top of the song.
    ///
    /// **Written to the project's own `recordings/` folder** (§17.1), under a
    /// name nothing there has: v1 records a new clip per take, and two takes
    /// sharing a filename would be one take and a clip pointing at somebody
    /// else's audio.
    ///
    /// Nothing captured is nothing kept: no file, no clip, and not a failure —
    /// `Ok(0)`. Pressing record and stopping without playing is an ordinary
    /// thing to do. `Err` is the other thing: a take that **was** captured and
    /// could not be kept, with the reason, because the window used to report
    /// every refusal as *"nothing arrived on the input"*.
    pub fn keep_audio_take(
        &mut self,
        at: fontelle_types::Sample,
        end_sample: fontelle_types::Sample,
    ) -> Result<usize, String> {
        // Drain whatever is still in the ring first, or the last blocks of the
        // take — the end of the phrase — are the ones that get lost.
        self.pump();
        let _ = end_sample;
        let frames = self.input_take.frames();
        if frames == 0 {
            return Ok(0);
        }
        let channels = self.input_take.channels();
        let rate = if self.input_rate == 0 {
            self.options.sample_rate
        } else {
            self.input_rate
        };
        let samples = self.input_take.take();

        let path = self.take_path()?;
        let mut writer =
            fontelle_assets::WavWriter::create(&path, rate, channels).map_err(|e| e.to_string())?;
        writer
            .write(&samples)
            .and_then(|()| writer.finish())
            .map_err(|e| e.to_string())?;

        // Straight back in through the ordinary import path, so a take and a
        // dropped file are the same kind of thing from here on — one code path
        // for the waveform, the editor, the playback and the undo.
        // A take names no row: the middle of the screen, where the person
        // who just pressed stop is looking.
        let landing = Landing::Arrival;
        self.import_audio_at(&path, at, self.take_track(), landing)?;
        Ok(frames)
    }

    /// Where the next take goes: `<bundle>/recordings/Take N.wav`, under a name
    /// nothing in the folder has.
    ///
    /// # A take makes an unsaved project real
    ///
    /// Reported from using the window: *"when i record it was working at
    /// first until i pressed stop to finish the recording and the clip didint
    /// get made."* The studio had been started with no arguments, so there
    /// was no bundle, and the take was refused. INVARIANT 10 says Fontelle
    /// writes nowhere the user has not named — but the **projects folder** is
    /// somewhere they have named, so the project is saved into it under its
    /// own name, exactly as the Projects tab's *New* would have, and the take
    /// goes into that. Losing a first recording because nobody had pressed
    /// Ctrl+S yet is the wrong answer to a first recording.
    ///
    /// `Err` only when there is no projects folder either: then there really
    /// is nowhere, and a take dropped in a temp directory is one nobody can
    /// find and one a bundle export would miss.
    fn take_path(&mut self) -> Result<PathBuf, String> {
        let bundle = self.make_real()?;
        let dir = bundle.join("recordings");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for n in 1..10_000 {
            let path = dir.join(format!("Take {n}.wav"));
            if !path.exists() {
                return Ok(path);
            }
        }
        Err("the recordings folder is full".to_string())
    }

    /// The song's bundle, saving it into the projects folder under its own
    /// name first if it has none — what a take and a render both need (see
    /// [`take_path`](Self::take_path) for why that is not a write nobody
    /// asked for).
    fn make_real(&mut self) -> Result<PathBuf, String> {
        if self.bundle.is_none() {
            let path = self
                .projects
                .new_project_path(&self.project.meta.name)
                .ok_or_else(|| {
                    "the take has nowhere to live \u{2014} choose a projects folder on the \
                     Projects tab, or save the project, and record again"
                        .to_string()
                })?;
            self.project.meta.stamp_save(&self.settings.your_name());
            crate::save_project(&self.project, &path).map_err(|e| e.to_string())?;
            self.name_after(&path);
            self.bundle = Some(path);
            self.note_for_crashes();
            self.projects.rescan();
            self.dirty = false;
            self.touch();
        }
        Ok(self.bundle.clone().expect("just made"))
    }

    /// The mixer track a take is recorded through, if there is one.
    ///
    /// *"when its recording its going through that track."* **Naming an input
    /// is the arming gesture**, so this is the track that names one — the
    /// selected strip when that is the one, and otherwise the first that does.
    ///
    /// It used to be the selected strip alone, which meant that clicking
    /// another track to move its fader quietly redirected the next take, and
    /// that monitoring would follow the selection around the mixer. Selection
    /// is where you are looking; an input is a decision you made.
    ///
    /// `None` for the master, which is where a take goes when nobody has built
    /// a strip for it.
    fn armed_track(&self) -> Option<MixerTrackId> {
        let ids = self.mixer_track_ids();
        let master = self.project.mixer.master;
        let records = |id: &MixerTrackId| {
            Some(*id) != master
                && self
                    .project
                    .mixer
                    .tracks
                    .get(*id)
                    .is_some_and(|track| track.input.is_some())
        };
        ids.get(self.selected_track)
            .filter(|id| records(id))
            .or_else(|| ids.iter().find(|id| records(id)))
            .copied()
    }

    /// The audio input this project wants open, if any.
    ///
    /// *"i should be able to hear routed input playing even when song isnt
    /// playing or im not recording"* — so the device is opened because a track
    /// **names** one, not because record was pressed. `None` closes it, which
    /// is what a project with no armed track should leave a microphone doing.
    pub fn audio_input_wanted(&self) -> Option<String> {
        let id = self.armed_track()?;
        self.project.mixer.tracks.get(id)?.input.clone()
    }

    /// Where a take has to be put so that it can be heard.
    ///
    /// > *"for ease of use make it so that if the input track has no output
    /// > send it automatically will just route it to master for the clip you
    /// > record putting it on that mixer track instead of the one you recorded
    /// > on that way your recording will actually be audible after playing it
    /// > even if you werent using monitoring."*
    ///
    /// The armed track normally, and the **master** when that track's signal
    /// arrives nowhere — a clip on a strip nobody can hear is a recording that
    /// plays back silent, which reads as a take that failed.
    fn take_track(&self) -> Option<MixerTrackId> {
        let id = self.armed_track()?;
        self.project.mixer.reaches_master(id).then_some(id)
    }

    /// The waveform an audio clip's block draws (TDD §15.3).
    ///
    /// See [`PREVIEW_BUCKET_FRAMES`] for how fine it is.
    ///
    /// Resampled onto buckets covering **this clip's own trimmed range**,
    /// and in **play order** — so a clip trimmed to the middle of a file
    /// draws the middle of it, and a reversed one draws backwards, which is
    /// what makes the picture the sound rather than a decoration beside it.
    ///
    /// Built from the peak summary rather than the samples, and kept
    /// (`previews`) until what the clip shows changes — never per frame,
    /// and not per revision either: §15.3's whole point, and the reason a
    /// long take can afford a fine picture.
    ///
    /// `start` is where the clip sits on the song, because the length its
    /// file takes **in ticks** depends on the tempo there: that length is
    /// what lets the block draw the file ending where it ends when the clip
    /// is not stretched (`AudioPreview::natural_length`).
    fn audio_preview(
        &self,
        id: ClipId,
        start: Tick,
        data: &fontelle_types::AudioClipData,
    ) -> fontelle_ui::document::AudioPreview {
        let mut preview = fontelle_ui::document::AudioPreview {
            peaks: Vec::new().into(),
            rms: Vec::new().into(),
            fade_in: 0.0,
            fade_out: 0.0,
            fade_in_tension: data.fade_in.tension,
            fade_out_tension: data.fade_out.tension,
            seconds: data.seconds() as f32,
            natural_length: 0,
            stretched: data.stretch.follows_block(),
            loop_offset: data.loop_phase,
            fetching: None,
        };
        let frames = data.source_frames();
        if frames > 0 && data.sample_rate > 0 {
            // The same arithmetic a drop uses to size the block
            // (`import_audio_at`), through the same map — so a clip that has
            // never been dragged draws its file exactly filling it.
            //
            // Divided by `time_rate()`, which is how fast the clip moves
            // through the file — its speed, and under `Resample` its pitch
            // too: the player consumes the file that much faster, so a clip
            // at double speed is over in half the ticks and its waveform has
            // to stop there. Pitch with stretch off is deliberately *not* in
            // it: it moves what is heard and nothing about time.
            //
            // At the tempo the clip belongs to (`AudioClipData::tempo`), which
            // is what the player anchors a clip at its own speed to: a song
            // slowed down stretches the take with its block, and the picture
            // still ends where the block does.
            let read = f64::from(data.sample_rate) * data.time_rate();
            let bpm = data
                .tempo
                .filter(|bpm| *bpm > 0.0 && bpm.is_finite())
                .unwrap_or_else(|| self.project.tempo_map.tempo_at(start));
            let seconds = frames as f64 / read;
            preview.natural_length = if data.stretch == fontelle_types::ClipStretch::IgnoreTempo {
                // Its seconds are its seconds: however many ticks the song
                // puts in them from its front.
                let map = &self.project.tempo_map;
                let end = map.tick_to_sample(start)
                    + (seconds * map.sample_rate_hz()).round() as fontelle_types::Sample;
                (map.sample_to_tick(end) - start).max(0)
            } else {
                ((seconds * bpm / 60.0 * fontelle_types::PPQN as f64).round() as Tick).max(0)
            };
        }
        if frames > 0 {
            // As a fraction of the clip, which is what the canvas draws
            // against. Clamped, because a fade longer than the clip is a real
            // thing to ask for by dragging and must not run off the block.
            preview.fade_in = (data.fade_in.frames as f32 / frames as f32).clamp(0.0, 1.0);
            preview.fade_out = (data.fade_out.frames as f32 / frames as f32).clamp(0.0, 1.0);
        }
        let Some(peaks) = self.library.audio_peaks(data.asset.id) else {
            // §15.3: draw what exists. Nothing yet is nothing drawn — never a
            // slab, which would say the take is loud all the way through.
            return preview;
        };
        let key = PreviewKey::of(data, peaks.frames);
        if let Some(cached) = self.previews.borrow().get(&id)
            && cached.key == key
        {
            preview.peaks = cached.peaks.clone();
            preview.rms = cached.rms.clone();
            return preview;
        }
        // How many of the **clip's own** frames the picture covers, which is
        // not the same number as the file's frames and is the whole of
        // *"when stretch is off ... it still is visually stretching the clip
        // in the arrangement"*.
        //
        // `source_position` takes a clip frame and multiplies it by the rate.
        // So handing it a count of *file* frames scales the file by the rate
        // a second time — an octave up drew half the file across the whole
        // strip and smeared its last bucket over the rest, which is a picture
        // of a clip being stretched rather than repitched.
        //
        // The two modes want two different spans, for the reason
        // `AudioClipData::read_ratio` gives:
        //
        // - **Off**: the block already shrank (`natural_length` divides by the
        //   time rate), so the picture covers `frames / time_rate` clip
        //   frames and `source_position` turns that back into the whole file.
        //   The file, drawn in the room its speed gives it.
        // - **Resample**: the block is the constant and the player's own
        //   ratio folds the pass length in, so one pass is `frames` clip
        //   frames whatever the pitch. An octave up really is through the
        //   file in half the block, and the picture says so.
        let covered = match data.stretch {
            fontelle_types::ClipStretch::Off | fontelle_types::ClipStretch::IgnoreTempo => {
                frames as f64 / data.time_rate().max(f64::MIN_POSITIVE)
            }
            fontelle_types::ClipStretch::Resample | fontelle_types::ClipStretch::Stretch => {
                frames as f64
            }
        };
        let buckets = ((covered / PREVIEW_BUCKET_FRAMES).ceil() as usize)
            .clamp(PREVIEW_BUCKETS_MIN, PREVIEW_BUCKETS_MAX);
        // The finest level that is not more detail than the buckets can hold.
        let which = peaks.level_for(frames as usize, buckets);
        let level = &peaks.levels[which];
        if level.is_empty() {
            return preview;
        }
        // The loudness at the same level, when the file has it: a peak file
        // read back from an older cache may not, and the outline alone is
        // then what is drawn.
        let loudness = peaks.rms.get(which).filter(|l| l.len() == level.len());
        let per_bucket = covered / buckets as f64;
        let scale = level.len() as f64 / peaks.frames.max(1) as f64;
        // Which slice of the *file* a bucket covers. Through
        // `source_position`, so trim, speed, reverse and looping are all
        // obeyed by one function rather than four.
        //
        // `None` for a bucket that begins past the trim, which is silence —
        // and a bucket that *ends* past it stops at the trim's last frame.
        // A position below every file used to be cast to frame zero, so the
        // last bucket of every clip drew the loud front of its file.
        let last_frame = if data.reverse {
            data.source_start as f64
        } else {
            (data.source_end - 1).max(data.source_start) as f64
        };
        let span = |bucket: usize| {
            let from = data.source_position(bucket as f64 * per_bucket);
            if from < 0.0 {
                return None;
            }
            let to = data.source_position((bucket + 1) as f64 * per_bucket);
            let to = if to < 0.0 { last_frame } else { to };
            let (from, to) = if from <= to { (from, to) } else { (to, from) };
            let a = ((from * scale) as usize).min(level.len() - 1);
            let b = ((to * scale) as usize).min(level.len() - 1);
            Some((a, b))
        };
        preview.peaks = (0..buckets)
            .map(|bucket| match span(bucket) {
                Some((a, b)) => level[a..=b].iter().fold((0.0f32, 0.0f32), |acc, (lo, hi)| {
                    (acc.0.min(*lo), acc.1.max(*hi))
                }),
                None => (0.0, 0.0),
            })
            .collect();
        if let Some(loudness) = loudness {
            // The **power** mean over the run, then the root: the RMS of
            // the frames the bucket covers, not a mean of RMS values.
            preview.rms = (0..buckets)
                .map(|bucket| match span(bucket) {
                    Some((a, b)) => {
                        let run = &loudness[a..=b];
                        (run.iter().map(|v| v * v).sum::<f32>() / run.len() as f32).sqrt()
                    }
                    None => 0.0,
                })
                .collect();
        }
        self.previews.borrow_mut().insert(
            id,
            CachedPreview {
                key,
                peaks: preview.peaks.clone(),
                rms: preview.rms.clone(),
            },
        );
        preview
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        project: Project,
        library: SampleLibrary,
        channel_nodes: HashMap<ChannelId, NodeId>,
        publisher: TimelinePublisher,
        options: RealiseOptions,
        clip: ClipId,
        bundle: Option<PathBuf>,
    ) -> Self {
        // **Defaults, and nothing read.** The user's own file is the
        // studio's to ask for (`with_user_settings`, in `main`); a session
        // made any other way — every test — reads and writes no settings
        // but the ones it is pointed at (`with_settings_path`). It used to
        // read `~/.config/fontelle/settings.json` here, so a test passed or
        // failed by what was on the machine running it: one did, when a
        // preview build left a favourite this build could not read.
        let settings = Settings::default();
        let plugin_dirs = settings.plugin_dirs.clone();
        let mut session = Self {
            project,
            history: History::new(),
            library,
            channel_nodes,
            param_nodes: HashMap::new(),
            audio_nodes: HashMap::new(),
            record_mode: fontelle_ui::transport::RecordMode::default(),
            wavetable_formulas: HashMap::new(),
            input: None,
            input_take: fontelle_engine::InputCapture::new(1),
            input_rate: 0,
            input_device: None,
            input_open: None,
            input_failed: None,
            capturing: false,
            monitor: None,
            input_retry: INPUT_RETRY,
            track_controls: HashMap::new(),
            voice_meters: HashMap::new(),
            effect_controls: HashMap::new(),
            spectrum_taps: HashMap::new(),
            scope_taps: HashMap::new(),
            tune_taps: HashMap::new(),
            disgusting_beat_tool: fontelle_ui::canvas::DisgustingBeatTool::default(),
            disgusting_beat_snap: fontelle_ui::canvas::DisgustingBeatSnap::default(),
            disgusting_beat_zoom: 1.0,
            disgusting_beat_menu: None,
            disgusting_beat_taps: HashMap::new(),
            master_taps: HashMap::new(),
            analyze_captures: HashMap::new(),
            disgusting_beat_controls: HashMap::new(),
            plugins: {
                let mut rack = crate::PluginRack::new();
                // The preset bar across the top of every plugin's own window.
                rack.set_editor_header(fontelle_ui::canvas::PLUGIN_HEADER_HEIGHT.round() as u32);
                rack
            },
            plugins_hosted: false,
            discord: crate::discord::DiscordPresence::new(),
            theme_editor_requested: false,
            analyser: fontelle_dsp::SpectrumAnalyser::new(),
            spectrum_scratch: Vec::new(),
            automation_clip: None,
            prefab: None,
            rack_tab: fontelle_ui::document::RackTab::default(),
            send_controls: HashMap::new(),
            automation_names: HashMap::new(),
            selected_track: 0,
            live_target: None,
            live_input: None,
            live_keys: None,
            ignored_notes_said: 0,
            metronome: None,
            master_meter: None,
            capture: None,
            take: Vec::new(),
            publisher,
            graphs: None,
            transport: None,
            play_mode: PlayMode::Song,
            effective_tempo: fontelle_model::TempoMap::default(),
            options,
            clip,
            selected: 0,
            bundle,
            untitled_backup: None,
            recovery: None,
            hold_back_once: None,
            silenced_reopened: HashMap::new(),
            dirty: false,
            collab: None,
            sharing: None,
            wake: None,
            told_end: false,
            end_card: None,
            session_notices: Vec::new(),
            job: None,
            row_queue: None,
            analysis: None,
            analysis_keys: HashMap::new(),
            study_player: fontelle_engine::StudyPlayer::new(),
            vocal: crate::vocal::VocalSession::new(),
            vocal_select: None,
            render_vocals: None,
            preview: None,
            analysis_target: None,
            render_job: None,
            recorder: None,
            listen_removed: false,
            take_files: Vec::new(),
            slice_keys_memo: None,
            input_tap: None,
            take_peaks: std::cell::RefCell::new(HashMap::new()),
            suite_pictures: std::cell::RefCell::new(HashMap::new()),
            revision: 1,
            preset_bank: crate::preset_bank::PresetBank::new(settings.user_preset_dir()),
            preset_device_open: None,
            open_insert: None,
            theme: crate::themes::ThemeLibrary::new(Self::themes_dir_for(None))
                .load(settings.theme_name.as_deref().unwrap_or_default())
                .unwrap_or_else(fontelle_ui::Theme::dark_default),
            theme_revision: 1,
            reduce_motion: false,
            mesa_egl: fontelle_host::gui::mesa_egl_vendor(|path| path.is_file()),
            graphics_offer: None,
            graphics_asked: false,
            restart_request: false,
            just_updated: false,
            new_rows: Vec::new(),
            ping_sender: None,
            ping_grace: crate::install_ping::NOTICE_GRACE,
            ping_due_at: None,
            ping_started: false,
            usage: crate::install_ping::Usage::default(),
            usage_generation: 0,
            ping_busy: Default::default(),
            ping_refused: Default::default(),
            settings,
            settings_path: None,
            links_to: None,
            identity: None,
            share_password: None,
            preview_index: std::cell::RefCell::new(crate::preview_index::PreviewIndex::default()),
            preview_jobs: std::cell::RefCell::new(None),
            previews_started: std::cell::Cell::new(false),
            settings_undo: None,
            settings_toast: None,
            output: None,
            output_lists: std::cell::RefCell::new(None),
            dropouts_said: false,
            audio_logged: (0, 0, None),
            import_bank: FileBank::default(),
            // Sounds, and the Import tab, are where a session starts: *"make
            // it start out opened on the audio import tab by default instead
            // of the soundfonts tab"*.
            import_kind: fontelle_types::FolderKind::Audio,
            arrival_row: 0,
            selected_lane: None,
            lanes_unsettled: None,
            graph_builds: 0,
            missing_plugins_said: None,
            singers_said: None,
            singer_question: None,
            singers_answered: std::collections::BTreeSet::new(),
            lane_question: None,
            known_conflicts: Vec::new(),
            routing_question: false,
            sound_lengths: std::collections::HashMap::new(),
            import_query: String::new(),
            pending_import: None,
            browser_mode: fontelle_ui::canvas::BrowserMode::default(),
            bank: SoundfontBank::default(),
            projects: ProjectLibrary::default(),
            updater: Updater::disabled(),
            supporter_packs: Vec::new(),
            query: String::new(),
            open_file: None,
            flopsynth_open: false,
            presets: Vec::new(),
            preset_index: PresetIndex::default(),
            clip_clipboard: Vec::new(),
            channel_presets: HashMap::new(),
            patch_cache: None,
            preview_node: NodeId::default(),
            preview_patch: None,
            random_state: 0,
            previewing: false,
            live_aims: Vec::new(),
            plugin_windows_heard: HashMap::new(),
            plugin_windows_looked: std::time::Instant::now(),
            message: None,
            audition: None,
            roll_notes: Arena::default(),
            previews: std::cell::RefCell::new(HashMap::new()),
            paint_stroke: false,
        };
        session.selected = session.channel_index_of_clip().unwrap_or(0);
        session.effective_tempo = session.tempo_for_scope();
        session.refresh_roll_notes();
        // The folders, but not a scan: walking them `dlopen`s every bundle on
        // the machine, and a *test* that never touches a plugin must not pay
        // for that. The studio scans a moment later, while it is still
        // opening — see `Session::scan_plugins`, which is the caller that
        // knows this is a window rather than a rig.
        session.plugins.set_folders(plugin_dirs);
        session
    }

    /// Gives the session the transport the window is driving, so a time
    /// selection and the play mode can reach it — see [`Session::transport`].
    pub fn with_transport(mut self, transport: std::sync::Arc<fontelle_engine::Transport>) -> Self {
        self.plugins
            .set_transport(std::sync::Arc::clone(&transport));
        // Analyze Musically's listen runs the graph with the song stopped;
        // without this its playhead moved only while the song did.
        transport.wake_for_preview(std::sync::Arc::clone(&self.study_player));
        self.transport = Some(transport);
        self.publish_loop();
        self
    }

    /// Points the session at a settings file other than the user's own.
    ///
    /// For tests, and for a `--config` flag when there is one. Reloads, because
    /// the settings that were read at construction came from somewhere else.
    /// Points the plugin browser at `folders` instead of the standard ones,
    /// and walks them now.
    ///
    /// For a test, which must not depend on what is installed on the machine
    /// running it, and for the setting that lets somebody keep their plugins
    /// somewhere the format does not nominate.
    /// Looks for plugins in **these folders and nowhere else**.
    ///
    /// The standard folders are turned off with them, which is the whole
    /// point: a test that says "the browser offers one instrument and one
    /// effect" is otherwise counting whatever this machine has installed.
    /// See `PluginRack::search_standard_folders`, which learnt this the day
    /// three hundred and seventy real plugins arrived on the developer's own.
    /// Plugin editors open on no screen — for a test of the studio's side of
    /// a plugin's window, which has no display to put one on.
    pub fn with_headless_plugin_editors(mut self) -> Self {
        self.plugins.set_headless_editors(true);
        self
    }

    /// What is asked before a plugin's own editor opens — see
    /// [`crate::PluginRack::set_editor_gate`]. The studio's probes its
    /// machine ([`crate::studio_editor_gate`]).
    pub fn with_plugin_editor_gate(mut self, gate: fontelle_host::EditorGate) -> Self {
        self.plugins.set_editor_gate(gate);
        self
    }

    /// Where Mesa's EGL vendor file is, if anywhere — what the Compatible
    /// plugin graphics row is offered by. Looked for at start; a test says.
    pub fn with_mesa_egl(mut self, file: Option<PathBuf>) -> Self {
        self.mesa_egl = file;
        self
    }

    /// [`with_plugin_prober`](Self::with_plugin_prober), when there is one.
    pub fn with_plugin_prober_if(
        self,
        prober: Option<std::sync::Arc<fontelle_host::BundleProber>>,
    ) -> Self {
        match prober {
            Some(prober) => self.with_plugin_prober(prober),
            None => self,
        }
    }

    /// Reads plugin bundles in child processes — see
    /// [`crate::PluginRack::set_prober`]. The studio passes one made from its
    /// own binary; a test that wants the studio's scan passes the same.
    pub fn with_plugin_prober(
        mut self,
        prober: std::sync::Arc<fontelle_host::BundleProber>,
    ) -> Self {
        self.plugins.set_prober(Some(prober));
        self
    }

    /// Looks for plugins where the formats nominate, and their libraries in
    /// the machine's data folders — what the studio does, for a test that is
    /// about what is installed (the real-plugin soak). The test rig's
    /// sessions start with [`with_plugin_folders`](Self::with_plugin_folders)
    /// of nothing.
    pub fn with_installed_plugins(mut self) -> Self {
        self.plugins.search_standard_folders(true);
        self.plugins
            .set_preset_roots(fontelle_host::PresetRoots::standard());
        self
    }

    pub fn with_plugin_folders(mut self, folders: Vec<PathBuf>) -> Self {
        self.plugins.search_standard_folders(false);
        // Nor a plugin's library in the machine's data folders: what a
        // plugin lists itself is all a rig this narrow should see.
        self.plugins
            .set_preset_roots(fontelle_host::PresetRoots::none());
        self.plugins.set_folders(folders);
        self.plugins.rescan();
        self
    }

    /// Walks the plugin folders now, and says what was in them:
    /// `(found, would not load)`.
    ///
    /// **The studio calls this while it is opening.** A scan `dlopen`s every
    /// bundle on the machine, which on a well-stocked one is seconds; done
    /// lazily that cost lands on the first person to open the *+ fx* menu,
    /// where a menu that does not come down for three seconds reads as a menu
    /// that is broken. Startup is where a wait is expected, so the wait goes
    /// there — reported from using it: *"can you make it load plugins when the
    /// program starts instead of loading them when you go to add a plugin"*.
    ///
    /// The lazy path is still there and is now a no-op in the studio: opening
    /// a project that names a plugin, or a menu that wants the list, still
    /// asks (`PluginRack::scan_once`), and a test that never scans still
    /// never pays for one.
    pub fn scan_plugins(&mut self) -> (usize, usize) {
        self.plugins.rescan();
        (
            self.plugins.scan().plugins.len(),
            self.plugins.scan().failures.len(),
        )
    }

    /// Says whether the desktop asks for less motion. The studio passes
    /// `desktop::reduce_motion()`; a test leaves it false.
    pub fn with_reduce_motion(mut self, reduce: bool) -> Self {
        self.reduce_motion = reduce;
        self
    }

    /// Where a song never saved is backed up, so a crash does not take it
    /// with it — a folder of Fontelle's own, beside the logs.
    pub fn with_untitled_backup(mut self, path: PathBuf) -> Self {
        self.untitled_backup = Some(path);
        self.note_for_crashes();
        self
    }

    /// What the last run left that is worth offering back — the start
    /// menu's *Recover* button. See [`crate::crashlog::recovery`].
    pub fn with_recovery(mut self, recovery: crate::crashlog::Recovery) -> Self {
        self.recovery = Some(recovery);
        self
    }

    /// The plugin the last run's crash report named (`crashlog::culprit`),
    /// held back the next time the song it crashed in (`home`; `None` for
    /// one never saved) is opened: kept in the document, not run, and said
    /// on the status line. Once — opening the song again tries it again.
    pub fn with_held_back(mut self, home: Option<PathBuf>, key: fontelle_types::PluginKey) -> Self {
        // The song it crashed in is the one opening now — a project named on
        // the command line — so its plugins are about to be opened.
        if home.is_some() && home == self.bundle {
            self.plugins.hold_back(Some(key));
        } else {
            self.hold_back_once = Some((home, key));
        }
        self
    }

    /// Tells the crash marker which song is open now and where an untitled
    /// one is backed up — see [`crate::crashlog::note`].
    fn note_for_crashes(&self) {
        let backup = match &self.bundle {
            Some(_) => None,
            None => self.untitled_backup.as_deref(),
        };
        crate::crashlog::note(
            Some(&self.project.meta.name),
            self.bundle.as_deref(),
            backup,
        );
    }

    /// Opens what the start menu offered back after a crash: the backup,
    /// **as the song it belongs to** — its samples found where that song
    /// keeps them, Save writing there — and unsaved, since nobody has said
    /// to keep it yet. A song never saved opens untitled.
    pub fn recover(&mut self) -> Result<(), String> {
        let recovery = self
            .recovery
            .take()
            .ok_or_else(|| "there is nothing to recover".to_string())?;
        let opened = crate::bundle::open_recovered(
            &recovery.backup,
            recovery.home.as_deref(),
            &self.library_dirs(),
        )
        .map_err(|e| e.to_string())?;
        self.adopt_at(opened, recovery.home.clone());
        self.dirty = true;
        if self.message.is_none() {
            self.message = Some(format!(
                "Recovered {} \u{2014} save to keep it",
                recovery.name
            ));
        }
        self.touch();
        Ok(())
    }

    /// > *"most times it just renders with nothing"*
    ///
    /// A plugin that played what is not a number is silenced at its node,
    /// and the rest of the mix plays on — which left its channel quiet with
    /// nothing saying why, and padthv1, once it has played NaN, plays nothing
    /// else. So it is named, and opened again from the song's copy of its
    /// state; one that does it again within [`SILENCED_AGAIN`] is left
    /// silenced and that is said, rather than opened over and over. During a
    /// render it is only said: the render has the plugins.
    fn deal_with_silenced(&mut self) {
        let silenced = self.plugins.take_silenced();
        if silenced.is_empty() {
            return;
        }
        let rendering = self.plugins.is_rendering();
        let mut reopened = false;
        for (slot, name) in silenced {
            let again = self
                .silenced_reopened
                .get(&slot)
                .is_some_and(|at| at.elapsed() < SILENCED_AGAIN);
            if rendering {
                self.message = Some(format!(
                    "{name} played invalid audio during the render \u{2014} its part is silent"
                ));
            } else if again {
                self.message = Some(format!(
                    "{name} keeps playing invalid audio \u{2014} it is silenced. Choose it again on the strip to reload it"
                ));
            } else {
                if !reopened {
                    // Whatever was turned in it since the last capture, kept.
                    self.capture_plugin_states();
                }
                self.plugins.reopen(slot);
                self.silenced_reopened
                    .insert(slot, std::time::Instant::now());
                self.message = Some(format!(
                    "{name} played invalid audio and was silenced \u{2014} it has been opened again"
                ));
                reopened = true;
            }
        }
        if reopened {
            self.rebuild_graph();
        }
        self.touch();
    }

    /// What the start menu's *Recover* button says, while there is
    /// something to recover.
    pub fn recovery_offer(&self) -> Option<String> {
        self.recovery
            .as_ref()
            .map(|recovery| format!("Recover unsaved work in {}", recovery.name))
    }

    /// The user's own settings, from the usual place
    /// ([`Settings::config_path`]) — what the studio runs on. Before the
    /// `with_*` that read settings (the MIDI input, the audio output).
    pub fn with_user_settings(self) -> Self {
        match Settings::config_path() {
            Some(path) => {
                let mut session = self.with_settings_path(path);
                let dirs = session.settings.plugin_dirs.clone();
                session.plugins.set_folders(dirs);
                session
            }
            None => self,
        }
    }

    /// The settings, to change in place — for the tests.
    pub fn settings_mut(&mut self) -> &mut crate::settings::Settings {
        &mut self.settings
    }

    /// Links pressed in this studio written into `links` rather than opened
    /// in the browser — for the tests, which must see where a press goes
    /// without a browser opening on the machine running them.
    pub fn with_links_to(mut self, links: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Self {
        self.links_to = Some(links);
        self
    }

    /// Where the install ping keeps its id: beside the settings file.
    fn install_ping_path(&self) -> Option<PathBuf> {
        let dir = match &self.settings_path {
            Some(path) => path.parent()?.to_path_buf(),
            None => Settings::config_dir()?,
        };
        Some(dir.join(crate::install_ping::FILE_NAME))
    }

    /// Whether the ping is on: the switch, and no `FOPULL_NO_PING`.
    fn install_ping_on(&self) -> bool {
        self.settings.install_ping
            && !crate::install_ping::no_ping_from_env(
                std::env::var("FOPULL_NO_PING").ok().as_deref(),
            )
    }

    /// What sends the install ping. `main` gives `send_with_curl`; a test
    /// gives something that writes the requests down.
    pub fn with_ping_sender(mut self, sender: PingSender) -> Self {
        self.ping_sender = Some(sender);
        self
    }

    /// How long after the notice the first launch's ping waits.
    pub fn with_ping_grace(mut self, grace: std::time::Duration) -> Self {
        self.ping_grace = grace;
        self
    }

    /// How long a milestone waits for others before a later send — about
    /// 30 s (§9); a test makes it short.
    pub fn with_usage_batch(mut self, batch: std::time::Duration) -> Self {
        self.usage = crate::install_ping::Usage::with_batch(batch);
        self
    }

    /// A milestone reached (hub card 0646): kept for the ping while it is
    /// on, and for nothing while it is off — nothing is queued (§9).
    pub fn reached(&mut self, milestone: crate::install_ping::Milestone) {
        if self.usage.has_seen(milestone) || !self.install_ping_on() {
            return;
        }
        let Some(path) = self.install_ping_path() else {
            return;
        };
        let key = milestone.key();
        let acknowledged = || {
            crate::install_ping::PingFile::read(&path).is_some_and(|f| f.milestones.contains(key))
        };
        if self
            .usage
            .reach(milestone, acknowledged, std::time::Instant::now())
        {
            crate::install_ping::note_reached(&path, key);
        }
    }

    /// A feature used today (hub card 0646), while the ping is on.
    pub fn used(&mut self, feature: crate::install_ping::Feature) {
        if !self.install_ping_on() {
            return;
        }
        let today = crate::install_ping::utc_date(std::time::SystemTime::now());
        self.usage
            .use_feature(feature, &today, std::time::Instant::now());
    }

    /// The pass's look at what the person has done since the last: this
    /// studio's own edits (a collaborator's never enter the undo stack),
    /// the transport, a shared song.
    fn count_usage(&mut self) {
        use crate::install_ping::{Counted, Feature, Milestone};
        if !self.install_ping_on() {
            return;
        }
        let generation = self.history.generation();
        if generation != self.usage_generation {
            self.usage_generation = generation;
            let mut found = Vec::new();
            if let Some(command) = self.history.last_applied() {
                crate::install_ping::usage_of(&command.to_edit(), &mut found);
            }
            for counted in found {
                match counted {
                    Counted::Reached(m) => self.reached(m),
                    Counted::Used(f) => self.used(f),
                }
            }
        }
        if self.transport.as_ref().is_some_and(|t| t.is_playing()) {
            self.used(Feature::Playback);
            if !self.usage.has_seen(Milestone::NotePlayed)
                && self
                    .project
                    .clips
                    .iter()
                    .any(|(_, clip)| match &clip.source {
                        ClipSource::Notes(notes) => !notes.notes.is_empty(),
                        _ => false,
                    })
            {
                self.reached(Milestone::NotePlayed);
            }
        }
        if self.collab.as_ref().is_some_and(|c| c.ended().is_none()) {
            self.used(Feature::Collab);
        }
    }

    /// A later send the same day, when §9 has news and its waits are over.
    fn pump_usage(&mut self) {
        use std::sync::atomic::Ordering;
        let now = std::time::Instant::now();
        // After the notice and its grace, whether or not this run sent the
        // day's first: a second launch the same day has news of its own.
        if self.ping_sender.is_none()
            || !self.settings.ping_notice_said
            || self.ping_due_at.is_some()
            || self.ping_busy.load(Ordering::Acquire)
            || self.ping_refused.load(Ordering::Acquire)
            || !self.usage.wants_send(now)
            || !self.install_ping_on()
        {
            return;
        }
        let Some(path) = self.install_ping_path() else {
            return;
        };
        let today = crate::install_ping::utc_date(std::time::SystemTime::now());
        let Some(file) = crate::install_ping::PingFile::read(&path) else {
            self.usage.defer(now);
            return;
        };
        self.usage.acknowledged(&file);
        // Only once today's first has been recorded: a day whose first was
        // refused or given up on is over (§4), and a new UTC day's first is
        // the next launch's.
        if file.last_sent.as_deref() != Some(today.as_str())
            || file.sends_on(&today) >= crate::install_ping::SENDS_A_DAY
        {
            // Asked again a batch from now, not every frame.
            self.usage.defer(now);
            return;
        }
        self.send_ping(path, today);
    }

    /// The notice, for a launch that shows no start menu — a project named
    /// on the command line (hub card 0645: that path was never counted). Said
    /// as a toast, once, and the ping follows it as it follows the menu's.
    pub fn say_ping_notice_without_menu(&mut self) {
        use fontelle_ui::document::StudioHost;
        if !self.ping_notice_due() {
            return;
        }
        self.session_notices
            .push(crate::install_ping::NOTICE_WITHOUT_MENU.to_string());
        self.set_ping_notice_said();
    }

    /// The pass's turn of the install ping: this run's, once its notice's
    /// grace is over.
    fn pump_install_ping(&mut self) {
        self.count_usage();
        self.pump_usage();
        if self
            .ping_due_at
            .is_some_and(|at| std::time::Instant::now() >= at)
        {
            self.ping_due_at = None;
            self.start_install_ping();
        }
    }

    /// Sends today's install ping on a thread of its own, if one is due —
    /// `main` calls it once a launch (hub card 0428), and on the first
    /// launch it is called again once the notice has been up its grace
    /// (hub card 0645). Nothing waits on it, and nothing it meets is shown.
    pub fn start_install_ping(&mut self) {
        // Started already, or the notice was said in this run and its grace
        // is not over: `pump_install_ping` asks again when it is.
        if self.ping_started || self.ping_due_at.is_some() {
            return;
        }
        if self.ping_sender.is_none() {
            return;
        }
        let Some(path) = self.install_ping_path() else {
            return;
        };
        let today = crate::install_ping::utc_date(std::time::SystemTime::now());
        let file = crate::install_ping::PingFile::read(&path);
        if !crate::install_ping::due(
            self.settings.ping_notice_said,
            !self.install_ping_on(),
            file.as_ref(),
            &today,
        ) {
            return;
        }
        self.ping_started = true;
        self.send_ping(path, today);
    }

    /// One send on a thread of its own, with all §9 knows of.
    fn send_ping(&mut self, path: PathBuf, today: String) {
        use std::sync::atomic::Ordering;
        let Some(sender) = self.ping_sender.clone() else {
            return;
        };
        let channel = if crate::distribution::Distribution::here().store().is_some() {
            "steam"
        } else if self.settings.beta_updates {
            "beta"
        } else {
            "stable"
        };
        let ping = crate::install_ping::Ping {
            path,
            version: env!("CARGO_PKG_VERSION").to_string(),
            channel: channel.to_string(),
            today,
            milestones: self.usage.reached(),
            used: self.usage.used(),
        };
        self.usage.sending(std::time::Instant::now());
        self.ping_busy.store(true, Ordering::Release);
        let busy = self.ping_busy.clone();
        let refused = self.ping_refused.clone();
        let spawned = std::thread::Builder::new()
            .name("install-ping".into())
            .spawn(move || {
                let answer = ping.run(|body| sender(body), std::thread::sleep);
                if answer == crate::install_ping::PingAnswer::Refused {
                    refused.store(true, Ordering::Release);
                }
                busy.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.ping_busy.store(false, Ordering::Release);
        }
    }

    /// Writes down that `current` is the version running — `main` calls it
    /// once per window opened, before [`count_launch`](Self::count_launch)
    /// — and keeps whether that makes this launch an update.
    pub fn note_version(&mut self, current: &str) {
        let before = self.settings.last_version.clone();
        self.just_updated = self.settings.note_version(current);
        self.new_rows = match &before {
            Some(before) if self.just_updated => {
                crate::settings::rows_added_between(&crate::settings::SETTING_ROWS, before, current)
            }
            _ => Vec::new(),
        };
        if self.settings.last_version != before
            && let Err(e) = self.save_settings()
        {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    /// One more launch of the studio, counted in the settings and written
    /// back — `main` calls it once per window opened. What the start menu's
    /// support line is timed by, and nothing else (hub card 0427).
    pub fn count_launch(&mut self) {
        self.count_launch_on_day(crate::settings::today());
    }

    /// [`count_launch`](Self::count_launch) on a given day, in days since
    /// 1970 — the day is the test's to say. Also counts the day toward the
    /// beta invitation (`Settings::count_use_day`).
    pub fn count_launch_on_day(&mut self, day: u32) {
        let before = self.settings.launches;
        self.settings.count_launch();
        let new_day = self.settings.count_use_day(day);
        if (self.settings.launches != before || new_day)
            && let Err(e) = self.save_settings()
        {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    /// Whether to ask now. A Steam copy is updated by Steam and has no beta
    /// channel of ours to offer.
    fn beta_invite_due(&self) -> bool {
        self.settings.beta_invite_due()
            && crate::distribution::Distribution::here().store().is_none()
    }

    /// The invitation's answer, whichever it is, written down at once so it
    /// is never asked again.
    fn answer_beta_invite(&mut self, yes: bool) {
        self.settings.beta_invite_said = true;
        if yes {
            self.settings.beta_updates = true;
            self.message = Some(
                "Beta updates on \u{2014} the start menu will offer the next beta".to_string(),
            );
        }
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    pub fn with_settings_path(mut self, path: PathBuf) -> Self {
        let (settings, error) = Settings::load_from(&path);
        self.preset_bank.set_user_dir(settings.user_preset_dir());
        self.settings = settings;
        if let Some(e) = error {
            self.message = Some(e.to_string());
        }
        self.projects.set_order(self.settings.project_order);
        self.settings_path = Some(path);
        self.theme = self
            .theme_library()
            .load(self.settings.theme_name.as_deref().unwrap_or_default())
            .unwrap_or_else(fontelle_ui::Theme::dark_default);
        self.theme_revision += 1;
        self.read_import_folder();
        self.adopt_old_preset_stars();
        self
    }

    // ----------------------------------------------------------- themes ---

    /// Where the theme library is: beside the settings file.
    fn themes_dir_for(settings_path: Option<&Path>) -> PathBuf {
        settings_path
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir)
            .join("themes")
    }

    /// The looks to choose from: the built-ins, and the user's files.
    pub fn theme_library(&self) -> crate::themes::ThemeLibrary {
        crate::themes::ThemeLibrary::new(Self::themes_dir_for(self.settings_path.as_deref()))
    }

    /// The look in use.
    pub fn theme(&self) -> fontelle_ui::Theme {
        self.theme.clone()
    }

    /// Puts `theme` on the window and remembers its name for next time.
    fn wear_theme(&mut self, theme: fontelle_ui::Theme) {
        self.settings.theme_name =
            (theme.name != fontelle_ui::Theme::dark_default().name).then(|| theme.name.clone());
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        // A shader that will not compile shows its section's colour; the
        // person wearing it is told which and why (hub card 0366).
        let problems = theme.shader_problems();
        if let Some((panel, why)) = problems.first() {
            let reason = why
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ");
            let more = match problems.len() {
                1 => String::new(),
                n => format!(" ({} more)", n - 1),
            };
            self.settings_toast = Some((
                format!(
                    "{}: the {} backdrop's shader does not compile, so it shows its colour{more} \u{2014} {reason}",
                    theme.name,
                    panel.label()
                ),
                false,
            ));
        }
        self.theme = theme;
        self.theme_revision += 1;
        self.touch();
    }

    /// Wears the library's look called `name`.
    pub fn choose_theme(&mut self, name: &str) -> bool {
        match self.theme_library().load(name) {
            Some(theme) => {
                if theme != self.theme {
                    self.wear_theme(theme);
                }
                true
            }
            None => false,
        }
    }

    /// Changes the look in use — on a copy of it if it is built in, so a
    /// built-in look is never written over. The copy is called
    /// "Midnight (mine)", saved into the library and worn.
    fn edit_theme(&mut self, edit: impl FnOnce(&mut fontelle_ui::Theme)) -> Result<(), String> {
        let library = self.theme_library();
        let mut theme = self.theme.clone();
        if fontelle_ui::Theme::builtins()
            .iter()
            .any(|t| t.name == theme.name)
        {
            theme.name = library.unique_name(&format!("{} (mine)", theme.name));
        }
        edit(&mut theme);
        if theme == self.theme {
            return Ok(());
        }
        library.save(&theme)?;
        self.wear_theme(theme);
        Ok(())
    }

    /// Puts the picture at `path` behind `panel`, inside the theme, or takes
    /// it off with `None`. A file that is not a picture is refused before
    /// anything is copied.
    pub fn set_backdrop_from(
        &mut self,
        panel: fontelle_ui::theme::BackdropPanel,
        path: Option<&Path>,
    ) -> Result<(), String> {
        let backdrop = match path {
            Some(path) => {
                let bytes = std::fs::read(path)
                    .map_err(|e| format!("could not read {}: {e}", path.display()))?;
                Some(
                    fontelle_ui::theme::Backdrop::from_image_bytes(&bytes, self.picture_strength())
                        .map_err(|e| e.to_string())?,
                )
            }
            None => None,
        };
        if backdrop.is_none() && self.theme.backdrops.get(panel).is_none() {
            return Ok(());
        }
        self.edit_theme(|theme| theme.backdrops.set(panel, backdrop))
    }

    /// How strongly the pictures show: the strongest one's, or where a first
    /// picture starts.
    fn picture_strength(&self) -> f32 {
        fontelle_ui::theme::BackdropPanel::ALL
            .iter()
            .filter_map(|panel| self.theme.backdrops.get(*panel))
            .map(|b| b.opacity)
            .fold(None, |most: Option<f32>, o| {
                Some(most.map_or(o, |m| m.max(o)))
            })
            .unwrap_or(DEFAULT_PICTURE_STRENGTH)
    }

    /// How see-through the panels are: 0 solid, up to [`MAX_SEE_THROUGH`].
    fn see_through(&self) -> f32 {
        1.0 - f32::from(self.theme.palette.panel.0[3]) / 255.0
    }

    /// Writes the look in use to `path`, a `.fontelletheme` to send.
    pub fn export_theme_to(&self, path: &Path) -> Result<(), String> {
        std::fs::write(path, self.theme.to_json())
            .map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    /// Adds the theme at `path` to the library and wears it. Answers the
    /// name it is listed under.
    pub fn import_theme_from(&mut self, path: &Path) -> Result<String, String> {
        let library = self.theme_library();
        let name = library.import(path)?;
        if let Some(theme) = library.load(&name) {
            self.wear_theme(theme);
        }
        Ok(name)
    }

    /// The settings page's rows for this studio: the settings', with a
    /// section's picture rows under every section the theme has a picture in.
    fn setting_rows(&self) -> Vec<crate::settings::SettingRow> {
        use crate::settings::SettingRow;
        let mut rows = crate::settings::setting_rows_with(&self.settings, |panel| {
            self.theme.backdrops.get(panel).is_some()
        });
        // A copy a store updates has no update switches to offer: the start
        // menu's line says who updates it (hub card 0429).
        if self.updater.is_managed() {
            rows.retain(|row| {
                !matches!(
                    row,
                    SettingRow::Heading("Updates")
                        | SettingRow::CheckForUpdates
                        | SettingRow::BetaUpdates
                )
            });
        }
        rows
    }

    /// Changes `panel`'s picture in the theme, on a copy if it is built in.
    fn edit_picture(
        &mut self,
        panel: fontelle_ui::theme::BackdropPanel,
        edit: impl FnOnce(&mut fontelle_ui::theme::Backdrop),
    ) {
        let Some(mut picture) = self.theme.backdrops.get(panel).cloned() else {
            return;
        };
        edit(&mut picture);
        // In place, so the picture keeps its place in the section's stack.
        let result = self.edit_theme(|t| {
            for layer in t.backdrops.layers_mut(panel).iter_mut().rev() {
                if let fontelle_ui::theme::Layer::Image(b) = layer {
                    *b = picture;
                    break;
                }
            }
        });
        if let Err(e) = result {
            self.message = Some(e);
        }
    }

    /// The settings page's Appearance buttons: a picker, then the work.
    fn press_theme_row(&mut self, row: crate::settings::SettingRow) {
        use crate::settings::SettingRow;
        let start = self.settings.projects_dir.clone();
        let result = match row {
            SettingRow::Backdrop(panel) if self.theme.backdrops.get(panel).is_some() => self
                .set_backdrop_from(panel, None)
                .map(|()| format!("{} picture taken off", panel.label())),
            SettingRow::Backdrop(panel) => match crate::desktop::choose_open_file(
                &format!("A picture behind the {}", panel.label().to_lowercase()),
                start.as_deref(),
                "*.png *.jpg *.jpeg",
            ) {
                Ok(Some(path)) => self
                    .set_backdrop_from(panel, Some(&path))
                    .map(|()| format!("{} picture set, in {}", panel.label(), self.theme.name)),
                Ok(None) => return,
                Err(e) => Err(e),
            },
            SettingRow::ImportTheme => match crate::desktop::choose_open_file(
                "Import a theme",
                start.as_deref(),
                &format!("*.{}", fontelle_ui::theme::THEME_EXTENSION),
            ) {
                Ok(Some(path)) => self
                    .import_theme_from(&path)
                    .map(|name| format!("Wearing {name}, now in your themes")),
                Ok(None) => return,
                Err(e) => Err(e),
            },
            SettingRow::SaveTheme => {
                let name = format!(
                    "{}.{}",
                    crate::themes::file_stem(&self.theme.name),
                    fontelle_ui::theme::THEME_EXTENSION
                );
                match crate::desktop::choose_save_file("Save this theme", &name, start.as_deref()) {
                    Ok(Some(path)) => self
                        .export_theme_to(&path)
                        .map(|()| format!("Saved {}", crate::desktop::elide_path(&path, 2))),
                    Ok(None) => return,
                    Err(e) => Err(e),
                }
            }
            _ => return,
        };
        match result {
            // Unless wearing it had something more to say.
            Ok(said) => {
                if self.settings_toast.is_none() {
                    self.settings_toast = Some((said, false));
                }
            }
            Err(why) => self.message = Some(why),
        }
        self.touch();
    }

    /// Reads the folder the Import tab opens on, **now**, rather than the
    /// first time somebody opens the tab.
    ///
    /// > *"make your audio files load on startup instead of being when you
    /// > open the import audio section"*
    ///
    /// The same rule [`scan_plugins`](Self::scan_plugins) follows: startup is
    /// where a wait is expected, and a tab that fills in a beat after you
    /// look at it is not. The studio calls this while it is opening; a
    /// session built with its own settings file reads the folder as it takes
    /// them. Switching the tab to another kind still reads that kind's folder
    /// when it is asked for.
    pub fn read_import_folder(&mut self) {
        self.ensure_import_bank();
    }

    /// Where this session's settings are read from and written to, when it
    /// was given a path of its own rather than the real config file.
    pub fn settings_path(&self) -> Option<&Path> {
        self.settings_path.as_deref()
    }

    /// Gives the session the update check the launch decided on — the real
    /// one, or the disabled one when the settings say not to ask.
    pub fn with_updater(mut self, mut updater: Updater) -> Self {
        updater.set_channel(self.settings.update_channel());
        self.updater = updater;
        self
    }

    /// Whether the settings say the start menu may ask GitHub for a newer
    /// release.
    pub fn checks_for_updates(&self) -> bool {
        self.settings.check_for_updates
    }

    /// The offer of Compatible plugin graphics, answered: 0 turns it on and
    /// asks the window to restart, 1 is "Don't ask again", anything else
    /// "Not now".
    fn answer_graphics_offer(&mut self, answer: usize) {
        match answer {
            0 => {
                self.settings.compatible_plugin_graphics = true;
                self.message = Some(match self.save_settings() {
                    Err(e) => format!("could not write settings: {e}"),
                    // Only a binary that knows where it is can start itself
                    // again; otherwise the person does it.
                    Ok(()) if std::env::current_exe().is_err() => {
                        "Compatible plugin graphics is on. Restart Fontelle to finish".to_string()
                    }
                    Ok(()) => {
                        self.restart_request = true;
                        "Compatible plugin graphics is on \u{2014} restarting".to_string()
                    }
                });
            }
            1 => {
                self.settings.never_ask_compatible_graphics = true;
                self.message = Some(match self.save_settings() {
                    Ok(()) => "Not asked again \u{2014} it is in Settings \u{2192} Compatible \
                               plugin graphics"
                        .to_string(),
                    Err(e) => format!("could not write settings: {e}"),
                });
            }
            _ => {}
        }
        self.touch();
    }

    /// Writes the settings to the file this session was pointed at — and
    /// with none, nowhere: a session with no settings file keeps them in
    /// memory (see `Session::new`).
    fn save_settings(&self) -> std::io::Result<()> {
        match &self.settings_path {
            Some(path) => self.settings.save_to(path),
            None => Ok(()),
        }
    }

    /// Gives the session the graph channel and the live end of the graph
    /// already in it, so instrument changes and fader moves reach a running
    /// stream. Without one it still edits — it just cannot be heard until the
    /// next launch, which is what the offline paths want.
    ///
    /// The two arrive together on purpose. `controls` belongs to the graph the
    /// caller realised and handed to `graph_channel`; a session given the
    /// channel but not the controls would have a mixer whose faders moved the
    /// document silently, which is the exact bug this pairing makes
    /// unwritable.
    pub fn with_graphs(
        mut self,
        graphs: GraphPublisher,
        controls: HashMap<MixerTrackId, std::sync::Arc<fontelle_engine::TrackControls>>,
    ) -> Self {
        self.graphs = Some(graphs);
        self.track_controls = controls;
        self
    }

    /// Keeps the voice meters the first graph was built with.
    ///
    /// The same reason `with_spectrum_taps` exists: without it a session only
    /// learns about them on its first *rebuild*, so a project opened on a
    /// synth would say "0 voices" while it played until something else
    /// changed the graph.
    pub fn with_voice_meters(
        mut self,
        meters: HashMap<ChannelId, std::sync::Arc<fontelle_engine::VoiceMeter>>,
    ) -> Self {
        self.voice_meters = meters;
        self
    }

    /// Keeps the instrument scopes the first graph was built with — the
    /// rings the sky through Flopsynth's canopy reads. `with_voice_meters`'
    /// reason exactly: without it the sky heard nothing until the first
    /// rebuild, which is how it was found.
    pub fn with_scope_taps(
        mut self,
        taps: HashMap<ChannelId, std::sync::Arc<fontelle_engine::SpectrumTap>>,
    ) -> Self {
        self.scope_taps = taps;
        self
    }

    /// Keeps the analyser taps the first graph was built with.
    ///
    /// Without this a session only learns about them on its first *rebuild*,
    /// so a project opened with an EQ already on a track would draw no
    /// spectrum until something else changed the graph — which is the kind of
    /// bug that looks like the feature is broken rather than unwired. See
    /// [`crate::Realised::spectrum_taps`].
    pub fn with_spectrum_taps(
        mut self,
        taps: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::SpectrumTap>>,
    ) -> Self {
        self.spectrum_taps = taps;
        self
    }

    /// The pitch traces the realised graph writes, so a corrector's window can
    /// draw them — [`with_spectrum_taps`](Self::with_spectrum_taps)'s sibling
    /// and the same reason (`docs/tune-plan.md` §7.3).
    pub fn with_tune_taps(
        mut self,
        taps: HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::TuneTap>>,
    ) -> Self {
        self.tune_taps = taps;
        self
    }

    /// The parameter addresses the realised graph answers to, so automation
    /// can be compiled at the right nodes — see [`crate::Realised::param_nodes`].
    ///
    /// Separate from [`with_graphs`](Self::with_graphs) rather than bundled
    /// into it because a session that never rebuilds its graph still needs
    /// this, and a caller that forgets it gets automation that draws and does
    /// nothing — which is the failure this whole pass exists to avoid, so it
    /// is worth a named method rather than a third positional argument.
    pub fn with_param_nodes(
        mut self,
        param_nodes: HashMap<fontelle_types::ParamAddress, NodeId>,
    ) -> Self {
        self.param_nodes = param_nodes;
        self
    }

    /// Gives the session somewhere to send auditions (TDD §14.1's live path).
    pub fn with_audition(mut self, sink: Box<dyn fontelle_types::EventSink>) -> Self {
        self.set_audition(sink);
        self
    }

    /// [`with_audition`](Self::with_audition) in place, for a session that has
    /// already been built.
    pub fn set_audition(&mut self, sink: Box<dyn fontelle_types::EventSink>) {
        self.audition = Some(sink);
    }

    /// Scans the soundfont folders, creating the default one on a first run.
    ///
    /// Returns the folder it had to create, if it did — worth telling the user
    /// about exactly once, because it is where their soundfonts go.
    pub fn open_bank(&mut self) -> Option<PathBuf> {
        let dirs = self.settings.soundfont_dirs_or_default();
        self.bank = self.bank_over(dirs.dirs);
        self.bank.rescan();
        // Remembered, so the default is only chosen once and any folder the
        // user adds with `--soundfonts` survives a restart.
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
        dirs.created
    }

    /// The bank over the person's `dirs`, with every Supporter Pack's
    /// soundfonts on a shelf beside them.
    fn bank_over(&self, dirs: Vec<PathBuf>) -> SoundfontBank {
        let mut bank = SoundfontBank::new(dirs);
        for pack in &self.supporter_packs {
            bank.add_shelf(pack.soundfonts(), pack.name.clone());
        }
        bank
    }

    /// The Supporter Packs this session lists content from — what the
    /// launch found (`supporter_pack::installed_packs`), or a test's.
    pub fn with_supporter_packs(
        mut self,
        packs: Vec<crate::supporter_pack::SupporterPack>,
    ) -> Self {
        self.supporter_packs = packs;
        self
    }

    /// The soundfont bank as it stands.
    pub fn soundfont_bank(&self) -> &SoundfontBank {
        &self.bank
    }

    /// Reads the projects folder the settings name, if they name one.
    ///
    /// Separate from [`Session::open_bank`] because the two folders answer
    /// unrelated questions, and because **there is no default projects
    /// folder**: INVARIANT 10 says Fontelle writes nothing outside places the
    /// user named, and `~/Documents` is not one of them. `None` means ask.
    pub fn open_projects(&mut self) {
        self.projects.set_dir(self.settings.projects_dir.clone());
        self.touch();
    }

    /// The projects this machine was last in, newest first — the start
    /// menu's list. Each is marked with whether its bundle is still there,
    /// because a project that was moved or deleted is drawn dead rather than
    /// dropped: the person who moved it is the one to say so.
    pub fn recent_projects(&self) -> Vec<RecentProject> {
        self.settings
            .recent_projects
            .iter()
            .map(|path| RecentProject {
                name: path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                exists: path.join("project.json").is_file(),
                path: path.clone(),
            })
            .collect()
    }

    /// Opens the bundle at `path`, leaving what is open behind.
    ///
    /// The start menu's *Recent* rows and its *Open…* both land here; the
    /// Projects tab's rows go through [`StudioHost::open_project`] by index.
    /// One bundle that is not there any more is an error naming it, not an
    /// empty studio.
    pub fn open_project_path(&mut self, path: &Path) -> Result<(), String> {
        let done = self.open_project_path_inner(path);
        if done.is_ok() {
            self.reached(crate::install_ping::Milestone::ProjectOpened);
        }
        done
    }

    fn open_project_path_inner(&mut self, path: &Path) -> Result<(), String> {
        if !path.join("project.json").is_file() {
            // The name and the end of the folder, not the whole path: the
            // sentence is drawn on the start menu, and a path from `/tmp`
            // down does not fit two lines there.
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let folder = path
                .parent()
                .map(|parent| crate::desktop::elide_path(parent, 2))
                .unwrap_or_default();
            return Err(format!(
                "{name} is not there any more \u{2014} it was in {folder}"
            ));
        }
        let opened = self.open_bundle(path).map_err(|e| e.to_string())?;
        self.adopt(opened, path.to_path_buf());
        Ok(())
    }

    /// Takes the `index`th recent project off the list.
    pub fn forget_recent(&mut self, index: usize) {
        let Some(path) = self.settings.recent_projects.get(index).cloned() else {
            return;
        };
        self.settings.forget_project(&path);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    /// Puts `path` at the top of the recent list and writes the settings.
    ///
    /// Called from the three places a bundle path enters the session —
    /// [`adopt`](Self::adopt) and [`save_as`](Self::save_as) — so nothing
    /// that opens or names a project can forget to.
    fn remember_project(&mut self, path: &Path) {
        self.settings.remember_project(path);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    /// Names the project after the folder it lives in (see
    /// [`adopt`](Self::adopt) for why the folder wins).
    ///
    /// Through a command, like every change to the document (INVARIANT 9),
    /// but **not through the history**: the name follows the folder, and an
    /// undo that put the old name back would put a title on the window that
    /// no folder has. For the same reason it is each machine's own — a
    /// joiner's copy may be "Song (2)" — and never crosses a wire
    /// (`docs/collab-plan.md` §5.2, F7).
    fn name_after(&mut self, path: &Path) {
        if let Some(stem) = path.file_stem() {
            let _ =
                fontelle_model::RenameProject::new(stem.to_string_lossy()).apply(&mut self.project);
        }
    }

    /// Opens a bundle, reading back every file it names — and finding one
    /// that is not where the song says in this studio's soundfont folders
    /// (`bundle::resolve`).
    fn open_bundle(&self, path: &Path) -> Result<crate::OpenedProject, crate::OpenError> {
        crate::open_project_with(path, &self.library_dirs())
    }

    /// Shares the open song: this studio becomes the host of a session over
    /// `transport` (`docs/collab-plan.md` §2, §4.3).
    ///
    /// A song has to be a file to be shared — the joiner's copy is a copy of
    /// a bundle — so a song never saved is refused (the window asks for a
    /// name first), and unsaved changes are saved.
    pub fn share(
        &mut self,
        transport: Box<dyn fontelle_net::Transport>,
        options: crate::collab::CollabOptions,
    ) -> Result<(), String> {
        let done = self.share_inner(transport, options);
        if done.is_ok() {
            self.reached(crate::install_ping::Milestone::CollabHosted);
        }
        done
    }

    fn share_inner(
        &mut self,
        transport: Box<dyn fontelle_net::Transport>,
        options: crate::collab::CollabOptions,
    ) -> Result<(), String> {
        if self.collab.as_ref().is_some_and(|c| c.ended().is_none()) {
            return Err("this studio is in a session already".into());
        }
        if self.bundle.is_none() {
            return Err("save the song before sharing it".into());
        }
        if self.dirty {
            fontelle_ui::document::DocumentHost::save(self)?;
        }
        // A copy is only a copy if it carries its samples (§7.1).
        if self.collect_assets()? {
            fontelle_ui::document::DocumentHost::save(self)?;
        }
        self.history.set_mint_space(None);
        self.history.open_outbox();
        self.start_saying_missing_plugins();
        let mut transport = transport;
        if let Some(wake) = &self.wake {
            transport.set_wake(wake.clone());
        }
        // Whoever the settings block is refused however the share began.
        let mut options = options;
        for key in self.blocked_keys() {
            if !options.blocked.contains(&key) {
                options.blocked.push(key);
            }
        }
        self.collab = Some(crate::collab::Collab::host(transport, options));
        self.tell_plugins_here();
        self.told_end = false;
        self.touch();
        Ok(())
    }

    /// Collects every file the song uses into its bundle (TDD §17.1's
    /// *Export Bundle*, `docs/collab-plan.md` §7.1, F23), and says whether
    /// anything moved.
    ///
    /// A sample or a recording is **copied** to `assets/<its SHA-256>.<ext>`
    /// and every reference to it follows, bundle-relative: a copy of the
    /// bundle is then a copy of the song. A soundfont is not — it can be
    /// hundreds of megabytes, and it belongs in the bank — but its reference
    /// gains its real hash, so another machine can find its own copy of it.
    /// Nothing is moved or deleted from where it was. A file that is not on
    /// this machine is left as it is: there is nothing to collect.
    ///
    /// Applied **outside the history**: where a file is kept is not the song,
    /// and an undo that put a sample back on somebody's desktop would un-share
    /// it without anybody asking.
    pub fn collect_assets(&mut self) -> Result<bool, String> {
        let bundle = self
            .bundle
            .clone()
            .ok_or("a song is collected into its bundle, and this one has none yet")?;
        let banks = self.library_dirs();
        let mut moves: Vec<(PathBuf, PathBuf, u64, u64)> = Vec::new();
        for file in self.project.files() {
            if moves.iter().any(|m| m.0 == file.path) {
                continue;
            }
            let Some(from) = crate::bundle::resolve(Some(&bundle), &file, &banks) else {
                continue;
            };
            let hash = fontelle_assets::content_hash::hash_file(&from)
                .map_err(|e| format!("{}: {e}", from.display()))?;
            let to = match file.kind {
                fontelle_types::AssetKind::Sample => {
                    let ext = from
                        .extension()
                        .map(|e| e.to_string_lossy().to_lowercase())
                        .unwrap_or_else(|| "wav".to_string());
                    // Its name, then what it is: see `library::sound_name`.
                    let name = crate::projects::safe_name(&crate::library::sound_name(&from));
                    let relative =
                        PathBuf::from("assets").join(format!("{name}.{:016x}.{ext}", hash.low));
                    let target = bundle.join(&relative);
                    if !target.is_file() {
                        std::fs::create_dir_all(bundle.join("assets"))
                            .map_err(|e| format!("{}: {e}", bundle.display()))?;
                        // Beside and renamed, so a copy cut off half way is
                        // never mistaken for the file.
                        let part = target.with_extension("part");
                        std::fs::copy(&from, &part)
                            .map_err(|e| format!("could not copy {}: {e}", from.display()))?;
                        std::fs::rename(&part, &target)
                            .map_err(|e| format!("{}: {e}", target.display()))?;
                    }
                    relative
                }
                _ => file.path.clone(),
            };
            if to != file.path || hash.low != file.content_hash || hash.size != file.size {
                moves.push((file.path.clone(), to, hash.low, hash.size));
            }
        }
        // And the files plugins loaded (`plugin_files`), written straight into
        // their states as a capture is: what the plugin holds is unchanged,
        // only where the song keeps the file.
        self.capture_plugin_states();
        let plugin_files = crate::plugin_files::collect(&mut self.project, &bundle)?;
        if plugin_files && moves.is_empty() {
            self.dirty = true;
            self.touch();
            return Ok(true);
        }
        if moves.is_empty() {
            return Ok(false);
        }
        for (from, to, hash, size) in &moves {
            self.library.relocate(from, to, *hash, *size);
        }
        let _ = fontelle_model::RelocateAssets::new(moves).apply(&mut self.project);
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        Ok(true)
    }

    /// While the song is shared, a sound brought in is collected into the
    /// bundle straight away, as sharing collected everything before it: the
    /// bundle is then the song, on this machine as on the others, and "is it
    /// here" is always answered by what is in it (`collab::files::Here`).
    fn collect_if_shared(&mut self) {
        if self.collab_live()
            && let Err(e) = self.collect_assets()
        {
            self.message = Some(e);
        }
    }

    /// Joins a shared song over `transport`: says hello, and waits for the
    /// song and for the answer to the question it asks (§4.3).
    ///
    /// **Unsaved work is asked about before anything else** (§4.4, rule 3):
    /// with changes nobody has saved this refuses, and the window runs the
    /// same save-or-discard question quitting does before it asks again.
    pub fn join(
        &mut self,
        transport: Box<dyn fontelle_net::Transport>,
        options: crate::collab::CollabOptions,
    ) -> Result<(), String> {
        if self.collab.as_ref().is_some_and(|c| c.ended().is_none()) {
            return Err("this studio is in a session already".into());
        }
        if self.dirty {
            return Err("save or discard the open song before joining another".into());
        }
        let done = self.begin_join(transport, options);
        if done.is_ok() {
            self.reached(crate::install_ping::Milestone::CollabJoined);
        }
        done
    }

    /// [`join`](Self::join), once whatever was unsaved has been asked about.
    fn begin_join(
        &mut self,
        mut transport: Box<dyn fontelle_net::Transport>,
        options: crate::collab::CollabOptions,
    ) -> Result<(), String> {
        let projects = self.projects.dir().map(Path::to_path_buf).ok_or_else(|| {
            "a joined song is copied into your projects folder \u{2014} choose one first"
                .to_string()
        })?;
        if let Some(wake) = &self.wake {
            transport.set_wake(wake.clone());
        }
        self.collab = Some(crate::collab::Collab::join(transport, options, projects));
        self.told_end = false;
        self.touch();
        Ok(())
    }

    /// One turn of the shared session, if there is one: this studio's edits
    /// go out and everybody else's come in. Once a tick, beside `poll_job`.
    pub fn pump_collab(&mut self) {
        self.land_share();
        if self.collab.is_none() {
            return;
        }
        let place = crate::collab::files::Place {
            bundle: self.bundle.clone(),
            banks: self.library_dirs(),
        };
        // Somebody else's edits never move this studio's selection: it
        // follows the channel, not its place in a list they can add to or
        // take from.
        let selected = self.selected_channel_id();
        let agreed = self.project.meta.shared_revision;
        let collab = self.collab.as_mut().expect("just checked");
        let effects = collab.pump(&mut self.project, &mut self.history, &place);
        self.note_agreement(agreed);
        if let Some(at) =
            selected.and_then(|id| self.channel_ids().iter().position(|other| *other == id))
        {
            self.selected = at;
        } else {
            self.selected = self
                .selected
                .min(self.project.channels.len().saturating_sub(1));
        }
        // Imports mint where the history does, so a sound this studio brings
        // in and one somebody else does at the same moment are two sounds
        // (F56).
        self.library.set_mint_space(self.history.mint_space());
        self.collab_effects(effects);
        self.share_singers();
    }

    /// Loads a file that has just arrived into whatever plays it: every clip
    /// and prefab whose audio it is, under the id the song gave it, and every
    /// instrument's samples out of it (§7.3).
    fn load_arrived(&mut self, hash: u64) {
        // A soundfont that arrived went into a soundfont folder: the list is
        // read again, or it is not there until a restart — *"copied
        // soundfonts from shared projects dont get added to that users
        // soundfont folder"* (2026-10-18).
        if self.project.files().iter().any(|file| {
            file.content_hash == hash
                && matches!(
                    file.kind,
                    fontelle_types::AssetKind::Sf2
                        | fontelle_types::AssetKind::Sf3
                        | fontelle_types::AssetKind::Sfz
                )
        }) {
            self.bank.rescan();
        }
        let banks = self.library_dirs();
        let bundle = self.bundle.clone();
        let mut samples: std::collections::BTreeMap<fontelle_types::AssetRef, Vec<u32>> =
            Default::default();
        for channel in self.project.channels.values() {
            for data in [&channel.patch_data, &channel.ab.other]
                .into_iter()
                .flatten()
            {
                for sample in fontelle_core::referenced_samples(data).unwrap_or_default() {
                    if sample.file.content_hash == hash {
                        let entry = samples.entry(sample.file).or_default();
                        if !entry.contains(&sample.sample) {
                            entry.push(sample.sample);
                        }
                    }
                }
            }
        }
        for file in self.project.files() {
            if file.content_hash != hash || samples.contains_key(&file) {
                continue;
            }
            if let Some(from) = crate::bundle::resolve_checked(bundle.as_deref(), &file, &banks)
                && let Err(e) = self.library.reload_audio(&file, &from)
            {
                self.message = Some(format!("{}: {e}", from.display()));
            }
        }
        for (file, wanted) in samples {
            let Some(from) = crate::bundle::resolve_checked(bundle.as_deref(), &file, &banks)
            else {
                continue;
            };
            let loaded = match file.kind {
                fontelle_types::AssetKind::Sample => self.library.reload_sample(&file, &from),
                _ => self.library.reload_sf2_samples(&file, &from, &wanted),
            };
            if let Err(e) = loaded {
                self.message = Some(format!("{}: {e}", from.display()));
            }
        }
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
    }

    /// The files waiting on the person before they are fetched — a soundfont,
    /// which goes into the bank, or anything big (§7.1, F29).
    pub fn fetch_question(&self) -> Option<crate::collab::FetchQuestion> {
        self.collab.as_ref()?.fetch_question()
    }

    pub fn answer_fetch(&mut self, fetch: bool) -> Result<(), String> {
        let collab = self.collab.as_mut().ok_or("there is nothing to fetch")?;
        collab.answer_fetch(fetch);
        self.touch();
        Ok(())
    }

    /// Asks again about every file the song names that is not here — the
    /// ones turned down, and the ones that failed.
    pub fn fetch_missing_again(&mut self) {
        let place = crate::collab::files::Place {
            bundle: self.bundle.clone(),
            banks: self.library_dirs(),
        };
        let Some(collab) = self.collab.as_mut() else {
            return;
        };
        for hash in collab.fetch_missing_again(&self.project, &place) {
            self.load_arrived(hash);
        }
        self.touch();
    }

    /// How far along the file `hash` is while it is on its way here.
    pub fn collab_fetching(&self, hash: u64) -> Option<f32> {
        self.collab.as_ref()?.fetching(hash)
    }

    /// How many times this studio has built its graph, for a test to count
    /// what a burst of somebody else's edits costs.
    pub fn graph_builds(&self) -> u64 {
        self.graph_builds
    }

    /// The files that have arrived whole in this session, by hash.
    pub fn files_received(&self) -> Vec<u64> {
        self.collab
            .as_ref()
            .map(|c| c.files_received().to_vec())
            .unwrap_or_default()
    }

    /// The files the open song names that are not on this machine, by hash.
    pub fn missing_files(&self) -> Vec<u64> {
        let place = crate::collab::files::Place {
            bundle: self.bundle.clone(),
            banks: self.library_dirs(),
        };
        crate::collab::files::missing(&self.project, &place.with(&self.project))
            .into_iter()
            .map(|entry| entry.hash)
            .collect()
    }

    fn collab_effects(&mut self, effects: Vec<crate::collab::Effect>) {
        use crate::collab::Effect;
        for effect in effects {
            match effect {
                // As far as the edits reach, and no further: a rebuild ends
                // every voice that was sounding, so somebody else moving a
                // note must cost what moving it here costs — a republish.
                Effect::Changed(reach) => {
                    use fontelle_model::wire::Reach;
                    self.dirty = true;
                    match reach {
                        Reach::Timeline => self.republish(),
                        Reach::Values => self.publish_values(),
                        Reach::Graph => {
                            self.patch_cache = None;
                            self.rebuild_graph();
                            self.say_new_missing_plugins();
                        }
                    }
                    self.touch();
                }
                Effect::Say(line) => {
                    self.message = Some(line);
                    self.touch();
                }
                Effect::FileArrived(hash) => {
                    if !self.install_arrived_singer(hash) {
                        self.load_arrived(hash);
                    }
                }
                Effect::Open(path) => {
                    let opened = match self.open_bundle(&path) {
                        Ok(opened) => opened,
                        Err(e) => {
                            self.message = Some(format!("could not open the copy: {e}"));
                            continue;
                        }
                    };
                    // Out of the way while the copy is adopted, so nothing
                    // that ends a session on a document swap ends this one.
                    let mut collab = self.collab.take();
                    self.adopt(opened, path);
                    let place = crate::collab::files::Place {
                        bundle: self.bundle.clone(),
                        banks: self.library_dirs(),
                    };
                    let more = collab
                        .as_mut()
                        .map(|c| c.went_live(&mut self.project, &mut self.history, &place))
                        .unwrap_or_default();
                    self.library.set_mint_space(self.history.mint_space());
                    self.collab = collab;
                    self.say_missing_plugins();
                    self.collab_effects(more);
                }
            }
        }
    }

    /// Says which plugins a joined song uses that this machine has not got
    /// — the slot is silent, and its settings are kept as they came. Said
    /// once, as the copy opens, rather than left to a status line the next
    /// message overwrites: a song that sounds different here and nobody said
    /// why reads as the session being broken.
    fn say_missing_plugins(&mut self) {
        self.start_saying_missing_plugins();
        let mut missing: Vec<String> = Vec::new();
        let states: Vec<fontelle_types::PluginState> = self
            .project
            .channels
            .values()
            .filter(|channel| channel.instrument == Some(fontelle_types::InstrumentKind::Plugin))
            .filter_map(|channel| channel.plugin.as_ref())
            .chain(
                self.project
                    .mixer
                    .tracks
                    .values()
                    .flat_map(|track| track.inserts.iter())
                    .filter_map(|insert| insert.plugin.as_ref()),
            )
            .cloned()
            .collect();
        // A song with no plugins asks nothing of the rack — a scan is a walk
        // of every plugin on the machine.
        if states.is_empty() {
            return;
        }
        self.plugins.scan_once();
        for state in &states {
            if self.plugins.scan().find(&state.key).is_none() && !missing.contains(&state.name) {
                missing.push(state.name.clone());
            }
        }
        if missing.is_empty() {
            return;
        }
        let (names, verb) = match missing.as_slice() {
            [one] => (one.clone(), "is"),
            [rest @ .., last] => (format!("{} and {last}", rest.join(", ")), "are"),
            [] => unreachable!(),
        };
        self.session_notices.push(format!(
            "{names} {verb} not installed here \u{2014} what plays through {} is silent on this \
             machine, and its settings are kept for the others.",
            if missing.len() == 1 { "it" } else { "them" }
        ));
    }

    /// Every plugin the open song plays that this computer has not got, one
    /// entry a plugin, with each place the song uses it.
    fn missing_plugins(&self) -> Vec<(fontelle_types::PluginState, Vec<String>)> {
        let mut missing: Vec<(fontelle_types::PluginState, Vec<String>)> = Vec::new();
        let mut note = |state: &fontelle_types::PluginState, place: String| {
            if self.plugins.scan().find(&state.key).is_some() {
                return;
            }
            match missing.iter_mut().find(|(s, _)| s.key == state.key) {
                Some((_, places)) => {
                    if !places.contains(&place) {
                        places.push(place);
                    }
                }
                None => missing.push((state.clone(), vec![place])),
            }
        };
        for channel in self.project.channels.values() {
            if channel.instrument == Some(fontelle_types::InstrumentKind::Plugin)
                && let Some(state) = &channel.plugin
            {
                note(state, format!("the instrument {}", channel.name));
            }
        }
        // The strips in the mixer's order, the master among them.
        let mut tracks = self.project.mixer.ordered_tracks();
        for track in self.project.mixer.tracks.keys() {
            if !tracks.contains(&track) {
                tracks.push(track);
            }
        }
        for track in tracks {
            let strip = &self.project.mixer.tracks[track];
            for insert in &strip.inserts {
                if let Some(state) = &insert.plugin {
                    note(state, format!("an effect on {}", strip.name));
                }
            }
        }
        missing
    }

    /// What [`set_audio_clip`](DocumentHost::set_audio_clip) actually
    /// writes for `data`: the route held in lane-style, and a change of
    /// stretch converted so the sound stays where it was.
    fn audio_clip_as_set(
        &mut self,
        clip: ClipId,
        mut data: fontelle_types::AudioClipData,
    ) -> fontelle_types::AudioClipData {
        // In lane-style the lane decides where a clip is heard; the editor's
        // route is kept as the clip had it, and a change to it says why.
        if self.lane_style()
            && let Some(ClipSource::Audio(held)) = self.project.clips.get(clip).map(|c| &c.source)
        {
            if data.mixer_track != self.project.clip_route(clip) {
                self.message = Some(
                    "In lane-style a clip plays through its lane\u{2019}s track \u{2014} move it to another lane to change that"
                        .to_string(),
                );
            }
            data.mixer_track = held.mixer_track;
        }
        // The clip's length on the arrangement follows its trim: a clip that
        // draws four bars and plays two is the picture lying about the sound.
        // Not its *speed*, though — a clip played at half speed still occupies
        // the block it was given, which is what makes a loop stretchable.
        // `run` republishes and bumps the revision, so the block on the
        // arrangement redraws with its new fades on the same frame.
        //
        // The editor's stretch chooser goes through here, and it is the same
        // switch the arrangement's toolbar is: a change of mode keeps the
        // sound where it was (`fontelle_model::with_stretch`), or the two
        // ways of turning stretch off would leave two different sounds.
        match self.project.clips.get(clip) {
            Some(held) => match &held.source {
                ClipSource::Audio(was) if was.stretch != data.stretch => {
                    let stretch = data.stretch;
                    let mut frozen = data;
                    frozen.stretch = was.stretch;
                    fontelle_model::with_stretch(&frozen, held, &self.project.tempo_map, stretch)
                }
                _ => data,
            },
            None => data,
        }
    }

    /// What the open song uses that this computer has not got, for the
    /// Share panel (F91): each plugin, by name, format and maker, with every
    /// place the song plays it; and each file a shared song names that could
    /// not be had, with why.
    ///
    /// > *"if there are plugins missing, it should tell you which plugins."*
    pub fn missing_here(&self) -> Vec<fontelle_ui::document::MissingItem> {
        use fontelle_ui::document::MissingItem;
        let mut items: Vec<MissingItem> = self
            .missing_plugins()
            .into_iter()
            .map(|(state, places)| {
                let mut what = format!("{} \u{2014} {}", state.name, state.key.format.label());
                if let Some(vendor) = &state.vendor {
                    what.push_str(", ");
                    what.push_str(vendor);
                }
                MissingItem {
                    what,
                    detail: format!("not installed here \u{2014} {}", places.join("; ")),
                }
            })
            .collect();
        let Some(collab) = self.collab.as_ref() else {
            return items;
        };
        let who = collab.host_name().unwrap_or("the host").to_string();
        for need in collab.singers() {
            if self.has_singer(&need.engine, &need.singer) {
                continue;
            }
            let (what, detail) = crate::collab::singers::missing_words(need, &who);
            items.push(MissingItem { what, detail });
        }
        let from = collab
            .host_name()
            .map(|host| format!("{host}\u{2019}s computer"))
            .unwrap_or_else(|| "the computer it came from".to_string());
        let place = crate::collab::files::Place {
            bundle: self.bundle.clone(),
            banks: self.library_dirs(),
        };
        // Only the files with a fetch problem are listed, so only they are
        // looked for on disk — see `files::missing_by`.
        let here = place.with(&self.project);
        for entry in crate::collab::files::missing_by(
            &self.project,
            |hash| collab.file_trouble(hash).is_some(),
            |entry| here.has(entry),
        ) {
            use crate::collab::Trouble;
            let why = match collab.file_trouble(entry.hash) {
                Some(Trouble::Asking) => "waiting for your yes to fetch it".to_string(),
                Some(Trouble::Declined) => "you chose not to fetch it".to_string(),
                Some(Trouble::NotThere) => format!("{from} does not have it either"),
                Some(Trouble::Damaged) => "it arrived damaged".to_string(),
                None => continue,
            };
            let name = crate::library::sound_name(std::path::Path::new(
                entry
                    .file_name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&entry.file_name),
            ));
            // Not the same file, but one by the same name: a different
            // version, which reads as "not recognised" unless it is said.
            let why = match here.namesake(&entry) {
                Some(found) => format!(
                    "you have a different version of it ({}) \u{2014} {why}",
                    found.display()
                ),
                None => why,
            };
            items.push(MissingItem {
                what: format!("{name} \u{2014} {}", file_kind(entry.kind)),
                detail: format!("{why} \u{2014} what plays it is silent here"),
            });
        }
        items
    }

    /// From now on, a plugin this computer has not got that arrives in the
    /// song is said ([`say_new_missing_plugins`](Self::say_new_missing_plugins));
    /// the ones the song has already are said as it opens, or not at all.
    fn start_saying_missing_plugins(&mut self) {
        if !crate::plugin_slots(&self.project).is_empty() {
            self.plugins.scan_once();
        }
        self.missing_plugins_said = Some(
            self.missing_plugins()
                .into_iter()
                .map(|(state, _)| format!("{}:{}", state.key.format.label(), state.key.id))
                .collect(),
        );
    }

    /// Whether this studio can sing as `engine`'s `singer`.
    fn has_singer(&self, engine: &str, singer: &str) -> bool {
        self.vocal
            .registry()
            .voices()
            .iter()
            .any(|v| v.backend == engine && v.info.id == singer)
    }

    /// The singers of a shared song (F93). A host says which its song uses
    /// whenever that changes, packing what it may send; a joiner asks about
    /// a sent one it has not got — its terms first.
    ///
    /// > *"collaborating doesn't share singer files currently like it does
    /// > with sound fonts and audio so you cannot sync singers you don't
    /// > share. please add this."*
    fn share_singers(&mut self) {
        let Some(collab) = self.collab.as_ref() else {
            return;
        };
        if !collab.is_live() {
            return;
        }
        if collab.is_host() {
            let mut used: Vec<(String, String)> = self
                .project
                .channels
                .values()
                .filter_map(|c| c.vocal.as_ref())
                .map(|v| (v.engine.clone(), v.singer.clone()))
                .collect();
            used.sort();
            used.dedup();
            if self.singers_said.as_ref() == Some(&used) {
                return;
            }
            let (needs, packs) = crate::collab::singers::needs_of(&self.project, &self.vocal);
            self.singers_said = Some(used);
            if let Some(collab) = self.collab.as_mut() {
                collab.offer_singers(needs, packs);
            }
            return;
        }
        if self.singer_question.is_some() {
            return;
        }
        let ask = collab
            .singers()
            .iter()
            .find(|need| {
                matches!(&need.offer, SingerOffer::Send { hash, .. }
                    if !self.singers_answered.contains(hash))
                    && !self.has_singer(&need.engine, &need.singer)
            })
            .cloned();
        if ask.is_some() {
            self.singer_question = ask;
            self.touch();
        }
    }

    /// A packed singer has arrived whole: installed, its terms agreed here —
    /// the person agreed before it was fetched — and the song sings with it.
    /// `false` when `hash` was not a singer.
    fn install_arrived_singer(&mut self, hash: u64) -> bool {
        let Some(packed) = self.collab.as_ref().and_then(|c| c.singer_pack(hash)) else {
            return false;
        };
        let Some(need) = self
            .collab
            .as_ref()
            .and_then(|c| {
                c.singers()
                    .iter()
                    .find(|n| matches!(n.offer, SingerOffer::Send { hash: h, .. } if h == hash))
            })
            .cloned()
        else {
            return true;
        };
        // Unpacked under the bank's own folder name — the name an install
        // from a folder keeps.
        let staging = self
            .vocal
            .voicebanks_dir()
            .join(format!(".incoming-{hash:016x}"));
        let name = match &need.offer {
            SingerOffer::Send { file_name, .. } => file_name
                .strip_suffix(".pack")
                .unwrap_or(file_name)
                .to_string(),
            _ => need.name.clone(),
        };
        let folder = staging.join(crate::projects::safe_name(&name));
        let installed = crate::collab::singers::unpack(&packed, &folder)
            .map_err(|e| e.to_string())
            .and_then(|()| self.vocal.install(&folder));
        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_file(&packed);
        match installed {
            Ok(_) => {
                let banks = fontelle_vocal::voicebanks::list(&self.vocal.voicebanks_dir());
                if let Some(bank) =
                    fontelle_vocal::voicebanks::bank_for_voice(&banks, &need.singer, None)
                {
                    self.vocal.agree_bank(&bank.id);
                }
                self.vocal.agree(&need.engine, &need.singer);
                self.session_notices.push(format!(
                    "{} arrived and is installed \u{2014} its terms agreed, and it sings.",
                    need.name
                ));
                self.republish();
                self.rebuild_graph();
            }
            Err(e) => self.session_notices.push(format!(
                "{} arrived, and could not be installed: {e}",
                need.name
            )),
        }
        self.touch();
        true
    }

    /// A plugin somebody put in the shared song that this computer has not
    /// got is said the moment it arrives, once (F91): it is silent here, and
    /// nothing else would say why.
    /// What anybody in a session may add without being allowed plugins:
    /// what this computer's scan has found, as far as it has looked. Not a
    /// scan of its own — that loads every plugin, and is not a thing to do
    /// at the press of Share.
    fn tell_plugins_here(&mut self) {
        let Some(collab) = self.collab.as_mut() else {
            return;
        };
        let scan = self.plugins.scan();
        collab.set_plugins_here(
            scan.instruments()
                .chain(scan.effects())
                .map(|p| p.key.clone())
                .collect(),
        );
    }

    fn say_new_missing_plugins(&mut self) {
        if self.missing_plugins_said.is_none() || crate::plugin_slots(&self.project).is_empty() {
            return;
        }
        self.plugins.scan_once();
        self.tell_plugins_here();
        let mut fresh = Vec::new();
        for (state, places) in self.missing_plugins() {
            let key = format!("{}:{}", state.key.format.label(), state.key.id);
            let said = self.missing_plugins_said.as_mut().expect("checked");
            if said.insert(key) {
                fresh.push(format!(
                    "{} ({}{}) is not installed here \u{2014} {} is silent on this computer, \
                     and the others still hear it.",
                    state.name,
                    state.key.format.label(),
                    state
                        .vendor
                        .as_ref()
                        .map(|v| format!(", {v}"))
                        .unwrap_or_default(),
                    places.join("; ")
                ));
            }
        }
        self.session_notices.extend(fresh);
    }

    /// The join's question, while it is waiting for an answer.
    pub fn join_question(&self) -> Option<&crate::collab::JoinQuestion> {
        self.collab.as_ref()?.question()
    }

    pub fn answer_join(&mut self, answer: crate::collab::JoinAnswer) -> Result<(), String> {
        let collab = self.collab.as_mut().ok_or("there is no join to answer")?;
        let effects = collab.answer(answer, &mut self.history)?;
        self.collab_effects(effects);
        self.touch();
        Ok(())
    }

    /// Stops sharing, or leaves the session and carries on alone with the
    /// copy (§10.3).
    pub fn leave_session(&mut self) {
        let agreed = self.project.meta.shared_revision;
        if let Some(collab) = self.collab.as_mut() {
            collab.leave(&mut self.project, &mut self.history);
            self.note_agreement(agreed);
            self.touch();
        }
    }

    /// What two copies agreed on as a session ended is written into the
    /// song in memory; the song asks to be saved so it reaches the disk, or
    /// the next join cannot tell the copies were ever the same.
    fn note_agreement(&mut self, before: Option<(fontelle_types::PersistentId, u64)>) {
        if self.project.meta.shared_revision != before {
            self.dirty = true;
        }
        self.note_end();
    }

    /// Tells the person once why the session ended: a line for what they
    /// did themselves, a card for what somebody else (or the network) did —
    /// a toast was gone before it was read, and the copy left open is theirs
    /// now, which they ought to know.
    fn note_end(&mut self) {
        if self.told_end {
            return;
        }
        let Some(collab) = &self.collab else {
            return;
        };
        let Some(why) = collab.ended() else {
            return;
        };
        self.told_end = true;
        if !collab.ended_by_others() {
            self.session_notices.push(why.to_string());
            return;
        }
        self.end_card = Some((end_card_lines(why), self.dirty && self.bundle.is_some()));
        self.touch();
    }

    /// Whether this studio is sharing, or has a shared song open.
    pub fn collab_live(&self) -> bool {
        self.collab.as_ref().is_some_and(|c| c.is_live())
    }

    /// Why the session ended, once it has.
    pub fn collab_ended(&self) -> Option<&str> {
        self.collab.as_ref()?.ended()
    }

    /// Who else is in the session.
    pub fn session_peers(&self) -> Vec<crate::collab::Peer> {
        self.collab
            .as_ref()
            .filter(|c| c.ended().is_none())
            .map(|c| c.peers())
            .unwrap_or_default()
    }

    /// Makes somebody view only, or lets them edit again (§10.1, F49).
    pub fn set_peer_view_only(&mut self, peer: u16, view_only: bool) -> Result<(), String> {
        let collab = self.collab.as_mut().ok_or("nothing is shared")?;
        collab.set_view_only(peer, view_only)?;
        self.touch();
        Ok(())
    }

    /// Takes somebody out of the session (§10.1, F49).
    pub fn remove_peer(&mut self, peer: u16) -> Result<(), String> {
        let collab = self.collab.as_mut().ok_or("nothing is shared")?;
        collab.remove(peer, &mut self.project)?;
        self.touch();
        Ok(())
    }

    /// Whether the host refuses this studio's edits — what the joiner's panel
    /// says before anybody tries one.
    pub fn session_view_only(&self) -> bool {
        self.collab
            .as_ref()
            .is_some_and(|c| c.ended().is_none() && c.view_only())
    }

    /// What the session has to tell the person — a refused edit, somebody
    /// joining — taken once.
    pub fn take_collab_notices(&mut self) -> Vec<String> {
        self.collab
            .as_mut()
            .map(|c| c.take_notices())
            .unwrap_or_default()
    }

    /// Who this studio is to the others, as the settings say — minting the
    /// studio's id, and writing it down, the first time it is asked for.
    fn collab_options(&mut self) -> crate::collab::CollabOptions {
        let had = self.settings.install.is_some();
        let install = self.settings.install_id();
        if !had && let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write the settings: {e}"));
        }
        let mut options = crate::collab::CollabOptions::new(self.settings.your_name(), install);
        options.pace = fontelle_net::Relay::from_setting(self.settings.relay.as_deref()).pace();
        options.identity = self.identity();
        options.blocked = self.blocked_keys();
        options
    }

    /// This install's key pair: the one beside the settings file, made there
    /// the first time it is asked for. Without a settings file — or with one
    /// whose folder cannot be written — one for this session alone, which
    /// says so: blocks against it would not outlive the session.
    fn identity(&mut self) -> crate::collab::Identity {
        if let Some(identity) = &self.identity {
            return identity.clone();
        }
        let made = match self.settings_path.as_ref().and_then(|p| p.parent()) {
            Some(dir) => crate::collab::Identity::load_or_create(&dir.join("identity.key"))
                .unwrap_or_else(|e| {
                    self.message = Some(format!(
                        "could not keep this studio's key ({e}) \u{2014} using one for now"
                    ));
                    crate::collab::Identity::generate()
                }),
            None => crate::collab::Identity::generate(),
        };
        self.identity = Some(made.clone());
        made
    }

    /// Who this studio proves itself as in shared songs, instead of the key
    /// beside the settings file — for tests.
    pub fn set_identity(&mut self, identity: crate::collab::Identity) {
        self.identity = Some(identity);
    }

    /// Every key the settings block, read back from hex.
    fn blocked_keys(&self) -> Vec<Vec<u8>> {
        self.settings
            .blocked
            .iter()
            .filter_map(|person| crate::collab::identity::unhex(&person.key))
            .collect()
    }

    /// Writes somebody just blocked into the settings, so every later share
    /// refuses them too.
    fn keep_blocked(&mut self, blocked: crate::collab::BlockedKey) {
        let key = crate::collab::identity::hex(&blocked.key);
        if !self.settings.blocked.iter().any(|p| p.key == key) {
            self.settings.blocked.push(crate::settings::BlockedPerson {
                key,
                name: blocked.name,
                when: fontelle_model::now_iso8601(),
            });
        }
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    /// Settings ▸ Sharing's Unblock on the `which`th blocked person: off the
    /// list, and let in again by a session being shared now.
    fn unblock(&mut self, which: usize) {
        if which >= self.settings.blocked.len() {
            return;
        }
        let gone = self.settings.blocked.remove(which);
        if let (Some(collab), Some(key)) = (
            self.collab.as_mut(),
            crate::collab::identity::unhex(&gone.key),
        ) {
            collab.unblock(&key);
        }
        self.message = Some(format!("{} can join your songs again", gone.name));
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    /// Takes somebody out of the session and keeps them out (Block).
    pub fn block_peer(&mut self, peer: u16) -> Result<(), String> {
        let collab = self.collab.as_mut().ok_or("nothing is shared")?;
        let blocked = collab.block(peer, &mut self.project)?;
        self.keep_blocked(blocked);
        Ok(())
    }

    /// The question a knock raises on the host: the first person waiting.
    fn knock_question(&self) -> Option<fontelle_ui::document::SessionQuestion> {
        let collab = self.collab.as_ref().filter(|c| c.ended().is_none())?;
        let knocks = collab.knocks();
        let first = knocks.first()?;
        let mut lines = vec![format!("{first} wants to join.")];
        lines.push(match knocks.len() - 1 {
            0 => "Let them into the song?".to_string(),
            1 => "Let them into the song? One more is waiting after them.".to_string(),
            n => format!("Let them into the song? {n} more are waiting after them."),
        });
        Some(fontelle_ui::document::SessionQuestion {
            lines,
            buttons: KNOCK_ANSWERS.map(str::to_string).to_vec(),
            // Enter lets them in (Ty, 2026-10-19: no click needed); Escape,
            // the last button, still turns them away. The card only takes
            // a key once it has been up a moment, so a stray Enter can't.
            default: 0,
        })
    }

    /// Shares the open song through the relay the settings name, the relay
    /// asked off this thread (§10.1). The code is in
    /// [`StudioHost::session`] once it has answered.
    fn start_sharing(&mut self) -> Result<(), String> {
        if self.sharing.is_some() || self.collab.as_ref().is_some_and(|c| c.ended().is_none()) {
            return Err("this studio is in a session already".into());
        }
        if self.bundle.is_none() {
            return Err("save the song before sharing it".into());
        }
        let relay = fontelle_net::Relay::from_setting(self.settings.relay.as_deref());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(fontelle_net::host(&relay, env!("CARGO_PKG_VERSION")));
        });
        self.sharing = Some(rx);
        // `told_end` stays as it is until the new session is in place
        // (`share`): until then `self.collab` is still the last one, and
        // clearing it here showed that session's ending card again (Ty,
        // 2026-10-20: *"it pops up the screen saying that the previous
        // person in the last session stopped sharing"*).
        self.touch();
        Ok(())
    }

    /// The relay's answer to a share, when it has come.
    fn land_share(&mut self) {
        let Some(answer) = self.sharing.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.sharing = None;
        let shared = answer.and_then(|(transport, _code)| {
            let mut options = self.collab_options();
            options.password = self.share_password.take();
            self.share(transport, options)
        });
        if let Err(why) = shared {
            let said = format!("Could not share the song \u{2014} {why}");
            self.message = Some(said.clone());
            self.session_notices.push(said);
        }
        self.touch();
    }

    /// Applies an edit somebody else made to the song
    /// (`docs/collab-plan.md` §5.4).
    ///
    /// Not onto the undo stack — undo is each person's own (§5.7) — and
    /// republished the way an undo is, because which of the rebuild, the
    /// republish and the mixer an edit needs is decided by hand at each of
    /// forty-odd call sites and a foreign edit could be any of them. Heavier
    /// than necessary, and exactly what an undo already costs.
    ///
    /// It marks the document **unsaved** (F12): a joiner's copy that was
    /// changed by somebody else is work nobody has saved yet, and closing it
    /// without being asked would lose it.
    pub fn apply_foreign(&mut self, edit: fontelle_model::Edit) -> Result<(), String> {
        self.history
            .apply_foreign(edit, &mut self.project)
            .map_err(|e| e.to_string())?;
        self.dirty = true;
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
        Ok(())
    }

    /// Loads singer engines from `folders` rather than Fontelle's own
    /// singers folder — for tests, and for anybody keeping engines elsewhere.
    pub fn set_singer_folders(&mut self, folders: Vec<PathBuf>) {
        self.vocal.set_folders(folders);
        self.republish();
        self.touch();
    }

    /// The voicebanks folder and the Fontelle Singer's runtimes over it,
    /// rather than Fontelle's own — for tests.
    pub fn set_voicebanks(
        &mut self,
        folder: PathBuf,
        builtins: Vec<fontelle_vocal::BuiltinBackend>,
    ) {
        self.vocal.set_voicebanks(folder, builtins);
        self.republish();
        self.touch();
    }

    /// Where Find singers reads its index and where Get it watches for the
    /// download; pages are not opened in a browser — for tests.
    pub fn set_catalogue_for_tests(&mut self, index: Option<PathBuf>, downloads: Option<PathBuf>) {
        self.vocal.set_catalogue(index, downloads);
        self.vocal.quiet_pages = true;
    }

    /// Opens engine windows on no screen — for tests.
    pub fn set_headless_singer_editors(&mut self, headless: bool) {
        self.vocal.headless_editors = headless;
    }

    /// Whether an engine's window is open.
    pub fn singer_editor_open(&self) -> bool {
        self.vocal.editor_open()
    }

    /// One frame of an engine's window: what it asked, applied — each batch
    /// one undo step — and the transport moved.
    fn pump_singer_editor(&mut self) {
        if !self.vocal.editor_open() {
            return;
        }
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        let sr = f64::from(self.options.sample_rate.max(1));
        let (playhead, playing) = self.transport.as_ref().map_or((0.0, false), |t| {
            (t.position_sample().max(0) as f64 / sr, t.is_playing())
        });
        let asks = self
            .vocal
            .tick_editor(&self.project, &tempo, playhead, playing);
        for command in asks.commands {
            self.let_go();
            self.run(command);
            self.let_go();
        }
        for why in asks.refused {
            self.message = Some(format!(
                "The singer's window asked for an edit that could not be made: {why}"
            ));
        }
        if let Some(select) = asks.select {
            self.vocal_select = Some(select);
        }
        if let Some(transport) = &self.transport {
            for t in asks.transport {
                match t {
                    fontelle_sing::Transport::Play => transport.play(),
                    fontelle_sing::Transport::Stop => transport.stop(),
                    fontelle_sing::Transport::Seek(seconds) => {
                        transport.seek((seconds.max(0.0) * sr).round() as i64)
                    }
                }
            }
        }
    }

    /// Points the session at a projects folder and remembers it. For tests,
    /// and for a `--projects <dir>` flag when there is one.
    pub fn set_projects_dir(&mut self, dir: Option<PathBuf>) {
        self.settings.projects_dir = dir.clone();
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.projects.set_dir(dir);
        self.touch();
    }

    /// Where the open project lives, if it has been saved anywhere.
    pub fn bundle_path(&self) -> Option<&Path> {
        self.bundle.as_deref()
    }

    /// Whether the document has a file yet.
    ///
    /// What the window asks before saving: a studio started with no arguments
    /// has a project and nowhere to put it, and the answer to Ctrl+S there is
    /// *"what shall I call it"* rather than an error.
    pub fn has_file(&self) -> bool {
        self.bundle.is_some()
    }

    /// Saves what is open into a **new** project of that name, in the projects
    /// folder, and stays in it.
    ///
    /// > *"when im not in a project yet, i currently cant save that blank no
    /// > project into a new project ... if i try to save and theirs no project
    /// > directory it can just make a new one."*
    ///
    /// The same move [`take_path`](Self::take_path) already made for a first
    /// recording, with the name asked for rather than assumed. A name is not a
    /// path: it is made safe and made unique inside the folder the user chose,
    /// which is **INVARIANT 10** — with no projects folder there is nowhere
    /// they have named, and the answer is a sentence rather than a guess at
    /// `~/Documents`.
    pub fn save_as(&mut self, name: &str) -> Result<(), String> {
        let done = self.save_as_inner(name);
        if done.is_ok() {
            self.reached(crate::install_ping::Milestone::ProjectSaved);
        }
        done
    }

    fn save_as_inner(&mut self, name: &str) -> Result<(), String> {
        let path = self.projects.new_project_path(name).ok_or_else(|| {
            "there is no projects folder yet \u{2014} choose one on the Projects tab".to_string()
        })?;
        // The **file name** is the project's name from here on, so what the
        // Projects tab lists and what the title bar says are the same word —
        // and it is the unique one, not the one that was typed, when the
        // folder already held it.
        self.name_after(&path);
        // A Save As of a song that already has a file is a **new song** that
        // remembers where it came from (`docs/collab-plan.md` §15, decision
        // 2): "Song" and "Song v2" are then two songs, and sharing one never
        // offers to replace the other on a friend's disk. The first save of
        // a song that has never had a file is that song.
        if self.bundle.is_some() {
            self.project.meta.fork();
        }
        self.project.meta.stamp_save(&self.settings.your_name());
        self.capture_plugin_states();
        crate::save_project(&self.project, &path).map_err(|e| e.to_string())?;
        self.remember_project(&path);
        self.bundle = Some(path);
        self.note_for_crashes();
        self.projects.rescan();
        self.dirty = false;
        self.touch();
        Ok(())
    }

    /// Makes a project of that name in the projects folder and opens it,
    /// leaving what is open behind. See [`DocumentHost::new_project`].
    pub fn new_project_named(&mut self, name: &str) -> Result<(), String> {
        let done = self.new_project_named_inner(name);
        if done.is_ok() {
            self.reached(crate::install_ping::Milestone::ProjectCreated);
        }
        done
    }

    fn new_project_named_inner(&mut self, name: &str) -> Result<(), String> {
        let path = self
            .projects
            .new_project_path(name)
            .ok_or_else(|| "no projects folder yet \u{2014} \"Change...\" picks one".to_string())?;
        // Written to disk before it is opened, so the thing in the list and
        // the thing on screen are the same thing from the first moment. A new
        // project that only exists in memory until somebody remembers to save
        // is the commonest way to lose one.
        let mut project = crate::blank_project(NEW_PROJECT_BARS, 120.0, self.options.sample_rate);
        if let Some(stem) = path.file_stem() {
            // Not through `name_after`: this document is not the open one.
            let _ = fontelle_model::RenameProject::new(stem.to_string_lossy()).apply(&mut project);
        }
        // Routed the way new songs are, or asked once the song is open.
        let asks = self.settings.new_song_routing.is_none();
        if let Some(mode) = self.settings.new_song_routing {
            begin_as(&mut project, mode);
        }
        project.meta.stamp_save(&self.settings.your_name());
        crate::save_project(&project, &path).map_err(|e| e.to_string())?;
        self.projects.rescan();
        let opened = self.open_bundle(&path).map_err(|e| e.to_string())?;
        self.adopt(opened, path);
        self.routing_question = asks;
        self.touch();
        Ok(())
    }

    /// Opens the tour's song (`crate::tour`), fresh: written over the last
    /// one, in a folder of Fontelle's own beside the settings rather than
    /// among the user's projects, and kept off the recent list — it is not
    /// one of theirs.
    pub fn start_tour(&mut self) -> Result<(), String> {
        let dir = self
            .settings_path
            .as_ref()
            .and_then(|path| path.parent().map(|dir| dir.join("tour")))
            .or_else(|| Some(std::env::temp_dir().join("fontelle-tour")))
            .ok_or("there is nowhere to keep the tour\u{2019}s song")?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}.fontelle", crate::tour::TOUR_NAME));
        // The last tour's song goes first, with whatever was made in it: an
        // export left behind made the next one "Fontelle tour 2.wav", and
        // every tour taken added to the pile in the config folder.
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
        }
        let project = crate::tour::tour_project(self.options.sample_rate);
        crate::save_project(&project, &path).map_err(|e| e.to_string())?;
        let opened = self.open_bundle(&path).map_err(|e| e.to_string())?;
        self.adopt(opened, path.clone());
        self.settings.forget_project(&path);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        // The one audio clip, imported the way a dropped file is — from a
        // file kept in the song's own folder, since an import names the file
        // where it is rather than copying it.
        let pad = path.join("recordings").join("Tour pad.wav");
        if let Some(folder) = pad.parent() {
            std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        }
        crate::tour::write_pad(&pad, self.options.sample_rate)?;
        let lane = self
            .project
            .lanes
            .iter()
            .find(|(_, lane)| lane.name == crate::tour::TOUR_AUDIO_LANE)
            .map(|(id, _)| id)
            .ok_or("the tour\u{2019}s song has no Vocal lane")?;
        let at = self.project.tempo_map.tick_to_sample(PPQN * 4 * 2);
        self.import_audio_named(&pad, at, None, Landing::Onto(lane), None)?;
        // How the song begins, not edits to it.
        self.history = History::new();
        self.lanes_unsettled = None;
        <Self as DocumentHost>::save(self)?;
        self.rebuild_graph();
        self.touch();
        Ok(())
    }

    /// The first-song question: how new songs route their sound.
    fn routing_question_view(&self) -> Option<fontelle_ui::document::SessionQuestion> {
        self.routing_question
            .then(|| fontelle_ui::document::SessionQuestion {
                lines: vec![
                    "How should this song send its sound to the mixer?".to_string(),
                    "Rack-style: each instrument picks its track, as in FL Studio.".to_string(),
                    "Lane-style: each lane owns a track, as in Reaper or Logic.".to_string(),
                    "New songs start the same way; change it in Settings \u{2192} Project."
                        .to_string(),
                ],
                buttons: vec!["Rack-style".to_string(), "Lane-style".to_string()],
                default: 0,
            })
    }

    /// Answers it: the song begins that way, and new songs will too.
    fn answer_routing_question(&mut self, answer: usize) {
        use fontelle_model::RoutingMode;
        self.routing_question = false;
        let mode = if answer == 1 {
            RoutingMode::Lane
        } else {
            RoutingMode::Rack
        };
        self.settings.new_song_routing = Some(mode);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        // How the song began, not an edit to it: not an undo step.
        begin_as(&mut self.project, mode);
        self.rebuild_graph();
        if let Err(e) = <Self as DocumentHost>::save(self) {
            self.message = Some(e);
        }
        self.touch();
    }

    /// Replaces everything that is open with `opened`, from `path`.
    ///
    /// The one place a whole document is swapped, so everything that has to be
    /// dropped with it is dropped in one place: the history (an undo into the
    /// *previous* project is not an undo), every cache keyed by an id the old
    /// document minted, and — the one that would be a real bug —
    /// `track_controls`. A slotmap's keys start over per document, so an id
    /// from the old project can name a different track in the new one, and a
    /// reused control surface would be a fader silently moving somebody
    /// else's track.
    fn adopt(&mut self, opened: crate::bundle::OpenedProject, path: PathBuf) {
        self.adopt_at(opened, Some(path));
    }

    /// [`adopt`](Self::adopt), for a song that has a folder or — recovered
    /// from an untitled song's backup — none.
    fn adopt_at(&mut self, opened: crate::bundle::OpenedProject, path: Option<PathBuf>) {
        // **A different song ends the session first** — for everyone, the
        // way Stop sharing does: what is in the hand goes, then the goodbye.
        // Only the Share panel used to end one, so a host who opened another
        // song stayed "hosting" and went on applying a joiner's edits to the
        // new, unrelated song; the copies then disagreed and the resync sent
        // the joiner that song, which a save would write over their shared
        // copy. A join's own copy is adopted with the session lifted out of
        // the way (`Effect::Open`), so this never ends the session it opens.
        self.leave_session();
        self.project = opened.project;
        // The **folder's** name is the project's name. They could drift apart
        // — `save_project` writes `meta.name` and never renames a bundle — so
        // opening `MySong.fontelle` used to put "Untitled" in the title bar,
        // in the projects list, and on every render it exported. The folder is
        // the name somebody typed, so the folder wins.
        if let Some(path) = &path {
            self.name_after(path);
        }
        self.library = opened.library;
        self.history = History::new();
        self.lanes_unsettled = None;
        self.lane_question = None;
        self.known_conflicts = fontelle_model::lane_conflicts(&self.project)
            .iter()
            .map(|c| c.clip)
            .collect();
        self.routing_question = false;
        self.clip = Session::first_clip(&self.project).unwrap_or_default();
        if let Some(path) = &path {
            self.remember_project(path);
        }
        // The plugin the last crash named, held back if this is the song it
        // crashed in — once (`with_held_back`).
        let held = self
            .hold_back_once
            .take_if(|(home, _)| *home == path)
            .map(|(_, key)| key);
        self.plugins.hold_back(held);
        self.bundle = path;
        self.note_for_crashes();
        self.dirty = false;
        self.patch_cache = None;
        self.channel_presets.clear();
        self.clip_clipboard.clear();
        self.track_controls.clear();
        self.selected = self.channel_index_of_clip().unwrap_or(0);
        self.automation_clip = None;
        self.prefab = None;
        // A different document is a different tempo curve and a different
        // loop; both are read off the project that has just arrived.
        self.effective_tempo = self.tempo_for_scope();
        self.publish_loop();
        // The memo belongs to the session, the question to the project: a
        // microphone that would not open for the last project is asked for
        // again by this one, on the first frame, whatever the last answer was.
        self.input_failed = None;
        for missing in &opened.missing {
            self.message = Some(format!(
                "{} could not be found",
                missing.file.path.display()
            ));
        }
        // And what a plugin loaded — see `plugin_files`. Said after the
        // rebuild below, beside whatever the rack has to say about the
        // plugins themselves.
        let plugin_files = opened.missing_plugin_files.first().map(|first| {
            let name = first.file_name().map_or_else(
                || first.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            match opened.missing_plugin_files.len() - 1 {
                0 => format!("{name}, which a plugin in this song uses, could not be found"),
                n => {
                    format!("{name} and {n} more files plugins in this song use could not be found")
                }
            }
        });
        // Rebuilds the graph, recompiles the timeline and bumps the revision.
        self.rebuild_graph();
        if let Some(files) = plugin_files {
            self.message = Some(match self.message.take() {
                Some(before) => format!("{before}; {files}"),
                None => files,
            });
        }
    }

    /// Adds a folder to the bank and remembers it (INVARIANT 10: it is only
    /// ever the user who says where).
    pub fn add_soundfont_dir(&mut self, dir: &Path) {
        let dir = dir.to_path_buf();
        if !self.settings.soundfont_dirs.contains(&dir) {
            self.settings.soundfont_dirs.push(dir);
        }
    }

    /// The folders the bank scans. The first is the one the browser's buttons
    /// act on.
    pub fn library_dirs(&self) -> Vec<PathBuf> {
        self.bank.dirs().to_vec()
    }

    /// Points the bank at `dirs`, rescans, and writes the choice down.
    ///
    /// `add` keeps the folders already configured; otherwise this replaces
    /// them, which is what somebody who clicked "Change" meant.
    pub fn set_library_dirs(&mut self, dirs: Vec<PathBuf>, add: bool) {
        let mut wanted = if add {
            self.bank.dirs().to_vec()
        } else {
            Vec::new()
        };
        for dir in dirs {
            if !wanted.contains(&dir) {
                wanted.push(dir);
            }
        }
        self.settings.soundfont_dirs = wanted.clone();
        // Remembered before the scan, so a folder that turns out to be empty is
        // still the folder Fontelle opens on next time — the user said so.
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.bank = self.bank_over(wanted);
        self.bank.rescan();
        // The bank is a different collection now: the file that was open may
        // not be in any of these folders.
        self.open_file = None;
        self.presets.clear();
        self.touch();
    }

    /// The session's plugins, open — for a tool, or a test standing in for
    /// a plugin's own editor.
    pub fn plugin_rack_mut(&mut self) -> &mut crate::PluginRack {
        &mut self.plugins
    }

    /// Where the open clip starts on the song, or 0 with none open.
    fn open_clip_start(&self) -> fontelle_types::Tick {
        self.project.clips.get(self.clip).map_or(0, |c| c.start)
    }

    /// The bar whose key the open clip is in: the last key change at or
    /// before it, or 0 — the song's own key.
    fn governing_key_bar(&self) -> u32 {
        if self.project.key_changes.is_empty() {
            return 0;
        }
        let bar = self.project.meter().bar_at(self.open_clip_start().max(0)).0;
        self.project
            .key_changes
            .iter()
            .rev()
            .find(|c| c.bar <= bar)
            .map_or(0, |c| c.bar)
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn library(&self) -> &SampleLibrary {
        &self.library
    }

    /// The first clip in the project, which is the one a freshly opened
    /// project shows.
    pub fn first_clip(project: &Project) -> Option<ClipId> {
        project
            .clips
            .iter()
            .filter(|(_, clip)| matches!(clip.source, ClipSource::Notes(_)))
            .map(|(id, _)| id)
            .next()
    }

    /// The channels, in the order the rack lists them. One place, because
    /// "channel 2" has to mean the same thing to the rack, the roll and the
    /// node map.
    fn channel_ids(&self) -> Vec<ChannelId> {
        self.project.channels.keys().collect()
    }

    /// The mixer's tracks in the order the panel lays them out: the ordinary
    /// ones first, the master **last**.
    ///
    /// The same reason [`Session::channel_ids`] exists — "strip 3" has to mean
    /// one thing to the canvas and to the commands it produces — plus one
    /// more: the master is drawn apart from the rest, and a panel that decided
    /// which one it was by index would put whichever track happened to be last
    /// in the arena in its column.
    /// Sends one insert's curves down its own channel, from the document.
    ///
    /// The document stays the source of truth (INVARIANT 9) and this is what
    /// the sound is doing right now — the same split `EffectControls` is,
    /// and a rebuild seeds a fresh channel from the same place, so the two
    /// cannot drift.
    fn publish_disgusting_beat(&mut self, strip: usize, slot: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let Some(bank) = self
            .project
            .mixer
            .tracks
            .get(id)
            .and_then(|track| track.inserts.get(slot))
            .and_then(|insert| insert.disgusting_beat.as_ref())
        else {
            return;
        };
        let grid = fontelle_types::DisgustingBeatGrid::from(&**bank);
        if let Some(controls) = self.disgusting_beat_controls.get_mut(&(id, slot)) {
            controls.publish(grid);
        }
    }

    /// The colour each instrument's blocks wear when nothing more particular
    /// says: its mixer track's, or — on the master, which is grey — its own
    /// if somebody gave it one, else a palette colour by its place in the
    /// rack. See [`Session::clip_color`].
    fn instrument_colours(&self) -> HashMap<ChannelId, [u8; 4]> {
        let master = self.project.mixer.master;
        self.channel_ids()
            .into_iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let channel = self.project.channels.get(id)?;
                let track = channel
                    .mixer_track
                    .filter(|track| Some(*track) != master)
                    .and_then(|track| self.project.mixer.tracks.get(track))
                    .map(|track| track.color);
                let own = (channel.color != UNCOLOURED).then_some(channel.color);
                let colour = track.or(own).unwrap_or(
                    fontelle_model::TRACK_PALETTE[index % fontelle_model::TRACK_PALETTE.len()],
                );
                Some((id, colour))
            })
            .collect()
    }

    /// What colour a block is drawn — and its notes ghosted — in.
    ///
    /// > *"we need clip colors to always be the track color not some
    /// > arbitrary color and an outline"* (Ty, 2026-10-27)
    ///
    /// **The mixer track it plays into, first and always**: the lane's in
    /// lane-style, an audio clip's own route, else the instrument's. A clip's
    /// own colour and a coloured lane used to outrank it — an import's or an
    /// old song's, since nothing in the window sets either — and an audio
    /// clip never asked, so it was the default blue while the mixer ringed it
    /// in its track's colour. Those colours are only what is left for a block
    /// that plays straight into the master, which is grey; then the
    /// instrument's chip (`instrument_colours`).
    ///
    /// Older: *"clips made in old versions projects now on newer versions do
    /// not color the clips"* — every lane is made the same blue, which is why
    /// the instrument is asked before the lane's default.
    fn clip_color(
        &self,
        id: ClipId,
        clip: &fontelle_model::Clip,
        channel: Option<ChannelId>,
        colours: &HashMap<ChannelId, [u8; 4]>,
    ) -> [u8; 4] {
        let master = self.project.mixer.master;
        let track = if self.lane_style() {
            self.project.lane_track(clip.lane)
        } else if matches!(clip.source, fontelle_model::ClipSource::Audio(_)) {
            self.project.clip_route(id)
        } else {
            channel.and_then(|channel| self.project.channel_route(channel))
        };
        if let Some(track) = track
            .filter(|track| Some(*track) != master)
            .and_then(|track| self.project.mixer.tracks.get(track))
        {
            return track.color;
        }
        if let Some(colour) = clip.color {
            return colour;
        }
        let lane = self.project.lanes.get(clip.lane).map(|lane| lane.color);
        if let Some(colour) = lane.filter(|colour| *colour != UNCOLOURED) {
            return colour;
        }
        channel
            .and_then(|channel| colours.get(&channel).copied())
            .or(lane)
            .unwrap_or(UNCOLOURED)
    }

    fn mixer_track_ids(&self) -> Vec<MixerTrackId> {
        let master = self.project.mixer.master;
        // In the order a person put them in (`MixerTrack::order`).
        let mut ids: Vec<MixerTrackId> = self.project.mixer.ordered_tracks();
        ids.extend(master.filter(|id| self.project.mixer.tracks.contains_key(*id)));
        ids
    }

    /// What an automation clip is called on the arrangement.
    ///
    /// The words came from the **panel** that made it — "Master — band1.gain",
    /// which is a sentence only the side holding the strip names could write.
    /// Remembered against the address so a clip made in one session is still
    /// captioned in the next, and falling back to the address itself, which is
    /// unlovely and never wrong.
    fn automation_name(&self, address: &fontelle_types::ParamAddress) -> String {
        self.automation_names
            .get(address)
            .cloned()
            .unwrap_or_else(|| address.to_string())
    }

    /// How many sends `id` has.
    fn sends_of(&self, id: MixerTrackId) -> usize {
        self.project
            .mixer
            .tracks
            .get(id)
            .map_or(0, |track| track.sends.len())
    }

    /// The live end of every send, in the order `realise` built them.
    ///
    /// Public so a test can prove a send level was heard without a sound card,
    /// and prove it was heard *without* the graph being rebuilt.
    pub fn send_controls(
        &self,
    ) -> HashMap<(usize, usize), std::sync::Arc<fontelle_engine::SendControls>> {
        let ids = self.mixer_track_ids();
        self.send_controls
            .iter()
            .filter_map(|((track, index), live)| {
                let strip = ids.iter().position(|id| id == track)?;
                Some(((strip, *index), std::sync::Arc::clone(live)))
            })
            .collect()
    }

    /// Keeps the mixer's selection inside the mixer.
    ///
    /// Called after a track is deleted. Not on every read: an index that is
    /// briefly stale is a panel drawing the wrong strip for one frame, and an
    /// index silently rewritten under a caller is a bug that shows up
    /// somewhere else entirely.
    fn clamp_track_selection(&mut self) {
        let last = self.mixer_track_ids().len().saturating_sub(1);
        self.selected_track = self.selected_track.min(last);
    }

    /// Gives the session the click the running graph is playing through.
    ///
    /// **Without this the metronome button goes dead on the first rebuild.**
    /// `rebuild_graph` passes whatever it holds to `realise`, and `realise`
    /// mints a fresh `Metronome` when handed `None` — so a session that was
    /// never given one adopts a new node on every rebuild while the transport
    /// bar goes on holding the original `Arc`. Everything still compiles and
    /// nothing sounds. See `fontelle-app/tests/click.rs`.
    pub fn with_metronome(mut self, metronome: std::sync::Arc<fontelle_engine::Metronome>) -> Self {
        self.metronome = Some(metronome);
        self
    }

    /// The click itself, so a caller can hand the same switch to the transport
    /// bar — the button and the node in the schedule have to be one thing.
    pub fn metronome(&self) -> std::sync::Arc<fontelle_engine::Metronome> {
        self.metronome
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(fontelle_engine::Metronome::new()))
    }

    /// Gives the session the master meter the transport bar reads.
    ///
    /// **Without this the bar's meter goes dead on the first rebuild** —
    /// the same fault `with_metronome` closes, on the other `Arc` the first
    /// graph hands out. `rebuild_graph` passes whatever it holds to
    /// `realise`, and `realise` mints a fresh `MasterMeter` when handed
    /// `None`; the bar's `EngineHost` goes on holding the original. Reported
    /// as *"it seems to show sometimes but not always"*: it showed until
    /// anything rebuilt the graph. See `fontelle-app/tests/master_meter.rs`.
    pub fn with_master_meter(
        mut self,
        meter: std::sync::Arc<fontelle_engine::MasterMeter>,
    ) -> Self {
        self.master_meter = Some(meter);
        self
    }

    /// The meter the running graph publishes into, so a caller can check it
    /// is the one the bar was given.
    pub fn master_meter(&self) -> std::sync::Arc<fontelle_engine::MasterMeter> {
        self.master_meter
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(fontelle_engine::MasterMeter::default()))
    }

    /// Gives the session the cell live MIDI is routed through (TDD §14.3).
    ///
    /// Published straight away and again after every selection change and
    /// every graph rebuild: a rebuild mints new node ids, so a target set once
    /// and never again is aimed at a node that no longer exists — which is
    /// silence, and indistinguishable from never having wired it up.
    ///
    /// Optional, because every offline path builds a `Session` without one.
    pub fn with_live_target(mut self, target: std::sync::Arc<fontelle_midi::LiveTarget>) -> Self {
        self.live_target = Some(target);
        self.publish_live_target();
        self
    }

    /// Gives the session the cell the MIDI hub's routers read their input
    /// settings out of, and publishes what the settings file says into it.
    ///
    /// The same shape as [`Session::with_live_target`] and for the same
    /// reason: a device callback may not take a lock, and reopening a port to
    /// change one number would drop whatever was being played across it.
    pub fn with_input_settings(mut self, cell: std::sync::Arc<fontelle_midi::LiveMapping>) -> Self {
        self.live_input = Some(cell);
        self.publish_input_settings();
        self
    }

    /// Gives the session the cell every open device lights its keys in, so the
    /// roll can show what is being played (TDD §14.1).
    ///
    /// Read-only from here: the routers write it, the window draws it, and the
    /// session is only the road between them. Optional, like the two cells
    /// above, because every offline path builds a `Session` without one.
    pub fn with_live_keys(mut self, keys: std::sync::Arc<fontelle_midi::LiveKeys>) -> Self {
        self.live_keys = Some(keys);
        self
    }

    /// The MIDI-input settings, whole — onto the keyboard and into the file.
    pub fn set_midi_input(&mut self, input: crate::settings::MidiInputSettings) {
        self.settings.midi_input = input;
        self.write_input_settings();
    }

    /// Puts what the settings file says onto the shared cell, so a keyboard
    /// already plugged in plays by it.
    fn publish_input_settings(&self) {
        if let Some(cell) = &self.live_input {
            cell.set(self.settings.midi_input.into());
        }
    }

    /// A changed MIDI-input setting onto the keyboard and into the file.
    ///
    /// Onto the keyboard first and into the file second: what somebody is
    /// adjusting is how the next note feels, and a disk write that fails must
    /// not stop that. The three ways a MIDI row changes — a nudge, a slider
    /// drag, a drop-down pick — all end here so they cannot drift.
    fn write_input_settings(&mut self) {
        self.publish_input_settings();
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    /// Points live MIDI at the selected channel.
    fn publish_live_target(&self) {
        if let Some(target) = &self.live_target {
            target.set(self.audition_target());
        }
    }

    /// Gives the session the recording end of the live-event channel.
    ///
    /// Without one the studio still plays and still edits; it simply cannot
    /// keep a take, which is what the offline paths want.
    pub fn with_capture(mut self, capture: fontelle_engine::CaptureReader) -> Self {
        self.capture = Some(capture);
        self
    }

    /// Gives the session the ring a live input is heard through (TDD §15.4).
    ///
    /// The same `Arc` the audio device was given, so the input callback that
    /// fills it and the node in the graph that plays it are two ends of one
    /// thing. Without one the studio still records; it simply cannot let you
    /// hear yourself, which is what every offline path wants.
    pub fn with_monitor(mut self, monitor: std::sync::Arc<fontelle_engine::InputMonitor>) -> Self {
        self.monitor = Some(monitor);
        self
    }

    /// The output stream the studio plays through, for Settings to change
    /// and to report on. If it opened somewhere other than what the settings
    /// ask for, that is said.
    pub fn with_output(
        mut self,
        output: std::sync::Arc<std::sync::Mutex<fontelle_engine::AudioOutput>>,
    ) -> Self {
        let fell_back = output
            .lock()
            .ok()
            .and_then(|o| o.status())
            .filter(|status| status.fell_back.is_some());
        if let Some(status) = fell_back {
            self.message = Some(fell_back_words(&self.settings, &status));
        }
        self.output = Some(output);
        self
    }

    /// The backends and the chosen backend's devices, listed once and kept.
    fn output_lists(&self) -> std::cell::Ref<'_, OutputLists> {
        let host = self.settings.audio_output.host.clone();
        {
            let mut lists = self.output_lists.borrow_mut();
            if lists.as_ref().is_none_or(|l| l.for_host != host) {
                *lists = Some(OutputLists {
                    default_host: fontelle_engine::default_output_host_name(),
                    hosts: fontelle_engine::output_host_names(),
                    devices: fontelle_engine::output_device_names(host.as_deref()),
                    for_host: host,
                });
            }
        }
        std::cell::Ref::map(self.output_lists.borrow(), |l| {
            l.as_ref().expect("filled above")
        })
    }

    /// Opens the output the settings ask for in place of the one playing,
    /// and says what opened — or why it is the default instead, or why
    /// nothing is. The song carries on through it.
    fn apply_audio_output(&mut self) {
        let Some(output) = self.output.clone() else {
            return;
        };
        let Ok(mut output) = output.lock() else {
            return;
        };
        let said = match output.reopen(&self.settings.audio_output.choice()) {
            Ok(status) if status.fell_back.is_some() => fell_back_words(&self.settings, &status),
            Ok(status) => format!("Playing through {status}"),
            Err(e) => format!("No sound: {e}. Choose another output in Settings."),
        };
        drop(output);
        self.dropouts_said = false;
        self.settings_toast = Some((said, false));
        self.touch();
    }

    /// The output's dropouts, and a device that went away: the first is
    /// pointed out once — saying whose they were, since the cure for one is
    /// not the cure for the other — and logged as they come; the second is
    /// answered by opening the output again, or the default.
    fn watch_output(&mut self) {
        let Some(output) = self.output.clone() else {
            return;
        };
        let Ok(mut output) = output.lock() else {
            return;
        };
        let stats = output.stats();
        if stats.lost() {
            let why = output.loss_reason();
            let said = match output.reopen_after_loss(&self.settings.audio_output.choice()) {
                Ok(status) if status.fell_back.is_some() => {
                    fell_back_words(&self.settings, &status)
                }
                Ok(status) => format!("The audio output went away; playing through {status}"),
                Err(e) => {
                    self.reached(crate::install_ping::Milestone::AudioUnavailable);
                    format!("The audio output went away and nothing else opened: {e}")
                }
            };
            eprintln!(
                "fontelle: audio output lost{}; {said}",
                why.map(|w| format!(" ({w})")).unwrap_or_default()
            );
            self.message = Some(said);
            return;
        }
        if let Some(note) = output.take_note() {
            self.settings_toast = Some((note, false));
            self.touch();
        }
        let health = stats.health();
        let (device, late, at) = self.audio_logged;
        if (health.device_xruns, health.late) != (device, late)
            && at.is_none_or(|at| at.elapsed() >= AUDIO_LOG_EVERY)
        {
            let through = output
                .status()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "nothing".to_string());
            eprintln!("fontelle: audio: {} \u{b7} {through}", health.log_line());
            self.audio_logged = (
                health.device_xruns,
                health.late,
                Some(std::time::Instant::now()),
            );
        }
        if !self.dropouts_said && stats.xruns() >= DROPOUTS_WORTH_SAYING {
            self.dropouts_said = true;
            self.message = Some(dropout_words(&health));
        }
    }

    /// The Driver settings row: the ASIO driver's own panel, through the
    /// helper playing it, or a helper of its own when nothing plays through
    /// it yet.
    fn open_driver_panel(&mut self) {
        let through_output = self
            .output
            .as_ref()
            .and_then(|o| o.lock().ok().map(|mut o| o.open_driver_panel()));
        let opened = match through_output {
            Some(Ok(())) => Ok(()),
            _ => {
                let driver = self
                    .settings
                    .audio_output
                    .device
                    .clone()
                    .or_else(|| fontelle_engine::asio_driver_names().into_iter().next());
                match driver {
                    Some(driver) => fontelle_engine::open_asio_panel(&driver),
                    None => Err("no ASIO driver is installed".to_string()),
                }
            }
        };
        self.settings_toast = Some(match opened {
            Ok(()) => (
                "The driver's control panel is opening; a buffer or rate changed there \
                 applies by itself"
                    .to_string(),
                false,
            ),
            Err(e) => (format!("The driver's panel would not open: {e}"), false),
        });
    }

    /// How long an input that would not open waits before it is tried
    /// again. For tests; the window keeps [`INPUT_RETRY`].
    pub fn retry_inputs_every(&mut self, every: std::time::Duration) {
        self.input_retry = every;
    }

    /// Bounces the whole project to a WAV inside its own `renders/` folder,
    /// and says where it went.
    ///
    /// The last clause of §3's gate sentence. `render_offline` has existed
    /// since M0; what was missing was somewhere to put the result.
    ///
    /// Rendered at [`crate::RENDER_QUALITY`] rather than at the session's own
    /// playback quality — that is what those two constants are for (§7.6), and
    /// a bounce is the one time the extra cost does not have to fit in a
    /// callback.
    ///
    /// **A read.** It builds its own graph and its own transport rather than
    /// borrowing the running ones, so bouncing does not move the playhead,
    /// mark the document dirty, or disturb what you are listening to.
    /// Bounces one row of the arrangement to audio and puts the result on a
    /// row of its own underneath it.
    ///
    /// > *"add the ability to render a track into an audio clip by right
    /// > clicking and in the options there should be a new render option ...
    /// > it will either do my time selection (if i have one) ... or if there
    /// > was no time selection just render the whole track. this should add a
    /// > new lane below it called whatever the original track name is plus
    /// > "(rendered)" at the end."*
    ///
    /// `span` is the stretch to bounce; `None` is the whole row. The window
    /// asks which when there is a time selection to ask about, because
    /// guessing is the one thing it must not do — a render of the wrong range
    /// is minutes of somebody's time.
    ///
    /// **Through `CompileScope::Lane`**, so what comes out is that row and not
    /// the row plus whatever was playing beside it.
    pub fn render_lane(
        &mut self,
        index: usize,
        span: Option<(Tick, Tick)>,
    ) -> Result<String, String> {
        let (bounce, then) = self.prepare_render_lane(index, span)?;
        let path = bounce.path.clone();
        let clipped = bounce.run(&mut |_| {});
        self.end_render();
        self.finish_bounce(then, &path, clipped?)
    }

    /// Bounces **one clip** to audio, onto a row of its own under the clip's,
    /// named `<clip> (rendered)`, at the clip's own place.
    ///
    /// Ty: *"rendering just that clip into audio"*, from the menu a clip's
    /// name opens. **Through `CompileScope::Clip`**, so what comes out is that
    /// clip alone — not the clip beside it on its row, and not the song —
    /// and with the release ringing on past its end, as a whole-row bounce
    /// keeps it.
    pub fn render_clip(&mut self, clip: ClipId) -> Result<String, String> {
        let (bounce, then) = self.prepare_render_clip(clip)?;
        let path = bounce.path.clone();
        let clipped = bounce.run(&mut |_| {});
        self.end_render();
        self.finish_bounce(then, &path, clipped?)
    }

    /// Bounces **every row in `indices` played together** into one take, on
    /// one new row under the lowest of them, named after the rows it mixes.
    ///
    /// Ty, 2026-12-11: *"rendering multiple tracks to one"*. The other way to
    /// render a multi-selection; [`render_lanes`](Self::render_lanes) is each
    /// row onto its own. `span` is the stretch, as for one row.
    pub fn render_lanes_mixed(
        &mut self,
        indices: &[usize],
        span: Option<(Tick, Tick)>,
    ) -> Result<String, String> {
        let (bounce, then) = self.prepare_render_rows(indices, span)?;
        let path = bounce.path.clone();
        let clipped = bounce.run(&mut |_| {});
        self.end_render();
        self.finish_bounce(then, &path, clipped?)
    }

    /// Bounces **every row in `indices`**, each onto a row of its own under
    /// it, as [`render_lane`](Self::render_lane) does one.
    ///
    /// Ty, 2026-12-11: *"right clicking a track while multi selecting a new
    /// option [should] appear instead of just rendering one track to audio
    /// like right now ... render selected tracks to audio."* A row with
    /// nothing on it is skipped and named in what comes back rather than
    /// costing the others their render; with nothing rendered at all, it is
    /// the reason.
    pub fn render_lanes(
        &mut self,
        indices: &[usize],
        span: Option<(Tick, Tick)>,
    ) -> Result<String, String> {
        let lanes = self.lanes_at(indices)?;
        let (mut rendered, mut skipped) = (0, Vec::new());
        for lane in lanes {
            let name = self.lane_name(lane);
            let Some(index) = self.lane_ids().iter().position(|l| *l == lane) else {
                continue;
            };
            let outcome = self
                .prepare_render_lane(index, span)
                .and_then(|(bounce, then)| {
                    let path = bounce.path.clone();
                    let clipped = bounce.run(&mut |_| {});
                    self.end_render();
                    self.finish_bounce(then, &path, clipped?)
                });
            match outcome {
                Ok(_) => rendered += 1,
                Err(why) => skipped.push((name, why)),
            }
        }
        rows_said(rendered, &skipped)
    }

    /// The rows at `indices`, top first, each once.
    fn lanes_at(&self, indices: &[usize]) -> Result<Vec<LaneId>, String> {
        let ids = self.lane_ids();
        let mut chosen: Vec<usize> = indices.iter().copied().filter(|i| *i < ids.len()).collect();
        chosen.sort_unstable();
        chosen.dedup();
        if chosen.is_empty() {
            return Err("those rows are not there".to_string());
        }
        Ok(chosen.into_iter().map(|i| ids[i]).collect())
    }

    /// A row's name, as its header shows it.
    fn lane_name(&self, lane: LaneId) -> String {
        self.project
            .lanes
            .get(lane)
            .map_or_else(|| "Lane".to_string(), |l| l.name.clone())
    }

    /// Starts the next row of a selection's render, skipping (and keeping
    /// why) any that cannot start. `None` once there is nothing left to start.
    fn start_next_row(&mut self) -> Option<String> {
        loop {
            let queue = self.row_queue.as_mut()?;
            let lane = queue.lanes.pop_front()?;
            let (span, total, n) = (queue.span, queue.total, queue.total - queue.lanes.len());
            let name = self.lane_name(lane);
            let started = match self.lane_ids().iter().position(|l| *l == lane) {
                Some(index) => {
                    self.start_bounce(|s| s.prepare_render_lane(index, span), "Rendering")
                }
                None => Err("it was deleted".to_string()),
            };
            match started {
                Ok(label) => {
                    if let Some(job) = &mut self.job {
                        job.label = format!("{} ({n} of {total})", job.label);
                    }
                    if let Some(queue) = &mut self.row_queue {
                        queue.current = name;
                    }
                    return Some(label);
                }
                Err(why) => {
                    if let Some(queue) = &mut self.row_queue {
                        queue.skipped.push((name, why));
                    }
                }
            }
        }
    }

    /// The half of [`render_clip`](Self::render_clip) that needs the session.
    fn prepare_render_clip(&mut self, id: ClipId) -> Result<(Bounce, AfterBounce), String> {
        let bundle = self
            .bundle
            .clone()
            .ok_or_else(|| "save this project first — a render goes inside it".to_string())?;
        let clip = self
            .project
            .clips
            .get(id)
            .cloned()
            .ok_or("that clip is not there")?;
        if clip.muted {
            return Err("that clip is muted \u{2014} unmute it to render it".to_string());
        }
        let index = self
            .lane_ids()
            .iter()
            .position(|lane| *lane == clip.lane)
            .ok_or("that clip is on no row")?;
        let name = self
            .clips()
            .into_iter()
            .find(|info| info.id == id)
            .map_or_else(|| "Clip".to_string(), |info| info.name);
        let before = self.lane_ids();
        let options = RealiseOptions {
            quality: crate::RENDER_QUALITY,
            ..self.options
        };
        let realised = self.realise_for_render(options)?;
        let timeline = fontelle_sequencer::compile_with(
            &self.project,
            &fontelle_sequencer::NodeMaps {
                channels: &realised.channel_nodes,
                params: &realised.param_nodes,
                audio: &realised.audio_nodes,
            },
            fontelle_sequencer::CompileScope::Clip(id),
        );
        // Only this clip's track sings in it.
        if let ClipSource::Notes(data) = &clip.source
            && let Some(prep) = &mut self.render_vocals
        {
            let sings = data.channel;
            prep.retain_channels(|c| c == sings);
        } else if let Some(prep) = &mut self.render_vocals {
            prep.retain_channels(|_| false);
        }
        // From the song's zero and cut to the clip, for the reason a row's
        // bounce gives; cut where the drawn tempo puts it.
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        let from = tempo.tick_to_sample(clip.start).max(0);
        let to = tempo.tick_to_sample(clip.start + clip.length).max(from);
        let tail = tempo.tick_to_sample(RELEASE_TAIL).max(0);
        let renders = bundle.join("renders");
        std::fs::create_dir_all(&renders).map_err(|e| format!("{}: {e}", renders.display()))?;
        let path = free_render_path(&renders, &name);
        let at = self.project.tempo_map.tick_to_sample(clip.start);
        Ok((
            Bounce {
                timeline,
                graph: realised.graph,
                render_to: to + tail,
                from,
                end: BounceEnd::At(to + tail),
                floor: 0,
                path,
                sample_rate: self.options.sample_rate,
                vocals: None,
                singing: Default::default(),
                masters: Vec::new(),
                measure_only: false,
            },
            AfterBounce::Row {
                index,
                at,
                name,
                before,
            },
        ))
    }

    /// Names a clip, per keystroke — or, blank, gives it back the caption of
    /// what it plays. One undo for the typing (`RenameClip` coalesces).
    pub fn rename_clip(&mut self, clip: ClipId, name: &str) {
        self.run(Box::new(fontelle_model::RenameClip::new(
            clip,
            Some(name.to_string()),
        )));
    }

    /// The half of [`render_lane`](Self::render_lane) that needs the session.
    fn prepare_render_lane(
        &mut self,
        index: usize,
        span: Option<(Tick, Tick)>,
    ) -> Result<(Bounce, AfterBounce), String> {
        self.prepare_render_rows(&[index], span)
    }

    /// One bounce of every row in `indices` played together, onto one new
    /// row under the lowest of them. One row is [`render_lane`]'s render
    /// exactly; several are *Render selected lanes to audio* mixed onto one
    /// lane (Ty, 2026-12-11: *"rendering multiple tracks to one"*), named
    /// after the rows they are a mix of.
    ///
    /// [`render_lane`]: Self::render_lane
    fn prepare_render_rows(
        &mut self,
        indices: &[usize],
        span: Option<(Tick, Tick)>,
    ) -> Result<(Bounce, AfterBounce), String> {
        let bundle = self
            .bundle
            .clone()
            .ok_or_else(|| "save this project first — a render goes inside it".to_string())?;
        let ids = self.lane_ids();
        let mut indices: Vec<usize> = indices.to_vec();
        indices.sort_unstable();
        indices.dedup();
        let lanes: Vec<LaneId> = indices
            .iter()
            .map(|i| ids.get(*i).copied().ok_or("that row is not there"))
            .collect::<Result<_, _>>()?;
        let Some(&index) = indices.last() else {
            return Err("that row is not there".to_string());
        };
        let lane_name = |lane: LaneId| {
            self.project
                .lanes
                .get(lane)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Lane".to_string())
        };
        // A mix is named after what is in it: two rows by both names, more
        // by the first and how many more, so the name stays readable.
        let name = match lanes.as_slice() {
            [one] => lane_name(*one),
            [first, second] => format!("{} + {}", lane_name(*first), lane_name(*second)),
            [first, rest @ ..] => format!("{} + {} more", lane_name(*first), rest.len()),
            [] => unreachable!("checked above"),
        };
        let nothing = if lanes.len() > 1 {
            "there is nothing on those rows to render"
        } else {
            "there is nothing on that row to render"
        };

        // What to bounce: the selection when there is one, and otherwise
        // everything on the rows from the start of the song to the end of
        // their last clip.
        // **The tail is for a whole-row bounce only.** Asking for a stretch
        // means that stretch: a range render that ran two bars past its own
        // end would not line up with the selection it came from. A whole-row
        // render has no such edge to line up with, so it keeps the release so
        // the last note is not cut off mid-ring.
        let keep_tail = !matches!(span, Some((from, to)) if to > from);
        let (from_tick, to_tick) = match span {
            Some((from, to)) if to > from => (from, to),
            _ => {
                let end = self
                    .project
                    .clips
                    .values()
                    .filter(|clip| lanes.contains(&clip.lane) && !clip.muted)
                    .map(|clip| clip.start + clip.length)
                    .max()
                    .unwrap_or(0);
                (0, end)
            }
        };
        if to_tick <= from_tick {
            return Err(nothing.to_string());
        }

        // The rows there were, so the one the import makes can be picked out
        // of them afterwards.
        let before = self.lane_ids();

        let options = RealiseOptions {
            quality: crate::RENDER_QUALITY,
            ..self.options
        };
        let realised = self.realise_for_render(options)?;
        let nodes = fontelle_sequencer::NodeMaps {
            channels: &realised.channel_nodes,
            params: &realised.param_nodes,
            audio: &realised.audio_nodes,
        };
        let timeline = match lanes.as_slice() {
            [lane] => fontelle_sequencer::compile_with(
                &self.project,
                &nodes,
                fontelle_sequencer::CompileScope::Lane(*lane),
            ),
            several => fontelle_sequencer::compile_lanes(&self.project, &nodes, several),
        };
        // Only the vocal tracks with clips on these rows sing in it.
        let on_row: Vec<ChannelId> = self
            .project
            .clips
            .values()
            .filter(|c| lanes.contains(&c.lane))
            .filter_map(|c| match &c.source {
                ClipSource::Notes(data) => Some(data.channel),
                _ => None,
            })
            .collect();
        if let Some(prep) = &mut self.render_vocals {
            prep.retain_channels(|c| on_row.contains(&c));
        }
        // Rendered from the song's zero and then cut to the range asked for:
        // a note that starts before the selection is still ringing inside it,
        // and starting the render at the selection would drop its front.
        //
        // Cut where the **drawn** tempo puts it: the notes were compiled
        // against the tempo lane, and a cut by the box's tempo landed
        // somewhere else whenever the lane moved.
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        let from = tempo.tick_to_sample(from_tick).max(0);
        let to = tempo.tick_to_sample(to_tick).max(from);
        let tail = if keep_tail {
            tempo.tick_to_sample(RELEASE_TAIL).max(0)
        } else {
            0
        };
        let renders = bundle.join("renders");
        std::fs::create_dir_all(&renders).map_err(|e| format!("{}: {e}", renders.display()))?;
        let path = free_render_path(&renders, &name);
        let at = self.project.tempo_map.tick_to_sample(from_tick);
        Ok((
            Bounce {
                timeline,
                graph: realised.graph,
                render_to: to + tail,
                from,
                end: BounceEnd::At(to + tail),
                floor: 0,
                path,
                sample_rate: self.options.sample_rate,
                vocals: None,
                singing: Default::default(),
                masters: Vec::new(),
                measure_only: false,
            },
            AfterBounce::Row {
                index,
                at,
                name,
                before,
            },
        ))
    }

    /// The whole song, with what rings past its end kept — the export the
    /// keyboard's plain Ctrl+E and the command line ask for.
    pub fn export_wav(&mut self) -> Result<String, String> {
        self.export_wav_with(ExportOptions {
            range: ExportRange::WholeSong,
            tail: ExportTail::Keep,
        })
    }

    /// Bounces `options`' stretch of the song to a WAV inside the bundle's
    /// `renders/` folder — see [`ExportOptions`].
    ///
    /// > *"when exporting my project it wasnt exporting the time length
    /// > properly it was cut short it wasnt accounting for my audio clips"*
    ///
    /// The end of the song is [`crate::song_end_tick`]'s — every clip that
    /// sounds — where it used to be the last note's. Rendered from the
    /// song's zero whatever the stretch, then cut to it, for the reason the
    /// lane bounce gives: a note that starts before the selection is still
    /// ringing inside it. With the tail kept, the render runs on past the
    /// end for as long as [`EXPORT_TAIL_MAX`] allows and is then trimmed
    /// back to the last sound plus a breath, so a dry project does not get
    /// ten seconds of silence and a wet one keeps every second of its
    /// reverb.
    pub fn export_wav_with(&mut self, export: ExportOptions) -> Result<String, String> {
        let (mut bounce, then) = self.prepare_export(export)?;
        bounce.vocals = self.render_vocals.take();
        let path = bounce.path.clone();
        let masters = bounce.masters.clone();
        let clipped = bounce.run(&mut |_| {});
        self.end_render();
        let clipped = clipped?;
        self.keep_measures(&masters);
        self.finish_bounce(then, &path, clipped)
    }

    /// What an automated control is at `tick` in the song: where its knob
    /// sits and its read-out (board report #61, Ty, 2026-12-03: *"when
    /// automation happens the knob its affecting isnt shown being changed in
    /// realtime"*). The lane's value by §12.2's rules
    /// (`fontelle_model::automation_at`), read out the way the knob's own
    /// panel reads one — an effect's by its spec, anything else as a share.
    pub fn automated_param(
        &self,
        address: &fontelle_types::ParamAddress,
        tick: fontelle_types::Tick,
    ) -> Option<(f32, String)> {
        let value = fontelle_model::automation_at(&self.project, address, tick)? as f32;
        let value = value.clamp(0.0, 1.0);
        let display = match fontelle_types::ParamTarget::parse(address) {
            Some(fontelle_types::ParamTarget::Insert { track, slot, param }) => self
                .project
                .mixer
                .tracks
                .get(track)
                .and_then(|t| t.inserts.get(slot))
                .and_then(|insert| {
                    let spec = insert.config.specs().iter().find(|s| s.id == param)?;
                    Some(fontelle_ui::canvas::display_of(
                        spec,
                        spec.denormalise(value),
                    ))
                }),
            _ => None,
        };
        Some((
            value,
            display.unwrap_or_else(|| format!("{:.0}%", value * 100.0)),
        ))
    }

    /// Measures the whole song for its leveling Masters and keeps the
    /// measure in each, so playing starts at the gain the song wants — as
    /// one undo. Here and now; the window's runs beside it
    /// ([`StudioHost::measure_song`]).
    pub fn measure_song(&mut self) -> Result<String, String> {
        let (bounce, then) = self.prepare_measure()?;
        let masters = bounce.masters.clone();
        let ran = bounce.run(&mut |_| {});
        self.end_render();
        ran?;
        self.keep_measures(&masters);
        self.finish_bounce(then, Path::new(""), 0)
    }

    /// The leveling Masters among a render's taps.
    fn leveling_masters(
        &self,
        taps: &HashMap<(MixerTrackId, usize), std::sync::Arc<fontelle_engine::MasterTap>>,
    ) -> Vec<MasterInsert> {
        let mut masters: Vec<MasterInsert> = taps
            .iter()
            .filter_map(|((id, slot), tap)| {
                let insert = self.project.mixer.tracks.get(*id)?.inserts.get(*slot)?;
                match insert.config {
                    fontelle_types::EffectConfig::Master(config) if config.auto_level => {
                        Some(MasterInsert {
                            key: (*id, *slot),
                            tap: std::sync::Arc::clone(tap),
                            target: config.target_lufs,
                        })
                    }
                    _ => None,
                }
            })
            .collect();
        masters.sort_by_key(|m| m.key);
        masters
    }

    /// A render of the whole song for its Masters to measure, with no file.
    /// Needs no saved project: nothing is written.
    fn prepare_measure(&mut self) -> Result<(Bounce, AfterBounce), String> {
        let leveling = self.project.mixer.tracks.values().any(|track| {
            track.inserts.iter().any(|insert| {
                matches!(
                    insert.config,
                    fontelle_types::EffectConfig::Master(config) if config.auto_level
                )
            })
        });
        if !leveling {
            return Err(
                "there is no Master leveling this song \u{2014} add one to measure for".to_string(),
            );
        }
        let options = RealiseOptions {
            quality: crate::RENDER_QUALITY,
            ..self.options
        };
        let realised = self.realise_for_render(options)?;
        let masters = self.leveling_masters(&realised.master_taps);
        let timeline = fontelle_sequencer::compile_with(
            &self.project,
            &fontelle_sequencer::NodeMaps {
                channels: &realised.channel_nodes,
                params: &realised.param_nodes,
                audio: &realised.audio_nodes,
            },
            fontelle_sequencer::CompileScope::Song,
        );
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        let to = tempo
            .tick_to_sample(crate::song_end_tick(&self.project))
            .max(0);
        // And two seconds of what rings on: a tail is part of how loud a
        // song is, but a gated measure does not care for its silence.
        let render_to = to + 2 * i64::from(self.options.sample_rate);
        Ok((
            Bounce {
                timeline,
                graph: realised.graph,
                render_to,
                from: 0,
                end: BounceEnd::At(to),
                floor: 0,
                path: PathBuf::new(),
                sample_rate: self.options.sample_rate,
                vocals: None,
                singing: Default::default(),
                masters,
                measure_only: true,
            },
            AfterBounce::Measure,
        ))
    }

    /// Each Master's measure from a finished render, into its config — one
    /// undo for them all — and onto the running graph.
    fn keep_measures(&mut self, masters: &[MasterInsert]) {
        let mut edits: Vec<Box<dyn Command>> = Vec::new();
        let mut publish = Vec::new();
        for master in masters {
            let (id, slot) = (&master.key.0, &master.key.1);
            let Some(song) = master.tap.held_song() else {
                continue;
            };
            let Some(fontelle_types::EffectConfig::Master(config)) = self
                .project
                .mixer
                .tracks
                .get(*id)
                .and_then(|track| track.inserts.get(*slot))
                .map(|insert| insert.config)
            else {
                continue;
            };
            if config.song == Some(song) {
                continue;
            }
            let config = fontelle_types::EffectConfig::Master(fontelle_types::MasterConfig {
                song: Some(song),
                ..config
            });
            edits.push(Box::new(fontelle_model::RestoreInsertConfig::new(
                *id, *slot, config,
            )));
            publish.push(((*id, *slot), config));
        }
        if edits.is_empty() {
            return;
        }
        self.run(Box::new(fontelle_model::Compound::new(
            "Measure the song",
            edits,
        )));
        for (key, config) in publish {
            if let Some(controls) = self.effect_controls.get_mut(&key) {
                controls.publish(config);
            }
        }
        self.dirty = true;
        self.touch();
    }

    /// Everything of an export that needs the session: the graph, the
    /// stretch, and the file's name. What is left, [`Bounce::run`], needs
    /// nothing of it and can run on another thread.
    fn prepare_export(&mut self, export: ExportOptions) -> Result<(Bounce, AfterBounce), String> {
        // A render lives inside the bundle, so there has to be a bundle.
        // Guessing at somewhere else would be a write outside anywhere the
        // user named (INVARIANT 10). Every project *made in the window* is on
        // disk from the moment it is made, so this is the scratch session
        // `--blank` opens and nothing else.
        let bundle = self
            .bundle
            .clone()
            .ok_or_else(|| "save this project first — a render goes inside it".to_string())?;
        let (from_tick, to_tick) = match export.range {
            ExportRange::WholeSong => (0, crate::song_end_tick(&self.project)),
            ExportRange::Selection => self.project.loop_range.ok_or_else(|| {
                "select a stretch of the song first — drag along the ruler".to_string()
            })?,
        };
        // A silent song still exports — *"a silent bounce is a legitimate
        // thing to have asked for"* (`tests/exporting.rs`) — as its tail's
        // worth of silence, so the file exists and is not a refusal. The
        // tail allowance is trimmed to the last sound, and with no sound it
        // trims to the breath after the end: a short, silent file.

        let options = RealiseOptions {
            quality: crate::RENDER_QUALITY,
            ..self.options
        };
        let realised = self.realise_for_render(options)?;
        let masters = self.leveling_masters(&realised.master_taps);
        let timeline = fontelle_sequencer::compile_with(
            &self.project,
            &fontelle_sequencer::NodeMaps {
                channels: &realised.channel_nodes,
                params: &realised.param_nodes,
                audio: &realised.audio_nodes,
            },
            fontelle_sequencer::CompileScope::Song,
        );
        // Where the **drawn** tempo puts the stretch — see `prepare_render_lane`.
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        let from = tempo.tick_to_sample(from_tick).max(0);
        let to = tempo.tick_to_sample(to_tick).max(from);
        let allowance = match export.tail {
            ExportTail::Keep => i64::from(self.options.sample_rate) * EXPORT_TAIL_MAX_S,
            ExportTail::Cut => 0,
        };

        let renders = bundle.join("renders");
        std::fs::create_dir_all(&renders).map_err(|e| format!("{}: {e}", renders.display()))?;
        // Named after the **bundle**, not `meta.name`: the folder is the name
        // the user typed and the one they will look for in a file manager,
        // and the two can disagree on a project whose folder was renamed
        // outside Fontelle. `adopt` keeps them together on open; this is
        // right even when nothing has opened yet.
        let stem = bundle
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project.meta.name.clone());
        let path = free_render_path(&renders, &stem);

        Ok((
            Bounce {
                timeline,
                graph: realised.graph,
                render_to: to + allowance.max(i64::from(self.options.sample_rate) / 10),
                from,
                end: match export.tail {
                    ExportTail::Keep => BounceEnd::Tail(to),
                    ExportTail::Cut => BounceEnd::At(to),
                },
                // Never an empty file: a cut export of nothing is its breath
                // of silence rather than a WAV with no frames in it.
                floor: self.options.sample_rate as usize / 10,
                path,
                sample_rate: self.options.sample_rate,
                vocals: None,
                singing: Default::default(),
                masters,
                measure_only: false,
            },
            AfterBounce::Export,
        ))
    }

    /// What is left of a bounce once its file is written, back on the
    /// session's own thread: the line to show, and for a row render the row.
    fn finish_bounce(
        &mut self,
        then: AfterBounce,
        path: &Path,
        clipped: usize,
    ) -> Result<String, String> {
        match then {
            AfterBounce::Export => {
                self.touch();
                let mut said = match clipped {
                    // Surfaced rather than swallowed, which is what §11 of the
                    // plan asks for: a bounce that clipped is one you want to
                    // know about before you send it anywhere.
                    0 => format!("exported {}", path.display()),
                    1 => format!("exported {} \u{2014} 1 clipped sample", path.display()),
                    n => format!("exported {} \u{2014} {n} clipped samples", path.display()),
                };
                // And for the same reason, a line that is silent in it.
                let (mut unsung, mut why) = (0, None);
                for id in self.channel_ids() {
                    let (n, w) = self.vocal.unsung(id);
                    unsung += n;
                    if why.is_none() {
                        why = w;
                    }
                }
                if unsung > 0 {
                    said.push_str(&format!(
                        ". {unsung} vocal phrase{} could not be sung and {} silent in it: {}",
                        if unsung == 1 { "" } else { "s" },
                        if unsung == 1 { "is" } else { "are" },
                        why.unwrap_or_default()
                    ));
                }
                Ok(said)
            }
            AfterBounce::Vocal(after) => self.finish_vocal(after, path),
            AfterBounce::Measure => {
                // What the first leveling Master now knows, in its words.
                let measured = self.project.mixer.tracks.values().find_map(|track| {
                    track.inserts.iter().find_map(|insert| match insert.config {
                        fontelle_types::EffectConfig::Master(config) if config.auto_level => {
                            config.song.map(|song| (song, config.target_lufs))
                        }
                        _ => None,
                    })
                });
                match measured {
                    Some((song, target)) => {
                        let gain = (target - song.lufs
                            + song.loss_db.min(fontelle_fx::MAX_LOSS_MAKEUP_DB))
                        .clamp(-24.0, 24.0);
                        Ok(format!(
                            "Measured the song at {:.1} LUFS \u{2014} Master sets {gain:+.1} dB \
                             to bring it to {target:.0}",
                            song.lufs
                        ))
                    }
                    None => Err(
                        "the song is silent \u{2014} there is no loudness to measure".to_string(),
                    ),
                }
            }
            AfterBounce::Row {
                index,
                at,
                name,
                before,
            } => {
                // The import makes a row of its own (`AddAudioClip`),
                // **directly under** the row it is a render of — a bounce at
                // the bottom of a long arrangement is a bounce you have to go
                // looking for — and what is left is to **name** it for that
                // row.
                self.import_audio_named(
                    path,
                    at,
                    None,
                    Landing::NewRow(index + 1),
                    Some(format!("{name} (rendered)")),
                )?;
                self.lane_ids()
                    .into_iter()
                    .find(|id| !before.contains(id))
                    .ok_or("the row for the render was not made")?;
                self.let_go();
                self.dirty = true;
                self.republish();
                self.touch();
                Ok(format!("Rendered \u{2014} {}", path.display()))
            }
        }
    }

    /// The graph a render plays: the document's, **with the studio's own
    /// plugins in it** — see [`crate::PluginRack::lend_for_render`].
    ///
    /// The plugins' state is read into the document first, so a file saved
    /// while the render runs has what is playing.
    fn realise_for_render(&mut self, options: RealiseOptions) -> Result<crate::Realised, String> {
        self.end_render();
        // The vocal tracks get players of their own for the render, filled
        // once every phrase's final take is in: `Bounce::run` waits for them
        // on the render's thread (`VocalRenderPrep`).
        let (vocal_players, prep) = self.vocal.render_prep(&self.project);
        self.render_vocals = prep.filter(|p| !p.is_empty());
        if crate::plugin_slots(&self.project).is_empty() && vocal_players.is_empty() {
            return realise(&self.project, &self.library, options).map_err(|e| e.to_string());
        }
        let wiring = if crate::plugin_slots(&self.project).is_empty() {
            HashMap::new()
        } else {
            self.capture_plugin_states();
            self.free_retired_graphs();
            let wiring = self.plugins.lend_for_render(
                &self.project,
                f64::from(options.sample_rate),
                options.block_size as u32,
            );
            if let Some(message) = self.plugins.take_message() {
                self.message = Some(message);
            }
            wiring
        };
        let realised = crate::realise_hosting(
            &self.project,
            &self.library,
            options,
            &HashMap::new(),
            None,
            &crate::realise::KeptTaps {
                vocal: vocal_players,
                ..Default::default()
            },
            None,
            None,
            &wiring,
        )
        .map_err(|e| e.to_string());
        if realised.is_err() {
            self.end_render();
        }
        realised
    }

    /// The render's graph is gone: its processors are back in their bays,
    /// and the live graph plays them again.
    fn end_render(&mut self) {
        self.plugins.end_render();
    }

    /// Sends a prepared bounce to a thread of its own, so the window keeps
    /// drawing while it renders — see [`StudioHost::poll_job`].
    ///
    /// > *"right now the program freezes during actions instead of showing
    /// > progress bars for example when exporting / rendering things."*
    ///
    /// **One at a time.** Two bounces choosing a free name in one folder at
    /// once could choose the same one.
    fn start_bounce(
        &mut self,
        prepare: impl FnOnce(&mut Self) -> Result<(Bounce, AfterBounce), String>,
        verb: &str,
    ) -> Result<String, String> {
        if self.job.is_some() {
            return Err("a render is already running \u{2014} wait for it to finish".to_string());
        }
        let (mut bounce, then) = prepare(self)?;
        bounce.vocals = self.render_vocals.take();
        let singing = std::sync::Arc::clone(&bounce.singing);
        let path = bounce.path.clone();
        let total = (bounce.render_to * bounce.passes()).max(1);
        let masters = bounce.masters.clone();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
        let counter = std::sync::Arc::clone(&done);
        let worker = std::thread::Builder::new()
            .name("fontelle-bounce".to_string())
            .spawn(move || {
                bounce
                    .run(&mut |frames| counter.store(frames, std::sync::atomic::Ordering::Relaxed))
            })
            .map_err(|e| format!("could not start the render: {e}"))?;
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A measure writes no file: it is the song that is being measured.
        let label = if file.is_empty() {
            format!("{verb} the song")
        } else {
            format!("{verb} {file}")
        };
        self.job = Some(RunningJob {
            label: label.clone(),
            total,
            done,
            path,
            then,
            worker,
            singing,
            masters,
        });
        Ok(format!("{label}\u{2026}"))
    }

    /// [`StudioHost::poll_job`]'s answer: how far the running bounce has got,
    /// or — once, the pass its thread ends — how it went.
    pub fn poll_job(&mut self) -> JobPoll {
        let Some(job) = &self.job else {
            return JobPoll::Idle;
        };
        if !job.worker.is_finished() {
            // Waiting for the singer first: its own words and count.
            let singing = job.singing.load(std::sync::atomic::Ordering::Relaxed);
            let (sung, phrases) = (singing >> 32, singing & 0xffff_ffff);
            if phrases > 0 && sung < phrases {
                return JobPoll::Running(JobProgress {
                    label: format!("Singing the vocals \u{2014} {sung} of {phrases} phrases"),
                    fraction: Some((sung as f64 / phrases as f64) as f32),
                });
            }
            let done = job.done.load(std::sync::atomic::Ordering::Relaxed);
            return JobPoll::Running(JobProgress {
                label: job.label.clone(),
                fraction: Some((done as f64 / job.total as f64).clamp(0.0, 1.0) as f32),
            });
        }
        let Some(job) = self.job.take() else {
            return JobPoll::Idle;
        };
        let joined = job.worker.join();
        // The bounce's thread is over and its graph with it: every processor
        // is back in its bay, and the render's plugins can be closed.
        self.end_render();
        let result = match joined {
            Ok(Ok(clipped)) => {
                self.keep_measures(&job.masters);
                self.finish_bounce(job.then, &job.path, clipped)
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the render stopped with an error".to_string()),
        };
        if result.is_ok() {
            self.reached(crate::install_ping::Milestone::AudioExported);
            self.used(crate::install_ping::Feature::Export);
        }
        // One row of a selection's render: count it, start the next, and say
        // it is finished only once, when the last one is.
        if let Some(queue) = &mut self.row_queue {
            match result {
                Ok(_) => queue.rendered += 1,
                Err(why) => {
                    let name = std::mem::take(&mut queue.current);
                    queue.skipped.push((name, why));
                }
            }
            if self.start_next_row().is_some() {
                return self.poll_job();
            }
            let queue = self.row_queue.take().expect("checked above");
            return JobPoll::Finished(rows_said(queue.rendered, &queue.skipped));
        }
        JobPoll::Finished(result)
    }

    /// Saves the song out as a Standard MIDI File the user chooses the place
    /// for.
    ///
    /// Unlike a WAV bounce, which lives *inside* the project bundle because a
    /// render belongs to the project, a `.mid` is an interchange file: you
    /// export it to open somewhere else, so it asks where to put it. The
    /// picker opens on the projects folder with the song's name already filled
    /// in. `Ok(None)`'s status is the cancel; a machine with no picker at all
    /// falls back to writing beside the bundle so the feature is not lost on a
    /// headless box.
    ///
    /// It is the inverse of [`import_midi`](fontelle_assets::import_midi): the
    /// notes, the loops unrolled, and the tempo, on the project's own tick
    /// grid. See `fontelle_assets::export_project_to_midi` for what a `.mid`
    /// can and cannot carry.
    pub fn export_midi(&mut self) -> Result<String, String> {
        let default_name = {
            let name = self.project.meta.name.trim();
            let stem = if name.is_empty() { "song" } else { name };
            format!("{stem}.mid")
        };
        // Open the picker where the user's projects live, or beside the bundle.
        let start = self.settings.projects_dir.clone().or_else(|| {
            self.bundle
                .as_ref()
                .and_then(|b| b.parent().map(Path::to_path_buf))
        });

        let path = match crate::desktop::choose_save_file(
            "Export project as MIDI",
            &default_name,
            start.as_deref(),
        ) {
            Ok(Some(mut path)) => {
                // A picker that gave a name with no extension gets `.mid`, so a
                // file called "song" is still a MIDI file to everything else.
                if path.extension().is_none() {
                    path.set_extension("mid");
                }
                path
            }
            Ok(None) => return Ok("MIDI export cancelled".to_string()),
            // No picker on this machine: write beside the bundle rather than
            // losing the feature, and say where it went.
            Err(_) => {
                let dir = self
                    .bundle
                    .as_ref()
                    .and_then(|b| b.parent())
                    .map(Path::to_path_buf)
                    .or_else(|| self.settings.projects_dir.clone())
                    .ok_or_else(|| {
                        "no folder picker on this machine, and no project folder to \
                         write into — save this project first"
                            .to_string()
                    })?;
                dir.join(&default_name)
            }
        };

        fontelle_assets::export_midi(&self.project, &path).map_err(|e| e.to_string())?;
        Ok(format!("exported {}", path.display()))
    }

    /// Writes a backup of the open project into its own `backups/` folder.
    ///
    /// Returns whether anything was written. **Nothing is, unless there are
    /// unsaved changes** — the window sleeps at idle (§16.3) and a timer that
    /// wrote an identical file every minute would be the one thing keeping it
    /// awake.
    ///
    /// A whole bundle rather than a loose `project.json`, so recovering one is
    /// opening it like any other project rather than renaming a file by hand.
    /// It costs a few kilobytes: `save_project` writes one JSON file and
    /// assets are referenced, not copied (§17.4).
    ///
    /// **It does not count as saving.** The document stays dirty and the title
    /// bar keeps its dot, or somebody quits believing their work is on disk
    /// where they put it.
    pub fn autosave(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        // A song never saved goes where Fontelle keeps its own files: an
        // hour of work nobody had named yet is the work a crash took whole.
        let path = match (&self.bundle, &self.untitled_backup) {
            (Some(bundle), _) => bundle.join("backups").join("autosave.fontelle"),
            (None, Some(backup)) => backup.clone(),
            (None, None) => return false,
        };
        // A backup that recovers a project without its plugins' settings is a
        // backup of half the session. After the dirty check, so this still
        // writes nothing when nothing has changed.
        self.capture_plugin_states();
        match crate::save_project(&self.project, &path) {
            Ok(()) => true,
            Err(e) => {
                self.message = Some(format!("could not write a backup: {e}"));
                false
            }
        }
    }

    /// Whether the click is on, and the switch for it. The window's, not the
    /// document's: a project sent to somebody else must not arrive with a
    /// woodblock on every beat.
    pub fn metronome_on(&self) -> bool {
        self.metronome.as_ref().is_some_and(|m| m.is_on())
    }

    pub fn set_metronome(&mut self, on: bool) {
        if let Some(metronome) = &self.metronome {
            metronome.set_on(on);
        }
        self.touch();
    }

    /// Pushes the document's levels, pans and effective mutes at the graph
    /// that is already playing, and tells the panels to redraw.
    ///
    /// **Not** a graph rebuild, which is the point: `realise` deserialises
    /// every channel's patch, and a fader drag calls this sixty times a
    /// second. It is also why muting a track no longer reloads every
    /// soundfont in the project.
    fn publish_mixer(&mut self) {
        apply_mixer_controls(&self.project, &self.track_controls);
        apply_send_controls(&self.project, &self.send_controls);
        self.touch();
    }

    /// Every live value the document holds — faders, pans, mutes, sends and
    /// each effect's settings — published to the running graph, which is
    /// what a local knob does for its one value. For values that arrived
    /// from somebody else, without rebuilding the graph.
    fn publish_values(&mut self) {
        apply_mixer_controls(&self.project, &self.track_controls);
        apply_send_controls(&self.project, &self.send_controls);
        for (&(track, slot), controls) in self.effect_controls.iter_mut() {
            let Some(insert) = self
                .project
                .mixer
                .tracks
                .get(track)
                .and_then(|t| t.inserts.get(slot))
            else {
                continue;
            };
            if let Some(config) = insert.config() {
                controls.publish(*config);
            }
            controls.set_bypassed(insert.bypassed);
        }
        self.touch();
    }

    /// What the document says one insert is set to, whatever kind it holds.
    ///
    /// [`eq_config`](StudioHost::eq_config)'s general case: the curve editor
    /// wants the EQ specifically, and publishing to the live end wants
    /// whatever is there.
    pub fn insert_config(&self, strip: usize, slot: usize) -> Option<fontelle_types::EffectConfig> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        // `None` for an insert holding a plugin: there is no `EffectConfig`
        // behind one, and every caller here asks this first.
        self.project
            .mixer
            .tracks
            .get(id)?
            .inserts
            .get(slot)?
            .config()
            .copied()
    }

    /// What one insert's **live end** is set to right now — the config the
    /// audio thread is reading, rather than the one the document holds.
    ///
    /// Public for the reason [`Session::track_controls`] is: a test has to be
    /// able to prove a knob was heard without a sound card, and prove it was
    /// heard *without* the graph being rebuilt.
    pub fn live_effect_config(
        &self,
        strip: usize,
        slot: usize,
    ) -> Option<fontelle_types::EffectConfig> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        Some(self.effect_controls.get(&(id, slot))?.config())
    }

    /// The live end of every mixer track's fader, in the order
    /// [`Session::mixer_track_ids`] gives.
    ///
    /// Public so a test can prove a fader was heard without a sound card, and
    /// prove it was heard *without* the graph being rebuilt.
    pub fn track_controls(&self) -> Vec<std::sync::Arc<fontelle_engine::TrackControls>> {
        self.mixer_track_ids()
            .into_iter()
            .filter_map(|id| self.track_controls.get(&id).cloned())
            .collect()
    }

    /// The lanes, in the order the arrangement stacks them. The same reason
    /// [`Session::channel_ids`] exists: "lane 3" has to mean one thing to the
    /// canvas and to the commands it produces.
    pub fn lane_ids(&self) -> Vec<LaneId> {
        // One answer to "what is row 3", and it is the document's — see
        // `Project::lane_ids`. The arena's own order was this until rows could
        // be moved.
        self.project.lane_ids()
    }

    fn channel_index_of_clip(&self) -> Option<usize> {
        let face = self.clip_channels(self.clip)?.face()?;
        self.channel_ids().iter().position(|id| *id == face)
    }

    /// Which channels play in `clip` — a place reads its prefab's notes —
    /// against the rack as it is now. `None` for a clip that is not notes,
    /// or not there. See `fontelle_model::ClipChannels`.
    fn clip_channels(&self, clip: ClipId) -> Option<fontelle_model::ClipChannels> {
        match self.project.clip_source(clip)?.as_ref() {
            ClipSource::Notes(data) => {
                Some(fontelle_model::ClipChannels::of(data, &self.channel_ids()))
            }
            _ => None,
        }
    }

    /// Selects `channel` in the rack, if it is there and not already the
    /// selection; `None` leaves the rack alone.
    fn select_channel_id(&mut self, channel: Option<ChannelId>) {
        if let Some(channel) = channel
            && let Some(index) = self.channel_ids().iter().position(|id| *id == channel)
            && index != self.selected
        {
            self.select_channel(index);
        }
    }

    /// Recompiles the timeline and hands the result to the audio thread.
    ///
    /// A full recompile, not the segmented one §11.3 describes: at the sizes
    /// this opens today it is well under a frame, and an incremental path that
    /// is wrong is worse than a whole one that is slow. `DirtyBars` is where
    /// that goes when it is needed.
    /// The timeline this session's document compiles to, right now.
    ///
    /// Public so a test can prove a *sequencer* mute is one — that a muted
    /// channel puts no events on the timeline at all — without a sound card.
    pub fn compiled(&self) -> fontelle_types::CompiledTimeline {
        fontelle_sequencer::compile_with(
            &self.project,
            &fontelle_sequencer::NodeMaps {
                channels: &self.channel_nodes,
                params: &self.param_nodes,
                audio: &self.audio_nodes,
            },
            self.scope(),
        )
    }

    /// How much of the document the timeline carries: everything, or the one
    /// clip being edited (§6.3's clip mode).
    fn scope(&self) -> fontelle_sequencer::CompileScope {
        match self.play_mode {
            PlayMode::Song => fontelle_sequencer::CompileScope::Song,
            PlayMode::Clip => fontelle_sequencer::CompileScope::Clip(self.clip),
        }
    }

    /// Keeps every audio clip's trim what its block shows — see
    /// `fontelle_model::trim`. Before each compile, so the song that plays
    /// is the one the arrangement draws: a clip from an older build that was
    /// grown past a cut, and a clip whose block covers a different stretch of
    /// its take after a tempo change, are both fitted here.
    ///
    /// A clip that does not know how long its file is learns it from the take
    /// the library holds. A few multiplications per audio clip, which is well
    /// inside what a revision may cost.
    fn heal_audio_clips(&mut self) {
        let library = &self.library;
        let project = &mut self.project;
        let tempo = &project.tempo_map;
        for clip in project.clips.values_mut() {
            let frames = match &clip.source {
                ClipSource::Audio(data) => library
                    .audio_peaks(data.asset.id)
                    .map(|peaks| peaks.frames as fontelle_types::Sample),
                _ => continue,
            };
            fontelle_model::trim::heal(tempo, clip, frames);
        }
    }

    fn republish(&mut self) {
        // The tempo first: a tempo lane changes what sample every tick in the
        // pass lands on, and the loop the transport is running is in samples.
        //
        // **Against the same scope the timeline is compiled with**, which is
        // what keeps the window's clock and the song it is playing the same
        // clock. Clip mode compiles one clip and leaves every other clip out,
        // a tempo lane on another row included — so the window has to leave
        // it out too, or the playhead is drawn in a bar the notes are not in.
        self.effective_tempo = self.tempo_for_scope();
        self.publish_loop();
        self.heal_audio_clips();
        let timeline = self.compiled();
        self.publisher.publish(timeline);
        // The vocal tracks follow the song: phrases again, what is wanted of
        // the engines, and the tables re-placed. In the song's own time
        // whatever is playing — a phrase is sung once, wherever it is heard.
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        self.vocal
            .set_takes_dir(crate::vocal::takes_dir_here(self.bundle.as_deref()));
        self.vocal.sync(&self.project, &tempo);
    }

    /// The tempo map this session's [`scope`](Session::scope) plays by.
    fn tempo_for_scope(&self) -> fontelle_model::TempoMap {
        match self.play_mode {
            PlayMode::Song => fontelle_model::effective_tempo_map(&self.project),
            PlayMode::Clip => self.project.tempo_map.clone(),
        }
    }

    /// The bars the clip being edited covers, in song ticks.
    fn clip_span(&self) -> Option<(Tick, Tick)> {
        let clip = self.project.clips.get(self.clip)?;
        Some((clip.start, clip.start + clip.length))
    }

    /// Hands the transport the stretch it should be looping, in **both**
    /// units (§6.3), and whether to loop at all.
    ///
    /// In song mode that is the time selection somebody dragged out on a
    /// ruler; in clip mode it is the clip being edited, whatever the
    /// selection says — that is what clip mode *is*. Both halves are
    /// published together because the RT thread cannot run a `TempoMap`
    /// lookup against a map this thread may be editing.
    fn publish_loop(&self) {
        let Some(transport) = &self.transport else {
            return;
        };
        let range = match self.play_mode {
            PlayMode::Song => self.project.loop_range,
            PlayMode::Clip => self.clip_span(),
        };
        match range {
            Some((from, to)) if to > from => {
                transport.set_loop_range(
                    (from, to),
                    (
                        self.effective_tempo.tick_to_sample(from),
                        self.effective_tempo.tick_to_sample(to),
                    ),
                );
                transport.set_looping(true);
            }
            // Nothing selected is not a loop of nothing: it is no loop.
            _ => transport.set_looping(false),
        }
    }

    /// How long the piece is, in ticks. See [`StudioHost::song_length`].
    fn song_ticks(&self) -> Tick {
        self.project
            .clips
            .values()
            .map(|clip| clip.start + clip.length)
            .max()
            .unwrap_or(0)
            .max(self.project.meter().tick_of_bar(NEW_CLIP_BARS))
    }

    /// What an addressed parameter is worth right now, normalised.
    ///
    /// So a fresh automation clip starts by changing nothing: a lane that
    /// jumped the parameter the moment it was created is a lane nobody trusts.
    fn parameter_now(&self, address: &fontelle_types::ParamAddress) -> Option<f64> {
        use fontelle_types::ParamTarget;
        match ParamTarget::parse(address)? {
            // The **box's** tempo, not the automated one: a lane made on the
            // tempo starts flat where the box is, so making it changes
            // nothing you can hear (§12.4).
            ParamTarget::Tempo => Some(fontelle_types::normalised_tempo(
                self.project.tempo_map.tempo_at(0),
            )),
            ParamTarget::TrackGain(id) => {
                let db = self.project.mixer.tracks.get(id)?.gain_db;
                let span = fontelle_engine::GAIN_MAX_DB - fontelle_engine::GAIN_MIN_DB;
                Some(f64::from(
                    ((db - fontelle_engine::GAIN_MIN_DB) / span).clamp(0.0, 1.0),
                ))
            }
            ParamTarget::TrackPan(id) => {
                let pan = self.project.mixer.tracks.get(id)?.pan;
                Some(f64::from((pan + 1.0).clamp(0.0, 2.0) / 2.0))
            }
            ParamTarget::ChannelGain(id) => {
                let db = self.project.channels.get(id)?.gain_db;
                let span =
                    fontelle_engine::CHANNEL_GAIN_MAX_DB - fontelle_engine::CHANNEL_GAIN_MIN_DB;
                Some(f64::from(
                    ((db - fontelle_engine::CHANNEL_GAIN_MIN_DB) / span).clamp(0.0, 1.0),
                ))
            }
            ParamTarget::ChannelPan(id) => {
                let pan = self.project.channels.get(id)?.pan;
                Some(f64::from((pan + 1.0).clamp(0.0, 2.0) / 2.0))
            }
            // One of the instrument's own knobs. Read through the same table
            // the panel draws from and the audio thread writes through — see
            // `fontelle_core::patch_params`.
            ParamTarget::ChannelPatch { channel, param } => {
                let data = self.project.channels.get(channel)?.patch_data.as_ref()?;
                let patch =
                    fontelle_core::Patch::from_data(data, |file| self.library.resolve(file))
                        .ok()?
                        .patch;
                fontelle_core::patch_params::value(&patch, &param).map(f64::from)
            }
            // A clip's own knobs, where its Gain and Pan show them.
            ParamTarget::ClipGain(clip) => {
                let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
                    return None;
                };
                let span = fontelle_types::MAX_CLIP_GAIN_DB - fontelle_types::MIN_CLIP_GAIN_DB;
                Some(f64::from(
                    ((data.gain_db - fontelle_types::MIN_CLIP_GAIN_DB) / span).clamp(0.0, 1.0),
                ))
            }
            ParamTarget::ClipPan(clip) => {
                let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
                    return None;
                };
                Some(f64::from((data.pan + 1.0).clamp(0.0, 2.0) / 2.0))
            }
            // One knob of one block in a clip's filter stack (#63), through
            // the same travel the window and the player use.
            ParamTarget::ClipFilter { clip, block, param } => {
                let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
                    return None;
                };
                Some(f64::from(param.get(&data.filter_block(block)?.filter)))
            }
            ParamTarget::Insert { track, slot, param } => {
                let insert = self.project.mixer.tracks.get(track)?.inserts.get(slot)?;
                // A hosted plugin's parameters are stored plain, in the
                // plugin's own units, and the lane wants where they sit on
                // its 0..1 travel — which only the plugin's range can say.
                if let Some(state) = &insert.plugin {
                    let id: u32 = param.parse().ok()?;
                    let value = state.param(id)?;
                    let hosted = self
                        .plugins
                        .plugin(crate::PluginSlot::Insert { track, slot })?
                        .param(id)?;
                    return Some(hosted.normalise(value));
                }
                insert.config.normalised(&param).map(f64::from)
            }
        }
    }

    /// Rebuilds the whole graph and publishes it — what an instrument change,
    /// a new channel or a mute needs.
    ///
    /// Note the order: the node map is rebuilt *first*, because adding a
    /// channel renumbers the nodes, and a timeline compiled against the old map
    /// would address notes to nodes that have moved.
    /// Asks for a folder to look for plugins in, and looks in it.
    ///
    /// **Adds**, rather than replacing: the standard CLAP locations are
    /// searched whether or not anything is configured, and somebody with a
    /// collection on two disks has two folders. Its own picker rather than the
    /// import browser's, because a plugin folder is not somewhere files are
    /// imported from — see `FolderKind`, which is about the browser's tabs.
    fn choose_plugin_dir(&mut self) {
        let start = self
            .settings
            .plugin_dirs
            .last()
            .cloned()
            .or_else(|| self.settings.projects_dir.clone());
        match crate::desktop::choose_folder("Plugin folder", start.as_deref()) {
            Ok(Some(dir)) => {
                if !self.settings.plugin_dirs.contains(&dir) {
                    self.settings.plugin_dirs.push(dir);
                }
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.plugins.set_folders(self.settings.plugin_dirs.clone());
                <Self as StudioHost>::rescan_plugins(self);
            }
            // A cancel is not an event.
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
    }

    /// Takes the `which`th folder off the list and scans again.
    fn remove_plugin_dir(&mut self, which: usize) {
        if which >= self.settings.plugin_dirs.len() {
            return;
        }
        let gone = self.settings.plugin_dirs.remove(which);
        let shown = crate::desktop::elide_path(&gone, 2);
        // Reversible: keep what was removed so the toast's "Undo" can put it
        // back, and offer that rather than a confirmation prompt up front.
        self.settings_undo = Some((which, gone));
        self.settings_toast = Some((format!("No longer searching {shown}"), true));
        self.message = Some(format!("No longer searching {shown}"));
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.plugins.set_folders(self.settings.plugin_dirs.clone());
        <Self as StudioHost>::rescan_plugins(self);
    }

    /// Adds the folders FL Studio searches, and says how many were new.
    fn import_fl_folders(&mut self) {
        let found = crate::daw_folders::fl_studio_folders();
        if found.is_empty() {
            self.message = Some(
                "No FL Studio settings found on this machine (its extra search folders \
                 live in the registry, or in a Wine prefix's user.reg)"
                    .to_string(),
            );
            return;
        }
        let mut added = 0;
        for dir in found {
            if !self.settings.plugin_dirs.contains(&dir) {
                self.settings.plugin_dirs.push(dir);
                added += 1;
            }
        }
        self.message = Some(match added {
            0 => "FL Studio's folders were already listed".to_string(),
            1 => "Added the folder FL Studio searches".to_string(),
            n => format!("Added {n} folders FL Studio searches"),
        });
        if added == 0 {
            return;
        }
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.plugins.set_folders(self.settings.plugin_dirs.clone());
        <Self as StudioHost>::rescan_plugins(self);
    }

    /// Installs or removes the `which`th catalogue extension, depending on
    /// its state. Both are refused while a plugin is open through it — the
    /// rack asserts this, so the message says to close the project first
    /// rather than the rack panicking (`docs/vst-plan.md` §4.2).
    fn press_extension(&mut self, which: usize) {
        let Some(extension) = crate::extensions::CATALOGUE.get(which) else {
            return;
        };
        let state = crate::extensions::state_here(extension);
        match crate::extensions::action_for(&state) {
            crate::extensions::ExtensionAction::None => {
                self.message = Some(format!("{} needs a newer Fontelle", extension.name));
            }
            crate::extensions::ExtensionAction::Remove => {
                if self.plugins.has_open_plugins() {
                    self.message =
                        Some("Close the project before changing an extension".to_string());
                    return;
                }
                match crate::extensions::remove(extension) {
                    Ok(()) => {
                        // Not undoable by a click: getting it back is a
                        // download, which is why this one asks first (see
                        // `settings_confirm`) rather than offering an undo.
                        self.settings_toast = Some((format!("Removed {}", extension.name), false));
                        self.message = Some(format!("Removed {}", extension.name));
                        self.plugins.reload_bridges();
                        <Self as StudioHost>::rescan_plugins(self);
                    }
                    Err(why) => self.message = Some(why),
                }
            }
            // An update is an install over the one there: the new library is
            // renamed into place, and the version beside it is rewritten.
            crate::extensions::ExtensionAction::Install
            | crate::extensions::ExtensionAction::Update => {
                if self.plugins.has_open_plugins() {
                    self.message =
                        Some("Close the project before changing an extension".to_string());
                    return;
                }
                let updating = matches!(
                    crate::extensions::action_for(&state),
                    crate::extensions::ExtensionAction::Update
                );
                self.message = Some(format!(
                    "{} {}\u{2026}",
                    if updating { "Updating" } else { "Installing" },
                    extension.name
                ));
                let target = crate::updates::target_triple();
                let fetch: crate::updates::Fetcher = Box::new(crate::updates::fetch_with_progress);
                match crate::extensions::install(extension, &target, &fetch, &mut |_, _| {}) {
                    Ok(()) => {
                        self.message = Some(if updating {
                            format!("Updated {}", extension.name)
                        } else {
                            format!(
                                "Installed {} \u{2014} its plugins are found on the next scan",
                                extension.name
                            )
                        });
                        self.plugins.reload_bridges();
                        <Self as StudioHost>::rescan_plugins(self);
                    }
                    Err(why) => {
                        self.message = Some(format!("Could not install {}: {why}", extension.name));
                    }
                }
            }
        }
    }

    /// The `PluginState` for the instrument at `which` in the browser's list.
    fn instrument_state(&self, which: usize) -> Option<fontelle_types::PluginState> {
        self.plugins
            .scan()
            .instruments()
            .nth(which)
            .map(|found| self.plugins.state_for(found))
    }

    /// Reads every open plugin's state back into the document, before it is
    /// written to a file.
    ///
    /// **Not a command**, and that is deliberate. Nothing a person did caused
    /// it: a plugin's own blob is opaque, changes whenever the plugin feels
    /// like it, and putting it in the undo history would fill the history with
    /// entries nobody can see the effect of and cannot undo the meaning of.
    /// The parameters are already there — every knob went through
    /// [`SetPluginParam`](fontelle_model::SetPluginParam) — so what this adds
    /// is the half only the plugin knows.
    /// Reads one device's plugin state off the running plugin into the
    /// document — [`capture_plugin_states`](Self::capture_plugin_states) for
    /// the one a preset is about to be saved from or loaded over.
    ///
    /// The document's copy is as old as the last Ctrl+S, and what was done
    /// in the plugin's own editor since is newer: a preset saved from the
    /// document's copy was the patch as it was at the last save, and a load
    /// undone went back to that rather than to what was playing.
    fn capture_device_plugin(&mut self, device: PresetDevice) {
        let Some(slot) = self.plugin_slot_of(device) else {
            return;
        };
        self.free_retired_graphs();
        let Some(state) = self.plugins.snapshot(slot) else {
            return;
        };
        let held = match slot {
            crate::PluginSlot::Channel(channel) => self
                .project
                .channels
                .get_mut(channel)
                .and_then(|channel| channel.plugin.as_mut()),
            crate::PluginSlot::Insert { track, slot } => self
                .project
                .mixer
                .tracks
                .get_mut(track)
                .and_then(|track| track.inserts.get_mut(slot))
                .and_then(|insert| insert.plugin.as_mut()),
        };
        // Only over the same plugin: a snapshot is of what is open, and the
        // document may already be asking for something else.
        if let Some(held) = held
            && held.key == state.key
        {
            *held = state.clone();
            self.plugins.kept(slot, &state);
        }
    }

    /// Puts every plugin library listed since the last call into the preset
    /// bank, beside Fontelle's own presets of that plugin.
    fn register_plugin_libraries(&mut self) {
        let listed = self.plugins.take_libraries();
        if listed.is_empty() {
            return;
        }
        for (key, presets) in listed {
            self.preset_bank
                .set_library(&fontelle_types::DeviceKind::Plugin(key), &presets);
        }
        self.adopt_old_preset_stars();
        self.touch();
    }

    /// Matches the stars on presets written before a star named its
    /// category (settings format 11 and older) to presets the bank now has.
    ///
    /// An old star said only a device, a name and an origin, so two presets
    /// of one name in two banks shared it. It goes to the **first** preset of
    /// that name, in the order the menu lists them — the one the person saw
    /// first under that name, and on a device with one of the name, the only
    /// one — and is written with its category. A star that matches nothing
    /// here (a plugin whose library is still being listed, a preset since
    /// deleted) is kept as it was, to be matched later: a star is never
    /// dropped.
    fn adopt_old_preset_stars(&mut self) {
        let mut changed = false;
        let mut favorites = self.settings.favorites.clone();
        for favorite in favorites.iter_mut() {
            let fontelle_types::Favorite::Preset {
                device,
                name,
                origin,
                category: category @ None,
            } = favorite
            else {
                continue;
            };
            if let Some(first) = self
                .preset_bank
                .for_device(device)
                .into_iter()
                .find(|entry| entry.name == *name && entry.origin == *origin)
            {
                *category = Some(first.category.clone());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        // Two old stars may have come to name one preset.
        let mut seen = Vec::new();
        favorites.retain(|favorite| {
            let new = !seen.contains(favorite);
            seen.push(favorite.clone());
            new
        });
        self.settings.favorites = favorites;
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    /// Waits for the plugins' libraries still being listed, and puts them in
    /// the bank — for a headless run and a test, which have no next frame.
    pub fn settle_plugin_presets(&mut self) {
        self.plugins.wait_for_libraries();
        self.register_plugin_libraries();
    }

    /// [`selected_preset`](Self::selected_preset) for a channel this session
    /// did not load: what the **document** says it is on — a reopened
    /// project — found in the open soundfont by the file's name and the
    /// preset's.
    fn remembered_soundfont_preset(&self, channel: ChannelId) -> Option<usize> {
        let reference = self.project.channels.get(channel)?.preset.as_ref()?;
        if reference.origin != fontelle_types::PresetOrigin::Soundfont {
            return None;
        }
        let open = self.open_file_path()?;
        let stem = open.file_stem()?.to_string_lossy();
        if stem != reference.category {
            return None;
        }
        self.preset_rows().into_iter().position(|row| {
            matches!(row, PresetRow::Preset { file, name, .. }
                if file == open && name == reference.name)
        })
    }

    /// Frees the graphs the audio thread has handed back, **before the rack
    /// is asked for anything that needs a processor**.
    ///
    /// A retired graph's plugin nodes give their processors up when the graph
    /// is dropped, and it is dropped here, on this thread. Until then a
    /// processor that was still inside one is nowhere the rack can reach: it
    /// waits out its timeout and falls back to loading a state into a plugin
    /// it cannot run — which is how an undo straight after a preset left
    /// Surge XT holding a state it had only queued.
    fn free_retired_graphs(&mut self) {
        if let Some(graphs) = &mut self.graphs {
            graphs.pump();
        }
    }

    /// A change in a plugin's own window, sent to everybody sharing the
    /// song once the window has been quiet [`PLUGIN_WINDOW_QUIET`]: the
    /// plugin's whole state, read off it, as one [`SetPluginState`] — and only
    /// if it differs from the song's.
    ///
    /// > *"someone else in the session changing a preset in dexxed in a
    /// > collab session didnt transfer that change over. if i leave and
    /// > rejoin it updates it but not in realtime"*
    ///
    /// Alone, the song still takes a plugin's state at a save (§5.2): only a
    /// shared song needs it now. A plugin that changes without a word — a
    /// preset in its own browser — is read once a second while its editor is
    /// open; an LV2 one is not, since reading it takes it off the audio
    /// thread, and is sent when it says.
    ///
    /// [`SetPluginState`]: fontelle_model::SetPluginState
    fn share_plugin_windows(&mut self, heard: Vec<crate::PluginSlot>) {
        let now = std::time::Instant::now();
        for slot in heard {
            self.plugin_windows_heard.insert(slot, now);
        }
        if now.duration_since(self.plugin_windows_looked) >= std::time::Duration::from_secs(1) {
            self.plugin_windows_looked = now;
            for slot in self.plugins.open_editors_readable() {
                self.plugin_windows_heard
                    .entry(slot)
                    .or_insert(now - PLUGIN_WINDOW_QUIET);
            }
        }
        let mut due: Vec<crate::PluginSlot> = self
            .plugin_windows_heard
            .iter()
            .filter(|(_, at)| now.duration_since(**at) >= PLUGIN_WINDOW_QUIET)
            .map(|(slot, _)| *slot)
            .collect();
        due.sort_by_key(|slot| format!("{slot:?}"));
        for slot in due {
            self.plugin_windows_heard.remove(&slot);
            self.share_plugin_state(slot);
        }
    }

    fn share_plugin_state(&mut self, slot: crate::PluginSlot) {
        self.free_retired_graphs();
        let held = match slot {
            crate::PluginSlot::Channel(id) => self
                .project
                .channels
                .get(id)
                .and_then(|channel| channel.plugin.clone()),
            crate::PluginSlot::Insert { track, slot } => self
                .project
                .mixer
                .tracks
                .get(track)
                .and_then(|track| track.inserts.get(slot))
                .and_then(|insert| insert.plugin.clone()),
        };
        let Some(held) = held else {
            return;
        };
        let Some(mut state) = self.plugins.snapshot(slot) else {
            return;
        };
        if state.key != held.key {
            return;
        }
        // What the plugin cannot say of itself stays as the song has it, as
        // at a save (`capture_plugin_states`).
        state.mpe = held.mpe;
        if state.vendor.is_none() {
            state.vendor = held.vendor.clone();
        }
        if state == held {
            return;
        }
        self.plugins.kept(slot, &state);
        let command = match slot {
            crate::PluginSlot::Channel(id) => fontelle_model::SetPluginState::channel(id, state),
            crate::PluginSlot::Insert { track, slot } => {
                fontelle_model::SetPluginState::insert(track, slot, state)
            }
        };
        self.run(Box::new(command));
        self.history.break_gesture();
    }

    fn capture_plugin_states(&mut self) {
        self.free_retired_graphs();
        let slots: Vec<crate::PluginSlot> = crate::plugin_slots(&self.project);
        for slot in slots {
            let Some(state) = self.plugins.snapshot(slot) else {
                continue;
            };
            self.plugins.kept(slot, &state);
            let (place, written) = match slot {
                crate::PluginSlot::Channel(id) => (
                    crate::collab::PluginPlace::Channel(id),
                    self.project
                        .channels
                        .get_mut(id)
                        .map(|channel| &mut channel.plugin),
                ),
                crate::PluginSlot::Insert { track, slot } => {
                    let insert = self
                        .project
                        .mixer
                        .tracks
                        .get_mut(track)
                        .and_then(|track| track.inserts.get_mut(slot));
                    match insert {
                        Some(insert) => (
                            crate::collab::PluginPlace::Insert(insert.id),
                            Some(&mut insert.plugin),
                        ),
                        None => continue,
                    }
                }
            };
            let Some(written) = written else {
                continue;
            };
            // What the plugin cannot say of itself stays as the song had it:
            // who makes it (F91), and the MPE switch, which is the player's
            // and was reset to off at every save and backup — on a shared
            // song a change nobody could reach by an edit.
            let mut state = state;
            if let Some(old) = written.as_ref() {
                state.mpe = old.mpe;
                if state.vendor.is_none() {
                    state.vendor = old.vendor.clone();
                }
            }
            let before = written.replace(state.clone());
            // Written outside any edit: a shared copy keeps it from being
            // taken back when the copy is made again (§5.2).
            if before.as_ref() != Some(&state)
                && let Some(collab) = &mut self.collab
            {
                collab.plugin_kept_here(place, before.as_ref(), &state);
            }
        }
    }

    /// Opens one plugin's own editor, and says whether it went up.
    ///
    /// `false` is not a failure: it means this plugin has nothing of its own
    /// to show and Fontelle's panel is the answer. A refusal that *is* a
    /// failure — no X server to make a window on — is reported and still
    /// answers `false`, so the panel opens and the person is told why they got
    /// it.
    fn open_plugin_editor(&mut self, slot: crate::PluginSlot) -> bool {
        match self.plugins.open_editor(slot) {
            Ok(opened) => {
                if opened {
                    self.used(crate::install_ping::Feature::Plugins);
                }
                opened
            }
            Err(e) => {
                // Into the session log as well: a report of the knob panel
                // opening instead said nothing of why.
                eprintln!("Fontelle: the plugin's own editor did not open \u{2014} {e}");
                self.message = Some(e);
                // Refused by the driver probe, with the setting that fixes it
                // off and never answered: offer it, there and then, rather
                // than leave somebody thinking the studio is broken.
                if let Some(plugin) = self.plugins.take_gate_refusal()
                    && crate::settings::offer_compatible_graphics(
                        true,
                        self.settings.compatible_plugin_graphics,
                        self.settings.never_ask_compatible_graphics,
                        self.graphics_asked,
                        self.mesa_egl.is_some(),
                    )
                {
                    self.graphics_offer = Some(plugin);
                    self.graphics_asked = true;
                }
                self.touch();
                false
            }
        }
    }

    fn rebuild_graph(&mut self) {
        self.graph_builds += 1;
        // Reusing the control surfaces, so a track's fader and meter outlive
        // the graph they were built with — see `realise::fader`.
        // The live input goes onto the armed track, so the strip you chose an
        // input on is the strip whose fader, inserts and routing decide what
        // you hear of yourself (TDD §15.4).
        let monitor = self.monitor.clone().map(|monitor| crate::MonitorPlan {
            monitor,
            track: self.armed_track(),
        });
        // The plugins first: opening what the document has started asking for
        // and closing what it has not, before the graph that will hold them is
        // built. See `PluginRack` for why they cannot belong to the graph.
        self.free_retired_graphs();
        let plugins = self.plugins.realise(
            &self.project,
            f64::from(self.options.sample_rate),
            self.options.block_size as u32,
        );
        self.register_plugin_libraries();
        if let Some(message) = self.plugins.take_message() {
            self.message = Some(message);
        }
        match crate::realise::realise_hosting(
            &self.project,
            &self.library,
            self.options,
            &self.track_controls,
            self.metronome.clone(),
            &crate::realise::KeptTaps {
                spectrum: self.spectrum_taps.clone(),
                tune: self.tune_taps.clone(),
                disgusting_beat: self.disgusting_beat_taps.clone(),
                master_taps: self.master_taps.clone(),
                master: self.master_meter.clone(),
                analyze: Some(self.analyze_captures.clone()),
                vocal: self.vocal.players.clone(),
            },
            monitor.as_ref(),
            // Put back whatever the browser was letting you hear: the node is
            // minted fresh on every rebuild, so an instrument left in it would
            // otherwise go quiet the next time anything changed.
            self.preview_patch.as_ref(),
            &plugins,
        ) {
            Ok(realised) => {
                self.channel_nodes = realised.channel_nodes;
                self.param_nodes = realised.param_nodes;
                self.audio_nodes = realised.audio_nodes;
                // New graph, new node — and the preview has to follow it or
                // the next click would send a note to a node that is gone.
                self.preview_node = realised.preview_node;
                // The old set belonged to the graph that is being replaced.
                self.track_controls = realised.track_controls;
                self.voice_meters = realised.voice_meters;
                self.effect_controls = realised.effect_controls;
                self.spectrum_taps = realised.spectrum_taps;
                self.scope_taps = realised.scope_taps;
                self.tune_taps = realised.tune_taps;
                self.disgusting_beat_taps = realised.disgusting_beat_taps;
                self.master_taps = realised.master_taps;
                self.analyze_captures = realised.analyze_captures;
                self.vocal.players = realised.vocal_players;
                self.disgusting_beat_controls = realised.disgusting_beat_controls;
                self.send_controls = realised.send_controls;
                self.metronome = Some(realised.metronome);
                self.master_meter = Some(realised.master);
                // New graph, new node ids — including the one a plugged-in
                // keyboard is playing through.
                self.publish_live_target();
                for (_, missing) in &realised.unresolved {
                    self.message = Some(format!("layer {} has no audio", missing.layer));
                }
                let mut graph = realised.graph;
                // Analyze Musically's preview, on the master after
                // everything else: a listen is not part of the song.
                let mut player = fontelle_engine::StudyPlayerNode::new(std::sync::Arc::clone(
                    &self.study_player,
                ));
                fontelle_engine::AudioNode::prepare(
                    &mut player,
                    &fontelle_engine::PrepareContext {
                        sample_rate: self.options.sample_rate as f32,
                        max_block_size: self.options.block_size as u32,
                    },
                );
                graph.schedule.push(fontelle_engine::ScheduledNode {
                    id: study_player_node(),
                    node: Box::new(player),
                    input_buffers: Vec::new(),
                    output_buffers: vec![0, 1],
                });
                if let Some(graphs) = &mut self.graphs {
                    graphs.publish(graph);
                }
            }
            Err(e) => self.message = Some(e.to_string()),
        }
        self.republish();
        self.touch();
    }

    fn run(&mut self, command: Box<dyn Command>) {
        match self.history.apply(command, &mut self.project) {
            Ok(()) => {
                self.dirty = true;
                if self.project.lane_routing.mode == fontelle_model::RoutingMode::Lane {
                    self.lanes_unsettled =
                        Some((self.history.generation(), std::time::Instant::now()));
                }
                self.republish();
                // **Every accepted command moves the revision.** The window
                // caches every list it draws and re-reads them only when this
                // moves (`fontelle-ui`'s `refresh_studio`), so a mutation that
                // forgets to bump it is a change you cannot see.
                //
                // It used to be bumped by hand at each call site, and drawing
                // a note was one of the places that did not: harmless while a
                // clip's block on the arrangement carried nothing that changed
                // with its notes, and a preview that never updated the moment
                // the block started showing them. One place to bump it is one
                // place to be wrong, and this is the place every edit already
                // goes through (INVARIANT 9).
                self.touch();
            }
            // A refused edit is not a crash and not a history entry — a note
            // dragged past key 127 simply does not move.
            Err(e) => {
                eprintln!("Fontelle: {e}");
                self.message = Some(e.to_string());
            }
        }
    }

    // ------------------------------------------------ lane-style routing ---

    /// Lets go of the gesture in hand — after lane-style's upkeep has had its
    /// look, so what the upkeep does joins the edit that made it due.
    fn let_go(&mut self) {
        self.settle_lanes(true);
        self.history.break_gesture();
        self.paint_stroke = false;
    }

    /// One clip of a paint stroke, put down as **part of the stroke's one
    /// undo entry**: the first step through `apply_for` like any clip, every
    /// step after it amended into that entry (`History::amend`), so a stroke
    /// of sixteen copies is one Ctrl+Z and — the entry being sent once, when
    /// the gesture is let go of — one edit to anybody sharing the song.
    ///
    /// `AddClip` does not merge with itself, and should not: two clips drawn
    /// by two double-clicks are two things to take back.
    fn paint_step(&mut self, command: Box<dyn Command>) -> Option<ClipId> {
        /// The clip a paint step minted: a copy's or a place's.
        fn minted(command: &dyn Command) -> Option<ClipId> {
            let any = command.as_any();
            any.downcast_ref::<AddClip>()
                .and_then(AddClip::id)
                .or_else(|| {
                    any.downcast_ref::<fontelle_model::AddPrefabInstance>()?
                        .clip()
                })
        }
        if !self.paint_stroke {
            if let Err(e) = self.history.apply(command, &mut self.project) {
                self.message = Some(e.to_string());
                return None;
            }
            self.dirty = true;
            if self.project.lane_routing.mode == fontelle_model::RoutingMode::Lane {
                self.lanes_unsettled = Some((self.history.generation(), std::time::Instant::now()));
            }
            self.touch();
            self.paint_stroke = true;
            return self.history.last_applied().and_then(minted);
        }
        if let Err(e) = self.history.amend(command, &mut self.project) {
            self.message = Some(e.to_string());
            return None;
        }
        self.dirty = true;
        if self.project.lane_routing.mode == fontelle_model::RoutingMode::Lane {
            self.lanes_unsettled = Some((self.history.generation(), std::time::Instant::now()));
        }
        self.touch();
        // On top now: the entry the step joined, whose last part is it — or,
        // when the entry had already gone out and could not be joined, the
        // step on its own.
        let top = self.history.last_applied()?;
        minted(top).or_else(|| {
            let joined = top.as_any().downcast_ref::<fontelle_model::Compound>()?;
            minted(joined.parts().last()?.as_ref())
        })
    }

    /// Lane-style's upkeep, once an edit has settled: every lane gets its
    /// track and every instrument its lane (`LaneUpkeep`), folded into the
    /// edit's own undo entry; and a clip that landed on a lane its instrument
    /// has not claimed raises the question (`docs/ux-routing-and-learning-
    /// plan.md` §1). After the gesture rather than during it, so a drag is
    /// one undo entry and nobody is asked anything with the button held.
    fn settle_lanes(&mut self, ask: bool) {
        if self.lanes_unsettled.take().is_none() {
            return;
        }
        if let Some(upkeep) = fontelle_model::LaneUpkeep::due(&self.project) {
            match self.history.amend(Box::new(upkeep), &mut self.project) {
                Ok(()) => {
                    self.dirty = true;
                    self.rebuild_graph();
                }
                Err(e) => self.message = Some(e.to_string()),
            }
        }
        let conflicts = fontelle_model::lane_conflicts(&self.project);
        if ask
            && let Some(new) = conflicts
                .iter()
                .find(|c| !self.known_conflicts.contains(&c.clip))
        {
            self.lane_question = Some(*new);
        }
        self.known_conflicts = conflicts.iter().map(|c| c.clip).collect();
        self.touch();
    }

    /// Switches the open song between rack-style and lane-style routing, as
    /// one undo step. Routes are reset and tracks kept (Ty's answer B); a
    /// clip already on a lane its instrument did not claim is not asked
    /// about — the song was made that way, and the switch says so.
    pub fn set_routing_mode(&mut self, mode: fontelle_model::RoutingMode) {
        if self.project.lane_routing.mode == mode {
            return;
        }
        self.let_go();
        self.run(Box::new(fontelle_model::SetRoutingMode::new(mode)));
        self.settle_lanes(false);
        self.lane_question = None;
        self.history.break_gesture();
        self.rebuild_graph();
    }

    /// The lane-style question, while its clip still stands where it did.
    fn lane_question_view(&self) -> Option<fontelle_ui::document::SessionQuestion> {
        let asked = self.lane_question?;
        if !fontelle_model::lane_conflicts(&self.project).contains(&asked) {
            return None;
        }
        let instrument = self.project.channels.get(asked.channel)?.name.clone();
        let claimed = self.project.lanes.get(asked.claimed)?.name.clone();
        let lane = self.project.lanes.get(asked.lane)?.name.clone();
        Some(fontelle_ui::document::SessionQuestion {
            lines: vec![
                format!("{instrument} already plays through {claimed}\u{2019}s track."),
                "In lane-style an instrument has one lane.".to_string(),
                format!("Move it to {lane}, or duplicate it as a new channel for {lane}."),
            ],
            buttons: vec![
                "Take it back".to_string(),
                "Move it here".to_string(),
                "Duplicate it".to_string(),
            ],
            default: 0,
        })
    }

    /// Answers the lane-style question: 0 takes the clip back, 1 moves the
    /// instrument (and every clip of it) to the new lane, 2 duplicates the
    /// channel for the new lane. Each one undo step.
    fn answer_lane_question(&mut self, answer: usize) {
        let Some(asked) = self.lane_question.take() else {
            return;
        };
        match answer {
            0 => self.undo(),
            1 => {
                let moves: Vec<Box<dyn Command>> = self
                    .project
                    .clips
                    .iter()
                    .filter(|(id, clip)| {
                        clip.lane != asked.lane
                            && matches!(
                                self.project.clip_source(*id).as_deref(),
                                Some(fontelle_model::ClipSource::Notes(data))
                                    if data.channel == asked.channel
                            )
                    })
                    .map(|(id, _)| {
                        Box::new(fontelle_model::MoveClip::new(id, 0, Some(asked.lane)))
                            as Box<dyn Command>
                    })
                    .collect();
                let name = self
                    .project
                    .channels
                    .get(asked.channel)
                    .map_or_else(String::new, |c| c.name.clone());
                self.run(Box::new(fontelle_model::Compound::new(
                    format!("Move {name} to its new lane"),
                    moves,
                )));
            }
            _ => {
                self.run(Box::new(fontelle_model::DuplicateChannel::new(
                    asked.channel,
                )));
                let copy = self
                    .history
                    .last_applied()
                    .and_then(|c| {
                        c.as_any()
                            .downcast_ref::<fontelle_model::DuplicateChannel>()
                    })
                    .and_then(|d| d.channel());
                if let Some(copy) = copy
                    && let Err(e) = self.history.amend(
                        Box::new(fontelle_model::SetClipChannel::new(asked.clip, copy)),
                        &mut self.project,
                    )
                {
                    self.message = Some(e.to_string());
                }
            }
        }
        if answer != 0 {
            self.lanes_unsettled = Some((self.history.generation(), std::time::Instant::now()));
            self.settle_lanes(false);
            self.history.break_gesture();
            self.rebuild_graph();
        }
        self.known_conflicts = fontelle_model::lane_conflicts(&self.project)
            .iter()
            .map(|c| c.clip)
            .collect();
        self.touch();
    }

    /// The open clip's home channel, if it is a note clip.
    fn home_channel(&self, home: fontelle_model::NoteHome) -> Option<ChannelId> {
        use fontelle_model::NoteHome;
        let source = match home {
            NoteHome::Clip(clip) => self.project.clip_source(clip)?,
            NoteHome::Prefab(prefab) => {
                std::borrow::Cow::Borrowed(&self.project.prefabs.get(prefab)?.source)
            }
        };
        match source.as_ref() {
            ClipSource::Notes(data) => Some(data.channel),
            _ => None,
        }
    }

    /// Rebuilds what the roll sees: the open clip's notes **on the selected
    /// channel**, under their own ids.
    ///
    /// A copy rather than a filter over the document, because
    /// `DocumentHost::notes` hands the roll a whole arena by reference and
    /// the roll addresses everything by `NoteId` — the ids are the
    /// document's, so an edit the roll asks for lands on the right note.
    /// Rebuilt by [`touch`](Self::touch), which every revision goes through,
    /// so the view can never be a revision behind the document.
    fn refresh_roll_notes(&mut self) {
        let selected = self.selected_channel_id();
        let mut view = Arena::default();
        // **Through the note target**, not through `self.clip`: the roll may
        // be looking at a prefab picked from the list, or at a place on the
        // arrangement whose notes are that prefab's. See `note_target`.
        let held = self.note_target_source();
        if let Some(ClipSource::Notes(data)) = held.as_deref()
            && let Some(channel) = selected
        {
            for (id, note) in data.notes_on(channel) {
                view.insert_at(id, note.clone());
            }
        }
        self.roll_notes = view;
    }

    /// **Where a note edit goes, and where the roll reads from.**
    ///
    /// > *"editing a prefab clip basically works like just editing a normal
    /// > clip except you dont have to only be selecting it in the arrangement
    /// > a clip thats referencing the prefab you could also edit it just by
    /// > selecting the prefab in the prefab menu."*
    ///
    /// Two ways in, one answer, in one function — because "which of the two
    /// did you mean" is a question the roll, the keyboard and the arrangement
    /// would each get to answer differently otherwise:
    ///
    /// 1. A prefab picked from the list wins, because picking one is saying
    ///    "edit this" out loud.
    /// 2. Otherwise the open clip decides, through
    ///    [`Project::note_home`](fontelle_model::Project::note_home) — which
    ///    is the prefab when the clip follows one, and the clip itself when it
    ///    does not.
    fn note_target(&self) -> fontelle_model::NoteHome {
        use fontelle_model::NoteHome;
        if let Some(prefab) = self.prefab
            && self.project.prefabs.contains_key(prefab)
        {
            return NoteHome::Prefab(prefab);
        }
        self.project
            .note_home(self.clip)
            .unwrap_or(NoteHome::Clip(self.clip))
    }

    /// Whether `home` is a clip that cannot take notes — a take opened from
    /// the arrangement, an automation block — said once, in words, when it
    /// is.
    ///
    /// From Lore's log: *"Clip(ClipId(16777216v1)) does not hold notes"*,
    /// thirteen times. The roll over an open take shows nothing, and what
    /// was drawn or pasted there went to the take as notes: each a refused
    /// command, an id on the console, and the notes gone.
    fn holds_no_notes(&mut self, home: fontelle_model::NoteHome) -> bool {
        let fontelle_model::NoteHome::Clip(id) = home else {
            return false;
        };
        let kind = match self.project.clips.get(id).map(|clip| &clip.source) {
            Some(ClipSource::Audio(_)) => "audio",
            Some(ClipSource::Automation(_)) => "automation",
            Some(ClipSource::Notes(_)) | None => return false,
        };
        self.message = Some(format!(
            "The open clip is {kind} \u{2014} open or draw a note clip to write notes"
        ));
        self.touch();
        true
    }

    /// The content [`note_target`](Self::note_target) names.
    fn note_target_source(&self) -> Option<std::borrow::Cow<'_, ClipSource>> {
        use fontelle_model::NoteHome;
        match self.note_target() {
            NoteHome::Clip(clip) => self.project.clip_source(clip),
            NoteHome::Prefab(prefab) => self
                .project
                .prefabs
                .get(prefab)
                .map(|prefab| std::borrow::Cow::Borrowed(&prefab.source)),
        }
    }

    /// The prefab ids, in the order the list draws them.
    fn prefab_ids(&self) -> Vec<fontelle_types::PrefabId> {
        self.project.prefab_ids()
    }

    /// A name no prefab in this project has yet.
    ///
    /// Numbered from the count rather than from the list's length alone, so
    /// making one, deleting it and making another does not give two "Prefab 1"
    /// — a list of things that share a name is a list you cannot work from.
    fn next_prefab_name(&self) -> String {
        let taken: Vec<&str> = self
            .project
            .prefabs
            .values()
            .map(|prefab| prefab.name.as_str())
            .collect();
        (1..)
            .map(|n| format!("Prefab {n}"))
            .find(|name| !taken.iter().any(|taken| *taken == name))
            .unwrap_or_else(|| "Prefab".to_string())
    }

    /// The channel a new prefab's content plays: the selected one, or the
    /// first there is.
    ///
    /// A prefab holds notes and notes name a channel, so it needs one to be
    /// made at all. The rack's selection, because that is what every other
    /// interaction in this program means by "the instrument".
    fn prefab_home_channel(&self) -> Option<ChannelId> {
        self.selected_channel_id()
            .or_else(|| self.project.channels.keys().next())
    }

    /// Moves the revision — what the window watches — and refreshes what
    /// depends on it. The one way to do so; a bare `revision += 1` that
    /// forgot the roll's view would show a note that was undone away.
    fn touch(&mut self) {
        self.revision += 1;
        self.refresh_roll_notes();
    }

    /// A clip that plays `channel`, if any — the open one when it does, so
    /// selecting an instrument does not move the roll off the clip in hand.
    fn clip_of_channel(&self, channel: ChannelId) -> Option<ClipId> {
        let plays = |clip: &Clip| match &clip.source {
            ClipSource::Notes(data) => data.channels().contains(&channel),
            _ => false,
        };
        if self.project.clips.get(self.clip).is_some_and(plays) {
            return Some(self.clip);
        }
        self.project
            .clips
            .iter()
            .find(|(_, clip)| plays(clip))
            .map(|(id, _)| id)
    }

    /// The paths the browser's first list is showing, row by row.
    ///
    /// `None` for a row that is not a soundfont — the way up, and a folder.
    /// One function so `open_file`, `selected_file` and the panel can never
    /// disagree about what row `n` is.
    /// Whether the browser is showing Flopsynth's own row above the bank.
    ///
    /// Only at the top of the tree and only while not searching: a search
    /// lists soundfont files wherever they are, and a built-in bank is not one
    /// of them.
    fn shows_flopsynth_row(&self) -> bool {
        self.query.trim().is_empty()
            && self
                .bank
                .rows()
                .iter()
                .all(|row| !matches!(row, BankRow::Up { .. }))
    }

    /// How far the synthetic row shifts every index into the files list.
    ///
    /// One number, asked by everything that indexes it, rather than three
    /// places each remembering to add one — which is the arithmetic that goes
    /// wrong silently and opens the wrong soundfont.
    fn flopsynth_row_offset(&self) -> usize {
        usize::from(self.shows_flopsynth_row())
    }

    fn file_rows(&self) -> Vec<Option<PathBuf>> {
        if !self.query.trim().is_empty() {
            return self
                .bank
                .search(&self.query)
                .into_iter()
                .map(|entry| Some(entry.path.clone()))
                .collect();
        }
        self.bank
            .rows()
            .iter()
            .map(|row| match row {
                BankRow::File(entry) => Some(entry.path.clone()),
                _ => None,
            })
            .collect()
    }

    /// Which projects the live search leaves, as indices into the library's
    /// own list. The same shape as [`Session::filtered_files`] and for the
    /// same reason: the panel indexes the filtered list, the commands need the
    /// real one.
    fn filtered_projects(&self) -> Vec<usize> {
        let names: Vec<&str> = self
            .projects
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        matches_names(&names, &self.query)
    }

    /// One row of the preset list, which is not always the open file's.
    ///
    /// A search reaches across the whole collection (see [`PresetIndex`]), so
    /// a row can be a heading naming a soundfont or a preset inside one that
    /// is not open. Everything that acts on a row — loading it, highlighting
    /// it, naming a channel after it — goes through this, so the list the
    /// panel draws and the list a click is resolved against cannot disagree.
    fn preset_rows(&self) -> Vec<PresetRow> {
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Presets {
            return self.preset_tab_rows();
        }
        let query = self.query.trim();
        if self.flopsynth_open {
            // Grouped by category, with the category as a heading — which is
            // how the brief asked for them: *"organized by type"*. The
            // `file` field is empty and the `index` is the row's place in
            // `FACTORY`, which is what `install_preset` reads back.
            let mut rows = Vec::new();
            for category in fontelle_core::flopsynth::presets::FlopsynthCategory::ALL {
                let mut under = Vec::new();
                for (index, preset) in fontelle_core::flopsynth::presets::FACTORY
                    .iter()
                    .enumerate()
                {
                    if preset.category != category {
                        continue;
                    }
                    if !query.is_empty()
                        && !preset.name.to_lowercase().contains(&query.to_lowercase())
                    {
                        continue;
                    }
                    under.push(PresetRow::Preset {
                        file: PathBuf::new(),
                        index,
                        name: preset.name.to_string(),
                        detail: String::new(),
                    });
                }
                if under.is_empty() {
                    // A heading over nothing is a heading that says the
                    // search found nothing here, which is what the empty list
                    // already says.
                    continue;
                }
                rows.push(PresetRow::Group {
                    name: category.label().to_string(),
                    detail: format!("{}", under.len()),
                });
                rows.extend(under);
            }
            return rows;
        }
        if query.is_empty() {
            // The open soundfont's own presets, in file order — what the
            // browser has always shown.
            return self
                .presets
                .iter()
                .map(|preset| PresetRow::Preset {
                    file: self.open_file.clone().unwrap_or_default(),
                    index: preset.index,
                    name: preset.name.clone(),
                    detail: format!("{}:{}", preset.bank, preset.program),
                })
                .collect();
        }

        // Searching: every soundfont's presets, grouped by the file they are
        // in, with the open one's first.
        let names: Vec<&str> = self
            .preset_index
            .hits
            .iter()
            .map(|hit| hit.name.as_str())
            .collect();
        let mut groups: Vec<(PathBuf, String, Vec<&PresetHit>)> = Vec::new();
        for index in matches_names(&names, query) {
            let hit = &self.preset_index.hits[index];
            match groups.iter_mut().find(|(file, _, _)| *file == hit.file) {
                Some((_, _, rows)) => rows.push(hit),
                None => groups.push((hit.file.clone(), hit.file_name.clone(), vec![hit])),
            }
        }
        // *"if i have a soundfont selected already it should show the results
        // within the one selected at the top first"* — the rest keep the order
        // the index was built in, which is the order the browser lists them.
        if let Some(open) = &self.open_file
            && let Some(at) = groups.iter().position(|(file, _, _)| file == open)
        {
            let mine = groups.remove(at);
            groups.insert(0, mine);
        }

        let mut rows = Vec::new();
        for (file, name, hits) in groups {
            rows.push(PresetRow::Group {
                name,
                detail: match hits.len() {
                    1 => "1 sound".to_string(),
                    n => format!("{n} sounds"),
                },
            });
            for hit in hits {
                rows.push(PresetRow::Preset {
                    file: file.clone(),
                    index: hit.index,
                    name: hit.name.clone(),
                    detail: format!("{}:{}", hit.bank, hit.program),
                });
            }
        }
        rows
    }

    /// Makes sure a search across the collection has something to search.
    ///
    /// Called when the query changes rather than when the bank is scanned: a
    /// person who never types in the box never pays for the read.
    fn want_preset_index(&mut self) {
        if self.query.trim().is_empty() || self.preset_index.ready || self.preset_index.running() {
            return;
        }
        let files: Vec<PathBuf> = self
            .bank
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        self.preset_index.start(files);
    }

    /// Whether the collection is still being read. The status line says so,
    /// and a test waits on it.
    pub fn searching_presets(&self) -> bool {
        self.preset_index.running()
    }

    /// The node an audition should reach: the selected channel's.
    ///
    /// Public because it is also where **live MIDI** goes (§14.3). A keyboard
    /// and a clicked key on the roll play the same instrument, and having one
    /// answer to "which node is that" is what keeps them from drifting apart.
    /// The selected instrument played or edited: a feature of its own when
    /// it is Flopsynth or a hosted plugin (hub card 0646).
    fn used_by_the_selected_instrument(&mut self) {
        use fontelle_types::InstrumentKind;
        let kind = self
            .selected_channel_id()
            .and_then(|id| self.project.channels.get(id))
            .and_then(|c| c.instrument);
        match kind {
            Some(InstrumentKind::Flopsynth) => self.used(crate::install_ping::Feature::Flopsynth),
            Some(InstrumentKind::Plugin) => self.used(crate::install_ping::Feature::Plugins),
            _ => {}
        }
    }

    pub fn audition_target(&self) -> NodeId {
        // The preview voice while the browser is letting you hear something,
        // and the selected channel the rest of the time. One switch rather
        // than a second live path, so "every note-on is matched by one
        // note-off" stays a property of `Auditions` — the note goes wherever
        // this says, and both halves of it say the same thing because nothing
        // changes it mid-note.
        if self.previewing {
            return self.preview_node;
        }
        self.channel_ids()
            .get(self.selected)
            .and_then(|id| self.channel_nodes.get(id).copied())
            .unwrap_or_default()
    }

    fn send_live_to(&mut self, target: NodeId, payload: EventPayload) {
        if let Some(sink) = &mut self.audition {
            // Sample zero: the live drain stamps events with the position the
            // audio thread is actually at, so a timestamp from here would only
            // be a guess about a clock this thread cannot read.
            sink.send(TimedEvent {
                sample: 0,
                target,
                payload,
            });
        }
    }

    /// Puts a preset onto a channel, through the command path like everything
    /// else, and rebuilds the graph so it can be heard.
    /// One of Flopsynth's factory presets, onto `channel`.
    ///
    /// The same shape [`install_preset`](Self::install_preset) has and for the
    /// same reasons: one history entry for the patch, the kind and the name,
    /// because choosing an instrument is one thing a person did and changing
    /// it by mistake has to be one Ctrl+Z away.
    fn install_flopsynth_preset(
        &mut self,
        channel: ChannelId,
        preset: usize,
    ) -> Result<(), String> {
        let (name, index) = match self.preset_rows().into_iter().nth(preset) {
            Some(PresetRow::Preset { name, index, .. }) => (name, index),
            Some(PresetRow::Group { .. }) => {
                return Err("that row is a heading, not a sound".to_string());
            }
            None => return Err("that preset is not in the bank".to_string()),
        };
        let row = fontelle_core::flopsynth::presets::FACTORY
            .get(index)
            .ok_or("that preset is not in the bank")?;
        let data = (row.build)()
            .to_data(self.library.provenance())
            .map_err(|e| e.to_string())?;
        let parts: Vec<Box<dyn Command>> = vec![
            Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
            // A channel with a Flopsynth preset on it **is** a Flopsynth,
            // whatever it was before: the assignment is the choice, and a rack
            // still saying "SoundFont" over a synth preset is the loudest
            // "nothing happened" it can give.
            Box::new(fontelle_model::SetChannelKind::new(
                channel,
                fontelle_types::InstrumentKind::Flopsynth,
            )),
            Box::new(fontelle_model::RenameChannel::new(channel, name.clone())),
        ];
        self.run(Box::new(fontelle_model::Compound::new(
            "Choose preset",
            parts,
        )));
        self.let_go();
        // A Flopsynth names no soundfont, so nothing goes in the map that
        // remembers which file a channel's preset came from — and
        // `selected_preset` correctly shows no soundfont highlight.
        self.channel_presets.remove(&channel);
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        self.used(crate::install_ping::Feature::Flopsynth);
        Ok(())
    }

    fn install_preset(&mut self, channel: ChannelId, preset: usize) -> Result<(), String> {
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Presets {
            // The bank's own tab: which device it is for is the preset's to
            // say, not the channel's.
            let _ = channel;
            return self.install_bank_preset(preset);
        }
        if self.flopsynth_open {
            return self.install_flopsynth_preset(channel, preset);
        }
        // Which row was clicked, which is not always a preset of the open
        // soundfont: a search lists hits from the whole collection.
        let (file, index, name) = match self.preset_rows().into_iter().nth(preset) {
            Some(PresetRow::Preset {
                file, index, name, ..
            }) => (file, index, name),
            Some(PresetRow::Group { .. }) => {
                return Err("that row is a heading, not a sound".to_string());
            }
            None => return Err("that preset is not in this soundfont".to_string()),
        };
        let patch = self
            .library
            .import_sf2(&file, index)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        // Through the history, like every other document mutation
        // (INVARIANT 9). Putting the wrong soundfont on a channel is exactly
        // the kind of thing somebody presses Ctrl+Z on.
        let data = patch
            .to_data(self.library.provenance())
            .map_err(|e| e.to_string())?;
        // The patch and the channel's name are one thing a person did — they
        // chose an instrument — so they are one history entry. The rack says
        // what a channel is playing, and a channel that goes on saying what it
        // used to be is the loudest "nothing happened" a rack can give
        // somebody who has just changed its sound. There is no way to name a
        // channel by hand yet; when there is, this becomes "rename unless the
        // user named it".
        let mut parts: Vec<Box<dyn Command>> = vec![
            Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
            // **A channel with a soundfont on it is a soundfont player**,
            // whatever it was before. The assignment is the choice, so the
            // rack has to agree with what is actually loaded rather than
            // still saying "Sampler" over a preset.
            Box::new(fontelle_model::SetChannelKind::new(
                channel,
                fontelle_types::InstrumentKind::SoundFont,
            )),
        ];
        if !name.is_empty() {
            parts.push(Box::new(fontelle_model::RenameChannel::new(
                channel,
                name.clone(),
            )));
        }
        // And which preset it is, **in the document**: the browser's own
        // memory of it (`channel_presets`) does not outlive the session, and
        // a reopened project used to show every soundfont channel on nothing.
        // After `SetChannelKind`, which lets go of a preset from another kind.
        parts.push(Box::new(fontelle_model::SetPresetRef::new(
            fontelle_model::PresetTarget::Channel(channel),
            Some(fontelle_types::PresetRef::new(
                name.clone(),
                file.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                fontelle_types::PresetOrigin::Soundfont,
            )),
        )));
        self.history
            .apply(
                Box::new(fontelle_model::Compound::new("Choose instrument", parts)),
                &mut self.project,
            )
            .map_err(|e| e.to_string())?;
        self.let_go();

        // The browser follows what was loaded. A hit chosen out of a search
        // across the collection is very often in a soundfont that is not open,
        // and leaving the file list pointing somewhere else would make the
        // highlight — and the next click — belong to a different soundfont.
        if self.open_file.as_ref() != Some(&file) {
            self.presets = fontelle_assets::list_presets(&file).unwrap_or_default();
            self.open_file = Some(file.clone());
        }
        self.channel_presets.insert(channel, (file, index));
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.reached(crate::install_ping::Milestone::SoundfontLoaded);
        Ok(())
    }

    /// A new channel, with a lane and an empty clip of its own, ready to be
    /// played and drawn in.
    ///
    /// Shared by the two ways of making one — the button, which gives it the
    /// built-in synth, and a Ctrl-clicked preset, which puts a soundfont on it
    /// afterwards. A channel with nowhere to write notes is a channel the roll
    /// cannot open, so the lane and the clip are not optional extras.
    ///
    /// Through the history like everything else (INVARIANT 9), so adding an
    /// instrument by mistake is one Ctrl+Z away.
    fn new_channel(
        &mut self,
        name: String,
        patch_data: Option<fontelle_types::PatchData>,
    ) -> Result<ChannelId, String> {
        self.new_channel_inner(name, patch_data, None)
    }

    /// [`new_channel`](Self::new_channel), saying which of the three
    /// instruments it is.
    fn new_channel_of(
        &mut self,
        name: String,
        patch_data: Option<fontelle_types::PatchData>,
        kind: fontelle_types::InstrumentKind,
    ) -> Result<ChannelId, String> {
        self.new_channel_inner(name, patch_data, Some(kind))
    }

    fn new_channel_inner(
        &mut self,
        name: String,
        patch_data: Option<fontelle_types::PatchData>,
        kind: Option<fontelle_types::InstrumentKind>,
    ) -> Result<ChannelId, String> {
        let mut add = AddChannel::new(name, patch_data);
        if let Some(kind) = kind {
            add = add.of_kind(kind);
        }
        let channel = self
            .apply_for::<AddChannel>(Box::new(add))?
            .channel()
            .ok_or("the channel was not created")?;
        self.let_go();

        self.dirty = true;
        // The new channel is the selected one: you made it to play it. It
        // used to come with a lane and a clip of its own, because a clip
        // could only play one instrument; a clip holds several now
        // (`Note::channel`) and is drawn where it is wanted, so the roll
        // stays on the clip that is open and writes this instrument into
        // it — which is what *"base our interactions on what your currently
        // selected instrument in the channel rack is"* means.
        //
        // **By its id, never "the last one".** The list is in id order, and
        // a new channel is not always at its end: a removed one's place is
        // taken by the next made, and in a shared song a joiner's channels
        // sort after the host's — so the host's new instrument selected the
        // joiner's (Ty: *"it selects and opens the last one in the list"*).
        self.selected = self
            .channel_ids()
            .iter()
            .position(|id| *id == channel)
            .unwrap_or(self.selected);
        Ok(channel)
    }

    /// The selected channel, if there is one.
    fn selected_channel_id(&self) -> Option<ChannelId> {
        self.channel_ids().get(self.selected).copied()
    }

    /// The randomiser's state, seeded from the clock the first time so two
    /// launches do not deal the same variations.
    fn random_seed(&self) -> u64 {
        if self.random_state != 0 {
            return self.random_state;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        nanos | 1
    }

    /// The selected channel's patch, from the cache or freshly parsed.
    ///
    /// `None` when the channel has no instrument on it, or when what it has
    /// cannot be read — a patch from a future format version is a message, not
    /// a panel of knobs writing over it.
    /// The patch on the selected channel, resolved against the library.
    ///
    /// `pub` so a test can read what the panel is drawing without a window —
    /// there is no other route to a channel's instrument from outside.
    /// The selected channel's patch when it is a stack of soundfont
    /// layers (#64), with its one layer made if it had none yet — the
    /// suite's starting point for a read or an edit.
    fn suite_patch(&self) -> Option<(ChannelId, fontelle_core::Patch)> {
        let channel_id = self.selected_channel_id()?;
        let channel = self.project.channels.get(channel_id)?;
        let mut patch = self.selected_patch()?;
        // A channel that never said what it is — a song from before the
        // field, or one `--play-sf2` wrote — is a soundfont when its
        // recordings come out of one. `kind_of` cannot tell: an import's
        // zones are `Source::Sample`, the same as a sampler's (seen on
        // `:99`, where such a channel opened on the old wall of knobs).
        let soundfont = match channel.instrument {
            Some(kind) => kind == fontelle_types::InstrumentKind::SoundFont,
            None => self.suite_fonts(&patch).iter().any(|font| {
                font.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("sf2") || e.eq_ignore_ascii_case("sf3"))
            }),
        };
        if !soundfont || !crate::suite::has_zones(&patch) {
            return None;
        }
        let name = self.first_layer_name(channel, &patch);
        crate::suite::ensure_groups(&mut patch, &name);
        Some((channel_id, patch))
    }

    /// What an instrument's own zones are called as a layer: the font and
    /// the preset the channel says it is, else the font its first zone is
    /// read from and the channel's name.
    fn first_layer_name(
        &self,
        channel: &fontelle_model::Channel,
        patch: &fontelle_core::Patch,
    ) -> String {
        if let Some(preset) = &channel.preset
            && preset.origin == fontelle_types::PresetOrigin::Soundfont
            && !preset.category.is_empty()
        {
            return format!("{} — {}", preset.category, preset.name);
        }
        let font = patch.layers.iter().find_map(|layer| match layer.source {
            fontelle_core::Source::Sample { file } => self.library.provenance().get(&file),
            _ => None,
        });
        match font {
            Some(file) => crate::suite::layer_name(&file.file.path, &channel.name),
            None => channel.name.clone(),
        }
    }

    /// The fonts a soundfont instrument's zones are read from, in the order
    /// it first names them.
    fn suite_fonts(&self, patch: &fontelle_core::Patch) -> Vec<PathBuf> {
        let mut fonts: Vec<PathBuf> = Vec::new();
        for layer in &patch.layers {
            if let fontelle_core::Source::Sample { file } = layer.source
                && let Some(found) = self.library.provenance().get(&file)
                && !fonts.contains(&found.file.path)
            {
                fonts.push(found.file.path.clone());
            }
        }
        fonts
    }

    pub fn selected_patch(&self) -> Option<fontelle_core::Patch> {
        let channel = self.selected_channel_id()?;
        if let Some((cached, patch)) = &self.patch_cache
            && *cached == channel
        {
            return Some(patch.clone());
        }
        let data = self.project.channels.get(channel)?.patch_data.as_ref()?;
        fontelle_core::Patch::from_data(data, |file| self.library.resolve(file))
            .ok()
            .map(|loaded| loaded.patch)
    }

    /// How many entries `undo` could walk back through — the history's own
    /// depth, exposed so a test can say "that press was not a change".
    pub fn undo_depth(&self) -> usize {
        self.history.depth()
    }

    /// Which of the three instruments channel `index` is (TDD §7,
    /// [`fontelle_types::InstrumentKind`]).
    ///
    /// The channel's own answer when it has one, and otherwise **read off the
    /// patch that is loaded** — which is what a project written before the
    /// field existed needs, and is exactly the derivation the field replaced:
    /// a layer's `Source` says whether it is a soundfont zone, a sample or an
    /// oscillator. A channel with nothing on it and nothing said reads as a
    /// soundfont player, since that is what this program is for.
    pub fn channel_kind(&self, index: usize) -> Option<fontelle_types::InstrumentKind> {
        use fontelle_types::InstrumentKind;
        let id = self.channel_ids().get(index).copied()?;
        let channel = self.project.channels.get(id)?;
        if let Some(kind) = channel.instrument {
            return Some(kind);
        }
        let Some(data) = channel.patch_data.as_ref() else {
            return Some(InstrumentKind::default());
        };
        let Ok(loaded) = fontelle_core::Patch::from_data(data, |file| self.library.resolve(file))
        else {
            return Some(InstrumentKind::default());
        };
        Some(Self::kind_of(&loaded.patch))
    }

    /// What a patch's layers say it is.
    ///
    /// A soundfont zone anywhere makes it a soundfont player and a sample
    /// anywhere makes it a sampler, because those are the two that name a
    /// file; oscillators are what is left. An empty patch cannot be told
    /// apart, which is the whole reason `Channel::instrument` exists.
    fn kind_of(patch: &fontelle_core::Patch) -> fontelle_types::InstrumentKind {
        use fontelle_core::Source;
        use fontelle_types::InstrumentKind;
        if patch
            .layers
            .iter()
            .any(|layer| matches!(layer.source, Source::Sf2Zone { .. }))
        {
            return InstrumentKind::SoundFont;
        }
        if patch
            .layers
            .iter()
            .any(|layer| matches!(layer.source, Source::Sample { .. }))
        {
            return InstrumentKind::Sampler;
        }
        // Before the oscillator fallback and after the two that name files,
        // for the same reason they are in this order: a drum hit is the most
        // specific thing a layer can be.
        if patch
            .layers
            .iter()
            .any(|layer| matches!(layer.source, Source::Drum(_)))
        {
            return InstrumentKind::DrumMachine;
        }
        // Before the oscillator fallback and after the three above, for the
        // same reason they are in that order: a synth oscillator is a more
        // specific thing for a layer to be than "an oscillator".
        if fontelle_core::flopsynth::is_flopsynth(patch) {
            return InstrumentKind::Flopsynth;
        }
        if patch.layers.is_empty() {
            return InstrumentKind::default();
        }
        InstrumentKind::Osc3
    }

    /// A **sampler** on a new channel, playing `path` across the keyboard.
    ///
    /// *"i cannot drag an audio clip from the audio import tab into the
    /// channel rack to turn it into a sampler, please add this feature."*
    ///
    /// One layer over every key, rooted at middle C, so the file plays at its
    /// own pitch there and transposes either side of it — which is what a
    /// sampler *is*, and is the only reading of a file that has no key
    /// mapping of its own to offer.
    pub fn add_sampler_from(&mut self, path: &Path) -> Result<String, String> {
        let (name, data) = self.sampler_patch_for(path)?;
        self.new_channel_of(
            name.clone(),
            Some(data),
            fontelle_types::InstrumentKind::Sampler,
        )?;
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        self.collect_if_shared();
        Ok(name)
    }

    /// The same file, onto a channel that is **already there**.
    ///
    /// > *"i want to be able to click and drag them into the sampler or into
    /// > the channel rack to make it have a sampler with that clip sampled."*
    ///
    /// Two targets and two meanings, and the difference is the one every drop
    /// on this rack already makes: empty space makes a new channel, a row
    /// changes that one. Without it, building a kit means dragging eight files
    /// in and then deleting the eight channels they landed beside.
    ///
    /// One history entry for the three things it does — the patch, the kind
    /// and the name — for the reason [`install_preset`](Self::install_preset)
    /// gives: choosing an instrument is one thing a person did, and changing
    /// it by mistake has to be one Ctrl+Z away.
    pub fn set_channel_sampler_from(
        &mut self,
        index: usize,
        path: &Path,
    ) -> Result<String, String> {
        let channel = self
            .channel_ids()
            .get(index)
            .copied()
            .ok_or("there is no channel there")?;
        // **Decoded before anything is applied.** A file that turns out to be
        // silent or unreadable must leave the channel playing what it played:
        // this one replaces an instrument rather than adding one, so a failure
        // half way through is an instrument somebody was using, gone.
        let (name, data) = self.sampler_patch_for(path)?;
        self.history
            .apply(
                Box::new(fontelle_model::Compound::new(
                    "Load sample",
                    vec![
                        Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
                        Box::new(fontelle_model::SetChannelKind::new(
                            channel,
                            fontelle_types::InstrumentKind::Sampler,
                        )),
                        Box::new(fontelle_model::RenameChannel::new(channel, name.clone())),
                    ],
                )),
                &mut self.project,
            )
            .map_err(|e| e.to_string())?;
        self.let_go();
        // A channel that was a soundfont player is not one any more, so the
        // preset the browser remembered for it would name a sound it no longer
        // plays.
        self.channel_presets.remove(&channel);
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        self.collect_if_shared();
        Ok(name)
    }

    /// What a file becomes when it is played as a sampler: the name to put on
    /// the channel, and the patch to put in it.
    ///
    /// Shared by the two ways one arrives — a new channel and an existing one —
    /// so "a sampler made from a file" means exactly one thing whichever way
    /// the file came in.
    fn sampler_patch_for(
        &mut self,
        path: &Path,
    ) -> Result<(String, fontelle_types::PatchData), String> {
        let (name, patch, _seconds) = self.sampler_patch(path)?;
        let data = patch
            .to_data(self.library.provenance())
            .map_err(|e| e.to_string())?;
        Ok((name, data))
    }

    /// A one-shot sampler [`Patch`](fontelle_core::Patch) that plays the whole
    /// of `path`, its display name, and how long the file is in seconds.
    ///
    /// The one builder for "a file, as an instrument", shared by the two
    /// callers that turn a file into one — a channel's sampler
    /// ([`sampler_patch_for`](Self::sampler_patch_for)) and the Import tab's
    /// **preview**, which loads it into the preview voice to hear it without
    /// putting it on a channel.
    fn sampler_patch(
        &mut self,
        path: &Path,
    ) -> Result<(String, fontelle_core::Patch, f64), String> {
        let imported = self
            .library
            .import_sample(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // The **stem**, not the file name: a rack of "Kick.wav", "Snare.wav"
        // is a rack you read around rather than read. An audio *clip* keeps
        // its extension (`file_label`) because there it says what the file is;
        // an instrument's name says what it plays.
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_label(path));
        let seconds = if imported.sample_rate > 0 {
            imported.frames as f64 / imported.sample_rate as f64
        } else {
            0.0
        };
        let patch = fontelle_core::Patch {
            layers: vec![fontelle_core::Layer {
                group: 0,
                source: fontelle_core::Source::Sample { file: imported.id },
                // Every key: a file has no recorded range to run out of.
                key_range: (0, 127),
                vel_range: (0, 127),
                // Middle C, so the file plays at its own speed there.
                root_key: 60,
                fine_tune_cents: 0.0,
                playback: fontelle_core::PlaybackConfig {
                    // **The whole file.** `end_offset` is an absolute frame
                    // position and its default is zero, which is right for an
                    // oscillator — it has no end — and means "play nothing at
                    // all" for a sample. A sampler built on the default made a
                    // channel that said Sampler in the rack and rendered
                    // silence: *"i clicked and dragged my hardstyle kick in and
                    // it did make a sampler but nothing i did was audible at
                    // all."* SF2 import has always set this (`sf2_import`'s
                    // `buffer_len + end_delta`); this is the same fact for a
                    // file that brings no generators with it.
                    end_offset: imported.frames as f64,
                    ..Default::default()
                },
                gain_db: 0.0,
                pan: 0.0,
            }],
            ..fontelle_core::Patch::basic_synth()
        };
        Ok((name, patch, seconds))
    }

    /// **Send to sampler** (Analyze Musically's Slice page, plan §3.8): the
    /// slices of the file at `path`, laid out as `layout`, on a new Sampler
    /// channel — and, with `replay_at`, a note clip on a new row starting at
    /// that tick that plays them back in order. **One undo** takes back the
    /// channel and the clip together.
    ///
    /// `slices` are frames of the file at `path` (the study renders its
    /// processed audio there first, `<bundle>/renders/<name> slices.wav`).
    pub fn add_sampler_slices(
        &mut self,
        path: &Path,
        slices: &[fontelle_analysis::slice::Slice],
        layout: fontelle_analysis::slice::SliceLayout,
        replay_at: Option<fontelle_types::Tick>,
    ) -> Result<crate::slices::SlicesAdded, String> {
        let imported = self
            .library
            .import_sample(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let store = self.library.store();
        let audio = store
            .get(imported.id)
            .ok_or("the slices' file did not load")?;
        let laid = fontelle_analysis::slice::layout_slices(
            &audio.data,
            imported.sample_rate,
            slices,
            layout,
        );
        if laid.zones.is_empty() {
            return Err("none of the slices has a key to go on".to_string());
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_label(path));
        let data = crate::slices::slice_patch(imported.id, &laid)
            .to_data(self.library.provenance())
            .map_err(|e| e.to_string())?;
        // Two commands, one entry: the replay clip names the channel the
        // first one mints, so it cannot be built before it ran — it is
        // folded into the channel's entry instead (`History::amend`).
        let channel = self
            .apply_for::<AddChannel>(Box::new(
                AddChannel::new(name.clone(), Some(data))
                    .of_kind(fontelle_types::InstrumentKind::Sampler),
            ))?
            .channel()
            .ok_or("the channel was not created")?;
        let mut clip = None;
        if let Some(at) = replay_at {
            let tempo = fontelle_model::effective_tempo_map(&self.project);
            let notes = crate::slices::replay_notes(&laid.replay, imported.sample_rate, at, &tempo);
            let length = notes
                .iter()
                .map(|n| n.start + n.length)
                .max()
                .unwrap_or(fontelle_types::PPQN);
            let mut arena = Arena::default();
            for note in notes {
                arena.insert(note);
            }
            let before: Vec<ClipId> = self.project.clips.keys().collect();
            let add = fontelle_model::AddClip::on_new_row(
                fontelle_model::Clip {
                    name: None,
                    lane: Default::default(),
                    start: at,
                    length,
                    source: ClipSource::Notes(fontelle_model::NoteData {
                        channel,
                        notes: arena,
                        vocal: None,
                    }),
                    prefab_link: None,
                    color: None,
                    muted: false,
                    loop_length: None,
                },
                name.clone(),
                [0x8a, 0xa4, 0xe8, 0xff],
            );
            self.history
                .amend(Box::new(add), &mut self.project)
                .map_err(|e| e.to_string())?;
            clip = self.project.clips.keys().find(|id| !before.contains(id));
        }
        self.let_go();
        // The new channel is the selected one, as any new channel is
        // (`new_channel_inner`, which this does not go through because it
        // ends the history entry the clip has to join).
        self.selected = self
            .channel_ids()
            .iter()
            .position(|id| *id == channel)
            .unwrap_or(self.selected);
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        self.collect_if_shared();
        Ok(crate::slices::SlicesAdded {
            channel,
            clip,
            name,
            unmapped: laid.unmapped.len(),
        })
    }

    /// The capture of the Analyze Musically insert in `slot` on `track`
    /// (`docs/analyze-musically-plan.md` §6.1): arm it, read whether it is
    /// recording and what it lost, and hand it to an
    /// [`InsertTakeWriter`](crate::insert_takes::InsertTakeWriter). The same
    /// one across graph rebuilds; `None` for a slot that holds something
    /// else.
    pub fn analyze_capture(
        &self,
        track: MixerTrackId,
        slot: usize,
    ) -> Option<std::sync::Arc<fontelle_engine::AnalyzeCapture>> {
        self.analyze_captures.get(&(track, slot)).cloned()
    }

    /// The instrument a channel of `kind` arrives with.
    ///
    /// Only the synth arrives able to make a sound; the other two are waiting
    /// for a file, and one that arrived playing a saw would be lying about
    /// what it is (`InstrumentKind::plays_on_arrival`).
    fn starter_patch(
        &self,
        kind: fontelle_types::InstrumentKind,
    ) -> Option<fontelle_types::PatchData> {
        use fontelle_types::InstrumentKind;
        match kind {
            InstrumentKind::Osc3 => fontelle_core::Patch::basic_synth()
                .to_data(self.library.provenance())
                .ok(),
            // A kit references no file, so it arrives complete — the one
            // instrument here that works on a fresh install with nothing
            // configured. `Studio` because it is the neutral one: a menu that
            // handed you an 808 would be making a statement.
            InstrumentKind::DrumMachine => {
                fontelle_core::drum_kit(fontelle_core::DrumKitStyle::default())
                    .to_data(self.library.provenance())
                    .ok()
            }
            // A plugin is not a patch and never becomes one: what a channel
            // playing one holds is a `PluginState` beside its patch, and the
            // browser is what fills it in.
            // The **third** instrument that arrives able to play, and the
            // second that never wants a file: every wavetable it reads is
            // generated from a recipe at first use, so a fresh install with
            // nothing configured plays it.
            InstrumentKind::Flopsynth => fontelle_core::flopsynth::flopsynth_init()
                .to_data(self.library.provenance())
                .ok(),
            // A plugin is not a patch and never becomes one: what a channel
            // playing one holds is a `PluginState` beside its patch, and the
            // browser is what fills it in.
            InstrumentKind::SoundFont
            | InstrumentKind::Sampler
            | InstrumentKind::Plugin
            | InstrumentKind::Vocal => None,
        }
    }

    /// Writes `patch` back onto `channel` through the history **without
    /// rebuilding the graph** (`docs/flopsynth-plan.md` §2.3).
    ///
    /// The half of a parameter edit that is about the *document*: the history
    /// entry, the cache and the dirty flag. What makes it audible is the other
    /// half — a `ParamValue` on the live wire, aimed at the channel's own node,
    /// which the running sampler applies between one block and the next.
    ///
    /// **Why this exists.** [`store_patch`](Self::store_patch) rebuilds the
    /// graph, which builds a new `Sampler` and a fresh voice pool. That is
    /// tolerable for a soundfont's release knob and unacceptable for a
    /// wavetable position swept by hand under a held chord — every mouse move
    /// would cut every sounding note. See
    /// [`Self::set_instrument_param`], which is the one place that decides
    /// which of the two an edit is.
    fn store_patch_quiet(&mut self, channel: ChannelId, patch: fontelle_core::Patch) {
        let data = match patch.to_data(self.library.provenance()) {
            Ok(data) => data,
            Err(e) => {
                self.message = Some(e.to_string());
                return;
            }
        };
        if let Err(e) = self.history.apply(
            Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
            &mut self.project,
        ) {
            self.message = Some(e.to_string());
            return;
        }
        self.patch_cache = Some((channel, patch));
        self.dirty = true;
    }

    /// One patch parameter, onto the live wire, aimed at `channel`'s node.
    ///
    /// The address is spelled the way the document spells it — the same
    /// `channel:<id>/patch/...` an automation lane carries — because the node
    /// reads it with one `find("/patch/")` and a subslice, and two spellings
    /// of the same control would be two things to keep in step.
    fn send_patch_param(
        &mut self,
        channel: ChannelId,
        address: &fontelle_types::ParamAddress,
        value: f32,
    ) {
        let Some(target) = self.channel_nodes.get(&channel).copied() else {
            return;
        };
        let full = fontelle_types::ParamTarget::ChannelPatch {
            channel,
            param: address.as_str().to_string(),
        }
        .address();
        if let Some(sink) = &mut self.audition {
            sink.send(fontelle_types::TimedEvent {
                // Sample zero: the live drain stamps events with the position
                // the audio thread is actually at, so a timestamp from here
                // would only be a guess about a clock this thread cannot read.
                sample: 0,
                target,
                payload: EventPayload::ParamValue {
                    target: full,
                    value: f64::from(value),
                },
            });
        }
    }

    /// Writes `patch` back onto `channel` through the history, coalescing with
    /// its own predecessor so a knob drag is one undo entry.
    /// Loads a sound file onto one of Flopsynth's oscillators, as the table
    /// that oscillator reads.
    ///
    /// > *"i want to like with omnisphere or serum ... be able to drag audio
    /// > files into it to use those waveforms in the synthesis."*
    ///
    /// `layer` is the oscillator's index in the patch — 0..4 for A, B, C, the
    /// sub and the noise, which is the order
    /// [`fontelle_core::flopsynth::layer_role`] fixes.
    ///
    /// The samples are cut into frames of one cycle each and **stored in the
    /// patch** (see `fontelle_core::UserWavetable`), so the instrument stays
    /// self-contained: a preset made this way opens on a machine that has
    /// never seen the file, and nothing here can ever need relinking.
    ///
    /// Three things happen besides the load, and each is a report waiting to
    /// happen if it does not:
    ///
    /// - the oscillator is **switched on**, because every one but the first
    ///   is at the silence floor in the Init patch and a drop that loaded
    ///   silently reads as a drop that did nothing;
    /// - a table the same oscillator was already reading is **replaced**
    ///   rather than added to, since a patch carries its samples and a
    ///   discarded table is dead weight in every copy of the preset from
    ///   then on;
    /// - it goes through `store_patch`, so it is one entry on the history
    ///   and Ctrl+Z takes it back like anything else.
    pub fn load_wavetable(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(mut patch) = self.selected_patch() else {
            return Err("this channel has no instrument to drop a sound into".to_string());
        };
        if !matches!(
            patch.layers.get(layer).map(|l| &l.source),
            Some(fontelle_core::Source::Synth(_))
        ) {
            return Err("that is not one of this instrument's oscillators".to_string());
        }
        // **Through `import_audio`**, never straight to the decoder: every
        // `.wav` in the packs Fontelle is pointed at is really an Ogg in a
        // RIFF wrapper, and a reader that skips this refuses the whole
        // library. See `fontelle_assets::read_audio`.
        let decoded = fontelle_assets::import_audio(path).map_err(|e| e.to_string())?;
        if decoded.frames == 0 {
            return Err(format!("there is no sound in {}", path.display()));
        }
        // Mono by averaging, the same fold `SampleLibrary::import_sample`
        // uses: a table is one cycle and has no sides.
        let channels = decoded.channels.max(1) as usize;
        let samples: Vec<f32> = decoded
            .samples
            .chunks(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect();
        // As many whole cycles as the file holds, at the table's own frame
        // length — Serum's convention, and what makes a file exported from a
        // wavetable editor come back frame for frame.
        let frames =
            (samples.len() / fontelle_dsp::WAVETABLE_LEN).clamp(1, fontelle_dsp::MAX_USER_FRAMES);
        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Dropped".to_string());
        let table = fontelle_core::UserWavetable {
            name: name.clone(),
            frames,
            samples,
        };

        // Where this oscillator's table goes: over the one it was already
        // reading, or on the end.
        let existing = match &patch.layers[layer].source {
            fontelle_core::Source::Synth(osc) => match osc.source {
                fontelle_dsp::SynthSource::User(at) => Some(at as usize),
                _ => None,
            },
            _ => None,
        };
        let at = match existing.filter(|at| *at < patch.wavetables.len()) {
            Some(at) => {
                patch.wavetables[at] = table;
                at
            }
            None => {
                patch.wavetables.push(table);
                patch.wavetables.len() - 1
            }
        };
        let Ok(index) = u8::try_from(at) else {
            return Err("this instrument is already carrying as many sounds as it can".to_string());
        };
        if let fontelle_core::Source::Synth(osc) = &mut patch.layers[layer].source {
            osc.source = fontelle_dsp::SynthSource::User(index);
        }
        // On, if it was not: see this function's own note.
        if patch.layers[layer].gain_db <= fontelle_core::SILENT_DB {
            patch.layers[layer].gain_db = DROPPED_OSC_DB;
        }
        let role = fontelle_core::flopsynth::layer_role(layer).label();
        self.store_patch(channel, patch);
        self.let_go();
        self.touch();
        Ok(format!("{name} loaded into {role}"))
    }

    // ------------------------------------------- the wavetable editor (§4.3)

    /// The patch's own table layer `layer` reads, if it reads one.
    fn own_wavetable(patch: &fontelle_core::Patch, layer: usize) -> Option<usize> {
        match patch.layers.get(layer).map(|l| &l.source) {
            Some(fontelle_core::Source::Synth(osc)) => match osc.source {
                fontelle_dsp::SynthSource::User(at) if (at as usize) < patch.wavetables.len() => {
                    Some(at as usize)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The frame under `layer`'s position knob: the table's frames spread
    /// across the knob, the nearest one.
    fn wavetable_frame(patch: &fontelle_core::Patch, layer: usize) -> usize {
        let Some(at) = Self::own_wavetable(patch, layer) else {
            return 0;
        };
        let frames = patch.wavetables[at].frames.max(1);
        let position = match &patch.layers[layer].source {
            fontelle_core::Source::Synth(osc) => osc.position.clamp(0.0, 1.0),
            _ => 0.0,
        };
        ((position * (frames - 1) as f32).round() as usize).min(frames - 1)
    }

    /// Applies one edit to the table `layer` reads. Coalesced like a knob
    /// drag: `store_patch` puts it on the open gesture, and the window's
    /// release breaks the gesture — so a stroke of the pencil is one undo.
    pub fn edit_wavetable(
        &mut self,
        layer: usize,
        edit: fontelle_types::WavetableEdit,
    ) -> Result<(), String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(mut patch) = self.selected_patch() else {
            return Err("this channel has no instrument".to_string());
        };
        let Some(at) = Self::own_wavetable(&patch, layer) else {
            return Err(
                "this oscillator reads the bank's table; edit takes a copy first".to_string(),
            );
        };
        patch.wavetables[at].apply(&edit)?;
        // The frame count may have moved; the position knob is left where
        // it is, and the frame it names follows the table.
        self.store_patch(channel, patch);
        self.touch();
        Ok(())
    }

    /// Makes the bank table `layer` reads the patch's own copy — every
    /// frame's finest level, named after the recipe — so it can be edited.
    /// A layer already reading its own table is left alone.
    pub fn adopt_wavetable(&mut self, layer: usize) -> Result<(), String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(mut patch) = self.selected_patch() else {
            return Err("this channel has no instrument".to_string());
        };
        if Self::own_wavetable(&patch, layer).is_some() {
            return Ok(());
        }
        let id = match patch.layers.get(layer).map(|l| &l.source) {
            Some(fontelle_core::Source::Synth(osc)) => match osc.source {
                fontelle_dsp::SynthSource::Table(id) => id,
                _ => return Err("this oscillator is not reading a table".to_string()),
            },
            _ => return Err("that is not one of this instrument's oscillators".to_string()),
        };
        let bank = fontelle_dsp::wavetables().get(id);
        let frames = bank.frame_count().clamp(1, fontelle_dsp::MAX_USER_FRAMES);
        let mut samples = Vec::with_capacity(frames * fontelle_dsp::WAVETABLE_LEN);
        for frame in 0..frames {
            samples.extend_from_slice(bank.level(frame, 0));
        }
        let table = fontelle_core::UserWavetable {
            name: id.label().to_string(),
            frames,
            samples,
        };
        let Ok(index) = u8::try_from(patch.wavetables.len()) else {
            return Err("this instrument is already carrying as many sounds as it can".to_string());
        };
        patch.wavetables.push(table);
        if let fontelle_core::Source::Synth(osc) = &mut patch.layers[layer].source {
            osc.source = fontelle_dsp::SynthSource::User(index);
        }
        self.store_patch(channel, patch);
        self.let_go();
        self.touch();
        Ok(())
    }

    /// The frame under `layer`'s position replaced by `text` evaluated
    /// over the phase. The formula is remembered for the prompt.
    pub fn apply_wavetable_formula(&mut self, layer: usize, text: &str) -> Result<(), String> {
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument".to_string());
        };
        let frame = Self::wavetable_frame(&patch, layer);
        // Its own undo step, whatever stroke was open.
        self.let_go();
        self.edit_wavetable(
            layer,
            fontelle_types::WavetableEdit::Formula {
                frame,
                text: text.to_string(),
            },
        )?;
        self.let_go();
        self.wavetable_formulas.insert(layer, text.to_string());
        Ok(())
    }

    /// The last formula applied to `layer`'s table, or a sine to start
    /// from — a prompt that opened on nothing would show the naming
    /// prompt's "Untitled".
    pub fn wavetable_formula(&self, layer: usize) -> String {
        self.wavetable_formulas
            .get(&layer)
            .cloned()
            .unwrap_or_else(|| "sin(x)".to_string())
    }

    /// Writes `layer`'s table to `path` as a WAV Serum reads.
    pub fn export_wavetable_to(&self, layer: usize, path: &Path) -> Result<String, String> {
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument".to_string());
        };
        let Some(at) = Self::own_wavetable(&patch, layer) else {
            return Err(
                "this oscillator reads the bank's table; edit takes a copy first".to_string(),
            );
        };
        let table = &patch.wavetables[at];
        std::fs::write(path, table.export_wav()).map_err(|e| e.to_string())?;
        Ok(format!("{} written to {}", table.name, path.display()))
    }

    /// Writes `layer`'s table where the desktop's picker says.
    pub fn export_wavetable(&mut self, layer: usize) -> Result<String, String> {
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument".to_string());
        };
        let Some(at) = Self::own_wavetable(&patch, layer) else {
            return Err(
                "this oscillator reads the bank's table; edit takes a copy first".to_string(),
            );
        };
        let default_name = format!("{}.wav", patch.wavetables[at].name.trim());
        let start = self.settings.projects_dir.clone().or_else(|| {
            self.bundle
                .as_ref()
                .and_then(|b| b.parent().map(Path::to_path_buf))
        });
        let path = match crate::desktop::choose_save_file(
            "Export wavetable",
            &default_name,
            start.as_deref(),
        ) {
            Ok(Some(mut path)) => {
                if path.extension().is_none() {
                    path.set_extension("wav");
                }
                path
            }
            Ok(None) => return Ok("export cancelled".to_string()),
            Err(_) => {
                let dir = self
                    .bundle
                    .as_ref()
                    .and_then(|b| b.parent())
                    .map(Path::to_path_buf)
                    .or_else(|| self.settings.projects_dir.clone())
                    .ok_or_else(|| {
                        "no folder picker on this machine, and no project folder to \
                         write into — save this project first"
                            .to_string()
                    })?;
                dir.join(&default_name)
            }
        };
        self.export_wavetable_to(layer, &path)
    }

    // --- packs (`docs/flopsynth-next.md` §5) ---

    /// Writes every preset the user made for `device` as one pack file at
    /// `path` — what to hand to somebody.
    pub fn export_pack_to(&self, device: PresetDevice, path: &Path) -> Result<String, String> {
        let kind = self
            .preset_device(device)
            .ok_or("there is no device here to pack presets for")?;
        let mine: Vec<crate::preset_bank::PresetEntry> = self
            .preset_bank
            .for_device(&kind)
            .into_iter()
            .filter(|entry| entry.origin == fontelle_types::PresetOrigin::User)
            .cloned()
            .collect();
        if mine.is_empty() {
            return Err(format!(
                "you have no {} presets of your own to pack",
                kind.label()
            ));
        }
        let count = self.preset_bank.export_pack(&mine, path)?;
        Ok(format!(
            "packed {count} preset{} into {}",
            if count == 1 { "" } else { "s" },
            path.display()
        ))
    }

    /// Reads a pack into the user's bank; a name already taken is skipped.
    pub fn import_pack_from(&mut self, path: &Path) -> Result<String, String> {
        let (imported, skipped) = self.preset_bank.import_pack(path)?;
        self.touch();
        Ok(match (imported, skipped) {
            (n, 0) => format!("imported {n} preset{}", if n == 1 { "" } else { "s" }),
            (0, s) => format!("nothing imported: {s} already in your bank"),
            (n, s) => format!("imported {n}, skipped {s} already in your bank"),
        })
    }

    /// [`export_pack_to`](Self::export_pack_to), asking where.
    pub fn export_pack(&mut self, device: PresetDevice) -> Result<String, String> {
        let kind = self
            .preset_device(device)
            .ok_or("there is no device here to pack presets for")?;
        let default_name = format!("{} presets.fontelle-pack.json", kind.label());
        let start = self.settings.projects_dir.clone();
        let path = match crate::desktop::choose_save_file(
            "Export preset pack",
            &default_name,
            start.as_deref(),
        ) {
            Ok(Some(path)) => path,
            Ok(None) => return Ok("export cancelled".to_string()),
            Err(_) => self
                .settings
                .projects_dir
                .clone()
                .ok_or_else(|| {
                    "no file picker on this machine, and no projects folder to write into"
                        .to_string()
                })?
                .join(&default_name),
        };
        self.export_pack_to(device, &path)
    }

    /// [`import_pack_from`](Self::import_pack_from), asking which.
    pub fn import_pack(&mut self) -> Result<String, String> {
        let start = self.settings.projects_dir.clone();
        let path = match crate::desktop::choose_open_file(
            "Import preset pack",
            start.as_deref(),
            "*.json",
        ) {
            Ok(Some(path)) => path,
            Ok(None) => return Ok("import cancelled".to_string()),
            Err(why) => return Err(why),
        };
        self.import_pack_from(&path)
    }

    /// Loads a sound onto one of Flopsynth's oscillators as the **recording**
    /// it plays — the whole sound, pitched across the keyboard — or a
    /// **folder** of sounds as one recording per file.
    ///
    /// > *"we could actually sample a real piano sound and then do effects
    /// > and modulating and layering with other oscilators and stuff."*
    ///
    /// The shape is [`load_wavetable`](Self::load_wavetable)'s — the samples
    /// live in the patch, the oscillator is switched on, a recording it
    /// already had is replaced, and it is one entry on the history — with
    /// the two things a recording has that a cycle does not: a **pitch**,
    /// read off the file's name or failing that its sound
    /// (`sampling::note_in_name`, `sampling::detect_root`), and a **range**
    /// of keys, which for a folder of notes is the keys nearest each one
    /// (`sampling::key_ranges`). Files that are not sounds are skipped; a
    /// folder with none is refused.
    pub fn load_sample(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument to drop a sound into".to_string());
        };
        match patch.layers.get(layer).map(|l| &l.source) {
            Some(fontelle_core::Source::Synth(osc))
                if matches!(osc.source, fontelle_dsp::SynthSource::Noise) =>
            {
                return Err(
                    "the noise layer plays noise; drop the sound on an oscillator".to_string(),
                );
            }
            Some(fontelle_core::Source::Synth(_)) => {}
            _ => return Err("that is not one of this instrument's oscillators".to_string()),
        }

        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Dropped".to_string());
        let files: Vec<PathBuf> = if path.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(path)
                .map_err(|e| format!("could not read {}: {e}", path.display()))?
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                        fontelle_types::FolderKind::Audio
                            .extensions()
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(ext))
                    })
                })
                .collect();
            files.sort();
            if files.is_empty() {
                return Err(format!("there are no sounds in {}", path.display()));
            }
            files
        } else {
            vec![path.to_path_buf()]
        };

        let mut zones = Vec::new();
        for file in &files {
            // **Through `import_audio`**, never straight to the decoder —
            // see `load_wavetable`.
            let decoded = match fontelle_assets::import_audio(file) {
                Ok(decoded) => decoded,
                // One bad file in a folder is skipped; the one file dropped
                // is the whole drop, and its reason is the answer.
                Err(e) if files.len() > 1 => {
                    self.message = Some(format!("{}: {e}", file.display()));
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            };
            if decoded.frames == 0 {
                if files.len() > 1 {
                    continue;
                }
                return Err(format!("there is no sound in {}", file.display()));
            }
            // Mono by averaging, the same fold `load_wavetable` uses; and
            // no longer than a note is ever held.
            let channels = decoded.channels.max(1) as usize;
            let keep = decoded
                .frames
                .min(crate::sampling::MAX_SAMPLE_SECONDS * decoded.sample_rate as usize);
            let samples: Vec<f32> = decoded
                .samples
                .chunks(channels)
                .take(keep)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32)
                .collect();
            let stem = file
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // The name first, the sound second, middle C last: a library's
            // file names are its truth, a detector can be fooled by a
            // chord, and a recording that is neither still has to play.
            let (root_key, fine_cents) = match crate::sampling::note_in_name(&stem) {
                Some(key) => (key, 0.0),
                None => {
                    crate::sampling::detect_root(&samples, decoded.sample_rate).unwrap_or((60, 0.0))
                }
            };
            zones.push(fontelle_core::SampleZone {
                name: stem.clone(),
                root_key,
                fine_cents,
                key_range: (0, 127),
                sample_rate: decoded.sample_rate,
                samples: samples.into(),
                vel_range: (0, 127),
                gain_db: 0.0,
                loop_frames: None,
            });
        }
        if zones.is_empty() {
            return Err(format!(
                "nothing in {} could be read as a sound",
                path.display()
            ));
        }
        // Sorted by root, and each given the keys nearest it.
        zones.sort_by_key(|zone| zone.root_key);
        let roots: Vec<u8> = zones.iter().map(|zone| zone.root_key).collect();
        for (zone, range) in zones.iter_mut().zip(crate::sampling::key_ranges(&roots)) {
            zone.key_range = range;
        }
        let count = zones.len();
        let sample = fontelle_core::UserSample {
            name: name.clone(),
            factory: None,
            zones,
        };
        self.install_sample(channel, patch, layer, sample, count)
    }

    /// One of the bank's own recordings (`fontelle_core::factory_samples`)
    /// onto an oscillator — the card's menu lists them over the folder, so
    /// the sampled grand can be layered and modulated without a file to
    /// find. Named in the patch, not carried: see `UserSample::factory`.
    pub fn load_factory_sample(
        &mut self,
        layer: usize,
        set: fontelle_core::factory_samples::FactorySampleSet,
    ) -> Result<String, String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument to drop a sound into".to_string());
        };
        match patch.layers.get(layer).map(|l| &l.source) {
            Some(fontelle_core::Source::Synth(osc))
                if matches!(osc.source, fontelle_dsp::SynthSource::Noise) =>
            {
                return Err(
                    "the noise layer plays noise; drop the sound on an oscillator".to_string(),
                );
            }
            Some(fontelle_core::Source::Synth(_)) => {}
            _ => return Err("that is not one of this instrument's oscillators".to_string()),
        }
        // Already in the patch — another oscillator plays it — so this one
        // plays the same, rather than the patch naming the same set twice.
        if let Some(at) = patch
            .samples
            .iter()
            .position(|sample| sample.factory == Some(set))
        {
            let mut patch = patch;
            let Ok(index) = u8::try_from(at) else {
                return Err(
                    "this instrument is already carrying as many sounds as it can".to_string(),
                );
            };
            if let fontelle_core::Source::Synth(osc) = &mut patch.layers[layer].source {
                if !matches!(osc.source, fontelle_dsp::SynthSource::Sample(_)) {
                    osc.position = 0.0;
                }
                osc.source = fontelle_dsp::SynthSource::Sample(index);
            }
            if patch.layers[layer].gain_db <= fontelle_core::SILENT_DB {
                patch.layers[layer].gain_db = DROPPED_OSC_DB;
            }
            let role = fontelle_core::flopsynth::layer_role(layer).label();
            self.store_patch(channel, patch);
            self.let_go();
            self.touch();
            return Ok(format!("{} loaded into {role}", set.label()));
        }
        self.install_sample(channel, patch, layer, set.sample(), 1)
    }

    /// The second half of a drop: where the recording goes in the patch and
    /// which oscillator plays it, for a file's recording and the bank's
    /// alike.
    fn install_sample(
        &mut self,
        channel: ChannelId,
        mut patch: fontelle_core::Patch,
        layer: usize,
        sample: fontelle_core::UserSample,
        count: usize,
    ) -> Result<String, String> {
        let name = sample.name.clone();
        // Where this oscillator's recording goes: over the one it was
        // already playing — unless another oscillator plays that one too,
        // in which case theirs is left alone and this gets its own — or on
        // the end.
        let existing = match &patch.layers[layer].source {
            fontelle_core::Source::Synth(osc) => match osc.source {
                fontelle_dsp::SynthSource::Sample(at) => Some(at as usize),
                _ => None,
            },
            _ => None,
        };
        let shared = |at: usize| {
            patch.layers.iter().enumerate().any(|(other, l)| {
                other != layer
                    && matches!(
                        &l.source,
                        fontelle_core::Source::Synth(osc)
                            if osc.source == fontelle_dsp::SynthSource::Sample(at as u8)
                    )
            })
        };
        let at = match existing.filter(|at| *at < patch.samples.len() && !shared(*at)) {
            Some(at) => {
                patch.samples[at] = sample;
                at
            }
            None => {
                patch.samples.push(sample);
                patch.samples.len() - 1
            }
        };
        let Ok(index) = u8::try_from(at) else {
            return Err("this instrument is already carrying as many sounds as it can".to_string());
        };
        if let fontelle_core::Source::Synth(osc) = &mut patch.layers[layer].source {
            // The position knob becomes the recording's start: a table's
            // frame position carried over would start every note partway
            // through the sound (OSC B's Init frame is the middle one).
            if existing.is_none() {
                osc.position = 0.0;
            }
            osc.source = fontelle_dsp::SynthSource::Sample(index);
        }
        if patch.layers[layer].gain_db <= fontelle_core::SILENT_DB {
            patch.layers[layer].gain_db = DROPPED_OSC_DB;
        }
        let role = fontelle_core::flopsynth::layer_role(layer).label();
        self.store_patch(channel, patch);
        self.let_go();
        self.touch();
        Ok(if count > 1 {
            format!("{name}: {count} notes loaded into {role}")
        } else {
            format!("{name} loaded into {role}")
        })
    }

    /// A sound dropped on an oscillator: a **recording** unless it is shaped
    /// like a wavetable (`sampling::looks_like_wavetable`), in which case it
    /// is the table it was exported as. One drop, one rule; the chip says
    /// which before the button comes up.
    pub fn load_sound(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        if fontelle_types::is_multisample_path(path) {
            return self.load_multisample(layer, path);
        }
        if !path.is_dir()
            && let Ok(decoded) = fontelle_assets::import_audio(path)
            && crate::sampling::looks_like_wavetable(decoded.frames)
        {
            return self.load_wavetable(layer, path);
        }
        self.load_sample(layer, path)
    }

    /// An `.sfz` onto an oscillator (`docs/flopsynth-next.md` §4.3): the
    /// file's regions as the zones of one recording, velocity layers and
    /// all, through `fontelle_assets::import_sfz`.
    pub fn load_multisample(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        let Some(channel) = self.selected_channel_id() else {
            return Err("no channel is selected".to_string());
        };
        let Some(patch) = self.selected_patch() else {
            return Err("this channel has no instrument to drop a sound into".to_string());
        };
        match patch.layers.get(layer).map(|l| &l.source) {
            Some(fontelle_core::Source::Synth(osc))
                if matches!(osc.source, fontelle_dsp::SynthSource::Noise) =>
            {
                return Err(
                    "the noise layer plays noise; drop the sound on an oscillator".to_string(),
                );
            }
            Some(fontelle_core::Source::Synth(_)) => {}
            _ => return Err("that is not one of this instrument's oscillators".to_string()),
        }
        let sample = fontelle_assets::import_sfz(path).map_err(|e| e.to_string())?;
        let count = sample.zones.len();
        self.install_sample(channel, patch, layer, sample, count)
    }

    /// [`store_patch`](Self::store_patch) for a change to the patch's
    /// **shape** — a slot added, taken off or moved; a route added or taken
    /// off — which is one thing somebody did and one undo entry. `store_patch`
    /// merges consecutive writes into one, because a knob drag is forty of
    /// them; that rule turned three effects added one after another into one
    /// undo, and a slot moved and then moved back into nothing to undo at all
    /// (found by the move test, `tests/flopsynth_ui.rs`). The gesture is
    /// broken on either side, the way choosing a preset breaks it.
    fn store_patch_structural(&mut self, channel: ChannelId, patch: fontelle_core::Patch) {
        self.let_go();
        self.store_patch(channel, patch);
        self.let_go();
    }

    fn store_patch(&mut self, channel: ChannelId, patch: fontelle_core::Patch) {
        let data = match patch.to_data(self.library.provenance()) {
            Ok(data) => data,
            Err(e) => {
                self.message = Some(e.to_string());
                return;
            }
        };
        if let Err(e) = self.history.apply(
            Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
            &mut self.project,
        ) {
            self.message = Some(e.to_string());
            return;
        }
        self.patch_cache = Some((channel, patch));
        self.dirty = true;
        // The graph carries the instrument, so a patch change is a graph
        // change — otherwise you cannot hear what you just turned.
        self.rebuild_graph();
    }

    /// Takes the instrument off the selected channel, leaving a channel that
    /// plays nothing.
    ///
    /// A real state and a reachable one — it is what every channel used to
    /// start in, and it is what a project saved before the built-in synth
    /// existed opens as. Through the history like every other document
    /// mutation (INVARIANT 9).
    pub fn clear_channel_instrument(&mut self) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        // A channel playing a plugin has no patch to clear — the plugin *is*
        // the instrument — so clearing one and not the other would be a menu
        // row that does nothing. Both, in one entry, because taking an
        // instrument off a channel is one thing somebody did.
        let plays_a_plugin = self
            .project
            .channels
            .get(channel)
            .is_some_and(|c| c.plugin.is_some());
        if plays_a_plugin {
            let parts: Vec<Box<dyn fontelle_model::Command>> = vec![
                Box::new(fontelle_model::SetChannelPatch::new(channel, None)),
                Box::new(fontelle_model::SetChannelPlugin::new(channel, None)),
            ];
            self.run(Box::new(fontelle_model::Compound::new(
                "Clear instrument",
                parts,
            )));
            self.let_go();
            self.channel_presets.remove(&channel);
            self.patch_cache = None;
            self.dirty = true;
            self.rebuild_graph();
            self.touch();
            return;
        }
        self.run(Box::new(fontelle_model::SetChannelPatch::new(
            channel, None,
        )));
        self.let_go();
        self.channel_presets.remove(&channel);
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
    }

    /// Every parameter address the running graph can reach, as the instrument
    /// panel spells them.
    ///
    /// What a test asks to check the one invariant this feature rests on: the
    /// panel's list and the graph's map are the same list. A knob the panel
    /// offers and the graph does not know is a lane that is made, drawn, saved
    /// — and silent, because an unresolved target emits no events at all.
    pub fn automatable_addresses(&self) -> Vec<fontelle_types::ParamAddress> {
        let Some(channel) = self.selected_channel_id() else {
            return Vec::new();
        };
        self.param_nodes
            .keys()
            .filter_map(
                |address| match fontelle_types::ParamTarget::parse(address) {
                    Some(fontelle_types::ParamTarget::ChannelGain(id)) if id == channel => Some(
                        fontelle_types::ParamAddress::new(crate::instrument::MIXER_GAIN),
                    ),
                    Some(fontelle_types::ParamTarget::ChannelPan(id)) if id == channel => Some(
                        fontelle_types::ParamAddress::new(crate::instrument::MIXER_PAN),
                    ),
                    Some(fontelle_types::ParamTarget::ChannelPatch { channel: id, param })
                        if id == channel =>
                    {
                        Some(fontelle_types::ParamAddress::new(param))
                    }
                    _ => None,
                },
            )
            .collect()
    }

    /// Which soundfont the browser has open, if any.
    ///
    /// Public so a test can check that choosing a search hit from another
    /// soundfont brought the browser with it.
    pub fn open_file_path(&self) -> Option<PathBuf> {
        self.open_file.clone()
    }
}

impl DocumentHost for Session {
    /// The open clip's notes **on the selected channel** — see
    /// `refresh_roll_notes`. Selecting another instrument in the rack shows
    /// that instrument's notes in the same clip, which is the whole of
    /// *"clips can have multiple instruments"*.
    fn notes(&self) -> &Arena<NoteId, Note> {
        &self.roll_notes
    }

    fn edit(&mut self, edit: RollEdit) -> Vec<NoteId> {
        // Not `self.clip`: an edit lands wherever the roll is looking, which
        // is a prefab when one is picked or when the open clip follows one.
        // Every command below takes `impl Into<NoteHome>`, so this is the only
        // line that had to change when prefabs arrived — and it is the only
        // line that could have got it wrong.
        let clip = self.note_target();
        // Nothing open to write into — a new project's empty arrangement.
        // Said once, in words, rather than eighteen times as "no clip
        // ClipId(null)" on the console of a studio that went on sounding the
        // notes it never kept.
        if let fontelle_model::NoteHome::Clip(id) = clip
            && !self.project.clips.contains_key(id)
        {
            self.message = Some(NOTHING_OPEN.to_string());
            return Vec::new();
        }
        if self.holds_no_notes(clip) {
            return Vec::new();
        }
        // `AddNotes` is the one command whose ids the caller needs back, so it
        // is applied through the history by hand rather than through `run`.
        // Everything else goes the ordinary way.
        match edit {
            // The roll hands over a whole note, properties and all: what you
            // draw is a copy of the last note you drew or clicked, which is
            // `PianoRoll::template`.
            RollEdit::Add { mut note } => {
                // A drawn note on a vocal track sings the language's own
                // syllable, not the word of the note the template was
                // copied from (`insert` fills it in).
                note.lyric.clear();
                self.insert(clip, vec![note])
            }
            RollEdit::Insert(notes) => self.insert(clip, notes),
            RollEdit::Apply { label, result } => self.apply_tool(clip, label, result),
            RollEdit::Remove(ids) => {
                self.run(Box::new(RemoveNotes::new(clip, ids)));
                Vec::new()
            }
            RollEdit::Move {
                ids,
                tick_delta,
                key_delta,
            } => {
                self.run(Box::new(MoveNotes::new(clip, ids, tick_delta, key_delta)));
                Vec::new()
            }
            // A note's path and length, from the S-gesture or a dragged
            // point. Not broken per step: `SetNotePath::merge_with` folds
            // the drag into one undo, and the release ends the gesture.
            RollEdit::Shape { id, length, path } => {
                self.run(Box::new(
                    fontelle_model::SetNotePath::new(clip, id, path).with_length(length),
                ));
                Vec::new()
            }
            RollEdit::SetKeys { ids, keys, paths } => {
                // Fitting to the scale: a key each, and each sliding note's
                // path where it lands — one command, one undo.
                if paths.is_empty() {
                    self.run(Box::new(fontelle_model::SetNoteKeys::new(clip, ids, keys)));
                } else {
                    let mut parts: Vec<Box<dyn fontelle_model::Command>> = Vec::new();
                    if !ids.is_empty() {
                        parts.push(Box::new(fontelle_model::SetNoteKeys::new(clip, ids, keys)));
                    }
                    for (id, path) in paths {
                        parts.push(Box::new(fontelle_model::SetNotePath::new(clip, id, path)));
                    }
                    self.run(Box::new(fontelle_model::Compound::new(
                        "Fit to scale".to_string(),
                        parts,
                    )));
                }
                self.let_go();
                Vec::new()
            }
            RollEdit::SetLengths { ids, lengths } => {
                // The legato tool. One command, so one press of Ctrl+Z takes
                // the whole phrase back — see `fontelle_model::SetNoteLengths`.
                self.run(Box::new(fontelle_model::SetNoteLengths::new(
                    clip, ids, lengths,
                )));
                self.let_go();
                Vec::new()
            }
            // Quantize: each note to its own start, and the lengths with
            // them — one command, so one undo, and the notes keep their ids.
            RollEdit::Retime {
                ids,
                starts,
                lengths,
            } => {
                let mut parts: Vec<Box<dyn fontelle_model::Command>> = Vec::new();
                for (id, start) in ids.iter().zip(&starts) {
                    let Some(now) = self.roll_notes.get(*id).map(|n| n.start) else {
                        continue;
                    };
                    if *start != now {
                        parts.push(Box::new(fontelle_model::MoveNotes::new(
                            clip,
                            vec![*id],
                            start - now,
                            0,
                        )));
                    }
                }
                parts.push(Box::new(fontelle_model::SetNoteLengths::new(
                    clip, ids, lengths,
                )));
                self.run(Box::new(fontelle_model::Compound::new(
                    "Quantize".to_string(),
                    parts,
                )));
                self.let_go();
                Vec::new()
            }
            RollEdit::Resize { ids, tick_delta } => {
                self.run(Box::new(ResizeNotes::new(clip, ids, tick_delta)));
                Vec::new()
            }
            // The Tools panel's *Add* and *Take off*: every note moved by the
            // same amount from wherever it already was, which is what keeps a
            // phrase's shape while changing its level.
            RollEdit::NudgeProperty {
                ids,
                property,
                delta,
            } => {
                self.run(Box::new(fontelle_model::NudgeNoteProperty::new(
                    clip, ids, property, delta,
                )));
                Vec::new()
            }
            // And the randomizer's: a value each, as one entry in the
            // history so one undo takes the whole roll back.
            RollEdit::SetPropertyEach {
                ids,
                property,
                values,
            } => {
                self.run(Box::new(fontelle_model::SetNotePropertyEach::new(
                    clip, ids, property, values,
                )));
                Vec::new()
            }
            RollEdit::Slice { cuts } => {
                self.run(Box::new(fontelle_model::SliceNotes::new(clip, cuts)));
                self.let_go();
                Vec::new()
            }
            RollEdit::SetProperty {
                ids,
                property,
                value,
            } => {
                self.run(Box::new(SetNoteProperty::new(
                    clip,
                    ids,
                    property.property(),
                    value,
                )));
                Vec::new()
            }
        }
    }

    fn undo(&mut self) {
        let label = self.history.undo_label().map(str::to_string);
        if let Some(result) = self.history.undo(&mut self.project) {
            if let Err(e) = result {
                eprintln!("Fontelle: could not undo — {e}");
                // In a shared song the likeliest reason is somebody else:
                // what the edit was about has changed or gone since (§5.7).
                let what = label.unwrap_or_else(|| "that".into());
                self.message = Some(if self.collab_live() {
                    format!("Could not undo {what} \u{2014} it has changed since you did it ({e})")
                } else {
                    format!("Could not undo {what}: {e}")
                });
                self.touch();
                return;
            }
            self.dirty = true;
            // An undo can put a different patch back, and the graph carries the
            // instrument, so both caches have to go and the graph has to be
            // rebuilt — a Ctrl+Z that changes what you see and not what you
            // hear is worse than one that does nothing.
            self.patch_cache = None;
            self.rebuild_graph();
        }
    }

    fn redo(&mut self) {
        if let Some(result) = self.history.redo(&mut self.project) {
            if let Err(e) = result {
                eprintln!("Fontelle: could not redo — {e}");
                return;
            }
            self.dirty = true;
            self.patch_cache = None;
            self.rebuild_graph();
        }
    }

    fn end_gesture(&mut self) {
        self.let_go();
    }

    /// The tempo at the **start** of the piece. See the trait's own note: a
    /// song with a tempo change has no single BPM (INVARIANT 5), and this is
    /// the number the transport's box shows and moves.
    fn tempo(&self) -> f64 {
        self.project.tempo_map.tempo_at(0)
    }

    /// What the song is doing at `position_sample`, which is the box value
    /// bent by the tempo lane.
    ///
    /// Read through `effective_tempo` — **never** `project.tempo_map` — which
    /// is the rule everything that turns a tick into a sample already follows:
    /// the latter is the tempo *box*, the former is that map with the lane
    /// applied, and the two disagree by exactly the automation the report says
    /// the indicator was ignoring.
    fn tempo_at(&self, position_sample: fontelle_types::Sample) -> f64 {
        let tick = self.playhead_song_tick(position_sample);
        self.effective_tempo.tempo_at(tick)
    }

    fn set_tempo(&mut self, bpm: f64) {
        self.run(Box::new(SetNumber::new(NumberTarget::Tempo, bpm)));
        // The tempo is the one document value the *timeline* depends on for
        // more than its contents: every tick becomes a different sample.
        // `run` has already republished it. The graph is untouched — nothing
        // in it knows about beats.
        self.touch();
    }

    fn meter(&self) -> fontelle_types::Meter {
        self.project.meter()
    }

    // A signature is the song's meter, which the timeline carries to the
    // audio thread — `run` republishes it, and the click, the plugins and
    // DisgustingBeat follow from the next block.
    fn set_meter_change(&mut self, bar: u32, to: Option<fontelle_types::Signature>) {
        self.run(Box::new(fontelle_model::SetMeterChange::new(bar, to)));
        self.let_go();
        self.touch();
    }

    fn move_meter_change(&mut self, from: u32, to: u32) {
        self.run(Box::new(fontelle_model::MoveMeterChange::new(from, to)));
        self.let_go();
        self.touch();
    }

    /// From the song's own tempo map rather than from a BPM: a song with a
    /// tempo change has no single BPM (INVARIANT 5), and this is what makes a
    /// clicked note sound for as long as it *is*.
    ///
    /// Measured over a whole beat and divided down, so a map stored in samples
    /// answers to within a sample rather than to within a tick.
    fn seconds_per_tick(&self) -> f64 {
        let map = &self.effective_tempo;
        let rate = map.sample_rate_hz();
        if rate <= 0.0 {
            return 0.5 / PPQN as f64;
        }
        let beat = map.tick_to_sample(PPQN) - map.tick_to_sample(0);
        if beat <= 0 {
            return 0.5 / PPQN as f64;
        }
        beat as f64 / rate / PPQN as f64
    }

    fn playhead_tick(&self, position_sample: Sample) -> Option<Tick> {
        let clip = self.project.clips.get(self.clip)?;
        let tick = self.effective_tempo.sample_to_tick(position_sample);
        // Only while the playhead is actually over this clip: a roll that
        // draws a playhead parked at its left edge whenever the song is
        // elsewhere is lying about where you are.
        (tick >= clip.start && tick <= clip.start + clip.length).then(|| tick - clip.start)
    }

    /// How long the open clip is, so the roll can shade what is past it —
    /// a note written out there does not sound (TDD §11.4).
    fn clip_length(&self) -> Option<Tick> {
        Some(self.project.clips.get(self.clip)?.length)
    }

    fn sample_of_clip_tick(&self, tick: Tick) -> Sample {
        let start = self
            .project
            .clips
            .get(self.clip)
            .map_or(0, |clip| clip.start);
        self.effective_tempo.tick_to_sample(start + tick.max(0))
    }

    /// A tick of the open clip, as a tick of the song.
    fn song_tick_of_clip_tick(&self, tick: Tick) -> Tick {
        let start = self
            .project
            .clips
            .get(self.clip)
            .map_or(0, |clip| clip.start);
        start + tick
    }

    fn clip_tick_of_song_tick(&self, tick: Tick) -> Tick {
        let start = self
            .project
            .clips
            .get(self.clip)
            .map_or(0, |clip| clip.start);
        tick - start
    }

    fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn has_file(&self) -> bool {
        Session::has_file(self)
    }

    fn save_as(&mut self, name: &str) -> Result<(), String> {
        Session::save_as(self, name)
    }

    fn save(&mut self) -> Result<(), String> {
        self.capture_plugin_states();
        // No file yet is not an error any more — the window asks for a name
        // first (see `has_file`), and this is what a save reached any other
        // way does. `save_as` is where the folder and the name are decided.
        let Some(bundle) = self.bundle.clone() else {
            return Session::save_as(self, &self.project.meta.name.clone());
        };
        self.project.meta.stamp_save(&self.settings.your_name());
        crate::save_project(&self.project, &bundle).map_err(|e| e.to_string())?;
        self.dirty = false;
        self.touch();
        self.reached(crate::install_ping::Milestone::ProjectSaved);
        Ok(())
    }

    fn name(&self) -> &str {
        &self.project.meta.name
    }
}

impl Session {
    /// A clip of notes for a take that began over no open clip: whole bars
    /// from the one it began in to the one it ended in, playing the selected
    /// instrument, on the open clip's row when that stretch of it is free,
    /// else the first row that is, else a new row. Opened, as a drawn clip
    /// is. `None`, with the reason said, when there is nothing to play it.
    fn clip_for_take(&mut self, first: Tick, last: Tick) -> Option<(ClipId, Tick, Tick)> {
        let Some(channel) = self
            .selected_channel_id()
            .or_else(|| self.project.channels.keys().next())
        else {
            self.message =
                Some("add an instrument first — a take has to play something".to_string());
            return None;
        };
        // Whole bars of the signature they are in, around what was played.
        let meter = self.project.meter();
        let start = meter.tick_of_bar(meter.bar_at(first).0);
        let end = match meter.bar_at(last.max(first + 1)) {
            (bar, 0) => meter.tick_of_bar(bar),
            (bar, _) => meter.tick_of_bar(bar + 1),
        };
        let free = |lane: fontelle_types::LaneId| {
            !self.project.clips.values().any(|clip| {
                clip.lane == lane && clip.start < end && start < clip.start + clip.length
            })
        };
        // The selected lane first (`Landing::Arrival`'s rule): onto it when
        // that stretch is free, onto a row of its own under it when not.
        let selected = self.selected_lane_id();
        let under_selected = selected
            .filter(|lane| !free(*lane))
            .map(|_| self.arrival_index());
        let beside = selected
            .filter(|lane| free(*lane))
            .or_else(|| self.project.clips.get(self.clip).map(|clip| clip.lane));
        let lane = match under_selected {
            Some(index) => {
                let add = self
                    .apply_for::<fontelle_model::AddLane>(Box::new(fontelle_model::AddLane::at(
                        format!("Lane {}", self.project.lanes.len() + 1),
                        index,
                    )))
                    .ok()?;
                add.id()?
            }
            None => match beside.filter(|lane| free(*lane)) {
                Some(lane) => lane,
                None => match self.lane_ids().into_iter().find(|lane| free(*lane)) {
                    Some(lane) => lane,
                    None => {
                        let add = self
                            .apply_for::<fontelle_model::AddLane>(Box::new(
                                fontelle_model::AddLane::new(format!(
                                    "Lane {}",
                                    self.project.lanes.len() + 1
                                )),
                            ))
                            .ok()?;
                        add.id()?
                    }
                },
            },
        };
        let clip = Clip {
            name: None,
            lane,
            start,
            length: end - start,
            source: ClipSource::Notes(NoteData {
                channel,
                notes: Arena::default(),
                vocal: None,
            }),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        };
        let id = self
            .apply_for::<AddClip>(Box::new(AddClip::new(clip)))
            .ok()?
            .id()?;
        self.clip = id;
        // The prefab picked in the list would otherwise still be where a
        // take — and the next drawn note — goes.
        self.prefab = None;
        Some((id, start, end))
    }

    /// The half of [`DocumentHost::edit`] that has to hand ids back.
    ///
    /// The history owns the command from the moment it is applied, so the ids
    /// it minted are read back off the entry on top of the undo stack — see
    /// `History::last_applied`, which exists for exactly this.
    fn insert(&mut self, clip: fontelle_model::NoteHome, mut notes: Vec<Note>) -> Vec<NoteId> {
        if notes.is_empty() {
            return Vec::new();
        }
        // A take, a pasted score, a drawn note: all of them need a clip to
        // land in, and a new project has none open.
        if let fontelle_model::NoteHome::Clip(id) = clip
            && !self.project.clips.contains_key(id)
        {
            self.message = Some(NOTHING_OPEN.to_string());
            return Vec::new();
        }
        if self.holds_no_notes(clip) {
            return Vec::new();
        }
        self.tag_for_insert(clip, &mut notes);
        // Through `apply_for` like every other command that hands its ids
        // back. It used to call `History::apply` itself, which made a **third**
        // way into the history — and the third way was the one that forgot to
        // move the revision, so notes drawn in the roll never reached the
        // block on the arrangement. Two ways in are enough to keep honest.
        let ids = match self.apply_for::<AddNotes>(Box::new(AddNotes::new(clip, notes))) {
            Ok(add) => add.ids().to_vec(),
            Err(e) => {
                eprintln!("Fontelle: {e}");
                self.message = Some(e);
                return Vec::new();
            }
        };
        self.republish();
        ids
    }

    /// What every note written into `clip` gets: the channel the rack has
    /// selected, and on a vocal track a syllable to sing — shared by
    /// [`insert`](Self::insert) and a roll tool's new notes.
    fn tag_for_insert(&self, clip: fontelle_model::NoteHome, notes: &mut [Note]) {
        // **On the selected channel**, whatever the note said and whatever
        // the clip's own channel is: the rack's selection is the instrument
        // every interaction means. A note drawn, pasted or recorded while
        // the bass is selected is a bass note, in whichever clip is open.
        // `None` when that is the clip's own channel, so a clip that never
        // mixes instruments is saved exactly as it always was.
        let home = self.home_channel(clip);
        let selected = self.selected_channel_id();
        // On a vocal track every note sings something: one written with no
        // lyric gets the language's own syllable, so it shows and sings.
        let syllable = selected
            .and_then(|id| self.project.channels.get(id))
            .filter(|c| c.instrument == Some(fontelle_types::InstrumentKind::Vocal))
            .map(|c| {
                fontelle_model::lyrics::default_syllable(
                    c.vocal.as_ref().map_or("en", |v| v.language.as_str()),
                )
            });
        for note in notes.iter_mut() {
            note.channel = match (selected, home) {
                (Some(selected), Some(home)) if selected == home => None,
                (Some(selected), _) => Some(selected),
                (None, _) => None,
            };
            if let Some(syllable) = syllable
                && note.lyric.trim().is_empty()
            {
                note.lyric = syllable.to_string();
            }
        }
    }

    /// A roll tool's answer, as one compound — one undo — that keeps the
    /// rewritten notes' ids. Answers with the new notes' ids.
    fn apply_tool(
        &mut self,
        clip: fontelle_model::NoteHome,
        label: String,
        result: fontelle_model::ToolResult,
    ) -> Vec<NoteId> {
        use fontelle_model::{Command, NoteProperty};
        const PROPERTIES: [NoteProperty; 6] = [
            NoteProperty::Velocity,
            NoteProperty::Pan,
            NoteProperty::FinePitch,
            NoteProperty::Release,
            NoteProperty::ModX,
            NoteProperty::ModY,
        ];
        let mut parts: Vec<Box<dyn Command>> = Vec::new();
        let mut lengths: (Vec<NoteId>, Vec<fontelle_types::Tick>) = (Vec::new(), Vec::new());
        let mut values: Vec<(Vec<NoteId>, Vec<i32>)> =
            vec![(Vec::new(), Vec::new()); PROPERTIES.len()];
        let mut muting: (Vec<NoteId>, Vec<bool>) = (Vec::new(), Vec::new());
        for (id, new) in &result.rewrite {
            let Some(old) = self.roll_notes.get(*id) else {
                continue;
            };
            let moved = new.start - old.start;
            let keyed = i16::from(new.key) - i16::from(old.key);
            if moved != 0 || keyed != 0 {
                parts.push(Box::new(fontelle_model::MoveNotes::new(
                    clip,
                    vec![*id],
                    moved,
                    keyed,
                )));
            }
            if new.length != old.length {
                lengths.0.push(*id);
                lengths.1.push(new.length);
            }
            for (slot, property) in PROPERTIES.iter().enumerate() {
                if property.get(new) != property.get(old) {
                    values[slot].0.push(*id);
                    values[slot].1.push(property.get(new));
                }
            }
            if new.path != old.path {
                parts.push(Box::new(fontelle_model::SetNotePath::new(
                    clip,
                    *id,
                    new.path.clone(),
                )));
            }
            if new.muted != old.muted {
                muting.0.push(*id);
                muting.1.push(new.muted);
            }
        }
        if !muting.0.is_empty() {
            parts.push(Box::new(fontelle_model::SetNoteMuted::new(
                clip, muting.0, muting.1,
            )));
        }
        if !lengths.0.is_empty() {
            parts.push(Box::new(fontelle_model::SetNoteLengths::new(
                clip, lengths.0, lengths.1,
            )));
        }
        for (slot, (ids, vals)) in values.into_iter().enumerate() {
            if !ids.is_empty() {
                parts.push(Box::new(fontelle_model::SetNotePropertyEach::new(
                    clip,
                    ids,
                    PROPERTIES[slot],
                    vals,
                )));
            }
        }
        if !result.remove.is_empty() {
            parts.push(Box::new(RemoveNotes::new(clip, result.remove)));
        }
        let mut insert = result.insert;
        if !insert.is_empty() {
            self.tag_for_insert(clip, &mut insert);
            parts.push(Box::new(AddNotes::new(clip, insert)));
        }
        if parts.is_empty() {
            return Vec::new();
        }
        let ids = match self.apply_for::<fontelle_model::Compound>(Box::new(
            fontelle_model::Compound::new(label, parts),
        )) {
            Ok(done) => done
                .parts()
                .iter()
                .filter_map(|part| part.as_any().downcast_ref::<AddNotes>())
                .flat_map(|add| add.ids().to_vec())
                .collect(),
            Err(e) => {
                eprintln!("Fontelle: {e}");
                self.message = Some(e);
                return Vec::new();
            }
        };
        self.let_go();
        self.republish();
        ids
    }

    // ------------------------------------------------ importing files ---

    /// Sets the folder `kind` is imported from, remembers it, and reads it.
    ///
    /// The half of `choose_import_dir` that does not involve a dialog, so a
    /// test — or a command-line flag, when there is one — can point the
    /// importer somewhere without a person clicking through a picker.
    pub fn set_import_folder(&mut self, kind: fontelle_types::FolderKind, dir: Option<PathBuf>) {
        self.settings.set_folder(kind, dir);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        if self.import_kind == kind {
            self.rescan_imports();
        } else {
            self.touch();
        }
    }

    /// The audio folder's files, whichever kind the Import tab is on — what
    /// an oscillator card's own menu lists. Read every time it is asked for:
    /// a menu opens seldom and a folder somebody just dropped a recording
    /// into should show it.
    fn audio_sound_bank(&self) -> FileBank {
        let dirs = self
            .settings
            .folder(fontelle_types::FolderKind::Audio)
            .map(|dir| vec![dir.to_path_buf()])
            .unwrap_or_default();
        let mut bank =
            FileBank::with_filter(dirs, BankFilter::Files(fontelle_types::FolderKind::Audio));
        bank.rescan();
        bank
    }

    /// Reads the import folder **if the bank is not already the right one**.
    ///
    /// The lazy form, and the one every entry point goes through. It exists
    /// because the eager form was wrong in a way nothing could see: the bank
    /// was rescanned when the *kind changed*, so opening the Import tab on
    /// the kind it already had — which is what "Import MIDI…" does on a fresh
    /// launch — browsed an empty, never-scanned bank and reported "no sf2
    /// files" over a folder of MIDI. Asking "is the bank the one the settings
    /// name?" cannot go stale the way "did something just change?" can.
    ///
    /// Cheap when it is already right: two path comparisons and no disk.
    fn ensure_import_bank(&mut self) {
        let wanted: Vec<PathBuf> = self
            .settings
            .folder(self.import_kind)
            .map(|dir| vec![dir.to_path_buf()])
            .unwrap_or_default();
        if self.import_bank.filter() == BankFilter::Files(self.import_kind)
            && self.import_bank.dirs() == wanted.as_slice()
        {
            return;
        }
        self.rescan_imports();
    }

    /// Points the import bank at the folder for `kind` and reads it.
    ///
    /// The disk read itself. Callers want [`ensure_import_bank`] unless they
    /// know something has changed underneath.
    fn rescan_imports(&mut self) {
        let dirs = self
            .settings
            .folder(self.import_kind)
            .map(|dir| vec![dir.to_path_buf()])
            .unwrap_or_default();
        self.import_bank = FileBank::with_filter(dirs, BankFilter::Files(self.import_kind));
        self.import_bank.rescan();
        self.touch();
    }

    /// The **audio** file row `index` of the Import tab stands for.
    ///
    /// The one lookup both ways of making a sampler share, so the guard is
    /// stated once: a `.mid` is a score and a `.fsc` is a phrase, neither is a
    /// sound a sampler can play, and turning one into a silent instrument
    /// would be worse than saying so.
    fn import_audio_row(&mut self, index: usize) -> Result<PathBuf, String> {
        self.ensure_import_bank();
        if self.import_kind != fontelle_types::FolderKind::Audio {
            return Err("only an audio file can become a sampler".to_string());
        }
        self.import_rows()
            .get(index)
            .cloned()
            .flatten()
            .ok_or_else(|| "that file is not in the folder any more".to_string())
    }

    /// The path each row of the Import tab stands for. `None` for a folder or
    /// the `..` row, which are moves rather than files.
    fn import_rows(&self) -> Vec<Option<PathBuf>> {
        if !self.import_query.trim().is_empty() {
            return self
                .import_bank
                .search(&self.import_query)
                .into_iter()
                .map(|entry| Some(entry.path.clone()))
                .collect();
        }
        self.import_bank
            .rows()
            .iter()
            .map(|row| match row {
                BankRow::File(entry) => Some(entry.path.clone()),
                _ => None,
            })
            .collect()
    }

    /// Brings `parts` in as instruments, rows and clips — one history entry.
    ///
    /// The tempo is **not** touched when the project already has clips in it.
    /// A file's tempo is right for the file and wrong for the piece you are
    /// working on, and changing the song's tempo is an edit nobody asked for;
    /// on an empty project it is the only tempo there is, so it is taken.
    ///
    /// The file's signatures, `meter`, are the same: taken into an empty song,
    /// said and left alone in one under way. So are its keys (#59): the song's
    /// key and a flag at every change.
    fn bring_in(
        &mut self,
        what: &str,
        parts: Vec<ImportPart>,
        bpm: Option<f64>,
        meter: Option<fontelle_types::Meter>,
        keys: Option<FileKeys>,
    ) -> Result<String, String> {
        if parts.is_empty() {
            return Err(format!("there is nothing in {what} to import"));
        }
        let names: Vec<String> = parts.iter().map(|part| part.name.clone()).collect();
        let empty = self.project.clips.is_empty();
        // A file's parts name no row: they arrive as a block where the
        // window is looking (`arrival_row`), not under everything.
        let command =
            Box::new(ImportParts::new(what.to_string(), parts).at_row(self.arrival_index()));
        let made = self.apply_for::<ImportParts>(command)?.made().to_vec();
        if made.is_empty() {
            return Err(format!("there is nothing in {what} to import"));
        }

        // The roll opens on what just arrived, which is what somebody who
        // pressed "import" is looking for.
        if let Some(first) = made.first() {
            self.open_clip(first.clip);
        }
        if let (Some(bpm), true) = (bpm, empty) {
            self.set_tempo(bpm);
        }
        if let (Some(meter), true) = (&meter, empty) {
            self.run(Box::new(fontelle_model::SetMeterChange::new(
                0,
                Some(meter.song()),
            )));
            for change in meter.changes() {
                self.run(Box::new(fontelle_model::SetMeterChange::new(
                    change.bar,
                    Some(change.signature()),
                )));
            }
            self.let_go();
        }
        if let (Some((key, changes)), true) = (&keys, empty)
            && (key.is_some() || !changes.is_empty())
        {
            self.run(Box::new(fontelle_model::SetKey::new(key.clone())));
            for change in changes {
                self.run(Box::new(fontelle_model::SetKeyChange::put(
                    change.bar,
                    change.key.clone(),
                )));
            }
            self.let_go();
        }
        self.rebuild_graph();
        self.republish();

        // Said only where the file and the song differ.
        let song_bpm = self.project.tempo_map.tempo_at(0);
        let mut tempo_note = match (bpm, empty) {
            (Some(bpm), false) if (bpm - song_bpm).abs() >= 0.01 => {
                format!(" \u{2014} the file is {bpm:.0} bpm, this song is not")
            }
            _ => String::new(),
        };
        if let (Some(meter), false) = (&meter, empty)
            && meter != &self.project.meter()
        {
            tempo_note.push_str(&format!(
                " \u{2014} the file is in {}, this song keeps its own signature",
                meter.song().label()
            ));
        }
        if let (Some((Some(key), _)), false) = (&keys, empty)
            && Some(key) != self.project.key.as_ref()
        {
            tempo_note.push_str(&format!(
                " \u{2014} the file is in {}, this song keeps its own key",
                key.label()
            ));
        }
        Ok(match names.len() {
            1 => format!("Imported \u{201c}{}\u{201d}{tempo_note}", names[0]),
            n => format!("Imported {n} parts from {what}{tempo_note}"),
        })
    }

    /// Every part of a surveyed MIDI file, as things to bring in.
    fn midi_parts(
        path: &Path,
        which: MidiChannels,
    ) -> Result<(Vec<ImportPart>, f64, fontelle_types::Meter, FileKeys), String> {
        let import = import_midi(path, which).map_err(|e| e.to_string())?;
        let mut parts = Vec::new();
        for (index, channel) in import.channels.iter().enumerate() {
            // The notes are in the project the importer built; they are read
            // out of it rather than re-derived, so what arrives is exactly
            // what `import_midi` is tested to produce.
            let Some(clip) = import
                .project
                .clips
                .values()
                .find(|clip| match &clip.source {
                    ClipSource::Notes(data) => data.channel == channel.channel,
                    _ => false,
                })
            else {
                continue;
            };
            let ClipSource::Notes(data) = &clip.source else {
                continue;
            };
            parts.push(ImportPart {
                name: channel.name.clone(),
                notes: data.notes.values().cloned().collect(),
                pan: channel.pan,
                volume_db: channel.volume_db,
                color: IMPORT_COLOURS[index % IMPORT_COLOURS.len()],
            });
        }
        let keys = (
            import.project.key.clone(),
            import.project.key_changes.clone(),
        );
        Ok((parts, import.bpm, import.project.meter(), keys))
    }

    /// Imports a `.mid` file, or asks which part of it to import.
    fn import_midi_file(
        &mut self,
        path: &Path,
        which: Option<MidiChannels>,
    ) -> Result<String, String> {
        let name = file_label(path);
        if let Some(which) = which {
            let (parts, bpm, meter, keys) = Self::midi_parts(path, which)?;
            return self.bring_in(&name, parts, Some(bpm), Some(meter), Some(keys));
        }
        let survey = survey_midi(path).map_err(|e| e.to_string())?;
        if survey.parts.is_empty() {
            return Err(format!("there are no notes in {name}"));
        }
        // **One part needs no question.** A prompt with a single answer is a
        // click somebody has to make to get what they already asked for.
        if !survey.is_multi_part() {
            let only = survey.parts[0].channel;
            let (parts, bpm, meter, keys) = Self::midi_parts(path, MidiChannels::Only(only))?;
            return self.bring_in(&name, parts, Some(bpm), Some(meter), Some(keys));
        }
        // More than one: the window asks. What it asks *with* is
        // `pending_import`, which it reads back through `import_prompt`.
        self.pending_import = Some(PendingImport {
            path: path.to_path_buf(),
            survey,
        });
        Ok(String::new())
    }

    /// Brings a sound into the arrangement as a clip on a row of its own
    /// (TDD §15).
    ///
    /// **A row of its own**, because an audio clip is a take or a loop and
    /// dropping one over what is already on a row would replace music with
    /// music. A `.mid` gets a row per part for the same reason.
    ///
    /// Its length is the sound's own **duration**, converted through the
    /// project's tempo map: a clip whose end is not where the sound ends is one
    /// every later trim is measured against wrongly.
    fn import_audio_file(&mut self, path: &Path) -> Result<String, String> {
        // Where it lands: the time selection's start if there is one, and
        // otherwise the top of the song. The same rule an imported score
        // follows.
        let start = self
            .project
            .loop_range
            .map(|(from, _)| from.max(0))
            .unwrap_or(0);
        let at = self.project.tempo_map.tick_to_sample(start);
        let name = self.import_audio_at(path, at, None, Landing::Arrival)?;
        Ok(format!("Imported \u{201c}{name}\u{201d}"))
    }

    /// How many ticks a sound of `frames` at `rate` covers from song tick
    /// `from` — its own duration, through the tempo map that already owns
    /// every sample-to-tick conversion in the project. **One function** for
    /// the import and for the block drawn before it (`sound_footprint`), so
    /// the two cannot disagree.
    fn footprint_ticks(&self, frames: u64, rate: u32, from: Tick) -> Tick {
        let samples =
            (frames as f64 * self.options.sample_rate as f64 / f64::from(rate.max(1))) as i64;
        let start = self.project.tempo_map.tick_to_sample(from.max(0));
        let length = self.project.tempo_map.sample_to_tick(start + samples) - from.max(0);
        length.max(fontelle_model::MIN_CLIP_LENGTH)
    }

    /// Row index `row` of the arrangement as a landing: the row itself when
    /// there is one, and a new row at the foot when `row` is past the stack.
    fn landing_for(&self, row: usize) -> Landing {
        match self.project.lane_ids().get(row) {
            Some(lane) => Landing::Onto(*lane),
            None => Landing::NewRow(self.project.lanes.len()),
        }
    }

    /// Brings a sound in at song sample `at`, routed to `track`, and hands back
    /// what it is called.
    ///
    /// The one path a sound arrives by, whether it was dropped on the window,
    /// picked out of the Import tab, or just recorded — so the waveform, the
    /// editor, the playback and the undo are one code path rather than two that
    /// can disagree.
    fn import_audio_at(
        &mut self,
        path: &Path,
        at: fontelle_types::Sample,
        track: Option<MixerTrackId>,
        landing: Landing,
    ) -> Result<String, String> {
        self.import_audio_named(path, at, track, landing, None)
    }

    /// [`import_audio_at`](Self::import_audio_at), with the row it makes
    /// named `row` rather than after the file.
    fn import_audio_named(
        &mut self,
        path: &Path,
        at: fontelle_types::Sample,
        track: Option<MixerTrackId>,
        landing: Landing,
        row: Option<String>,
    ) -> Result<String, String> {
        let name = file_label(path);
        let imported = self.library.import_audio(path).map_err(|e| e.to_string())?;
        if imported.frames == 0 || imported.sample_rate == 0 {
            return Err(format!("there is no sound in {name}"));
        }

        let start = self.project.tempo_map.sample_to_tick(at.max(0)).max(0);
        let length = self.footprint_ticks(imported.frames as u64, imported.sample_rate, start);

        let mut data = fontelle_types::AudioClipData::whole(
            imported.asset.clone(),
            imported.frames as fontelle_types::Sample,
            imported.sample_rate,
        );
        data.mixer_track = track;
        let mut clip = fontelle_model::AddAudioClip::new(name.clone(), data, start, length);
        if let Some(row) = row {
            clip = clip.row_named(row);
        }
        let clip = match landing {
            // Onto the row the pointer was over.
            Landing::Onto(lane) => clip.on_lane(lane),
            // A row of its own, at the index — the foot when the drop was
            // past the last row, the middle of the screen when nothing named
            // a row at all (`arrival_row`).
            Landing::NewRow(index) => clip.at_row(index),
            Landing::Arrival => match self.selected_lane_id() {
                Some(lane) if self.lane_is_free(lane, start, start + length) => clip.on_lane(lane),
                _ => clip.at_row(self.arrival_index()),
            },
        };
        let command = Box::new(clip);
        self.apply_for::<fontelle_model::AddAudioClip>(command)?;
        // The graph has to be rebuilt: the player nodes hold the audio store,
        // and the one they are holding does not have this file in it.
        self.rebuild_graph();
        self.republish();
        self.collect_if_shared();
        Ok(name)
    }

    /// The selected lane, if it is still there.
    fn selected_lane_id(&self) -> Option<fontelle_types::LaneId> {
        self.selected_lane
            .filter(|lane| self.project.lanes.contains_key(*lane))
    }

    /// Whether nothing on `lane` plays between `start` and `end`.
    fn lane_is_free(&self, lane: fontelle_types::LaneId, start: Tick, end: Tick) -> bool {
        !self
            .project
            .clips
            .values()
            .any(|clip| clip.lane == lane && clip.start < end && start < clip.start + clip.length)
    }

    /// Where a row of its own goes for material with no row: directly under
    /// the selected lane, or mid-screen with none selected (`arrival_row`).
    fn arrival_index(&self) -> usize {
        match self.selected_lane_id() {
            Some(lane) => self
                .lane_ids()
                .iter()
                .position(|id| *id == lane)
                .map_or(self.arrival_row, |index| index + 1),
            None => self.arrival_row,
        }
    }

    /// Imports an FL Studio score into the clip that is open.
    ///
    /// A score is a **phrase** — no instrument, no tempo, no arrangement — so
    /// it lands in the roll rather than as a track of its own. That is what
    /// FL's own *import score* does with one, and it is the difference
    /// between the two formats rather than an inconsistency between them.
    fn import_score_file(&mut self, path: &Path) -> Result<String, String> {
        let score = import_fsc(path).map_err(|e| e.to_string())?;
        let name = file_label(path);
        // Where the phrase goes: the start of the time selection if there is
        // one, and otherwise the top of the clip.
        let at = self
            .project
            .loop_range
            .map(|(from, _)| self.clip_tick_of_song_tick(from).max(0))
            .unwrap_or(0);

        // Every instrument in the score, flattened onto the one clip. FL's own
        // library is single-instrument throughout; a score saved from a
        // pattern of several is rare, and merging is closer to what was asked
        // for than silently dropping all but one.
        let mut notes = score.phrase_on(None);
        if notes.is_empty() {
            return Err(format!("there are no notes in {name}"));
        }
        for note in &mut notes {
            note.start += at;
        }
        let count = notes.len();
        let ids = self.insert(self.note_target(), notes);
        if ids.is_empty() {
            return Err(format!("{name} could not be added to this clip"));
        }
        self.let_go();
        Ok(format!(
            "Imported {count} note(s) from \u{201c}{name}\u{201d} (FL {})",
            score.version
        ))
    }

    /// Applies `command` through the history and hands back the entry, so a
    /// caller that needs the id the command minted can downcast for it.
    fn apply_for<T: Command + 'static>(&mut self, command: Box<dyn Command>) -> Result<&T, String> {
        self.history
            .apply(command, &mut self.project)
            .map_err(|e| e.to_string())?;
        self.dirty = true;
        if self.project.lane_routing.mode == fontelle_model::RoutingMode::Lane {
            self.lanes_unsettled = Some((self.history.generation(), std::time::Instant::now()));
        }
        // The second of the two ways into the history — see `run`, which
        // carries the reasoning. Both bump it, so "the document changed" and
        // "the window knows" cannot come apart.
        self.touch();
        self.history
            .last_applied()
            .and_then(|c| c.as_any().downcast_ref::<T>())
            .ok_or_else(|| "the command that was just applied is not on the history".to_string())
    }
}

/// The preview player's node id: minted by no realisation (theirs count up
/// from the bottom), so it names nothing else.
fn study_player_node() -> fontelle_types::NodeId {
    fontelle_types::NodeId::from_bits((1 << 32) | 0xffff_fff0)
}

/// Makes a brand-new song rack-style or lane-style — how it began, applied
/// straight to the document rather than through the history.
fn begin_as(project: &mut Project, mode: fontelle_model::RoutingMode) {
    let _ = fontelle_model::SetRoutingMode::new(mode).apply(project);
    if let Some(mut upkeep) = fontelle_model::LaneUpkeep::due(project) {
        let _ = upkeep.apply(project);
    }
}

/// Which row a sound coming into the arrangement lands on.
///
/// Three things used to be one `Option<LaneId>` whose `None` meant "past the
/// bottom": a drop onto a row, a drop under the last row, and everything that
/// never named a row — a take, a double-click in the Import tab. The third is
/// the one the report is about (*"it always goes on a new lane at the very
/// bottom"*), and it needed an index rather than an absence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Landing {
    /// Onto a row that is there.
    Onto(fontelle_types::LaneId),
    /// A row of its own at this index in the stack.
    NewRow(usize),
    /// **No row of its own** — a recording, a double-click in the Import tab:
    /// onto the selected lane when that stretch of it is free, onto a row of
    /// its own directly under the selected lane when it is not, and with no
    /// lane selected a row of its own mid-screen (`arrival_row`).
    ///
    /// Ty, `docs/ux-routing-and-learning-plan.md` §2: *"Clicking a lane
    /// header selects it, and new clips, recordings and imports land on that
    /// lane."* Never over what is already there.
    Arrival,
}

/// How much waveform the sky is handed each frame.
const SKY_WAVE_FRAMES: usize = 512;

impl Session {
    /// The analyser's bands, in dBFS, off one tap — the shared half of
    /// `spectrum` and `instrument_sound`. Empty when nothing has gone through
    /// the tap: an offline session, or a graph built a moment ago. An empty
    /// spectrum draws nothing, which is honest.
    fn bands_of(&mut self, tap: &fontelle_engine::SpectrumTap) -> Vec<f32> {
        use fontelle_ui::canvas::{SPECTRUM_BANDS, SPECTRUM_BOTTOM_DB, spectrum_band_hz};

        if tap.frames_written() == 0 {
            return Vec::new();
        }
        tap.read(&mut self.spectrum_scratch);
        let magnitudes = self.analyser.analyse(&self.spectrum_scratch);

        // The transform's bins are **linear** in frequency and the picture is
        // logarithmic, so the bottom of the plot has a handful of bins spread
        // across a third of the width and the top has hundreds crammed into
        // the last inch. Each band takes the **loudest** bin it covers rather
        // than the average: an analyser is read for where the peaks are, and
        // averaging fifty bins in the top octave buries every one of them in
        // the quiet between.
        let bin_hz = fontelle_dsp::bin_width_hz(self.options.sample_rate as f32);
        (0..SPECTRUM_BANDS)
            .map(|band| {
                let (low, high) = spectrum_band_hz(band);
                let first = (low / bin_hz).floor().max(1.0) as usize;
                let last = (high / bin_hz).ceil() as usize;
                // A band narrower than one bin still reads one — the bottom
                // three octaves, where a 23 Hz bin is wider than the band.
                let last = last.max(first + 1).min(magnitudes.len());
                magnitudes
                    .get(first..last)
                    .map(|bins| bins.iter().cloned().fold(SPECTRUM_BOTTOM_DB, f32::max))
                    .unwrap_or(SPECTRUM_BOTTOM_DB)
            })
            .collect()
    }
}

impl StudioHost for Session {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn channels(&self) -> Vec<ChannelInfo> {
        self.project
            .channels
            .iter()
            .map(|(id, channel)| ChannelInfo {
                name: channel.name.clone(),
                // The channel's own switches, not its track's. Since a channel
                // plays through the master by default, a rack mute that
                // reached for the track would silence the whole song.
                muted: channel.muted,
                soloed: channel.soloed,
                // A channel playing a plugin has an instrument even though it
                // has no patch: the plugin *is* the instrument (TDD §8.4).
                // A vocal track's instrument is its singer.
                has_instrument: channel.patch_data.is_some()
                    || channel.plugin.is_some()
                    || (channel.instrument == Some(fontelle_types::InstrumentKind::Vocal)
                        && channel.vocal.is_some()),
                // What the row's route chip says. `None` is the master, which
                // the chip writes out by name rather than as a blank.
                route: self
                    .project
                    .channel_route(id)
                    .and_then(|id| self.mixer_track_ids().iter().position(|t| *t == id)),
                // Offered only where it means something: a plugin that hears
                // raw MIDI. CLAP and VST 3 carry a slide per note already.
                mpe: channel
                    .plugin
                    .as_ref()
                    .filter(|plugin| {
                        !matches!(
                            plugin.key.format,
                            fontelle_types::PluginFormat::Clap | fontelle_types::PluginFormat::Vst3
                        )
                    })
                    .map(|plugin| plugin.mpe),
            })
            .collect()
    }

    fn selected_channel(&self) -> usize {
        self.selected
    }

    fn select_channel(&mut self, index: usize) {
        let Some(channel) = self.channel_ids().get(index).copied() else {
            return;
        };
        self.selected = index;
        self.patch_cache = None;
        // **Choosing a channel ends a listen.** A click on the Import tab
        // aims the keys at the file for as long as it plays; the channel you
        // then pick is what you mean to play, and was not:
        //
        // > *"when i import sound file and select one seemingly creates an
        // > instrument and doesn't allow u to play anything else when you
        // > select a channel."*
        self.previewing = false;
        // A MIDI keyboard follows the rack, the same as an audition does.
        self.publish_live_target();
        // The roll shows this channel's notes **in the clip that is open**
        // — that is what a shared clip is for. Only when nothing is open,
        // or what is open is not a note clip, does it go looking for one
        // this channel plays.
        if !matches!(
            self.project.clips.get(self.clip).map(|c| &c.source),
            Some(ClipSource::Notes(_))
        ) && let Some(clip) = self
            .clip_of_channel(channel)
            .or_else(|| Self::first_clip(&self.project))
        {
            self.clip = clip;
        }
        self.touch();
    }

    /// The rack's mute. The **channel's**, not its mixer track's.
    ///
    /// A sequencer mute, so what has to be republished is the *timeline* — the
    /// compiler drops a muted channel's clips. `run` does that already, which
    /// is why there is nothing else here.
    fn toggle_mute(&mut self, index: usize) {
        let Some(channel) = self.channel_ids().get(index).copied() else {
            return;
        };
        let now = self.project.channels.get(channel).is_some_and(|c| c.muted);
        self.run(Box::new(SetFlag::new(
            FlagTarget::ChannelMuted(channel),
            !now,
        )));
        self.let_go();
        self.touch();
    }

    fn toggle_solo(&mut self, index: usize) {
        let Some(channel) = self.channel_ids().get(index).copied() else {
            return;
        };
        // Set directly, not by a command: a solo is this studio's own (see
        // `Channel::soloed`) — not undoable, not sent, not saved.
        if let Some(c) = self.project.channels.get_mut(channel) {
            c.soloed = !c.soloed;
        }
        self.republish();
        self.touch();
    }

    // ----------------------------------------------------- prefabs (§10.5) ---

    fn rack_tab(&self) -> fontelle_ui::document::RackTab {
        self.rack_tab
    }

    fn set_rack_tab(&mut self, tab: fontelle_ui::document::RackTab) {
        if self.rack_tab == tab {
            return;
        }
        self.rack_tab = tab;
        // Leaving the prefab list puts the roll back on the arrangement. A
        // prefab that stayed open behind the instruments tab would be a roll
        // editing something the panel is no longer showing, and the first
        // note drawn would land somewhere nobody could see.
        if tab != fontelle_ui::document::RackTab::Prefabs {
            self.prefab = None;
        }
        self.touch();
    }

    fn prefabs(&self) -> Vec<fontelle_ui::document::PrefabInfo> {
        let open = self.prefab;
        self.prefab_ids()
            .into_iter()
            .filter_map(|id| {
                let prefab = self.project.prefabs.get(id)?;
                Some(fontelle_ui::document::PrefabInfo {
                    name: prefab.name.clone(),
                    uses: self.project.prefab_instances(id).len(),
                    open: Some(id) == open,
                })
            })
            .collect()
    }

    fn add_prefab(&mut self) {
        let Some(channel) = self.prefab_home_channel() else {
            self.message =
                Some("a prefab holds notes, and there is no instrument to play them".to_string());
            return;
        };
        let name = self.next_prefab_name();
        let source = ClipSource::Notes(fontelle_model::NoteData {
            channel,
            notes: Arena::default(),
            vocal: None,
        });
        let made = match self.apply_for::<fontelle_model::AddPrefab>(Box::new(
            fontelle_model::AddPrefab::new(name, source),
        )) {
            Ok(add) => add.prefab(),
            Err(e) => {
                self.message = Some(e);
                return;
            }
        };
        self.let_go();
        // Selected, because you pressed the plus to write something in it.
        self.prefab = made;
        self.rack_tab = fontelle_ui::document::RackTab::Prefabs;
        self.dirty = true;
        self.touch();
    }

    fn rename_prefab(&mut self, index: usize, name: &str) {
        let Some(id) = self.prefab_ids().get(index).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::RenamePrefab::new(id, name)));
        self.dirty = true;
        self.touch();
    }

    fn remove_prefab(&mut self, index: usize) {
        let Some(id) = self.prefab_ids().get(index).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::RemovePrefab::new(id)));
        self.let_go();
        if self.prefab == Some(id) {
            self.prefab = None;
        }
        self.dirty = true;
        self.republish();
    }

    fn selected_prefab(&self) -> Option<usize> {
        let open = self.prefab?;
        self.prefab_ids().iter().position(|id| *id == open)
    }

    fn select_prefab(&mut self, index: Option<usize>) {
        self.prefab = index.and_then(|index| self.prefab_ids().get(index).copied());
        if self.prefab.is_some() {
            self.rack_tab = fontelle_ui::document::RackTab::Prefabs;
        }
        self.touch();
    }

    fn paint_prefab(&mut self, index: usize, lane: usize, start: Tick) -> Option<ClipId> {
        let id = self.prefab_ids().get(index).copied()?;
        let lane = self.lane_ids().get(lane).copied()?;
        // A bar, as `draw_prefab`'s place is.
        let length = fontelle_types::PPQN * 4;
        let made = self.paint_step(Box::new(fontelle_model::AddPrefabInstance::new(
            id,
            lane,
            start.max(0),
            length,
        )));
        self.republish();
        made
    }

    fn draw_prefab(&mut self, index: usize, lane: usize, start: Tick) -> Option<ClipId> {
        let id = self.prefab_ids().get(index).copied()?;
        let lane = self.lane_ids().get(lane).copied()?;
        // A bar, the same as the draw tool's own default: a place is a window
        // on the prefab's content and the person who drew it decides how wide.
        let length = fontelle_types::PPQN * 4;
        let made = match self.apply_for::<fontelle_model::AddPrefabInstance>(Box::new(
            fontelle_model::AddPrefabInstance::new(id, lane, start.max(0), length),
        )) {
            Ok(place) => place.clip(),
            Err(e) => {
                self.message = Some(e);
                return None;
            }
        };
        self.let_go();
        self.dirty = true;
        self.republish();
        made
    }

    fn detach_prefab(&mut self, clip: ClipId) {
        self.run(Box::new(fontelle_model::DetachPrefab::new(clip)));
        self.let_go();
        self.dirty = true;
        self.republish();
    }

    fn make_prefab_from(&mut self, clip: ClipId) -> Result<(), String> {
        // Checked here as well as in the command, so the studio can *say* why
        // rather than only refusing: the message goes to the status line.
        if !self.project.clips.contains_key(clip) {
            return Err("that block is not in this project".to_string());
        }
        let name = self.next_prefab_name();
        let made = match self.apply_for::<fontelle_model::MakePrefabFromClip>(Box::new(
            fontelle_model::MakePrefabFromClip::new(clip, name),
        )) {
            Ok(make) => make.prefab(),
            Err(e) => {
                self.message = Some(e.clone());
                return Err(e);
            }
        };
        self.let_go();
        // The clip keeps its id, so the roll is still on the block it was on —
        // which is the whole reason the command works in place. Opening it
        // again would be a no-op; what does need saying is that the *prefab*
        // is now a thing the list shows.
        let _ = made;
        self.dirty = true;
        self.republish();
        Ok(())
    }

    // --- routing (TDD §13.1) ---

    fn route_names(&self) -> Vec<String> {
        self.mixer_track_ids()
            .into_iter()
            .filter_map(|id| self.project.mixer.tracks.get(id))
            .map(|track| track.name.clone())
            .collect()
    }

    fn set_channel_route(&mut self, channel: usize, route: Option<usize>) {
        let Some(id) = self.channel_ids().get(channel).copied() else {
            return;
        };
        // `None` from the panel and `None` in the document mean the same
        // thing — the master — and so does a route naming the master's own
        // strip, which is what the chip's first row is.
        let track = route
            .and_then(|strip| self.mixer_track_ids().get(strip).copied())
            .filter(|id| Some(*id) != self.project.mixer.master);
        self.run(Box::new(fontelle_model::SetChannelRoute::new(id, track)));
        self.let_go();
        // The channel's audio arrives on a different bus now, which is the
        // graph's shape and not a value in it.
        self.rebuild_graph();
    }

    fn add_mixer_track(&mut self) {
        // Named for where it lands, which is what every mixer does and what
        // makes "send the drums to 3" a sentence.
        let name = format!("Track {}", self.project.mixer.tracks.len());
        self.run(Box::new(fontelle_model::AddMixerTrack::new(name)));
        self.let_go();
        // The one you just made is the one you are about to put an effect on,
        // so the options column follows it. It lands before the master, which
        // `mixer_track_ids` keeps last.
        self.selected_track = self.mixer_track_ids().len().saturating_sub(2);
        // A new bus is a new pair of buffers, so this is the graph's shape
        // changing rather than a value in it.
        self.rebuild_graph();
    }

    fn remove_mixer_track(&mut self, strip: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // In lane-style a lane keeps its track: deleting it would have the
        // upkeep make it again at once, empty.
        if let Some(lane) = self
            .project
            .lane_ids()
            .into_iter()
            .find(|lane| self.project.lane_track(*lane) == Some(id))
            .filter(|_| self.lane_style())
        {
            let name = self.project.lanes[lane].name.clone();
            self.message = Some(format!(
                "That track is {name}\u{2019}s \u{2014} in lane-style a lane keeps its track. Delete the lane instead."
            ));
            self.touch();
            return;
        }
        self.run(Box::new(fontelle_model::RemoveMixerTrack::new(id)));
        self.let_go();
        // The list is shorter than the selection now, if the last strip went.
        self.clamp_track_selection();
        self.rebuild_graph();
    }

    fn duplicate_mixer_track(&mut self, strip: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        if Some(id) == self.project.mixer.master {
            return;
        }
        // What is copied is what is playing: the document's copy of a
        // plugin is as old as the last save.
        self.capture_plugin_states();
        let made = self
            .apply_for::<fontelle_model::DuplicateMixerTrack>(Box::new(
                fontelle_model::DuplicateMixerTrack::new(id),
            ))
            .map(|command| command.track());
        self.let_go();
        match made {
            Ok(Some(copy)) => {
                // The copy is the track you are about to change.
                if let Some(at) = self.mixer_track_ids().iter().position(|t| *t == copy) {
                    self.selected_track = at;
                }
            }
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
        self.republish();
        // A new bus, so the graph's shape changes — as `add_mixer_track`.
        self.rebuild_graph();
    }

    fn move_mixer_track(&mut self, from: usize, to: usize) {
        let ids = self.mixer_track_ids();
        // The master is last in that list and in no other's place.
        let master = self.project.mixer.master;
        let movable = ids.iter().filter(|id| Some(**id) != master).count();
        if from >= movable || to >= movable || from == to {
            return;
        }
        let selected = ids.get(self.selected_track).copied();
        self.run(Box::new(fontelle_model::MoveMixerTrack::new(from, to)));
        self.let_go();
        // The selection is a track, not a place: it follows the one it was on.
        if let Some(selected) = selected
            && let Some(at) = self.mixer_track_ids().iter().position(|t| *t == selected)
        {
            self.selected_track = at;
        }
        self.touch();
    }

    fn selected_mixer_track(&self) -> usize {
        self.selected_track
    }

    fn select_mixer_track(&mut self, strip: usize) {
        // Ignored rather than clamped when it is past the end: a panel and a
        // document disagree for a frame every time a track is deleted, and a
        // selection that followed the panel off the end would be an index
        // nothing else could use.
        if strip >= self.mixer_track_ids().len() {
            return;
        }
        self.selected_track = strip;
        self.touch();
    }

    fn clip_routes(&self) -> Vec<(ClipId, Vec<usize>)> {
        let ids = self.mixer_track_ids();
        let master = self.project.mixer.master;
        // `None` and the master's own id are one destination, as everywhere.
        let strip = |track: Option<MixerTrackId>| {
            let track = track.or(master)?;
            ids.iter().position(|id| *id == track)
        };
        self.project
            .clips
            .iter()
            .filter_map(|(id, clip)| {
                let mut strips: Vec<usize> = match &clip.source {
                    fontelle_model::ClipSource::Notes(data) => data
                        .channels()
                        .into_iter()
                        .filter_map(|channel| {
                            self.project.channels.get(channel)?;
                            strip(self.project.channel_route(channel))
                        })
                        .collect(),
                    fontelle_model::ClipSource::Audio(_) => {
                        strip(self.project.clip_route(id)).into_iter().collect()
                    }
                    _ => return None,
                };
                strips.sort_unstable();
                strips.dedup();
                Some((id, strips))
            })
            .collect()
    }

    fn track_output(&self, strip: usize) -> Option<usize> {
        let ids = self.mixer_track_ids();
        let output = self.project.mixer.tracks.get(*ids.get(strip)?)?.output?;
        // The master has two spellings in the document — `None`, and its own
        // id, which `AddMixerTrack` writes because it is "the only destination
        // that is always there". The panel has one, so both come back as
        // `None` here.
        if Some(output) == self.project.mixer.master {
            return None;
        }
        ids.iter().position(|id| *id == output)
    }

    fn set_track_output(&mut self, strip: usize, target: Option<usize>) {
        let ids = self.mixer_track_ids();
        let Some(id) = ids.get(strip).copied() else {
            return;
        };
        // `None` from the panel and `None` in the document mean the same
        // thing, and so does a target naming the master's own strip — which is
        // what the menu's first row is. The same normalisation
        // `set_channel_route` does.
        let output = target
            .and_then(|strip| ids.get(strip).copied())
            .filter(|id| Some(*id) != self.project.mixer.master);
        // A loop is refused by the command and reported by `run`, which is
        // what puts the message in front of the user (§13.2).
        self.run(Box::new(fontelle_model::SetTrackOutput::new(id, output)));
        self.let_go();
        // The signal arrives on a different bus now, which is the graph's
        // shape rather than a value in it.
        self.rebuild_graph();
    }

    fn track_output_on(&self, strip: usize) -> bool {
        self.mixer_track_ids()
            .get(strip)
            .and_then(|id| self.project.mixer.tracks.get(*id))
            .is_none_or(|track| track.output_on)
    }

    fn set_track_output_on(&mut self, strip: usize, on: bool) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetFlag::new(
            fontelle_model::FlagTarget::TrackOutputOn(id),
            on,
        )));
        self.let_go();
        // The bus sum is the edge, so switching it changes the *shape* of the
        // schedule rather than a value in it — see `realise`.
        self.rebuild_graph();
    }

    fn move_insert(&mut self, strip: usize, from: usize, to: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let len = self
            .project
            .mixer
            .tracks
            .get(id)
            .map_or(0, |track| track.inserts.len());
        // Guarded here rather than left to the command, which refuses both of
        // these with an error. A drag that ended where it started is not a
        // mistake worth telling anybody about — see `MoveInsert::apply`.
        if from >= len || to >= len || from == to {
            return;
        }
        // A plugin is known to the rack by its place in the chain, so a move
        // opens it again from the document — which has to hold what it is
        // playing, not what the last save wrote down.
        self.capture_plugin_states();
        self.run(Box::new(fontelle_model::MoveInsert::new(id, from, to)));
        self.let_go();
        // Order is what the chain *is*, so the schedule changes.
        self.rebuild_graph();
    }

    fn rename_mixer_track(&mut self, strip: usize, name: &str) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::RenameMixerTrack::new(id, name)));
        self.touch();
    }

    fn set_track_color(&mut self, strip: usize, color: [u8; 4]) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetMixerTrackColor::new(id, color)));
        // One choice from one menu: the next edit is not folded into it.
        self.let_go();
        self.touch();
    }

    /// What the browser's first list shows: the folder you are standing in,
    /// or — the moment anything is typed — the whole collection.
    ///
    /// **The search box decides which.** Browsing is a question about
    /// structure and searching is a question about names, and a search that
    /// only looked in the folder you happened to be standing in would not be
    /// §17.5's "instant fuzzy search over a large collection".
    fn library_files(&self) -> Vec<LibraryEntry> {
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Presets {
            return self.preset_tab_devices();
        }
        if !self.query.trim().is_empty() {
            return self
                .bank
                .search(&self.query)
                .into_iter()
                .map(|entry| LibraryEntry {
                    name: entry.name.clone(),
                    // Where it is, not how big: two files called `Kit` in
                    // different folders is the commonest thing in a
                    // collection, and a flat list of names cannot tell them
                    // apart. The size is on the row once you are in the folder.
                    detail: match self.bank.folder_of(entry) {
                        folder if folder.is_empty() => human_size(entry.size_bytes),
                        folder => folder,
                    },
                    kind: fontelle_ui::document::LibraryKind::File,
                })
                .collect();
        }

        // Flopsynth first, above the bank: the built-in instrument does not
        // live in the soundfont folder and there is nothing to configure
        // before it works, so it is the one row that is always there.
        let flopsynth = self.shows_flopsynth_row().then(|| LibraryEntry {
            name: "Flopsynth".to_string(),
            detail: format!(
                "{} presets",
                fontelle_core::flopsynth::presets::FACTORY.len()
            ),
            kind: fontelle_ui::document::LibraryKind::Folder,
        });
        flopsynth
            .into_iter()
            .chain(self.bank.rows().iter().map(|row| match row {
                BankRow::Up { .. } => LibraryEntry {
                    name: "..".to_string(),
                    detail: String::new(),
                    kind: fontelle_ui::document::LibraryKind::Up,
                },
                BankRow::Folder { name, files, .. } => LibraryEntry {
                    name: name.clone(),
                    detail: match files {
                        0 => String::new(),
                        1 => "1 sf2".to_string(),
                        n => format!("{n} sf2"),
                    },
                    kind: fontelle_ui::document::LibraryKind::Folder,
                },
                BankRow::File(entry) => LibraryEntry {
                    name: entry.name.clone(),
                    detail: human_size(entry.size_bytes),
                    kind: fontelle_ui::document::LibraryKind::File,
                },
            }))
            .collect()
    }

    fn library_presets(&self) -> Vec<LibraryEntry> {
        self.preset_rows()
            .into_iter()
            .map(|row| match row {
                // Bank and program on a preset, because a General MIDI
                // soundfont has three presets called "Piano" and the numbers
                // are what tell them apart.
                PresetRow::Preset { name, detail, .. } => LibraryEntry::file(name, detail),
                PresetRow::Group { name, detail } => LibraryEntry {
                    name,
                    detail,
                    kind: fontelle_ui::document::LibraryKind::Group,
                },
            })
            .collect()
    }

    fn preset_source(&self, index: usize) -> Option<(PathBuf, usize)> {
        // A soundfont's preset and nothing else: Flopsynth's rows carry no
        // file, and the Presets tab's may be a plugin's.
        match self.preset_rows().into_iter().nth(index)? {
            PresetRow::Preset { file, index, .. }
                if file.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("sf2") || e.eq_ignore_ascii_case("sf3")
                }) =>
            {
                Some((file, index))
            }
            _ => None,
        }
    }

    fn query(&self) -> &str {
        // Whichever list is showing — see `set_browser_mode`.
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Import {
            return &self.import_query;
        }
        &self.query
    }

    fn set_browser_mode(&mut self, mode: fontelle_ui::canvas::BrowserMode) {
        if self.browser_mode == mode {
            return;
        }
        self.browser_mode = mode;
        if mode == fontelle_ui::canvas::BrowserMode::Import {
            self.ensure_import_bank();
        }
        self.touch();
    }

    fn set_query(&mut self, query: &str) {
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Import {
            self.import_query = query.to_string();
            // The list is a different list now — the whole folder tree rather
            // than one folder, or the other way round.
            self.touch();
            return;
        }
        self.query = query.to_string();
        // Typing is what asks for the collection to be read — see
        // `want_preset_index`. Nothing happens on the second keystroke: the
        // index is built once and searched many times.
        self.want_preset_index();
        // The list is a different list now — the whole collection rather than
        // one folder, or the other way round. The file that was open is still
        // open; only which row it is has changed, and `selected_file` works
        // that out from its path.
        self.touch();
    }

    fn open_file(&mut self, index: usize) -> Result<(), String> {
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Presets {
            return self.open_preset_device(index);
        }
        // Flopsynth's own row, when it is showing: opening it puts its
        // hundred and twenty-eight presets in the list below, the same way
        // opening a soundfont puts that file's presets there.
        let offset = self.flopsynth_row_offset();
        if offset > 0 && index == 0 {
            self.flopsynth_open = true;
            self.open_file = None;
            self.presets.clear();
            self.touch();
            return Ok(());
        }
        let index = index - offset;
        // Anything else in the list is a soundfont or a folder, so the bank is
        // no longer what is open.
        self.flopsynth_open = false;
        // A folder row moves the browser and opens nothing. Only while
        // *browsing*: a search lists files wherever they are, and a hit is
        // always a file.
        if self.query.trim().is_empty() && self.bank.open_row(index) {
            // The rows under the pointer are different ones now, and the file
            // that was open is not in this folder.
            self.open_file = None;
            self.presets.clear();
            self.touch();
            return Ok(());
        }

        let path = self
            .file_rows()
            .get(index)
            .cloned()
            .flatten()
            .ok_or("that soundfont is not in the bank any more")?;
        // Presets only: this reads the file's headers and decodes no audio, so
        // clicking through a collection costs nothing (TDD §17.5's "audition
        // on click without loading into a channel" is the next step past it).
        let presets =
            fontelle_assets::list_presets(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.presets = presets;
        self.open_file = Some(path);
        self.touch();
        Ok(())
    }

    fn selected_file(&self) -> Option<usize> {
        // Nothing is "open" in the Import tab: its rows are files you act on
        // rather than a file you are looking inside. Answering with the
        // soundfont's index would light whichever import row happened to sit
        // at that position — a highlight on a file nobody chose.
        //
        // Nor on any tab but Sounds: the Presets, Projects and Settings lists
        // are other lists, and the soundfont's row number lit whatever sat at
        // that place in them.
        if self.browser_mode != fontelle_ui::canvas::BrowserMode::Sounds {
            return None;
        }
        if self.flopsynth_open {
            // The one row that is not a file: it is highlighted by being the
            // one that is open, which is what `open_file` recorded.
            return self.shows_flopsynth_row().then_some(0);
        }
        let open = self.open_file.as_ref()?;
        // Worked out from the path each time, so a folder change or a search
        // moves the highlight to wherever the file now is — or removes it,
        // which is true when the file is not in the list at all.
        let offset = self.flopsynth_row_offset();
        self.file_rows()
            .into_iter()
            .position(|row| row.as_ref() == Some(open))
            .map(|at| at + offset)
    }

    fn selected_preset(&self) -> Option<usize> {
        let channel = self.channel_ids().get(self.selected).copied()?;
        let Some((file, index)) = self.channel_presets.get(&channel) else {
            return self.remembered_soundfont_preset(channel);
        };
        // Only when the browser is showing the file it came from: a preset
        // number means nothing across two different soundfonts, and a stale
        // highlight is worse than none.
        if self.open_file_path().as_ref() != Some(file) {
            return None;
        }
        // Into the list the panel draws — a search that has hidden the chosen
        // preset shows no highlight, which is true.
        self.preset_rows().into_iter().position(|row| {
            matches!(row, PresetRow::Preset { file: f, index: i, .. } if f == *file && i == *index)
        })
    }

    fn add_channel(&mut self) -> Result<(), String> {
        let name = format!("Channel {}", self.project.channels.len() + 1);
        // **The built-in synth, not silence.** A channel with no instrument
        // has no panel, no keys that sound and nothing a knob can change, so
        // the button that made one looked broken until a soundfont had been
        // chosen — and then looked haunted, because the click people made next
        // (a preset, meaning *"swap this channel's sound"*) was the one that
        // finally seemed to do it. See `fontelle_core::Patch::basic_synth`.
        let patch = fontelle_core::Patch::basic_synth()
            .to_data(self.library.provenance())
            .map_err(|e| e.to_string())?;
        let channel = self.new_channel(name, Some(patch))?;
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
        let _ = channel;
        Ok(())
    }

    fn plugin_instruments(&self) -> Vec<fontelle_ui::PluginListing> {
        listings(self.plugins.scan().instruments())
    }

    fn plugin_effects(&self) -> Vec<fontelle_ui::PluginListing> {
        listings(self.plugins.scan().effects())
    }

    fn scan_plugins_once(&mut self) {
        self.plugins.scan_once();
    }

    fn interface_scale(&self) -> f32 {
        self.settings.interface_scale()
    }

    fn favorites(&self) -> Vec<fontelle_types::Favorite> {
        self.settings.favorites.clone()
    }

    /// A star pressed. Written to the settings file at once, like a folder
    /// choice: there is no "save" for the settings, and a star that only
    /// lasted the session would be a star that forgot.
    ///
    /// **Not** `touch()`ed and not a command: the project did not change.
    fn toggle_favorite(&mut self, favorite: fontelle_types::Favorite) {
        let name = match &favorite {
            fontelle_types::Favorite::Effect(kind) => kind.label().to_string(),
            fontelle_types::Favorite::Instrument(kind) => kind.label().to_string(),
            fontelle_types::Favorite::Plugin(key) => self
                .plugins
                .scan()
                .plugins
                .iter()
                .find(|plugin| plugin.key == *key)
                .map_or_else(|| key.to_string(), |plugin| plugin.name.clone()),
            // The preset's own name, which is what the row said: a star on
            // "Choir Ahh" reads back as "Choir Ahh" and not as "Flopsynth".
            fontelle_types::Favorite::Preset { name, .. } => name.clone(),
        };
        let starred = self.settings.toggle_favorite(favorite);
        self.message = Some(if starred {
            format!("Favorite: {name}")
        } else {
            format!("No longer a favorite: {name}")
        });
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn open_plugin_editor_for_channel(&mut self, index: usize) -> bool {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return false;
        };
        // A singer engine with a window of its own is that window, the way a
        // plugin's own editor is the plugin: *"[the engine instrument] also
        // shouldnt be blank"*. One without a window gets the panel.
        if let Some(channel) = self.project.channels.get(id)
            && channel.instrument == Some(fontelle_types::InstrumentKind::Vocal)
        {
            let Some(engine) = channel
                .vocal
                .as_ref()
                .and_then(|v| v.engine_instrument())
                .map(str::to_string)
            else {
                return false;
            };
            let has_editor = self
                .vocal
                .instruments()
                .iter()
                .any(|i| i.engine.as_deref() == Some(engine.as_str()) && i.has_editor);
            if !has_editor {
                return false;
            }
            if self.vocal.editor_open() {
                return true;
            }
            let opened = self.vocal.open_editor(&self.project, id, self.clip);
            self.touch();
            return match opened {
                Ok(_) => true,
                Err(e) => {
                    self.message = Some(e);
                    false
                }
            };
        }
        self.open_plugin_editor(crate::PluginSlot::Channel(id))
    }

    fn open_plugin_editor_for_insert(&mut self, strip: usize, slot: usize) -> bool {
        let Some(track) = self.mixer_track_ids().get(strip).copied() else {
            return false;
        };
        self.open_plugin_editor(crate::PluginSlot::Insert { track, slot })
    }

    fn plugin_headers(&self) -> Vec<fontelle_ui::canvas::PluginHeaderView> {
        self.plugins
            .editor_headers()
            .into_iter()
            .filter_map(|header| {
                let device = self.device_of_slot(header.slot)?;
                Some(fontelle_ui::canvas::PluginHeaderView {
                    device,
                    bar: self.preset_bar(device),
                    width: header.width,
                    height: header.height,
                    area: header.area,
                    scale: header.scale,
                    hover: header.hover.map(|(x, y)| (x as f32, y as f32)),
                })
            })
            .collect()
    }

    fn set_plugin_header_pixels(
        &mut self,
        device: PresetDevice,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) {
        if let Some(slot) = self.plugin_slot_of(device) {
            self.plugins.set_header_pixels(slot, rgba, width, height);
        }
    }

    fn take_plugin_play_pause(&mut self) -> u32 {
        self.plugins.take_play_pause()
    }

    fn take_plugin_header_presses(&mut self) -> Vec<(PresetDevice, f32, f32)> {
        self.plugins
            .take_header_presses()
            .into_iter()
            .filter_map(|(slot, x, y)| Some((self.device_of_slot(slot)?, x as f32, y as f32)))
            .collect()
    }

    fn take_plugin_menu_input(
        &mut self,
    ) -> Vec<(PresetDevice, fontelle_ui::canvas::PluginMenuInput)> {
        use fontelle_host::{OverlayEvent, OverlayKey};
        use fontelle_ui::canvas::{PluginMenuInput, PluginMenuKey};
        self.plugins
            .take_overlay_events()
            .into_iter()
            .filter_map(|(slot, event)| {
                let input = match event {
                    OverlayEvent::Press(x, y) => PluginMenuInput::Press(x as f32, y as f32),
                    OverlayEvent::Pointer(x, y) => PluginMenuInput::Pointer(x as f32, y as f32),
                    OverlayEvent::Scroll(notches) => PluginMenuInput::Scroll(notches),
                    OverlayEvent::Lost => PluginMenuInput::Lost,
                    OverlayEvent::Key(key) => PluginMenuInput::Key(match key {
                        OverlayKey::Text(text) => PluginMenuKey::Text(text),
                        OverlayKey::Backspace => PluginMenuKey::Backspace,
                        OverlayKey::Enter => PluginMenuKey::Enter,
                        OverlayKey::Escape => PluginMenuKey::Escape,
                        OverlayKey::Up => PluginMenuKey::Up,
                        OverlayKey::Down => PluginMenuKey::Down,
                        OverlayKey::PageUp => PluginMenuKey::PageUp,
                        OverlayKey::PageDown => PluginMenuKey::PageDown,
                        OverlayKey::Home => PluginMenuKey::Home,
                        OverlayKey::End => PluginMenuKey::End,
                    }),
                };
                Some((self.device_of_slot(slot)?, input))
            })
            .collect()
    }

    fn show_plugin_menu(
        &mut self,
        device: PresetDevice,
        x: i32,
        y: i32,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) {
        if let Some(slot) = self.plugin_slot_of(device) {
            self.plugins.show_overlay(slot, (x, y), rgba, width, height);
        }
    }

    fn hide_plugin_menu(&mut self, device: PresetDevice) {
        if let Some(slot) = self.plugin_slot_of(device) {
            self.plugins.hide_overlay(slot);
        }
    }

    fn open_presets_for(&mut self, device: PresetDevice) {
        let Some(kind) = self.preset_device(device) else {
            return;
        };
        // Where a row pressed there goes: the insert, or the channel — made
        // the selected one, which is what the browser's rows load onto.
        match device {
            PresetDevice::Insert { strip, slot } => self.open_insert = Some((strip, slot)),
            PresetDevice::Channel { index } => self.select_channel(index),
            PresetDevice::Instrument | PresetDevice::Track { .. } => {}
        }
        self.query.clear();
        self.browser_mode = fontelle_ui::canvas::BrowserMode::Presets;
        self.preset_device_open = Some(kind);
        self.touch();
    }

    fn tick_plugin_editors(&mut self) -> bool {
        // Once a frame, whatever the editors are doing: a plugin's own
        // library listed on its thread since the last one.
        self.register_plugin_libraries();
        self.plugins.service_main_thread();
        self.deal_with_silenced();
        let open = self.plugins.tick_editors();
        // *"Every time I log out the instrument resets, this is when I
        // save."* A knob turned in a plugin's own window is an edit the
        // history never saw; without this the title had no star, quitting
        // asked nothing and the minute's backup skipped it.
        let heard = self.plugins.take_slots_heard();
        if !heard.is_empty() && !self.dirty {
            self.dirty = true;
            self.touch();
        }
        if self.collab.is_some() {
            self.share_plugin_windows(heard);
        }
        // An open editor keeps the audio thread running the graph, because
        // an LV2 editor reaches its plugin only through `run` — see
        // `fontelle_engine::IdleGate::set_attended`.
        if let Some(transport) = &self.transport {
            transport.set_attended(open);
        }
        open
    }

    fn rescan_plugins(&mut self) {
        // Pressed: try again what would not load last time.
        self.plugins.rescan_fresh();
        self.message = Some(self.plugins.scan().summary());
        self.touch();
    }

    fn add_plugin_channel(&mut self, which: usize) {
        let Some(state) = self.instrument_state(which) else {
            return;
        };
        let name = state.name.clone();
        let channel = match self.new_channel_of(name, None, fontelle_types::InstrumentKind::Plugin)
        {
            Ok(channel) => channel,
            Err(e) => {
                self.message = Some(e);
                return;
            }
        };
        self.run(Box::new(fontelle_model::SetChannelPlugin::new(
            channel,
            Some(state),
        )));
        self.let_go();
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
    }

    fn set_channel_plugin(&mut self, channel: usize, which: usize) {
        let Some(id) = self.channel_ids().get(channel).copied() else {
            return;
        };
        let Some(state) = self.instrument_state(which) else {
            return;
        };
        // > *"sometimes they'll just revert back to the init preset"*
        //
        // **The plugin it already has, chosen again, is not a new one.** This
        // wrote a fresh, empty state over the channel's, and the rack — which
        // keeps a plugin open while its key is the same — carried the empty
        // state's opinion onto it: every parameter to its default. Only while
        // the plugin is really open; one that would not load can be chosen
        // again to try it again.
        let already = self
            .project
            .channels
            .get(id)
            .and_then(|c| c.plugin.as_ref())
            .is_some_and(|held| held.key == state.key);
        if already
            && self
                .plugins
                .plugin_mut(crate::PluginSlot::Channel(id))
                .is_some()
        {
            return;
        }
        // **The rack has to say what is on it.** Choosing a plugin used to
        // name a channel only when it *made* one, so a Surge XT channel given
        // Calf Organ instead still read "Surge XT" — in the rack and in the
        // title of its own window. Found by driving the window.
        //
        // Only when the name is still the one the last plugin was given:
        // "recognised, not remembered", the rule the preset chips follow. A
        // channel somebody called "Lead" stays "Lead".
        let named_by_its_plugin = self
            .project
            .channels
            .get(id)
            .is_some_and(|c| c.plugin.as_ref().is_some_and(|was| was.name == c.name));
        let rename = named_by_its_plugin.then(|| state.name.clone());
        let mut parts: Vec<Box<dyn Command>> = vec![Box::new(
            fontelle_model::SetChannelPlugin::new(id, Some(state)),
        )];
        if let Some(name) = rename {
            parts.push(Box::new(fontelle_model::RenameChannel::new(id, name)));
        }
        // One entry: "put this plugin on this channel" is one thing somebody
        // did and one press of Ctrl+Z.
        self.run(Box::new(fontelle_model::Compound::new(
            "Choose plugin",
            parts,
        )));
        self.let_go();
        self.channel_presets.remove(&id);
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
    }

    fn add_plugin_insert(&mut self, strip: usize, which: usize) {
        let Some(track) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let Some(found) = self.plugins.scan().effects().nth(which) else {
            return;
        };
        let state = self.plugins.state_for(found);
        self.run(Box::new(fontelle_model::AddPluginInsert::new(track, state)));
        self.let_go();
        self.rebuild_graph();
        self.touch();
    }

    fn singers(&self) -> Vec<fontelle_ui::document::SingerChoice> {
        self.vocal.singers()
    }

    fn singer_problems(&self) -> Vec<String> {
        self.vocal.problems()
    }

    fn singers_folder(&self) -> String {
        self.vocal.folder_hint()
    }

    fn vocal_voice(&self, index: usize) -> Option<fontelle_model::VocalVoice> {
        let id = self.channel_ids().get(index).copied()?;
        let channel = self.project.channels.get(id)?;
        (channel.instrument == Some(fontelle_types::InstrumentKind::Vocal))
            .then(|| channel.vocal.clone())
            .flatten()
    }

    fn set_singer(&mut self, index: usize, voice: Option<fontelle_model::VocalVoice>) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        if self.project.channels.get(id).and_then(|c| c.vocal.as_ref()) == voice.as_ref() {
            return;
        }
        self.let_go();
        self.run(Box::new(fontelle_model::SetSinger::new(id, voice)));
        self.let_go();
    }

    fn set_lyrics(&mut self, ids: &[NoteId], lyrics: Vec<String>) -> Result<(), String> {
        let home = self.note_target();
        let before = self.history.generation();
        self.let_go();
        self.run(Box::new(fontelle_model::SetLyrics::new(
            home,
            ids.to_vec(),
            lyrics,
        )));
        // Each commit its own step: Tab through a line, and Ctrl+Z takes
        // back one word at a time.
        self.let_go();
        if self.history.generation() == before {
            return Err(self
                .message
                .clone()
                .unwrap_or_else(|| "the lyrics could not be set".to_string()));
        }
        Ok(())
    }

    fn set_lyric_line(&mut self, ids: &[NoteId], line: &str) -> Result<String, String> {
        // In time order, whatever order they were selected in.
        let mut ordered: Vec<NoteId> = ids
            .iter()
            .copied()
            .filter(|id| self.notes().get(*id).is_some())
            .collect();
        ordered.sort_by_key(|id| {
            let n = &self.notes()[*id];
            (n.start, std::cmp::Reverse(n.key))
        });
        let spread = fontelle_model::lyrics::spread(line, ordered.len());
        if spread.lyrics.is_empty() {
            return Err("no words to spread".to_string());
        }
        ordered.truncate(spread.lyrics.len());
        let count = ordered.len();
        self.set_lyrics(&ordered, spread.lyrics)?;
        Ok(match spread.left_over {
            0 => format!("Lyrics on {count} notes"),
            1 => format!(
                "Lyrics on {count} notes \u{2014} 1 more word than notes was left over; select \
                 more notes to place it"
            ),
            n => format!(
                "Lyrics on {count} notes \u{2014} {n} more words than notes were left over; \
                 select more notes to place them"
            ),
        })
    }

    fn vocal_view(&self) -> Option<fontelle_ui::document::VocalView> {
        let channel = self.selected_channel_id()?;
        let tempo = fontelle_model::effective_tempo_map(&self.project);
        self.vocal.view(&self.project, channel, self.clip, &tempo)
    }

    fn vocal_revision(&self) -> u64 {
        self.vocal.revision()
    }

    fn vocal_busy(&self) -> bool {
        self.vocal.busy()
    }

    fn vocal_rendering_spans(&self) -> Vec<(ClipId, Vec<(Tick, Tick)>)> {
        self.vocal.rendering_spans(&self.project)
    }

    fn set_note_voices(
        &mut self,
        ids: &[NoteId],
        voices: Vec<Option<fontelle_model::NoteVoice>>,
        label: &str,
    ) -> Result<(), String> {
        let home = self.note_target();
        let before = self.history.generation();
        self.run(Box::new(fontelle_model::SetNoteVoices::new(
            home,
            ids.to_vec(),
            voices,
            label,
        )));
        if self.history.generation() == before {
            return Err(self
                .message
                .clone()
                .unwrap_or_else(|| "the notes could not be changed".to_string()));
        }
        Ok(())
    }

    fn set_vocal_lane(
        &mut self,
        key: fontelle_model::LaneKey,
        curve: Option<fontelle_model::LaneCurve>,
    ) {
        let home = self.note_target();
        self.run(Box::new(fontelle_model::SetVocalLane::new(
            home, key, curve,
        )));
    }

    fn set_vocal_settings(
        &mut self,
        backend: &str,
        settings: std::collections::BTreeMap<String, f32>,
    ) {
        let home = self.note_target();
        self.run(Box::new(fontelle_model::SetVocalSettings::new(
            home, backend, settings,
        )));
    }

    fn end_vocal_gesture(&mut self) {
        self.let_go();
    }

    fn set_vocal_selection(&mut self, ids: &[NoteId]) {
        if self.vocal.selection != ids {
            self.vocal.selection = ids.to_vec();
        }
    }

    fn take_vocal_selection(&mut self) -> Option<Vec<NoteId>> {
        self.vocal_select.take()
    }

    fn singer_panel(&self) -> Option<fontelle_ui::document::SingerPanelView> {
        let channel = self.selected_channel_id()?;
        self.vocal
            .panel(&self.project, channel)
            .map(|(header, _)| header)
    }

    fn translate_terms(&mut self, text: &str) {
        let url = fontelle_vocal::catalogue::translate_url(text, crate::vocal::READER_LANGUAGE);
        fontelle_ui::document::StudioHost::open_url(self, &url);
    }

    fn open_singer_editor(&mut self) -> Result<String, String> {
        let channel = self
            .selected_channel_id()
            .ok_or("select a vocal track first")?;
        let said = self.vocal.open_editor(&self.project, channel, self.clip)?;
        self.touch();
        Ok(said)
    }

    fn close_singer_editor(&mut self) {
        self.vocal.close_editor();
        self.touch();
    }

    fn agree_singer_terms(&mut self, engine: &str, singer: &str) {
        self.vocal.agree(engine, singer);
        self.touch();
    }

    fn voicebanks(&self) -> Vec<fontelle_ui::document::VoicebankRow> {
        self.vocal.voicebank_rows()
    }

    fn voicebanks_folder(&self) -> String {
        self.vocal.voicebanks_dir().display().to_string()
    }

    fn install_voicebank(&mut self, path: &std::path::Path) -> Result<String, String> {
        let said = self.vocal.install(path)?;
        self.republish();
        self.touch();
        Ok(said)
    }

    fn choose_and_install_voicebank(&mut self) -> Result<Option<String>, String> {
        let start = fontelle_vocal::catalogue::downloads_dir();
        match crate::desktop::choose_open_file(
            "Install a voicebank",
            start.as_deref(),
            "*.zip *.7z *.uar *.oudep",
        ) {
            Ok(Some(path)) => self.install_voicebank(&path).map(Some),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn reveal_voicebanks_dir(&mut self) {
        let dir = self.vocal.voicebanks_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
    }

    fn reveal_voicebank(&mut self, id: &str) {
        let Some(dir) = self.vocal.voicebank_path(id) else {
            self.message = Some(format!("{id} is not installed"));
            return;
        };
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
    }

    fn preview_voicebank_sample(&mut self, id: &str) -> Result<f64, String> {
        // The same preview voice the Import tab's listen uses: nothing is
        // written to the document.
        let path = self
            .vocal
            .voicebank_sample(id)
            .ok_or_else(|| "this voicebank names no sample to listen to".to_string())?;
        let (_name, patch, seconds) = self.sampler_patch(&path)?;
        self.preview_patch = Some(patch);
        self.previewing = true;
        self.rebuild_graph();
        Ok(seconds)
    }

    fn uninstall_voicebank(&mut self, id: &str) -> Result<String, String> {
        let said = self.vocal.uninstall(id)?;
        self.republish();
        self.touch();
        Ok(said)
    }

    fn agree_voicebank_terms(&mut self, id: &str) {
        self.vocal.agree_bank(id);
        self.touch();
    }

    fn catalogue(&self) -> Vec<fontelle_ui::document::CatalogueRow> {
        self.vocal.catalogue_rows()
    }

    fn catalogue_get(&mut self, id: &str) -> Result<String, String> {
        let said = self.vocal.catalogue_get(id)?;
        self.touch();
        Ok(said)
    }

    fn choose_and_import_vocal(
        &mut self,
        channel: Option<usize>,
    ) -> Result<Option<String>, String> {
        self.choose_vocal_file(channel)
    }

    fn export_vocal(
        &mut self,
        index: usize,
        format: fontelle_ui::document::VocalFileFormat,
    ) -> Result<String, String> {
        self.export_vocal_chosen(index, format)
    }

    fn vocal_frozen(&self, index: usize) -> bool {
        self.vocal_is_frozen(index)
    }

    fn freeze_vocal(&mut self, index: usize) -> Result<String, String> {
        self.start_vocal_bounce(|s| s.prepare_freeze(index), "Freezing")
    }

    fn unfreeze_vocal(&mut self, index: usize) -> Result<String, String> {
        self.unfreeze_vocal_now(index)
    }

    fn render_vocal_selection(&mut self) -> Result<String, String> {
        self.start_vocal_bounce(|s| s.prepare_render_selection(), "Rendering")
    }

    fn add_channel_of(&mut self, kind: fontelle_types::InstrumentKind) -> Result<(), String> {
        // A vocal track is one of the singer instruments: whichever sings
        // the first singer there is (a free voicebank before any engine).
        if kind == fontelle_types::InstrumentKind::Vocal {
            let engine = self
                .vocal
                .default_voice()
                .and_then(|v| v.engine_instrument().map(str::to_string));
            return self.add_singer_channel(engine.as_deref());
        }
        // Named for what it is rather than "Channel N": a rack of "Sampler",
        // "3OSC", "SoundFont" tells you what you are looking at, and a rack of
        // "Channel 4" does not.
        let name = format!(
            "{} {}",
            kind.default_name(),
            self.project.channels.len() + 1
        );
        let patch = self.starter_patch(kind);
        let channel = self.new_channel_of(name, patch, kind)?;
        // A vocal track arrives singing: the first singer installed, in
        // its own language, as part of the same step as the channel.
        if kind == fontelle_types::InstrumentKind::Vocal
            && let Some(voice) = self.vocal.default_voice()
            && let Err(e) = self.history.amend(
                Box::new(fontelle_model::SetSinger::new(channel, Some(voice))),
                &mut self.project,
            )
        {
            self.message = Some(e.to_string());
        }
        self.patch_cache = None;
        // On the status line through the session, like `set_channel_kind`.
        self.message = Some(match kind {
            fontelle_types::InstrumentKind::Sampler => {
                "New Sampler \u{2014} drag a sound onto it from the Import tab".to_string()
            }
            other => format!("New instrument: {}", other.label()),
        });
        self.rebuild_graph();
        self.touch();
        let _ = channel;
        Ok(())
    }

    fn channel_kind(&self, index: usize) -> Option<fontelle_types::InstrumentKind> {
        Session::channel_kind(self, index)
    }

    fn singer_instruments(&self) -> Vec<fontelle_ui::document::SingerInstrument> {
        self.vocal.instruments()
    }

    fn add_singer_channel(&mut self, engine: Option<&str>) -> Result<(), String> {
        use fontelle_types::InstrumentKind;
        let voice = self.vocal.default_voice_for(engine, None).or_else(|| {
            // An engine with no singer to offer is still its instrument.
            engine.map(|e| fontelle_model::VocalVoice::new(e, "", "en"))
        });
        let instrument = crate::vocal::VocalSession::instrument_name(voice.as_ref());
        // Named for the instrument: a rack of "Fontelle Singer 4" and "Some
        // Engine 5" says which is which.
        let name = format!("{instrument} {}", self.project.channels.len() + 1);
        let patch = self.starter_patch(InstrumentKind::Vocal);
        let channel = self.new_channel_of(name, patch, InstrumentKind::Vocal)?;
        // It arrives singing, as part of the same step as the channel.
        if let Some(voice) = voice
            && let Err(e) = self.history.amend(
                Box::new(fontelle_model::SetSinger::new(channel, Some(voice))),
                &mut self.project,
            )
        {
            self.message = Some(e.to_string());
            return Ok(());
        }
        self.patch_cache = None;
        self.message = Some(format!("New instrument: {instrument}"));
        self.rebuild_graph();
        self.touch();
        Ok(())
    }

    fn set_singer_instrument(&mut self, index: usize, engine: Option<&str>) {
        use fontelle_types::InstrumentKind;
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        let Some(channel) = self.project.channels.get(id) else {
            return;
        };
        let vocal = channel.instrument == Some(InstrumentKind::Vocal);
        let before = channel.vocal.clone();
        // Already that instrument is not a change (nothing applied, no step).
        if vocal && before.as_ref().and_then(|v| v.engine_instrument()) == engine {
            return;
        }
        let old_name = channel.name.clone();
        let old_instrument =
            vocal.then(|| crate::vocal::VocalSession::instrument_name(before.as_ref()));
        // The part stays as it is — one part format for every singer — and
        // the new instrument sings it with one of its own singers, in the
        // part's language when one sings that.
        let language = before.as_ref().map(|v| v.language.as_str());
        let voice = self.vocal.default_voice_for(engine, language).or_else(|| {
            engine.map(|e| fontelle_model::VocalVoice::new(e, "", language.unwrap_or("en")))
        });
        let instrument = crate::vocal::VocalSession::instrument_name(voice.as_ref());
        let mut parts: Vec<Box<dyn fontelle_model::Command>> = Vec::new();
        if !vocal {
            let patch = self.starter_patch(InstrumentKind::Vocal);
            parts.push(Box::new(fontelle_model::SetChannelKind::new(
                id,
                InstrumentKind::Vocal,
            )));
            parts.push(Box::new(fontelle_model::SetChannelPatch::new(id, patch)));
        }
        parts.push(Box::new(fontelle_model::SetSinger::new(id, voice)));
        // A track still called what its old instrument named it is renamed
        // for the new one ("Fontelle Singer 4" → "Some Engine 4"); a name
        // somebody gave it is theirs.
        if let Some(rest) = old_instrument
            .as_deref()
            .and_then(|old| old_name.strip_prefix(old))
            .or_else(|| old_name.strip_prefix("Vocal"))
            .filter(|rest| rest.is_empty() || rest.trim().chars().all(|c| c.is_ascii_digit()))
        {
            parts.push(Box::new(fontelle_model::RenameChannel::new(
                id,
                format!("{instrument}{rest}"),
            )));
        }
        self.let_go();
        if let Err(e) = self.history.apply(
            Box::new(fontelle_model::Compound::new("Choose instrument", parts)),
            &mut self.project,
        ) {
            self.message = Some(e.to_string());
            return;
        }
        self.let_go();
        self.channel_presets.remove(&id);
        self.patch_cache = None;
        self.dirty = true;
        self.message = Some(format!("Instrument is now {instrument}"));
        self.rebuild_graph();
        self.touch();
    }

    fn set_channel_kind(&mut self, index: usize, kind: fontelle_types::InstrumentKind) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        // **Already that kind is not a change.** Choosing "3OSC" on a 3OSC you
        // have spent ten minutes editing must not hand you a fresh one, and a
        // menu press that quietly discards work is the worst thing this could
        // do. Nothing is applied, so it is not a history entry either.
        if Session::channel_kind(self, index) == Some(kind) {
            return;
        }
        // The label and the instrument move together, in one entry: "make this
        // a sampler" is one thing somebody did and one press of Ctrl+Z.
        let patch = self.starter_patch(kind);
        let mut parts: Vec<Box<dyn fontelle_model::Command>> = vec![
            Box::new(fontelle_model::SetChannelKind::new(id, kind)),
            Box::new(fontelle_model::SetChannelPatch::new(id, patch)),
        ];
        // A channel turned into a vocal track gets a singer, unless it had
        // one from before (kept, like a plugin is).
        if kind == fontelle_types::InstrumentKind::Vocal
            && self
                .project
                .channels
                .get(id)
                .is_some_and(|c| c.vocal.is_none())
            && let Some(voice) = self.vocal.default_voice()
        {
            parts.push(Box::new(fontelle_model::SetSinger::new(id, Some(voice))));
        }
        if let Err(e) = self.history.apply(
            Box::new(fontelle_model::Compound::new("Choose instrument", parts)),
            &mut self.project,
        ) {
            self.message = Some(e.to_string());
            return;
        }
        self.let_go();
        // The channel is not playing that preset any more, whatever it was.
        self.channel_presets.remove(&id);
        self.patch_cache = None;
        self.dirty = true;
        // Said here, where the status line reads it, rather than by the
        // window — whose own sentence the next refresh replaced with the
        // soundfont folder's path.
        self.message = Some(match kind {
            fontelle_types::InstrumentKind::Sampler => {
                "Instrument is now a Sampler \u{2014} drag a sound onto it from the Import tab"
                    .to_string()
            }
            other => format!("Instrument is now {}", other.label()),
        });
        self.rebuild_graph();
        self.touch();
    }

    fn add_channel_with(&mut self, preset: usize) -> Result<(), String> {
        let name = match self.preset_rows().into_iter().nth(preset) {
            Some(PresetRow::Preset { name, .. }) if !name.is_empty() => name,
            _ => format!("Channel {}", self.project.channels.len() + 1),
        };
        let channel = self.new_channel(name, None)?;
        self.install_preset(channel, preset)
    }

    fn duplicate_channel(&mut self, index: usize) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        // The copy is of what is playing — see `duplicate_mixer_track`.
        self.capture_plugin_states();
        match self.apply_for::<fontelle_model::DuplicateChannel>(Box::new(
            fontelle_model::DuplicateChannel::new(id),
        )) {
            Ok(command) => {
                let made = command.channel();
                self.let_go();
                // The copy is what you are now working on — you made it to
                // play it — and the roll follows, the same handshake adding a
                // channel has.
                if let Some(made) = made {
                    self.selected = self
                        .channel_ids()
                        .iter()
                        .position(|c| *c == made)
                        .unwrap_or(self.selected);
                }
                self.patch_cache = None;
                self.dirty = true;
                self.rebuild_graph();
            }
            Err(e) => self.message = Some(e),
        }
    }

    fn remove_channel(&mut self, index: usize) {
        let ids = self.channel_ids();
        let Some(id) = ids.get(index).copied() else {
            return;
        };
        // The last one stays. A rack with no channels is a studio with nothing
        // to play and no clip for the roll to open — and every way back in
        // makes a channel anyway, so this only ever costs a press of the add
        // button.
        if ids.len() <= 1 {
            self.message = Some("a project needs at least one instrument".to_string());
            return;
        }
        // Its **notes**, not every clip drawn with it — see `DeleteChannel`.
        self.run(Box::new(fontelle_model::DeleteChannel::new(id)));
        self.let_go();
        self.channel_presets.remove(&id);
        self.patch_cache = None;
        self.selected = self
            .selected
            .min(self.project.channels.len().saturating_sub(1));
        // The roll cannot go on showing a clip that is not there.
        if !self.project.clips.contains_key(self.clip)
            && let Some(next) = Self::first_clip(&self.project)
        {
            self.clip = next;
        }
        self.refresh_roll_notes();
        self.dirty = true;
        self.rebuild_graph();
    }

    fn rename_channel(&mut self, index: usize, name: &str) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        // No `break_gesture`: `RenameChannel::merge_with` folds every keystroke
        // into one entry, so undo takes back the *name*, not the last letter.
        self.run(Box::new(fontelle_model::RenameChannel::new(id, name)));
        self.dirty = true;
        self.touch();
    }

    fn set_plugin_mpe(&mut self, index: usize, on: bool) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetFlag::new(
            fontelle_model::FlagTarget::ChannelPluginMpe(id),
            on,
        )));
        self.let_go();
        // The plugin node reads the switch when the graph is built.
        self.rebuild_graph();
    }

    fn clear_channel_instrument(&mut self, index: usize) {
        let Some(id) = self.channel_ids().get(index).copied() else {
            return;
        };
        let was = self.selected;
        self.selected = index;
        Session::clear_channel_instrument(self);
        self.selected = was.min(self.project.channels.len().saturating_sub(1));
        let _ = id;
    }

    // --- the arrangement's rows ---

    fn add_lane(&mut self) {
        let name = format!("Lane {}", self.project.lanes.len() + 1);
        self.run(Box::new(fontelle_model::AddLane::new(name)));
        self.let_go();
        self.dirty = true;
        self.touch();
    }

    fn render_lane(&mut self, index: usize, span: Option<(Tick, Tick)>) -> Result<String, String> {
        self.start_bounce(|s| s.prepare_render_lane(index, span), "Rendering")
    }

    fn render_lanes(
        &mut self,
        indices: &[usize],
        span: Option<(Tick, Tick)>,
    ) -> Result<String, String> {
        if self.job.is_some() {
            return Err("a render is already running \u{2014} wait for it to finish".to_string());
        }
        let lanes = self.lanes_at(indices)?;
        self.row_queue = Some(RowQueue {
            total: lanes.len(),
            lanes: lanes.into(),
            span,
            current: String::new(),
            rendered: 0,
            skipped: Vec::new(),
        });
        match self.start_next_row() {
            Some(label) => Ok(label),
            // Not one of them could start: say why, and leave nothing queued.
            None => {
                let queue = self.row_queue.take().expect("set above");
                rows_said(queue.rendered, &queue.skipped)
            }
        }
    }

    fn render_lanes_mixed(
        &mut self,
        indices: &[usize],
        span: Option<(Tick, Tick)>,
    ) -> Result<String, String> {
        self.start_bounce(|s| s.prepare_render_rows(indices, span), "Rendering")
    }

    fn render_clip(&mut self, clip: ClipId) -> Result<String, String> {
        self.start_bounce(|s| s.prepare_render_clip(clip), "Rendering")
    }

    fn rename_clip(&mut self, clip: ClipId, name: &str) {
        Session::rename_clip(self, clip, name);
    }

    /// **Analyze Musically** on an audio clip: its span of audio, mixed to
    /// mono, analysed on a worker of its own (or read from the cache).
    fn analyze_musically(&mut self, clip: ClipId) -> Result<String, String> {
        Session::open_analysis(self, clip)
    }

    fn poll_analysis(&mut self) -> JobPoll {
        self.service_recorder();
        self.service_preview();
        let Some(open) = &mut self.analysis else {
            return JobPoll::Idle;
        };
        if open.running() {
            return JobPoll::Running(JobProgress {
                label: format!("Analysing \u{201c}{}\u{201d}", open.name),
                fraction: Some(open.fraction()),
            });
        }
        match open.take_ending() {
            Some(result) => {
                if let Some(key) = open.key() {
                    self.analysis_keys.insert(open.span, key);
                }
                JobPoll::Finished(result)
            }
            None => JobPoll::Idle,
        }
    }

    fn analysis_revision(&self) -> u64 {
        // The analysis, the song's edits, the preview, the render and the
        // recorder, each moving it.
        if self.analysis_target.is_none() {
            return 0;
        }
        self.analysis
            .as_ref()
            .map_or(1, |open| open.revision())
            .wrapping_add(self.history.generation().wrapping_mul(0x1_0000))
            .wrapping_add(
                self.preview
                    .as_ref()
                    .map_or(0, |p| p.version.wrapping_mul(0x1_0000_0000)),
            )
            .wrapping_add(self.study_revision().wrapping_mul(0x1_0000_0000_0000))
    }

    fn analyze_view(&self) -> Option<fontelle_ui::canvas::AnalyzeView> {
        self.analysis_target?;
        let mut view = match &self.analysis {
            Some(open) => open.view(),
            None => fontelle_ui::canvas::AnalyzeView::default(),
        };
        // Melody mode's chord lane, a bar of the song's tempo at a time: the
        // half-second reading named every sung note as a chord.
        let bar = fontelle_types::BarSize::of(self.project.beats_per_bar, self.project.beat_unit)
            .quarters
            * f64::from(crate::beat_samples(&self.project))
            / f64::from(self.options.sample_rate.max(1));
        view.melody_chords = crate::analyze::melody_chords(&view.melody, view.duration, bar);
        if let (Some(open), Some(study), Some(preview)) = (
            &self.analysis,
            self.open_study_id()
                .and_then(|id| self.project.studies.get(id)),
            &self.preview,
        ) {
            let (from, rate) = (open.span.1, f64::from(preview.rate));
            let frame_of = |t: f64| from + (t * rate).round() as i64;
            crate::analyze::show_edits(&mut view.melody, &study.pitch_edits, frame_of);
            crate::analyze::show_edits(&mut view.notes, &study.pitch_edits, frame_of);
            view.rendered = study.rendered.is_some()
                && matches!(
                    self.analysis_target,
                    Some(study::StudyTarget::Clip(clip)) if matches!(
                        self.project.clips.get(clip).map(|c| &c.source),
                        Some(ClipSource::Audio(d)) if Some(&d.asset) == study.rendered.as_ref()
                    )
                );
        }
        view.preview_pending = self.preview.as_ref().is_some_and(|p| p.pending());
        self.fill_study_view(&mut view);
        Some(view)
    }

    fn analysis_play(&mut self, from: f64, to: Option<f64>, looped: bool) {
        self.service_preview();
        let Some(start) = self.analysis_frame(from) else {
            return;
        };
        let end = to.and_then(|t| self.analysis_frame(t));
        self.study_player
            .play(start.max(0) as u64, end.map(|e| e.max(0) as u64), looped);
    }

    fn analysis_stop(&mut self) {
        self.study_player.stop();
    }

    fn analysis_playhead(&self) -> Option<f64> {
        if !self.study_player.playing() {
            return None;
        }
        let open = self.analysis.as_ref()?;
        let rate = f64::from(self.preview.as_ref()?.rate.max(1));
        Some((self.study_player.position() as f64 - open.span.1 as f64) / rate)
    }

    fn analysis_set_original(&mut self, original: bool) {
        self.study_player.set_original(original);
    }

    fn set_analysis_edits(
        &mut self,
        changes: &[fontelle_ui::canvas::AnalyzeEditChange],
        merge: bool,
    ) -> Result<String, String> {
        self.set_study_edits(changes, merge)
    }

    fn render_analysis(&mut self, new_clip_below: bool) -> Result<String, String> {
        self.render_study(new_clip_below)
    }

    fn revert_analysis(&mut self) -> Result<String, String> {
        self.revert_study()
    }

    fn poll_analysis_render(&mut self) -> JobPoll {
        self.poll_study_render()
    }

    fn set_analysis_clean(
        &mut self,
        clean: fontelle_types::StudyClean,
        merge: bool,
    ) -> Result<String, String> {
        self.set_study_clean(clean, merge)
    }

    fn capture_analysis_noise(&mut self, from: f64, to: f64) -> Result<String, String> {
        self.capture_study_noise(from, to)
    }

    fn analysis_listen_removed(&mut self, on: bool) {
        self.set_listen_removed(on);
    }

    fn set_analysis_markers(
        &mut self,
        markers: Vec<fontelle_types::StudyMarker>,
        merge: bool,
    ) -> Result<String, String> {
        self.set_study_markers(markers, merge)
    }

    fn analysis_slice_keys(
        &mut self,
        cuts: &[f64],
        layout: fontelle_ui::canvas::AnalyzeSliceLayout,
    ) -> Vec<fontelle_ui::canvas::AnalyzeSliceKey> {
        self.study_slice_keys(cuts, layout)
    }

    fn send_analysis_to_sampler(
        &mut self,
        cuts: &[f64],
        layout: fontelle_ui::canvas::AnalyzeSliceLayout,
        replay: bool,
        playhead: Sample,
    ) -> Result<String, String> {
        self.send_study_to_sampler(cuts, layout, replay, playhead)
    }

    fn analysis_record(
        &mut self,
        op: fontelle_ui::canvas::AnalyzeRecordOp,
    ) -> Result<String, String> {
        self.study_record(op)
    }

    fn analysis_take(&mut self, op: fontelle_ui::canvas::AnalyzeTakeOp) -> Result<String, String> {
        self.study_take(op)
    }

    fn set_analysis_comp(
        &mut self,
        comp: Vec<fontelle_types::StudyCompSpan>,
        merge: bool,
    ) -> Result<String, String> {
        self.set_study_comp(comp, merge)
    }

    fn send_analysis_to_arrangement(&mut self, playhead: Sample) -> Result<String, String> {
        self.send_study_to_arrangement(playhead)
    }

    fn analysis_studies(&self) -> Vec<fontelle_ui::canvas::AnalyzeStudyRow> {
        self.study_rows()
    }

    fn open_study_analysis(&mut self, study: fontelle_types::StudyId) -> Result<String, String> {
        self.open_study_window(study)
    }

    fn is_analyze_insert(&self, strip: usize, slot: usize) -> bool {
        self.is_analyze_slot(strip, slot)
    }

    fn open_insert_analysis(&mut self, strip: usize, slot: usize) -> Result<String, String> {
        self.open_insert_study(strip, slot)
    }

    fn record_into_analysis(&mut self) -> Result<String, String> {
        self.record_into_study()
    }

    fn analysis_meter(&self) -> fontelle_ui::canvas::AnalyzeMeter {
        self.study_meter()
    }

    fn close_analysis(&mut self) {
        self.close_study_window();
    }

    fn analysis_notes(
        &self,
        mode: fontelle_ui::canvas::AnalyzeMode,
        selection: &[usize],
        keep_bends: bool,
    ) -> Option<(Vec<fontelle_model::Note>, Tick)> {
        let open = self.analysis.as_ref()?;
        let placement = match self.analysis_target? {
            study::StudyTarget::Clip(id) => {
                let clip = self.project.clips.get(id)?;
                let ClipSource::Audio(data) = &clip.source else {
                    return None;
                };
                crate::analyze::Placement {
                    tempo: &self.effective_tempo,
                    start_sample: self.effective_tempo.tick_to_sample(clip.start),
                    sample_rate: self.options.sample_rate,
                    speed: data.speed,
                    semitones: data.pitch_semitones,
                }
            }
            // Audio with no clip is placed where it was recorded, else at
            // the top of the song.
            _ => {
                let study = self
                    .open_study_id()
                    .and_then(|id| self.project.studies.get(id));
                let at = study
                    .and_then(|s| {
                        s.current_take
                            .and_then(|t| s.takes.iter().find(|k| k.id == t))
                    })
                    .and_then(|t| t.song_sample)
                    .unwrap_or(0);
                crate::analyze::Placement {
                    tempo: &self.effective_tempo,
                    start_sample: at,
                    sample_rate: self.options.sample_rate,
                    speed: 1.0,
                    semitones: 0.0,
                }
            }
        };
        crate::analyze::notes_for_roll(&open.view(), mode, selection, keep_bends, &placement)
    }

    fn make_analysis_clip(
        &mut self,
        mode: fontelle_ui::canvas::AnalyzeMode,
        selection: &[usize],
        keep_bends: bool,
    ) -> Result<String, String> {
        Session::analysis_clip(self, mode, selection, keep_bends)
    }

    fn add_lane_at(&mut self, index: usize) {
        // Named for the stack's size and not for its position: two rows called
        // "Lane 4" is worse than a row called "Lane 11" sitting third.
        let name = format!("Lane {}", self.project.lanes.len() + 1);
        self.run(Box::new(fontelle_model::AddLane::at(name, index)));
        self.let_go();
        self.dirty = true;
        self.touch();
    }

    fn remove_lane(&mut self, index: usize) {
        let Some(id) = self.lane_ids().get(index).copied() else {
            return;
        };
        let opened = self
            .project
            .clips
            .get(self.clip)
            .is_some_and(|clip| clip.lane == id);
        self.run(Box::new(fontelle_model::RemoveLane::new(id)));
        self.let_go();
        if opened && let Some(next) = Self::first_clip(&self.project) {
            self.clip = next;
            self.selected = self.channel_index_of_clip().unwrap_or(self.selected);
        }
        self.dirty = true;
        // The clips that went with it are gone from the timeline, so the
        // sequencer has to hear about it as well as the window.
        self.rebuild_graph();
    }

    fn rename_lane(&mut self, index: usize, name: &str) {
        let Some(id) = self.lane_ids().get(index).copied() else {
            return;
        };
        // In lane-style the lane's track is named after it, and follows it —
        // unless somebody named the track something else.
        let track = self
            .lane_style()
            .then(|| self.project.lane_track(id))
            .flatten()
            .filter(|track| {
                self.project.mixer.tracks.get(*track).map(|t| &t.name)
                    == self.project.lanes.get(id).map(|l| &l.name)
            });
        match track {
            Some(track) => self.run(Box::new(fontelle_model::Compound::new(
                "Rename lane",
                vec![
                    Box::new(fontelle_model::RenameLane::new(id, name)),
                    Box::new(fontelle_model::RenameMixerTrack::new(track, name)),
                ],
            ))),
            None => self.run(Box::new(fontelle_model::RenameLane::new(id, name))),
        }
        self.dirty = true;
        self.touch();
    }

    fn can_remove_lane(&self, index: usize) -> bool {
        self.project.lanes.len() > 1 && index < self.project.lanes.len()
    }

    fn automate_instrument_param(&mut self, address: &fontelle_types::ParamAddress, at: Sample) {
        let Some(id) = self.selected_channel_id() else {
            return;
        };
        // The panel's address is a *panel* address — `mixer/gain`,
        // `patch/filter[0]/cutoff` — and an automation target has to name the
        // channel as well, since two channels' panels offer the same strings.
        // This is the one place the two scrapes of §8.2's scheme meet.
        let target = match address.as_str() {
            crate::instrument::MIXER_GAIN => fontelle_types::ParamTarget::ChannelGain(id),
            crate::instrument::MIXER_PAN => fontelle_types::ParamTarget::ChannelPan(id),
            param if param.starts_with("patch/") => fontelle_types::ParamTarget::ChannelPatch {
                channel: id,
                param: param.to_string(),
            },
            // A control the panel drew and this build cannot address. Nothing
            // rather than a lane pointed at nothing.
            _ => return,
        };
        // What the control is *called*, taken from the panel rather than from
        // the address: "cutoff" is what somebody right-clicked, and
        // `patch/filter[0]/cutoff` is what the file says.
        let label = {
            let channel = self
                .project
                .channels
                .get(id)
                .map_or_else(String::new, |channel| channel.name.clone());
            let caption = self
                .instrument()
                .and_then(|view| {
                    view.groups
                        .iter()
                        .flat_map(|group| group.params.iter())
                        .find(|param| param.address == *address)
                        .map(|param| param.label.clone())
                })
                .unwrap_or_else(|| address.to_string());
            format!("{channel} \u{2014} {caption}")
        };
        let at = self.playhead_song_tick(at);
        self.create_automation(&target.address(), &label, at);
    }

    fn set_channel_instrument(&mut self, preset: usize) -> Result<(), String> {
        let channel = self
            .channel_ids()
            .get(self.selected)
            .copied()
            .ok_or("there is no channel selected")?;
        self.install_preset(channel, preset)
    }

    // --- the projects folder (TDD §17.1, §17.3) ---

    fn projects(&self) -> Vec<LibraryEntry> {
        self.filtered_projects()
            .into_iter()
            .filter_map(|index| self.projects.entries().get(index))
            .map(|entry| LibraryEntry::file(entry.name.clone(), entry.modified.clone()))
            .collect()
    }

    fn project_order(&self) -> fontelle_types::ProjectOrder {
        self.projects.order()
    }

    fn set_project_order(&mut self, order: fontelle_types::ProjectOrder) {
        self.projects.set_order(order);
        if self.settings.project_order != order {
            self.settings.project_order = order;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
        }
        self.touch();
    }

    fn project_status(&self) -> String {
        self.projects.status().to_string()
    }

    // Through the window, both bounces run beside it — see `poll_job`.
    fn export_wav(&mut self) -> Result<String, String> {
        StudioHost::export_wav_with(
            self,
            ExportOptions {
                range: ExportRange::WholeSong,
                tail: ExportTail::Keep,
            },
        )
    }

    fn export_wav_with(&mut self, options: ExportOptions) -> Result<String, String> {
        self.start_bounce(|s| s.prepare_export(options), "Exporting")
    }

    fn begin_measure_song(&mut self) -> Result<String, String> {
        self.start_bounce(|s| s.prepare_measure(), "Measuring")
    }

    fn pump_session(&mut self) -> bool {
        self.pump_collab();
        self.sharing.is_some()
            || self
                .collab
                .as_ref()
                .is_some_and(|c| c.ended().is_none() || c.flushing())
    }

    fn session(&self) -> fontelle_ui::document::SessionView {
        let mut view = self.session_view();
        view.missing = self.missing_here();
        view
    }

    fn share_song(&mut self) -> Result<(), String> {
        self.start_sharing()
    }

    fn join_song(&mut self, code: &str) -> Result<(), String> {
        // However it was typed: spaces, a dash, lower case.
        let code: String = code
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_uppercase();
        if self.sharing.is_some() || self.collab.as_ref().is_some_and(|c| c.ended().is_none()) {
            return Err("this studio is in a session already".into());
        }
        let relay = fontelle_net::Relay::from_setting(self.settings.relay.as_deref());
        let transport = fontelle_net::join(&relay, &code)?;
        let mut options = self.collab_options();
        // Signed into the proof of who this studio is, and the salt of a
        // password's keys: good for this session's code and no other.
        options.code = code;
        // The window has asked about anything unsaved before it got here
        // (§4.4, rule 3): a Don't Save is an answer.
        self.begin_join(transport, options)
    }

    fn leave_song(&mut self) {
        if self.sharing.take().is_some() {
            self.touch();
            return;
        }
        self.leave_session();
    }

    fn session_question(&self) -> Option<fontelle_ui::document::SessionQuestion> {
        if let Some((lines, offer_save)) = &self.end_card {
            // Escape answers the last, which keeps working; Enter saves.
            let mut buttons = Vec::new();
            if *offer_save {
                buttons.push(SESSION_SAVE.to_string());
            }
            buttons.push(SESSION_KEEP_WORKING.to_string());
            return Some(fontelle_ui::document::SessionQuestion {
                lines: lines.clone(),
                buttons,
                default: 0,
            });
        }
        // Somebody at the door waits on the host, whatever else is asked.
        if let Some(question) = self.knock_question() {
            return Some(question);
        }
        if let Some(plugin) = &self.graphics_offer {
            return Some(fontelle_ui::document::SessionQuestion {
                lines: vec![
                    format!("{plugin}'s window needs Compatible plugin graphics on this computer."),
                    "Turn it on? Fontelle restarts to apply it.".to_string(),
                ],
                buttons: vec![
                    GRAPHICS_TURN_ON.to_string(),
                    GRAPHICS_NEVER.to_string(),
                    GRAPHICS_NOT_NOW.to_string(),
                ],
                default: 0,
            });
        }
        if let Some(question) = self.routing_question_view() {
            return Some(question);
        }
        if let Some(question) = self.lane_question_view() {
            return Some(question);
        }
        if let Some(question) = self.join_question() {
            return Some(fontelle_ui::document::SessionQuestion {
                lines: question.lines.clone(),
                buttons: question
                    .buttons
                    .iter()
                    .map(|(_, label)| label.clone())
                    .collect(),
                default: question.default,
            });
        }
        if let Some(need) = &self.singer_question
            && let SingerOffer::Send { size, terms, .. } = &need.offer
        {
            let from = self
                .collab
                .as_ref()
                .and_then(|c| c.host_name())
                .unwrap_or("The host");
            let mut lines = vec![format!(
                "{from}\u{2019}s song is sung by {}, which you don\u{2019}t have ({:.1} MB).",
                need.name,
                *size as f64 / 1_048_576.0
            )];
            match terms {
                Some(terms) => {
                    lines.push("Its author\u{2019}s terms:".to_string());
                    let mut shown: String = terms.chars().take(600).collect();
                    if shown.len() < terms.len() {
                        shown.push('\u{2026}');
                    }
                    lines.extend(
                        shown
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .take(8)
                            .map(str::to_string),
                    );
                }
                None => lines.push("Its author gives no terms with it.".to_string()),
            }
            lines.push("Agree to them, and fetch it? It sings once it is here.".to_string());
            return Some(fontelle_ui::document::SessionQuestion {
                lines,
                buttons: vec!["Agree and fetch".to_string(), "Not now".to_string()],
                default: 0,
            });
        }
        if let Some(question) = self.fetch_question() {
            return Some(fontelle_ui::document::SessionQuestion {
                lines: question.lines,
                buttons: vec!["Fetch".to_string(), "Not now".to_string()],
                default: 0,
            });
        }
        // Last of all: nothing waits on it, and anything above is somebody
        // or something that does (Ty, 2026-12-04: *"show a one time popup
        // saying something along the lines of like how they used the app
        // frequently and asking if they want to get beta updates to get new
        // features ahead of time but warn that they may be more unstable"*).
        // Enter and Escape both mean no: a beta is asked for, never handed.
        self.beta_invite_due()
            .then(|| fontelle_ui::document::SessionQuestion {
                lines: vec![
                    "You\u{2019}ve been coming back to Fontelle a lot \u{2014} thank you!"
                        .to_string(),
                    "Want new features weeks early? Beta updates bring each one as soon as \
                     it\u{2019}s ready."
                        .to_string(),
                    "A beta is less stable than a regular release, so expect the odd rough edge."
                        .to_string(),
                    "You can change this any time in Settings, under Updates.".to_string(),
                ],
                buttons: vec![BETA_INVITE_YES.to_string(), BETA_INVITE_NO.to_string()],
                default: 1,
            })
    }

    fn answer_session_question(&mut self, answer: usize) -> Result<(), String> {
        if let Some((_, offer_save)) = self.end_card.take() {
            self.touch();
            if offer_save && answer == 0 {
                fontelle_ui::document::DocumentHost::save(self)?;
            }
            return Ok(());
        }
        if self.knock_question().is_some() {
            let knock = match answer {
                0 => crate::collab::Knock::LetIn,
                1 => crate::collab::Knock::Block,
                _ => crate::collab::Knock::TurnAway,
            };
            let collab = self.collab.as_mut().expect("a knock is a session's");
            if let Some(blocked) = collab.answer_knock(knock, &mut self.project) {
                self.keep_blocked(blocked);
            }
            self.touch();
            return Ok(());
        }
        if self.graphics_offer.take().is_some() {
            self.answer_graphics_offer(answer);
            return Ok(());
        }
        if self.routing_question {
            self.answer_routing_question(answer);
            return Ok(());
        }
        if self.lane_question_view().is_some() {
            self.answer_lane_question(answer);
            return Ok(());
        }
        if let Some(question) = self.join_question() {
            let answer = question
                .buttons
                .get(answer)
                .map(|(answer, _)| answer.clone())
                .ok_or("there is no such answer")?;
            return self.answer_join(answer);
        }
        if let Some(need) = self.singer_question.take() {
            if let SingerOffer::Send { hash, .. } = &need.offer {
                self.singers_answered.insert(*hash);
                if answer == 0
                    && let Some(collab) = self.collab.as_mut()
                {
                    collab.fetch_singer(&need);
                    self.message = Some(format!("Fetching {}\u{2026}", need.name));
                }
            }
            self.touch();
            return Ok(());
        }
        if self.fetch_question().is_some() {
            return self.answer_fetch(answer == 0);
        }
        if self.beta_invite_due() {
            self.answer_beta_invite(answer == 0);
        }
        Ok(())
    }

    fn set_peer_view_only(&mut self, peer: u16, view_only: bool) {
        if let Err(why) = Session::set_peer_view_only(self, peer, view_only) {
            self.session_notices.push(why);
        }
    }

    fn remove_peer(&mut self, peer: u16) {
        if let Err(why) = Session::remove_peer(self, peer) {
            self.session_notices.push(why);
        }
    }

    fn block_peer(&mut self, peer: u16) {
        if let Err(why) = Session::block_peer(self, peer) {
            self.session_notices.push(why);
        }
    }

    fn set_session_password(&mut self, password: Option<String>) {
        let password = password.filter(|p| !p.is_empty());
        match self
            .collab
            .as_mut()
            .filter(|c| c.is_host() && c.ended().is_none())
        {
            Some(collab) => collab.set_password(password),
            // Not shared yet: kept for the share the relay is answering.
            None => self.share_password = password,
        }
        self.touch();
    }

    fn set_session_ask_first(&mut self, on: bool) {
        if let Some(collab) = self.collab.as_mut() {
            collab.set_ask_first(on);
            self.touch();
        }
    }

    fn set_session_locked(&mut self, on: bool) {
        if let Some(collab) = self.collab.as_mut() {
            collab.set_locked(on);
            self.touch();
        }
    }

    fn answer_session_password(&mut self, password: Option<String>) {
        let Some(collab) = self.collab.as_mut() else {
            return;
        };
        match password {
            Some(password) => collab.give_password(&password),
            None => {
                let _ = collab.answer(crate::collab::JoinAnswer::Cancel, &mut self.history);
            }
        }
        self.touch();
    }

    fn fetch_missing_again(&mut self) {
        Session::fetch_missing_again(self);
    }

    fn take_restart_request(&mut self) -> bool {
        std::mem::take(&mut self.restart_request)
    }

    fn set_peer_permissions(&mut self, peer: u16, permissions: fontelle_model::wire::Permissions) {
        let Some(collab) = self.collab.as_mut() else {
            return;
        };
        match collab.set_permissions(peer, permissions) {
            Ok(()) => self.touch(),
            Err(why) => self.session_notices.push(why),
        }
    }

    fn say(&mut self, text: &str) {
        if let Some(collab) = self.collab.as_mut().filter(|c| c.is_live()) {
            collab.say(text);
            self.touch();
        }
    }

    fn read_chat(&mut self) {
        if let Some(collab) = self.collab.as_mut() {
            collab.read_chat();
        }
    }

    fn set_presence(&mut self, presence: fontelle_model::wire::Presence) {
        if let Some(collab) = self.collab.as_mut().filter(|c| c.is_live()) {
            collab.set_presence(presence);
        }
    }

    fn presences(&self) -> Vec<fontelle_ui::document::PersonHere> {
        let Some(collab) = self.collab.as_ref().filter(|c| c.is_live()) else {
            return Vec::new();
        };
        let peers = collab.peers();
        collab
            .presences()
            .into_iter()
            .filter_map(|(peer, presence)| {
                // The host is 0, and wears the first colour.
                let (name, colour) = if peer == 0 {
                    (collab.host_name()?.to_string(), 0)
                } else {
                    let who = peers.iter().find(|p| p.peer == peer)?;
                    (who.name.clone(), who.colour)
                };
                Some(fontelle_ui::document::PersonHere {
                    peer,
                    name,
                    colour,
                    presence,
                })
            })
            .collect()
    }

    fn closing(&mut self) {
        if let Some(collab) = &mut self.collab {
            collab.flush(std::time::Duration::from_millis(1500));
        }
    }

    /// Leaves this binary, on this song as it is on disk, for `main` to
    /// start once the window has gone (`crate::relaunch`).
    fn prepare_restart(&mut self) -> Result<(), String> {
        let relaunch = crate::relaunch::this_binary_on(self.bundle.as_deref())
            .map_err(|_| "Restart Fontelle to finish".to_string())?;
        crate::relaunch::request(relaunch);
        Ok(())
    }

    fn take_session_notices(&mut self) -> Vec<String> {
        self.note_end();
        let mut notices = std::mem::take(&mut self.session_notices);
        notices.extend(self.take_collab_notices());
        notices
    }

    fn name_to_ask_for(&self) -> Option<String> {
        self.settings
            .display_name
            .is_none()
            .then(|| self.settings.your_name())
    }

    fn set_your_name(&mut self, name: &str) {
        let name = name.trim();
        // A blank answer is the name it was offered, not a question asked
        // again next time.
        let name = if name.is_empty() {
            self.settings.your_name()
        } else {
            name.to_string()
        };
        self.settings.display_name = Some(name);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write the settings: {e}"));
        }
        self.touch();
    }

    fn set_wake(&mut self, wake: fontelle_ui::document::Wake) {
        if let Some(collab) = &mut self.collab {
            collab.set_wake(wake.clone());
        }
        self.wake = Some(wake);
    }

    fn copy_text(&mut self, text: &str) -> Result<(), String> {
        crate::desktop::copy_text(text)
    }

    fn system_clipboard(&self) -> Option<fontelle_ui::canvas::SystemClipboard> {
        Some(fontelle_ui::canvas::SystemClipboard {
            read: crate::desktop::paste_text,
            write: crate::desktop::copy_text,
        })
    }

    fn set_setting_text(&mut self, index: usize, text: &str) {
        let rows = self.setting_rows();
        let Some(row) = rows.get(index).copied() else {
            return;
        };
        row.set_text(&mut self.settings, text);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write the settings: {e}"));
        }
        self.touch();
    }

    fn poll_job(&mut self) -> JobPoll {
        Session::poll_job(self)
    }

    fn drop_audio_take_front(&mut self, frames: fontelle_types::Sample) {
        self.pump();
        let rate = if self.input_rate == 0 {
            self.options.sample_rate
        } else {
            self.input_rate
        };
        let input_frames = (frames.max(0) as f64 * f64::from(rate)
            / f64::from(self.options.sample_rate.max(1)))
        .round() as usize;
        self.input_take.drop_front(input_frames);
    }

    fn chase_automation(&mut self, sample: fontelle_types::Sample) {
        let tick = self.playhead_song_tick(sample);
        let Some(sink) = &mut self.audition else {
            return;
        };
        for target in fontelle_model::automated_targets(&self.project) {
            let Some(node) = self.param_nodes.get(&target).copied() else {
                continue; // the tempo, and anything with no node to tell
            };
            let value =
                fontelle_model::automation_at(&self.project, &target, tick).unwrap_or(f64::NAN);
            sink.send(fontelle_types::TimedEvent {
                // Stamped by the live drain with where the audio thread is.
                sample: 0,
                target: node,
                payload: EventPayload::ParamValue { target, value },
            });
        }
    }

    fn export_midi(&mut self) -> Result<String, String> {
        Session::export_midi(self)
    }

    fn autosave(&mut self) -> bool {
        Session::autosave(self)
    }

    fn new_project(&mut self) -> Result<(), String> {
        Session::new_project_named(self, "Untitled")
    }

    fn new_project_named(&mut self, name: &str) -> Result<(), String> {
        Session::new_project_named(self, name)
    }

    fn open_project(&mut self, index: usize) -> Result<(), String> {
        let path = self
            .filtered_projects()
            .get(index)
            .and_then(|i| self.projects.entries().get(*i))
            .map(|entry| entry.path.clone())
            .ok_or_else(|| "that project is not in the list any more".to_string())?;
        let opened = self.open_bundle(&path).map_err(|e| e.to_string())?;
        self.adopt(opened, path);
        self.reached(crate::install_ping::Milestone::ProjectOpened);
        Ok(())
    }

    // --- the start menu ---

    fn recent_projects(&self) -> Vec<RecentProject> {
        Session::recent_projects(self)
    }

    fn open_project_path(&mut self, path: &Path) -> Result<(), String> {
        Session::open_project_path(self, path)
    }

    fn forget_recent(&mut self, index: usize) {
        Session::forget_recent(self, index)
    }

    fn has_projects_dir(&self) -> bool {
        self.projects.dir().is_some()
    }

    fn choose_and_open_project(&mut self) -> Result<bool, String> {
        let start = self
            .bundle
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let start = start.or_else(|| self.projects.dir().map(Path::to_path_buf));
        match crate::desktop::choose_folder("Open a project", start.as_deref()) {
            Ok(Some(path)) => Session::open_project_path(self, &path).map(|()| true),
            Ok(None) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn update_status(&self) -> UpdateStatus {
        self.updater.status()
    }

    fn check_for_updates(&mut self) {
        self.updater.check();
    }

    fn upgrade(&mut self) {
        match crate::updates::launched_exe() {
            Some(exe) => self.updater.upgrade(exe),
            None => self.message = Some("could not find this binary".to_string()),
        }
    }

    fn open_release_page(&mut self) {
        let page = self
            .updater
            .release_page()
            .unwrap_or_else(|| crate::updates::RELEASES_PAGE.to_string());
        self.open_url(&page);
    }

    fn open_url(&mut self, url: &str) {
        if let Some(links) = &self.links_to {
            if let Ok(mut links) = links.lock() {
                links.push(url.to_string());
            }
            return;
        }
        if let Err(e) = crate::desktop::open_url(url) {
            self.message = Some(e);
        }
    }

    fn report_environment(&self) -> fontelle_ui::support::ReportEnvironment {
        fontelle_ui::support::ReportEnvironment {
            version: crate::updates::CURRENT.to_string(),
            os: crate::desktop::this_os(),
            plugins: crate::plugins::plugin_formats_label(&self.project),
        }
    }

    fn settings(&self) -> Vec<LibraryEntry> {
        self.setting_rows()
            .iter()
            .map(|row| {
                let value = match row {
                    // The song's, not the settings file's.
                    crate::settings::SettingRow::SongRouting => {
                        crate::settings::routing_label(Some(self.project.lane_routing.mode))
                            .to_string()
                    }
                    // The output's, which the session holds.
                    crate::settings::SettingRow::OutputNow => self
                        .output
                        .as_ref()
                        .and_then(|o| o.lock().ok()?.status().map(|s| s.to_string()))
                        .unwrap_or_else(|| "Not open".to_string()),
                    crate::settings::SettingRow::Dropouts => self
                        .output
                        .as_ref()
                        .and_then(|o| Some(o.lock().ok()?.stats().health()))
                        .map(|h| h.dropouts_label())
                        .unwrap_or_else(|| "None".to_string()),
                    crate::settings::SettingRow::AudioLoad => self
                        .output
                        .as_ref()
                        .and_then(|o| {
                            let o = o.lock().ok()?;
                            o.status()?;
                            Some(o.stats().health())
                        })
                        .map(|h| {
                            let mut said = h.load_label();
                            if let Some(ns) = h.handoff_ns {
                                said.push_str(&format!(
                                    ", ASIO handoff {} \u{b5}s",
                                    (ns + 500) / 1000
                                ));
                            }
                            said
                        })
                        .unwrap_or_else(|| "Not open".to_string()),
                    // Whether it is in force in this process, and whether it
                    // can be at all.
                    crate::settings::SettingRow::CompatibleGraphics => {
                        crate::settings::compatible_graphics_value(
                            self.settings.compatible_plugin_graphics,
                            fontelle_host::gui::compatible_graphics_active(),
                            self.mesa_egl.is_some(),
                        )
                    }
                    // The theme's, which the session holds.
                    crate::settings::SettingRow::Theme => self.theme.name.clone(),
                    crate::settings::SettingRow::CornerRounding => {
                        format!("{} px", self.theme.metrics.corner_radius.round())
                    }
                    crate::settings::SettingRow::Backdrop(panel) => {
                        if self.theme.backdrops.get(*panel).is_some() {
                            "Set".to_string()
                        } else {
                            "None".to_string()
                        }
                    }
                    crate::settings::SettingRow::PictureStrength => {
                        format!("{}%", (self.picture_strength() * 100.0).round())
                    }
                    crate::settings::SettingRow::PanelSeeThrough => {
                        format!("{}%", (self.see_through() * 100.0).round())
                    }
                    crate::settings::SettingRow::PictureFit(panel) => self
                        .theme
                        .backdrops
                        .get(*panel)
                        .map(|b| b.fit.label().to_string())
                        .unwrap_or_default(),
                    crate::settings::SettingRow::PictureSize(panel) => self
                        .theme
                        .backdrops
                        .get(*panel)
                        .map(|b| format!("{}%", (b.scale * 100.0).round()))
                        .unwrap_or_default(),
                    crate::settings::SettingRow::PicturePlace(panel) => self
                        .theme
                        .backdrops
                        .get(*panel)
                        .map(|b| picture_place(b.anchor).0.to_string())
                        .unwrap_or_default(),
                    _ => row.value(&self.settings),
                };
                LibraryEntry::file(row.label(&self.settings), value)
            })
            .collect()
    }

    fn start_tour(&mut self) -> Result<(), String> {
        Session::start_tour(self)
    }

    fn tour_options(
        &self,
        choice: fontelle_ui::canvas::GuideChoice,
    ) -> (Vec<String>, Option<usize>) {
        use fontelle_ui::canvas::GuideChoice;
        match choice {
            GuideChoice::Routing => (
                vec!["Rack-style".to_string(), "Lane-style".to_string()],
                self.settings
                    .new_song_routing
                    .map(|mode| usize::from(mode == fontelle_model::RoutingMode::Lane)),
            ),
            GuideChoice::Vst2 => {
                let installed = crate::extensions::CATALOGUE
                    .first()
                    .is_some_and(crate::extensions::is_installed);
                (
                    vec!["Leave it off".to_string(), "Turn it on".to_string()],
                    installed.then_some(1),
                )
            }
        }
    }

    fn choose_tour_option(&mut self, choice: fontelle_ui::canvas::GuideChoice, option: usize) {
        use fontelle_model::RoutingMode;
        use fontelle_ui::canvas::GuideChoice;
        match choice {
            // New songs start this way, and this song is switched to it.
            GuideChoice::Routing => {
                let mode = if option == 1 {
                    RoutingMode::Lane
                } else {
                    RoutingMode::Rack
                };
                self.settings.new_song_routing = Some(mode);
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.set_routing_mode(mode);
                self.touch();
            }
            // Turning it on is the settings page's install; leaving it off
            // does nothing — removing one is the settings page's, and asks.
            GuideChoice::Vst2 => {
                if option != 1 || self.tour_options(GuideChoice::Vst2).1 == Some(1) {
                    return;
                }
                if let Some(index) = self
                    .setting_rows()
                    .iter()
                    .position(|row| *row == crate::settings::SettingRow::Extension(0))
                {
                    <Self as StudioHost>::nudge_setting(self, index, 1);
                }
            }
        }
    }

    fn tour_offered(&self) -> bool {
        self.settings.tour_offered
    }

    fn set_tour_offered(&mut self) {
        self.settings.tour_offered = true;
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn launch_count(&self) -> u32 {
        self.settings.launches
    }

    fn support_line_said(&self) -> bool {
        self.settings.support_line_said
    }

    fn ping_notice_due(&self) -> bool {
        !self.settings.ping_notice_said && self.install_ping_on()
    }

    fn ping_notice_said(&self) -> bool {
        self.settings.ping_notice_said
    }

    fn just_updated(&self) -> bool {
        self.just_updated
    }

    fn days_since_support_line(&self) -> Option<u32> {
        self.settings
            .support_line_day
            .map(|day| crate::settings::today().saturating_sub(day))
    }

    fn set_ping_notice_said(&mut self) {
        self.settings.ping_notice_said = true;
        // Counted on the first open (hub card 0645): the ping follows the
        // notice in this same run, its grace later or sooner if the menu is
        // left. The switch is read again when it goes.
        self.ping_due_at = Some(std::time::Instant::now() + self.ping_grace);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn settings_place(&self) -> Option<(String, f32)> {
        self.settings
            .settings_page_place
            .as_ref()
            .map(|(heading, scroll)| (heading.clone(), *scroll as f32))
    }

    fn set_settings_place(&mut self, heading: &str, scroll: f32) {
        let place = Some((heading.to_string(), scroll.max(0.0).round() as u32));
        if self.settings.settings_page_place != place {
            self.settings.settings_page_place = place;
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
        }
    }

    fn tour_finished(&mut self) {
        self.reached(crate::install_ping::Milestone::TourFinished);
    }

    fn start_menu_left(&mut self) {
        // The notice's ping goes now rather than at the end of its grace.
        if self.ping_due_at.is_some() {
            self.ping_due_at = Some(std::time::Instant::now());
        }
    }

    fn set_support_line_said(&mut self) {
        self.settings.support_line_said = true;
        self.settings.support_line_day = Some(crate::settings::today());
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn setting_help(&self) -> Vec<String> {
        self.setting_rows()
            .iter()
            .map(|row| row.help().to_string())
            .collect()
    }

    /// Steinberg's ASIO logo beside the backend row, once, wherever ASIO is
    /// offered — their usage guidelines want it in the dialog that switches
    /// ASIO on (docs/asio.md §1). Offered means the helper is beside
    /// Fontelle, which only the Windows download has.
    fn setting_badges(&self) -> Vec<Option<fontelle_ui::canvas::SettingBadge>> {
        let offered = fontelle_engine::asio_helper_path().is_some();
        self.setting_rows()
            .iter()
            .map(|row| {
                (offered && *row == crate::settings::SettingRow::AudioBackend)
                    .then_some(fontelle_ui::canvas::SettingBadge::AsioCompatible)
            })
            .collect()
    }

    /// And in the start menu's credits, where it is offered.
    fn asio_credit(&self) -> bool {
        fontelle_engine::asio_helper_path().is_some()
    }

    fn theme_revision(&self) -> u64 {
        self.theme_revision
    }

    fn studio_theme(&self) -> Option<fontelle_ui::Theme> {
        Some(self.theme.clone())
    }

    fn take_theme_editor_request(&mut self) -> bool {
        std::mem::take(&mut self.theme_editor_requested)
    }

    fn save_edited_theme(&mut self, theme: fontelle_ui::Theme) -> Result<String, String> {
        self.edit_theme(|t| {
            let name = t.name.clone();
            *t = theme;
            t.name = name;
        })?;
        Ok(format!("Saved {}", self.theme.name))
    }

    fn backdrop_motion(&self) -> fontelle_ui::backdrop::Motion {
        self.settings.backdrop_motion(self.reduce_motion)
    }

    fn setting_controls(&self) -> Vec<fontelle_ui::canvas::SettingControl> {
        use crate::settings::SettingControlKind as K;
        use fontelle_ui::canvas::SettingControl;
        let midi = &self.settings.midi_input;
        self.setting_rows()
            .iter()
            .map(|row| match row.control_kind() {
                K::Heading => SettingControl::Heading,
                // Nothing to press without Mesa's EGL; the value says why.
                K::Switch
                    if *row == crate::settings::SettingRow::CompatibleGraphics
                        && self.mesa_egl.is_none() =>
                {
                    SettingControl::Button {
                        caption: String::new(),
                    }
                }
                K::Button => SettingControl::Button {
                    caption: match row {
                        crate::settings::SettingRow::Backdrop(panel) => {
                            if self.theme.backdrops.get(*panel).is_some() {
                                "Remove".to_string()
                            } else {
                                "Choose\u{2026}".to_string()
                            }
                        }
                        _ => row.caption(&self.settings),
                    },
                },
                K::Slider => SettingControl::Slider {
                    fraction: match row {
                        crate::settings::SettingRow::CornerRounding => {
                            (self.theme.metrics.corner_radius / MAX_CORNER_ROUNDING).clamp(0.0, 1.0)
                        }
                        crate::settings::SettingRow::InterfaceScale => {
                            let (low, high) = crate::settings::INTERFACE_SCALE_RANGE;
                            ((self.settings.interface_scale() - low) / (high - low)).clamp(0.0, 1.0)
                        }
                        crate::settings::SettingRow::PictureStrength => self.picture_strength(),
                        crate::settings::SettingRow::PictureSize(panel) => {
                            let (low, high) = crate::settings::PICTURE_SIZE_RANGE;
                            self.theme
                                .backdrops
                                .get(*panel)
                                .map_or(0.0, |b| ((b.scale - low) / (high - low)).clamp(0.0, 1.0))
                        }
                        crate::settings::SettingRow::PanelSeeThrough => {
                            self.see_through() / MAX_SEE_THROUGH
                        }
                        _ => row.fraction(midi).unwrap_or(0.0),
                    },
                },
                K::Choice
                    if matches!(
                        row,
                        crate::settings::SettingRow::AudioBackend
                            | crate::settings::SettingRow::AudioDevice
                            | crate::settings::SettingRow::AudioBuffer
                    ) =>
                {
                    let lists = self.output_lists();
                    let (options, chosen) = row
                        .audio_choices(
                            &self.settings,
                            &lists.default_host,
                            &lists.hosts,
                            &lists.devices,
                        )
                        .unwrap_or_default();
                    SettingControl::Choice { options, chosen }
                }
                K::Choice if *row == crate::settings::SettingRow::Theme => {
                    let options: Vec<String> = self
                        .theme_library()
                        .entries()
                        .into_iter()
                        .map(|e| e.name)
                        .collect();
                    let chosen = options
                        .iter()
                        .position(|n| *n == self.theme.name)
                        .unwrap_or(0);
                    SettingControl::Choice { options, chosen }
                }
                K::Choice if matches!(row, crate::settings::SettingRow::PictureFit(_)) => {
                    let crate::settings::SettingRow::PictureFit(panel) = row else {
                        unreachable!()
                    };
                    let all = fontelle_ui::theme::BackdropFit::ALL;
                    let now = self.theme.backdrops.get(*panel).map(|b| b.fit);
                    SettingControl::Choice {
                        options: all.iter().map(|f| f.label().to_string()).collect(),
                        chosen: all.iter().position(|f| Some(*f) == now).unwrap_or(0),
                    }
                }
                K::Choice if matches!(row, crate::settings::SettingRow::PicturePlace(_)) => {
                    let crate::settings::SettingRow::PicturePlace(panel) = row else {
                        unreachable!()
                    };
                    let anchor = self
                        .theme
                        .backdrops
                        .get(*panel)
                        .map_or([0.5, 0.5], |b| b.anchor);
                    SettingControl::Choice {
                        options: crate::settings::PICTURE_PLACES
                            .iter()
                            .map(|(name, _)| name.to_string())
                            .collect(),
                        chosen: picture_place(anchor).1,
                    }
                }
                K::Choice => {
                    let (options, chosen) = row
                        .backdrop_choices(&self.settings, self.reduce_motion)
                        .or_else(|| {
                            row.routing_choices(&self.settings, self.project.lane_routing.mode)
                        })
                        .or_else(|| row.choices(midi))
                        .unwrap_or_default();
                    SettingControl::Choice { options, chosen }
                }
                // The one switch reads its state off the whole settings, not
                // the MIDI half — see `nudge_setting`, which flips it here too.
                K::Switch => SettingControl::Switch {
                    on: if *row == crate::settings::SettingRow::SoundPlacedNotes {
                        self.settings.sound_placed_notes
                    } else if *row == crate::settings::SettingRow::DeselectFirst {
                        self.settings.deselect_first
                    } else if *row == crate::settings::SettingRow::FollowPlayhead {
                        self.settings.follow_playhead
                    } else if *row == crate::settings::SettingRow::HoldBackdrops {
                        self.settings.hold_backdrops_while_playing
                    } else if *row == crate::settings::SettingRow::DiscordStatus {
                        self.settings.discord_status
                    } else if *row == crate::settings::SettingRow::DiscordSongName {
                        self.settings.discord_song_name
                    } else if *row == crate::settings::SettingRow::BackdropsUnfocused {
                        self.settings.backdrops_when_unfocused
                    } else if *row == crate::settings::SettingRow::CompatibleGraphics {
                        self.settings.compatible_plugin_graphics
                    } else if *row == crate::settings::SettingRow::BetaUpdates {
                        self.settings.beta_updates
                    } else if *row == crate::settings::SettingRow::InstallPing {
                        self.settings.install_ping
                    } else {
                        self.settings.check_for_updates
                    },
                },
                K::Text => SettingControl::Text {
                    text: row.text(&self.settings),
                },
            })
            .collect()
    }

    fn set_setting_fraction(&mut self, index: usize, fraction: f32) {
        let rows = self.setting_rows();
        let Some(row) = rows.get(index).copied() else {
            return;
        };
        match row {
            crate::settings::SettingRow::InterfaceScale => {
                let (low, high) = crate::settings::INTERFACE_SCALE_RANGE;
                let step = crate::settings::INTERFACE_SCALE_STEP;
                let scale = low + fraction.clamp(0.0, 1.0) * (high - low);
                let scale = ((scale / step).round() * step).clamp(low, high);
                let percent = (scale * 100.0).round() as u16;
                if percent != self.settings.interface_scale_percent {
                    self.settings.interface_scale_percent = percent;
                    if let Err(e) = self.save_settings() {
                        self.message = Some(format!("could not write settings: {e}"));
                    }
                    // So the window reads the row again: without it the
                    // slider sat at the old value through the whole drag
                    // (Ty, 2026-12-06: *"the slider visually didn't update
                    // at all it stayed frozen"*).
                    self.touch();
                }
                return;
            }
            crate::settings::SettingRow::CornerRounding => {
                let radius = (fraction.clamp(0.0, 1.0) * MAX_CORNER_ROUNDING).round();
                if let Err(e) = self.edit_theme(|t| t.metrics.corner_radius = radius) {
                    self.message = Some(e);
                }
                return;
            }
            crate::settings::SettingRow::PanelSeeThrough => {
                let see = fraction.clamp(0.0, 1.0) * MAX_SEE_THROUGH;
                let alpha = (255.0 * (1.0 - see)).round() as u8;
                if let Err(e) = self.edit_theme(|t| {
                    let p = &mut t.palette;
                    for c in [
                        &mut p.panel,
                        &mut p.panel_header,
                        &mut p.row_accidental,
                        &mut p.row_out_of_scale,
                    ] {
                        *c = c.with_alpha(alpha);
                    }
                }) {
                    self.message = Some(e);
                }
                return;
            }
            crate::settings::SettingRow::PictureSize(panel) => {
                let (low, high) = crate::settings::PICTURE_SIZE_RANGE;
                let scale = low + fraction.clamp(0.0, 1.0) * (high - low);
                // To the percent, so a drag does not write a file per pixel
                // of difference nobody can see.
                let scale = (scale * 100.0).round() / 100.0;
                self.edit_picture(panel, |b| b.scale = scale);
                return;
            }
            crate::settings::SettingRow::PictureStrength => {
                let strength = fraction.clamp(0.0, 1.0);
                if self.theme.backdrops.is_empty() {
                    return;
                }
                let result = self.edit_theme(|t| {
                    for panel in fontelle_ui::theme::BackdropPanel::ALL {
                        if let Some(mut b) = t.backdrops.get(panel).cloned() {
                            b.opacity = strength;
                            t.backdrops.set(panel, Some(b));
                        }
                    }
                });
                if let Err(e) = result {
                    self.message = Some(e);
                }
                return;
            }
            _ => {}
        }
        let before = self.settings.midi_input;
        row.set_fraction(&mut self.settings.midi_input, fraction);
        if self.settings.midi_input == before {
            return;
        }
        self.write_input_settings();
    }

    fn choose_setting(&mut self, index: usize, option: usize) {
        use crate::settings::SettingRow;
        use fontelle_model::RoutingMode;
        let rows = self.setting_rows();
        let Some(row) = rows.get(index).copied() else {
            return;
        };
        match row {
            SettingRow::PictureFit(panel) => {
                if let Some(fit) = fontelle_ui::theme::BackdropFit::ALL.get(option).copied() {
                    self.edit_picture(panel, |b| b.fit = fit);
                }
                return;
            }
            SettingRow::PicturePlace(panel) => {
                if let Some((_, anchor)) = crate::settings::PICTURE_PLACES.get(option).copied() {
                    self.edit_picture(panel, |b| b.anchor = anchor);
                }
                return;
            }
            _ => {}
        }
        if matches!(
            row,
            SettingRow::AudioBackend | SettingRow::AudioDevice | SettingRow::AudioBuffer
        ) {
            let (hosts, devices) = {
                let lists = self.output_lists();
                (lists.hosts.clone(), lists.devices.clone())
            };
            if row.choose_audio(&mut self.settings, option, &hosts, &devices) {
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.apply_audio_output();
                self.touch();
            }
            return;
        }
        if row.choose_backdrop(&mut self.settings, option) {
            if let Err(e) = self.save_settings() {
                self.message = Some(format!("could not write settings: {e}"));
            }
            self.touch();
            return;
        }
        match row {
            SettingRow::Theme => {
                let entries = self.theme_library().entries();
                if let Some(entry) = entries.get(option) {
                    let name = entry.name.clone();
                    self.choose_theme(&name);
                }
                return;
            }
            SettingRow::SongRouting => {
                let mode = if option == 1 {
                    RoutingMode::Lane
                } else {
                    RoutingMode::Rack
                };
                if mode == self.project.lane_routing.mode {
                    return;
                }
                self.set_routing_mode(mode);
                let mut said = match mode {
                    RoutingMode::Lane => {
                        "This song is lane-style now: each lane plays through its own mixer track."
                            .to_string()
                    }
                    RoutingMode::Rack => {
                        "This song is rack-style now: each instrument's chip chooses its track."
                            .to_string()
                    }
                };
                said.push_str(" Routes were reset; Ctrl+Z switches back.");
                let strays = fontelle_model::lane_conflicts(&self.project).len();
                if strays > 0 {
                    said.push_str(&format!(
                        " {strays} clip{} sit on a lane their instrument does not play through.",
                        if strays == 1 { "" } else { "s" }
                    ));
                }
                self.settings_toast = Some((said, false));
                return;
            }
            SettingRow::NewSongRouting => {
                self.settings.new_song_routing = match option {
                    1 => Some(RoutingMode::Rack),
                    2 => Some(RoutingMode::Lane),
                    _ => None,
                };
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.touch();
                return;
            }
            _ => {}
        }
        let before = self.settings.midi_input;
        row.choose(&mut self.settings.midi_input, option);
        if self.settings.midi_input == before {
            return;
        }
        self.write_input_settings();
    }

    fn settings_status(&self) -> String {
        // The file, not the folder: "where do I edit this by hand" is the
        // question a settings tab leaves somebody with, and the answer is a
        // path. Elided from the left like the bank's, because the end of a
        // path is the half that says where you are.
        match self.settings_path.clone() {
            Some(path) => crate::desktop::elide_path(&path, 2),
            None => "settings are not being kept in a file".to_string(),
        }
    }

    fn nudge_setting(&mut self, index: usize, delta: i32) {
        // **A settings button answers on the settings page.** What each one
        // has to say — a folder chosen, a picker that failed, an install
        // refused while a plugin is open — is written to the status line,
        // one row clipped at forty characters under the page that was
        // pressed, and from the page a refused press looked like a press
        // that did nothing: *"anything that says click doesn't work"*. So
        // whatever a press left there comes back as the page's toast too,
        // unless the press made a toast of its own.
        let said_before = self.message.clone();
        self.press_setting(index, delta);
        if self.settings_toast.is_none()
            && self.message != said_before
            && let Some(said) = &self.message
        {
            self.settings_toast = Some((said.clone(), false));
        }
    }

    fn settings_confirm(&self, index: usize) -> Option<String> {
        let rows = self.setting_rows();
        // Only the irreversible destructive press asks first: uninstalling an
        // installed extension, which a click cannot bring back (it is a
        // download). Everything else acts and offers an undo instead.
        if let crate::settings::SettingRow::Extension(which) = rows.get(index).copied()? {
            let extension = crate::extensions::CATALOGUE.get(which)?;
            // Asked of what the button does, not of whether it is installed:
            // an out-of-date install's button updates, and that asks nothing.
            if crate::extensions::action_for(&crate::extensions::state_here(extension))
                == crate::extensions::ExtensionAction::Remove
            {
                return Some(format!("Remove the {} extension?", extension.name));
            }
        }
        None
    }

    fn take_settings_toast(&mut self) -> Option<(String, bool)> {
        self.settings_toast.take()
    }

    fn undo_settings(&mut self) -> Option<String> {
        let (index, path) = self.settings_undo.take()?;
        let shown = crate::desktop::elide_path(&path, 2);
        let at = index.min(self.settings.plugin_dirs.len());
        self.settings.plugin_dirs.insert(at, path);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.plugins.set_folders(self.settings.plugin_dirs.clone());
        <Self as StudioHost>::rescan_plugins(self);
        self.touch();
        Some(format!("Searching {shown} again"))
    }

    // ------------------------------------------------ importing files ---

    fn import_kind(&self) -> fontelle_types::FolderKind {
        self.import_kind
    }

    fn set_import_kind(&mut self, kind: fontelle_types::FolderKind) {
        if self.import_kind != kind {
            self.import_kind = kind;
            // A different folder is a different list, and a query typed
            // against one means nothing against the other.
            self.import_query.clear();
        }
        // **Unconditionally**, not only when the kind moved: on a fresh launch
        // the kind has not moved and the bank has never been read.
        self.ensure_import_bank();
    }

    fn has_import_dir(&self, kind: fontelle_types::FolderKind) -> bool {
        self.settings.folder(kind).is_some()
    }

    fn import_files(&self) -> Vec<LibraryEntry> {
        use fontelle_ui::document::LibraryKind;
        if !self.import_query.trim().is_empty() {
            return self
                .import_bank
                .search(&self.import_query)
                .into_iter()
                .map(|entry| LibraryEntry {
                    name: entry.name.clone(),
                    // Where it is, not how big: two files called `Intro` in
                    // different folders is the commonest thing in a
                    // collection, and a flat list of names cannot tell them
                    // apart.
                    detail: match self.import_bank.folder_of(entry) {
                        folder if folder.is_empty() => human_size(entry.size_bytes),
                        folder => folder,
                    },
                    kind: LibraryKind::File,
                })
                .collect();
        }
        let filter = self.import_bank.filter();
        self.import_bank
            .rows()
            .iter()
            .map(|row| match row {
                BankRow::Up { .. } => LibraryEntry {
                    name: "..".to_string(),
                    detail: String::new(),
                    kind: LibraryKind::Up,
                },
                BankRow::Folder { name, files, .. } => LibraryEntry {
                    name: name.clone(),
                    detail: match files {
                        0 => String::new(),
                        n => filter.count(*n),
                    },
                    kind: LibraryKind::Folder,
                },
                BankRow::File(entry) => LibraryEntry {
                    name: entry.name.clone(),
                    detail: human_size(entry.size_bytes),
                    kind: LibraryKind::File,
                },
            })
            .collect()
    }

    fn import_status(&self) -> String {
        let Some(dir) = self.settings.folder(self.import_kind) else {
            return format!(
                "no {} folder yet \u{2014} set one in Settings",
                self.import_kind.tab_label()
            );
        };
        if let Some((path, why)) = self.import_bank.unreadable().first() {
            return format!("{}: {why}", crate::desktop::elide_path(path, 2));
        }
        let at = self.import_bank.at().unwrap_or(dir);
        match self.import_bank.entries().len() {
            0 => format!(
                "no {} files under {}",
                self.import_bank.filter().noun(),
                crate::desktop::elide_path(at, 2)
            ),
            n => format!("{n} file(s) \u{2014} {}", crate::desktop::elide_path(at, 2)),
        }
    }

    fn add_sampler_from_import(&mut self, index: usize) -> Result<(), String> {
        let path = self.import_audio_row(index)?;
        let name = Session::add_sampler_from(self, &path)?;
        self.message = Some(format!("{name} \u{2014} sampler"));
        Ok(())
    }

    fn set_sampler_from_import(&mut self, channel: usize, index: usize) -> Result<(), String> {
        let path = self.import_audio_row(index)?;
        let name = Session::set_channel_sampler_from(self, channel, &path)?;
        self.message = Some(format!("{name} \u{2014} sampler"));
        Ok(())
    }

    fn drop_file_on_channel(&mut self, channel: usize, path: &Path) -> Result<(), String> {
        let name = Session::set_channel_sampler_from(self, channel, path)?;
        self.message = Some(format!("{name} \u{2014} sampler"));
        Ok(())
    }

    fn drop_file_as_channel(&mut self, path: &Path) -> Result<(), String> {
        let name = Session::add_sampler_from(self, path)?;
        self.message = Some(format!("{name} \u{2014} sampler"));
        Ok(())
    }

    fn select_lane(&mut self, lane: Option<usize>) {
        self.selected_lane = lane.and_then(|index| self.lane_ids().get(index).copied());
        self.touch();
    }

    fn selected_lane(&self) -> Option<usize> {
        let lane = self.selected_lane_id()?;
        self.lane_ids().iter().position(|id| *id == lane)
    }

    fn set_arrival_row(&mut self, row: usize) {
        self.arrival_row = row;
    }

    fn sound_footprint(
        &mut self,
        sound: fontelle_ui::document::CarriedSound<'_>,
        from: Tick,
    ) -> Option<Tick> {
        use fontelle_ui::document::CarriedSound;
        let path = match sound {
            CarriedSound::File(path) => path.to_path_buf(),
            CarriedSound::ImportRow(index) => self.import_audio_row(index).ok()?,
        };
        let length = match self.sound_lengths.get(&path) {
            Some(known) => *known,
            None => {
                // Off the header where the file has one, a decode where it
                // does not; either way once, and a refusal is remembered
                // too, or a `.txt` in the air would be re-read every move.
                let read = fontelle_assets::audio_length(&path).ok();
                self.sound_lengths.insert(path, read);
                read
            }
        };
        let (frames, rate) = length?;
        Some(self.footprint_ticks(frames, rate, from))
    }

    fn set_channel_instrument_on(&mut self, channel: usize, preset: usize) -> Result<(), String> {
        let channel = self
            .channel_ids()
            .get(channel)
            .copied()
            .ok_or("there is no channel there")?;
        self.install_preset(channel, preset)
    }

    fn open_import(&mut self, index: usize) -> Result<(), String> {
        self.ensure_import_bank();
        // A folder row moves the browser and opens nothing. Only while
        // *browsing*: a search lists files wherever they are, and a hit is
        // always a file.
        if self.import_query.trim().is_empty() && self.import_bank.open_row(index) {
            self.touch();
            return Ok(());
        }
        let path = self
            .import_rows()
            .get(index)
            .cloned()
            .flatten()
            .ok_or("that file is not in the folder any more")?;
        let result = match self.import_kind {
            fontelle_types::FolderKind::Midi => self.import_midi_file(&path, None),
            fontelle_types::FolderKind::Scores => self.import_score_file(&path),
            fontelle_types::FolderKind::Audio => self.import_audio_file(&path),
        };
        match result {
            // An empty message is the multi-part prompt going up: it has not
            // imported anything yet and there is nothing to announce.
            Ok(message) => {
                if !message.is_empty() {
                    self.message = Some(message);
                }
                self.touch();
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn drop_import_at(
        &mut self,
        index: usize,
        at: fontelle_types::Sample,
        lane: Option<usize>,
    ) -> Result<(), String> {
        // `import_audio_row` is the one place that turns a row into a path,
        // and it is the place that refuses a row that is not a sound —
        // dragging is only armed for those (`canvas::browser_row_carries`),
        // and this is the second half of that claim rather than a repeat of
        // it.
        let path = self.import_audio_row(index)?;
        // The drop's row index into a landing: the row, or a new one at the
        // foot when the pointer was past the last (a row that vanished between
        // the drop and here counts as past the last rather than refusing).
        let landing = self.landing_for(lane.unwrap_or(usize::MAX));
        let name = self.import_audio_at(&path, at.max(0), None, landing)?;
        self.message = Some(format!("Imported \u{201c}{name}\u{201d}"));
        self.touch();
        Ok(())
    }

    fn choose_import_dir(&mut self) {
        let kind = self.import_kind;
        let start = self
            .settings
            .folder(kind)
            .map(std::path::Path::to_path_buf)
            .or_else(|| self.settings.projects_dir.clone());
        match crate::desktop::choose_folder(kind.picker_title(), start.as_deref()) {
            Ok(Some(dir)) => {
                self.settings.set_folder(kind, Some(dir));
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.rescan_imports();
                self.message = Some(match self.import_bank.entries().len() {
                    0 => format!("no {} files in there", self.import_bank.filter().noun()),
                    n => format!("found {n} file(s)"),
                });
            }
            // A cancel is not an event.
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
    }

    fn reveal_import_dir(&mut self) {
        let dir = self
            .import_bank
            .at()
            .map(std::path::Path::to_path_buf)
            .or_else(|| {
                self.settings
                    .folder(self.import_kind)
                    .map(std::path::Path::to_path_buf)
            });
        let Some(dir) = dir else {
            self.message = Some(format!(
                "no {} folder yet \u{2014} set one in Settings",
                self.import_kind.tab_label()
            ));
            return;
        };
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
    }

    fn import_prompt(&self) -> Option<fontelle_ui::document::ImportPrompt> {
        let pending = self.pending_import.as_ref()?;
        let survey = &pending.survey;
        let mut choices = vec![format!(
            "All {} parts, as separate tracks",
            survey.parts.len()
        )];
        // Then one line per part, named and counted, so choosing between
        // "Bass" and "Strings" does not mean knowing which MIDI channel each
        // of them was on.
        for part in &survey.parts {
            choices.push(format!(
                "Only \u{201c}{}\u{201d} \u{2014} {} notes",
                part.name, part.notes
            ));
        }
        Some(fontelle_ui::document::ImportPrompt {
            title: format!(
                "{} \u{2014} {:.0} bpm",
                file_label(&pending.path),
                survey.bpm
            ),
            choices,
        })
    }

    fn answer_import(&mut self, choice: usize) {
        let Some(pending) = self.pending_import.take() else {
            return;
        };
        let which = match choice.checked_sub(1) {
            // Every part. Percussion included: it is on the list the person
            // just read, so leaving it out would be leaving out something
            // they were shown and chose.
            None => MidiChannels::All,
            Some(index) => match pending.survey.parts.get(index) {
                Some(part) => MidiChannels::Only(part.channel),
                None => return,
            },
        };
        match self.import_midi_file(&pending.path, Some(which)) {
            Ok(message) if !message.is_empty() => self.message = Some(message),
            Ok(_) => {}
            Err(e) => self.message = Some(e),
        }
        self.touch();
    }

    fn cancel_import(&mut self) {
        if self.pending_import.take().is_some() {
            self.touch();
        }
    }

    fn drop_file(&mut self, path: &Path) -> Result<String, String> {
        // No position at all: the time selection's start if there is one,
        // and otherwise the top of the song — the rule a row of the Import
        // tab follows (`import_audio_file`), since this is the same case.
        let start = self
            .project
            .loop_range
            .map(|(from, _)| from.max(0))
            .unwrap_or(0);
        let at = self.project.tempo_map.tick_to_sample(start);
        self.drop_file_on(path, at, None)
    }

    fn drop_file_at(&mut self, path: &Path, at: fontelle_types::Sample) -> Result<String, String> {
        self.drop_file_on(path, at, None)
    }

    fn drop_file_on(
        &mut self,
        path: &Path,
        at: fontelle_types::Sample,
        row: Option<usize>,
    ) -> Result<String, String> {
        let name = file_label(path);
        if !path.exists() {
            return Err(format!("{name} is not there"));
        }
        // By extension, which is the only thing a drop carries. Each kind is
        // asked whether it is *its* file rather than the extension being
        // matched here, so adding one is a variant and nothing else.
        // A vocal song — a UST, USTX, VSQX, MusicXML, or a MIDI file with
        // lyrics — is sung: before the MIDI import, which would take a
        // `.mid` with words as plain notes.
        if fontelle_vocal_files::is_vocal_song(path) {
            return self.import_vocal_file(path, at, row, None);
        }
        if fontelle_types::FolderKind::Midi.accepts(path) {
            return self.import_midi_file(path, None);
        }
        if fontelle_types::FolderKind::Scores.accepts(path) {
            return self.import_score_file(path);
        }
        if fontelle_types::FolderKind::Audio.accepts(path) {
            // **Where it was dropped.** A clip is a stretch of song, so the
            // bar you let go over is the bar it starts on and the row you
            // let go over is its row; every other kind here has no position
            // to be given. No row at all is the middle of the screen.
            let landing = match row {
                Some(row) => self.landing_for(row),
                None => Landing::Arrival,
            };
            return self
                .import_audio_at(path, at.max(0), None, landing)
                .map(|name| format!("Imported \u{201c}{name}\u{201d}"));
        }
        if crate::bank::is_soundfont(path) {
            // Not an import into the song: a soundfont is an *instrument*, so
            // dropping one puts it on the selected channel the way clicking
            // one in the browser does.
            self.presets = fontelle_assets::list_presets(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            self.open_file = Some(path.to_path_buf());
            self.touch();
            self.set_channel_instrument(0)?;
            return Ok(format!("Loaded \u{201c}{name}\u{201d}"));
        }
        Err(format!(
            "{name} is not something Fontelle can open \u{2014} it reads .wav, .flac, .mp3, \
             .ogg, .mid, .fsc, .sf2, and the vocal songs .ust, .ustx, .vsqx and .musicxml"
        ))
    }

    fn record_mode(&self) -> fontelle_ui::transport::RecordMode {
        self.record_mode
    }

    fn set_record_mode(&mut self, mode: fontelle_ui::transport::RecordMode) {
        self.record_mode = mode;
        self.touch();
    }

    fn audio_inputs(&self) -> Vec<String> {
        // Asked of the host every time rather than cached: a microphone
        // plugged in while the window is open should appear in the menu, and
        // enumerating a handful of devices costs nothing beside opening one.
        let mut names = fontelle_engine::AudioDevice::default_host().input_names();
        // The list is filtered by **asking each device whether it will open**,
        // which is the right question and has one blind spot now that a stream
        // stays open for monitoring: a backend that hands out capture
        // exclusively refuses the probe for the device this program is already
        // holding, and the one input that is definitely working would be the
        // one missing from its own menu.
        if let Some((_, open)) = &self.input_open
            && !names.iter().any(|name| name == open)
        {
            names.insert(0, open.clone());
        }
        names
    }

    fn track_input(&self, strip: usize) -> Option<String> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        self.project.mixer.tracks.get(id)?.input.clone()
    }

    fn set_track_input(&mut self, strip: usize, input: Option<String>) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetTrackInput::new(id, input)));
        self.let_go();
        // Choosing an input is what opens the microphone and what puts the
        // monitor node on that strip — not pressing record. See
        // `sync_audio_input`.
        self.sync_audio_input();
    }

    /// Starts **keeping** what the input delivers.
    ///
    /// The stream itself is opened by `sync_audio_input` the moment a track
    /// names an input, because that is what monitoring is; this is the half
    /// that says a take is being recorded, and it is why arming does not have
    /// to reopen a device that is already running.
    fn open_audio_input(&mut self) -> Result<String, String> {
        self.sync_audio_input();
        let Some(name) = self.audio_input_wanted() else {
            return Err(
                "no track has an input \u{2014} click a strip's input button and choose one".into(),
            );
        };
        if self.input.is_none() {
            // Read rather than taken: the memo is what stops a dead device
            // being retried on every frame, and clearing it here would make
            // pressing record the thing that started that.
            return Err(match &self.input_failed {
                Some(_) => format!("could not open \u{201c}{name}\u{201d}"),
                None => format!("\u{201c}{name}\u{201d} is not open"),
            });
        }
        if !self.capturing {
            // Whatever arrived before record was pressed belongs to nobody:
            // the stream has been running for as long as the input has been
            // chosen, so the ring is holding however long ago that was.
            // Drained while `capturing` is still false, which is what makes
            // this a discard rather than a very long take.
            self.pump();
            self.input_take.clear();
            self.capturing = true;
        }
        Ok(name)
    }

    /// Stops keeping it. The stream stays open if a track still names an
    /// input, because you go on hearing yourself after a take ends.
    fn close_audio_input(&mut self) {
        self.capturing = false;
        self.input_take.clear();
    }

    fn discard_audio_take(&mut self) {
        // The ring first: what is in it is the count-in bar, and leaving it
        // there would put a woodblock at the front of the take.
        self.pump();
        self.input_take.clear();
    }

    fn samples_per_beat(&self) -> fontelle_types::Sample {
        i64::from(crate::beat_samples(&self.project))
    }

    fn keep_audio_take(
        &mut self,
        at: fontelle_types::Sample,
        end_sample: fontelle_types::Sample,
    ) -> Result<usize, String> {
        let kept = Session::keep_audio_take(self, at, end_sample);
        if matches!(kept, Ok(n) if n > 0) {
            self.reached(crate::install_ping::Milestone::AudioRecorded);
            self.used(crate::install_ping::Feature::Recording);
        }
        kept
    }

    fn audio_clip(&self, clip: ClipId) -> Option<fontelle_types::AudioClipData> {
        match &self.project.clips.get(clip)?.source {
            ClipSource::Audio(data) => {
                let mut data = data.clone();
                // Where it is heard: in lane-style that is its lane's track,
                // whatever the clip itself last named.
                if self.lane_style() {
                    data.mixer_track = self.project.clip_route(clip);
                }
                Some(data)
            }
            _ => None,
        }
    }

    fn audio_clip_rate(&self, clip: ClipId) -> u32 {
        // Off the clip, which carries it — see `AudioClipData::sample_rate`.
        // It used to be looked up in the audio store, which meant a clip whose
        // file had not been decoded yet read as "no rate" and showed its fades
        // in nothing.
        match self.project.clips.get(clip).map(|c| &c.source) {
            Some(ClipSource::Audio(data)) => data.sample_rate,
            _ => 0,
        }
    }

    fn set_audio_clip(&mut self, clip: ClipId, data: fontelle_types::AudioClipData) {
        let data = self.audio_clip_as_set(clip, data);
        self.run(Box::new(fontelle_model::SetAudioClip::new(clip, data)));
    }

    /// One command for the lot, so a drag over a selection is one undo — see
    /// `fontelle_model::SetAudioClips`.
    fn set_audio_clips(&mut self, items: Vec<(ClipId, fontelle_types::AudioClipData)>) {
        let items = items
            .into_iter()
            .map(|(clip, data)| (clip, self.audio_clip_as_set(clip, data)))
            .collect();
        self.run(Box::new(fontelle_model::SetAudioClips::new(items)));
    }

    fn keymap_overrides(&self) -> Vec<(String, String)> {
        self.settings
            .keybinds
            .iter()
            .map(|(id, chords)| (id.clone(), chords.clone()))
            .collect()
    }

    fn set_keymap_overrides(&mut self, overrides: Vec<(String, String)>) {
        self.settings.keybinds = overrides.into_iter().collect();
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn roll_tool_settings(&self) -> Option<String> {
        self.settings.roll_tools.clone()
    }

    fn set_roll_tool_settings(&mut self, json: String) {
        if self.settings.roll_tools.as_deref() == Some(json.as_str()) {
            return;
        }
        self.settings.roll_tools = Some(json);
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    fn recovery_offer(&self) -> Option<String> {
        Session::recovery_offer(self)
    }

    fn recover(&mut self) -> Result<(), String> {
        Session::recover(self)
    }

    fn reveal_logs_dir(&mut self) -> Result<(), String> {
        let dir = crate::logs::current()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(crate::logs::default_dir)
            .ok_or_else(|| "Fontelle has no data folder to keep logs in".to_string())?;
        crate::desktop::reveal(&dir)
    }

    fn reveal_config_dir(&mut self) {
        let dir = self
            .settings_path
            .as_deref()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let Some(dir) = dir else {
            self.message = Some("there is no home directory to keep settings in".to_string());
            return;
        };
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
    }

    fn choose_projects_dir(&mut self) {
        // One projects folder, not a list: "where do my projects live" has one
        // answer, unlike a soundfont bank, which is genuinely several places.
        match crate::desktop::choose_folder("Projects folder", self.projects.dir()) {
            Ok(Some(dir)) => self.set_projects_dir(Some(dir)),
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
    }

    fn reveal_projects_dir(&mut self) {
        let Some(dir) = self.projects.dir().map(Path::to_path_buf) else {
            self.message =
                Some("no projects folder yet \u{2014} \"Change...\" picks one".to_string());
            return;
        };
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
        // The folder may have grown a project while the file manager was open.
        self.projects.rescan();
        self.touch();
    }

    /// One short line naming the bank folder.
    ///
    /// **Short is a requirement, not a preference.** The browser is 248 pixels
    /// wide, and the first version of this said "no .sf2 files yet — put them
    /// in /home/…" and ran off the end of the panel at exactly the word that
    /// mattered. The path is elided from the left, because the end of a path is
    /// the half that says where you are.
    fn library_count(&self) -> usize {
        self.bank.entries().len()
    }

    fn note_open_insert(&mut self, insert: Option<(usize, usize)>) {
        self.open_insert = insert;
    }

    fn preset_status(&self) -> String {
        self.preset_tab_status()
    }

    fn reveal_preset_dir(&mut self) {
        match self.preset_bank.user_dir() {
            Some(dir) => {
                // The folder may not be there yet — nobody has saved a preset
                // — and a file manager opened on nothing says nothing. Made
                // first, which is also INVARIANT 10's line: this is Fontelle's
                // own data directory.
                if let Err(e) = std::fs::create_dir_all(dir) {
                    self.message = Some(format!("could not make the preset folder: {e}"));
                    return;
                }
                let dir = dir.to_path_buf();
                if let Err(e) = crate::desktop::reveal(&dir) {
                    self.message = Some(e);
                }
                // Whatever was dropped in while the file manager was open is
                // picked up next time the panel is looked at.
                self.preset_bank.rescan();
                self.touch();
            }
            None => self.message = Some("there is no preset folder set".to_string()),
        }
    }

    fn choose_preset_dir(&mut self) {
        let start = self.preset_bank.user_dir().map(|dir| dir.to_path_buf());
        match crate::desktop::choose_folder("Preset folder", start.as_deref()) {
            Ok(Some(dir)) => {
                self.settings.preset_dir = Some(dir);
                self.preset_bank
                    .set_user_dir(self.settings.user_preset_dir());
                if let Err(e) = self.save_settings() {
                    self.message = Some(format!("could not write settings: {e}"));
                }
                self.touch();
            }
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
    }

    fn library_status(&self) -> String {
        let folders = self.bank.dirs();
        if folders.is_empty() {
            return "no soundfont folder set".to_string();
        }
        // While searching, say what is being searched — the whole collection,
        // which is the thing that is surprising about it.
        if !self.query.trim().is_empty() {
            let files = self.bank.search(&self.query).len();
            // The sounds *inside* the soundfonts, which is the half of the
            // answer a file-name search cannot give: nothing is called `tuba`
            // and four soundfonts have one in them.
            let sounds = self
                .preset_rows()
                .iter()
                .filter(|row| matches!(row, PresetRow::Preset { .. }))
                .count();
            if self.preset_index.running() {
                return format!(
                    "reading the collection\u{2026} {} of {} soundfonts",
                    self.preset_index.scanned, self.preset_index.total
                );
            }
            let query = self.query.trim();
            return match (files, sounds) {
                (0, 0) => format!("nothing matching \u{201c}{query}\u{201d}"),
                (0, n) => format!("{n} sounds matching \u{201c}{query}\u{201d}"),
                (1, 0) => "1 match in the whole collection".to_string(),
                (f, 0) => format!("{f} matches in the whole collection"),
                (f, n) => format!("{f} soundfonts and {n} sounds matching \u{201c}{query}\u{201d}"),
            };
        }
        // Otherwise say **where you are**, which is the question a browser you
        // can walk into raises and the flat list never did.
        let Some(at) = self.bank.at() else {
            return match folders.len() {
                1 => crate::desktop::elide_path(&folders[0], 2),
                n => format!("{n} soundfont folders"),
            };
        };
        let here = crate::desktop::elide_path(at, 2);
        match folders.len() {
            1 => here,
            n => format!("{here} \u{2014} 1 of {n} folders"),
        }
    }

    fn rescan_library(&mut self) {
        self.bank.rescan();
        self.touch();
    }

    fn reveal_library_dir(&mut self) {
        let Some(dir) = self.bank.dirs().first().cloned() else {
            self.message = Some("no soundfont folder is configured".to_string());
            return;
        };
        if let Err(e) = crate::desktop::reveal(&dir) {
            self.message = Some(e);
        }
        // Whatever was dropped in while the file manager was open is picked up
        // the next time the panel is looked at — which is very often the point
        // of having opened it.
        self.bank.rescan();
        self.touch();
    }

    fn choose_library_dir(&mut self, add: bool) {
        let start = self.bank.dirs().first().cloned();
        match crate::desktop::choose_folder("Soundfont folder", start.as_deref()) {
            Ok(Some(dir)) => {
                self.set_library_dirs(vec![dir], add);
                self.message = Some(match self.bank.entries().len() {
                    0 => "no .sf2 files in there".to_string(),
                    n => format!("found {n} soundfont(s)"),
                });
            }
            // A cancel is not an event.
            Ok(None) => {}
            Err(e) => self.message = Some(e),
        }
    }

    fn take_message(&mut self) -> Option<String> {
        self.message.take()
    }

    fn audition_on(&mut self, key: u8, velocity: u8, pan: i8) {
        self.reached(crate::install_ping::Milestone::NotePlayed);
        if !self.previewing {
            self.used_by_the_selected_instrument();
        }
        let target = self.audition_target();
        // A note-on the window never ended is not kept for ever.
        if self.live_aims.len() >= 256 {
            self.live_aims.remove(0);
        }
        self.live_aims.push((key, target));
        self.send_live_to(
            target,
            EventPayload::NoteOn {
                key,
                velocity,
                pan,
                // Auditioning plays the *instrument*, not a note off the score,
                // so the four score-only properties are at their written defaults.
                fine_pitch: 0,
                release: 0,
                mod_x: 0,
                mod_y: 0,
                voice_context: AUDITION_VOICE_CONTEXT,
            },
        );
    }

    fn preview_preset(&mut self, preset: usize) -> Result<(), String> {
        // > *"i could see them inside of that folder but when i click one it
        // > says os error [No such file or directory (os error 2)]. that was
        // > testing with cardinal synth."*
        //
        // A row of the Presets tab is no soundfont's: hearing one is loading
        // it onto what it is for, as the preset bar does — one undo. A
        // plugin's own preset has no file at all, and this went on to read
        // its empty path as a soundfont.
        if self.browser_mode == fontelle_ui::canvas::BrowserMode::Presets {
            return self.install_bank_preset(preset);
        }
        // Which row was clicked, the same way `install_preset` reads it: a
        // search lists hits from the whole collection, so the row is not
        // always a preset of the open file.
        let (file, index) = match self.preset_rows().into_iter().nth(preset) {
            Some(PresetRow::Preset { file, index, .. }) => (file, index),
            Some(PresetRow::Group { .. }) => {
                return Err("that row is a heading, not a sound".to_string());
            }
            None => return Err("that preset is not in this soundfont".to_string()),
        };
        let patch = self
            .library
            .import_sf2(&file, index)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        // **Nothing is written to the document.** Hearing an instrument is not
        // choosing one, which is the whole of the report: the old answer to
        // "what does this sound like" was to put it on a channel.
        self.preview_patch = Some(patch);
        self.previewing = true;
        self.rebuild_graph();
        Ok(())
    }

    fn preview_import(&mut self, index: usize) -> Result<f64, String> {
        // The same row-to-path the drag and the sampler-import use, refusing a
        // folder the same way — dragging and previewing are both only offered
        // for files (`canvas::browser_row_carries`).
        let path = self.import_audio_row(index)?;
        // A file, loaded into the preview voice as a one-shot sampler — the same
        // voice a soundfont preview uses (`preview_preset`), so hearing a file
        // and hearing an instrument are one path. **Nothing is written to the
        // document**: a listen is not an import, which is the whole of the
        // report — *"instead of being like soundfonts where they preview on
        // select ... if i click one it should play that audio."*
        let (_name, patch, seconds) = self.sampler_patch(&path)?;
        self.preview_patch = Some(patch);
        self.previewing = true;
        self.rebuild_graph();
        // How long to hold the note, so the UI can play the whole file and let
        // it stop on its own rather than ringing a silent voice afterwards.
        Ok(seconds)
    }

    fn end_preview(&mut self) {
        // The instrument is left loaded — only the aim changes. Rebuilding the
        // graph to empty it would cost a rebuild on every click away from the
        // browser, and a silent node costs nothing.
        self.previewing = false;
        // The keyboard's aim too: it followed the listen (`publish_live_target`
        // reads `audition_target`, which the rebuild aimed at the preview
        // voice) and stayed there until the next rebuild, playing whatever
        // was last listened to.
        self.publish_live_target();
    }

    /// To the instrument the note started on.
    ///
    /// > *"editing notes on plugins like dexxed in the piano roll sometimes
    /// > triggers a bug where a note gets stuck playing infinitely"*
    ///
    /// Aimed afresh, a note-off went wherever the selection or a preview had
    /// moved the aim since its note-on, and the instrument that had the note
    /// kept it: with the song stopped nothing resets a live voice.
    fn audition_off(&mut self, key: u8) {
        let target = match self.live_aims.iter().rposition(|(k, _)| *k == key) {
            Some(index) => self.live_aims.remove(index).1,
            None => self.audition_target(),
        };
        self.send_live_to(
            target,
            EventPayload::NoteOff {
                key,
                voice_context: AUDITION_VOICE_CONTEXT,
            },
        );
    }

    // -------------------------------------------------- the instrument editor ---

    // --- the modulation matrix (`docs/flopsynth-plan.md` §8.4) ---

    fn mod_sources(&self) -> Vec<String> {
        Session::mod_sources(self)
    }

    fn routes_to(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Vec<fontelle_ui::document::RouteInfo> {
        Session::routes_to(self, address)
    }

    fn is_mod_destination(&self, address: &fontelle_types::ParamAddress) -> bool {
        Session::is_mod_destination(self, address)
    }

    fn modulation_marks(&self) -> Vec<fontelle_ui::document::ModMark> {
        Session::modulation_marks(self)
    }

    fn add_route(&mut self, source: usize, address: &fontelle_types::ParamAddress) {
        Session::add_route(self, source, address);
    }

    fn remove_route(&mut self, address: &fontelle_types::ParamAddress, index: usize) {
        Session::remove_route(self, address, index);
    }

    fn set_lfo_shape(&mut self, lfo: usize, shape: fontelle_types::LfoShape) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        let Some(slot) = patch.lfos.get_mut(lfo) else {
            return;
        };
        if slot.shape.as_ref() == Some(&shape) {
            return;
        }
        slot.shape = Some(shape);
        // Coalesced, like a knob drag: one undo for one drag of a point,
        // broken by the release's `end_gesture`.
        self.store_patch(channel, patch);
    }

    fn lfo_wave_shape(&self, lfo: usize) -> Option<fontelle_types::LfoShape> {
        let patch = self.matrix_patch()?;
        let slot = patch.lfos.get(lfo)?;
        Some(fontelle_types::LfoShape::from_wave(
            slot.wave,
            fontelle_core::patch_params::DRAWN_POINTS,
        ))
    }

    fn set_route_source(&mut self, row: usize, source: usize) {
        self.edit_route(row, |patch, route| {
            let (source, _) = fontelle_core::flopsynth::sources(patch)
                .into_iter()
                .nth(source)?;
            route.source = source;
            Some(())
        });
    }

    fn set_route_destination(&mut self, row: usize, destination: usize) {
        self.edit_route(row, |patch, route| {
            let (dest, _) = fontelle_core::flopsynth::destinations(patch)
                .into_iter()
                .nth(destination)?;
            route.destination = dest;
            Some(())
        });
    }

    fn set_route_via(&mut self, row: usize, via: Option<usize>) {
        self.edit_route(row, |patch, route| {
            route.via = match via {
                None => None,
                Some(index) => Some(
                    fontelle_core::flopsynth::sources(patch)
                        .into_iter()
                        .nth(index)?
                        .0,
                ),
            };
            Some(())
        });
    }

    fn set_route_curve(&mut self, row: usize, curve: usize) {
        self.edit_route(row, |_, route| {
            route.curve = crate::flopsynth::CURVES.get(curve)?.0;
            Some(())
        });
    }

    fn set_route_invert(&mut self, row: usize, invert: bool) {
        self.edit_route(row, |_, route| {
            route.invert = invert;
            Some(())
        });
    }

    fn set_route_bypass(&mut self, row: usize, bypass: bool) {
        self.edit_route(row, |_, route| {
            route.bypass = bypass;
            Some(())
        });
    }

    fn remove_route_row(&mut self, row: usize) {
        self.edit_matrix(|_, routes| {
            if row >= routes.len() {
                return false;
            }
            routes.remove(row);
            true
        });
    }

    fn add_route_row(&mut self) {
        self.edit_matrix(|patch, routes| {
            // From the first LFO to the first filter's cutoff — the route
            // most patches have, and one that is heard at once — or to the
            // first destination there is, for a patch with no filter.
            let sources = fontelle_core::flopsynth::sources(patch);
            let destinations = fontelle_core::flopsynth::destinations(patch);
            let source = sources
                .iter()
                .find(|(s, _)| matches!(s, fontelle_core::ModSource::Lfo(_)))
                .or(sources.first())
                .map(|(s, _)| *s);
            let destination = destinations
                .iter()
                .find(|(d, _)| matches!(d, fontelle_core::ModDest::FilterCutoff(0)))
                .or(destinations.first())
                .map(|(d, _)| *d);
            let (Some(source), Some(destination)) = (source, destination) else {
                return false;
            };
            routes.push(fontelle_core::ModRoute {
                source,
                destination,
                depth: NEW_ROUTE_DEPTH,
                curve: fontelle_core::Curve::Linear,
                via: None,
                invert: false,
                bypass: false,
            });
            true
        });
    }

    fn move_route(&mut self, row: usize, to: usize) {
        self.edit_matrix(|_, routes| {
            if row >= routes.len() || to == row || to == row + 1 {
                return false;
            }
            let route = routes.remove(row);
            // Before the row that was at `to`, which slid up one if it was
            // past the one taken out; last for `to` past the end.
            let at = if to > row { to - 1 } else { to }.min(routes.len());
            routes.insert(at, route);
            true
        });
    }

    fn sort_routes(&mut self, by: fontelle_ui::document::RouteSort) {
        self.edit_matrix(|patch, routes| {
            let before = routes.clone();
            match by {
                fontelle_ui::document::RouteSort::Source => {
                    let order = fontelle_core::flopsynth::sources(patch);
                    routes.sort_by_key(|route| {
                        order
                            .iter()
                            .position(|(s, _)| *s == route.source)
                            .unwrap_or(usize::MAX)
                    });
                }
                fontelle_ui::document::RouteSort::Destination => {
                    let order = fontelle_core::flopsynth::destinations(patch);
                    routes.sort_by_key(|route| {
                        order
                            .iter()
                            .position(|(d, _)| *d == route.destination)
                            .unwrap_or(usize::MAX)
                    });
                }
            }
            *routes != before
        });
    }

    // --- the preset system (`docs/flopsynth-plan.md` §P) ---
    //
    // Thin overrides onto the inherent methods below, which are where the work
    // is: the window reaches them through the trait, and the app's own tests
    // reach them directly.

    fn preset_bar(
        &self,
        device: fontelle_ui::canvas::PresetDevice,
    ) -> fontelle_ui::canvas::PresetBarView {
        Session::preset_bar(self, device)
    }

    fn preset_choices(
        &self,
        device: fontelle_ui::canvas::PresetDevice,
    ) -> Vec<fontelle_ui::canvas::PresetChoice> {
        Session::preset_choices(self, device)
    }

    fn preset_categories(&self, device: fontelle_ui::canvas::PresetDevice) -> Vec<String> {
        Session::preset_categories(self, device)
    }

    fn apply_preset(&mut self, device: fontelle_ui::canvas::PresetDevice, index: usize) {
        Session::apply_preset(self, device, index);
    }

    fn audition_preset(
        &mut self,
        device: fontelle_ui::canvas::PresetDevice,
        index: usize,
    ) -> Result<(), String> {
        let kind = self
            .preset_device(device)
            .ok_or("there is no device here to hear a preset on")?;
        let entry = self
            .preset_bank
            .for_device(&kind)
            .into_iter()
            .nth(index)
            .ok_or("that preset is not in the bank")?
            .clone();
        let preset = self.preset_bank.load(&entry)?;
        let fontelle_types::PresetPayload::Patch(data) = preset.payload else {
            return Err(format!("{} is not an instrument", preset.name));
        };
        let loaded = fontelle_core::Patch::from_data(&data, |file| self.library.resolve(file))
            .map_err(|e| format!("{}: {e}", preset.name))?;
        // The soundfont browser's path (`preview_preset`): the patch goes
        // into the spare sampler and the live path is aimed at it. **Nothing
        // is written to the document.**
        self.preview_patch = Some(loaded.patch);
        self.previewing = true;
        self.rebuild_graph();
        Ok(())
    }

    fn live_input_notice(&mut self) -> Option<String> {
        let (count, why) = self.live_keys.as_ref()?.ignored()?;
        if count == self.ignored_notes_said {
            return None;
        }
        self.ignored_notes_said = count;
        let input = &self.settings.midi_input;
        // Short, for a toast's width: which setting, its value, and where.
        Some(match why {
            fontelle_midi::Ignored::Channel(channel) => format!(
                "channel {} note ignored \u{2014} MIDI channel filter is {} (Settings)",
                u32::from(channel) + 1,
                input
                    .channel_filter
                    .map_or("all".to_string(), |c| c.to_string())
            ),
        })
    }

    fn export_pack(&mut self, device: fontelle_ui::canvas::PresetDevice) -> Result<String, String> {
        Session::export_pack(self, device)
    }

    fn import_pack(&mut self) -> Result<String, String> {
        Session::import_pack(self)
    }

    fn ab_slot(&self) -> usize {
        self.selected_channel_id()
            .and_then(|id| self.project.channels.get(id))
            .map_or(0, |channel| usize::from(channel.ab.on_b))
    }

    fn ab_switch(&mut self) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        if self.selected_patch().is_none() {
            return;
        }
        self.let_go();
        self.run(Box::new(fontelle_model::SwitchChannelAb::new(channel)));
        self.let_go();
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
    }

    fn ab_copy(&mut self) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        if self.selected_patch().is_none() {
            return;
        }
        self.let_go();
        self.run(Box::new(fontelle_model::CopyChannelAb::new(channel)));
        self.let_go();
    }

    fn init_patch(&mut self) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let init = fontelle_core::flopsynth::flopsynth_init();
        let data = match init.to_data(self.library.provenance()) {
            Ok(data) => data,
            Err(e) => {
                self.message = Some(e.to_string());
                return;
            }
        };
        // The patch and the name in one entry: the Init patch came from no
        // preset, so the bar says so rather than "Grand Piano*".
        self.let_go();
        self.run(Box::new(fontelle_model::Compound::new(
            "Init",
            vec![
                Box::new(fontelle_model::SetChannelKind::new(
                    channel,
                    fontelle_types::InstrumentKind::Flopsynth,
                )),
                Box::new(fontelle_model::SetChannelPatch::new(channel, Some(data))),
                Box::new(fontelle_model::SetPresetRef::new(
                    fontelle_model::PresetTarget::Channel(channel),
                    None,
                )),
                // And the rack row's name, the way a load renames it: a row
                // still called "Grand Piano" over the Init patch is a lie.
                Box::new(fontelle_model::RenameChannel::new(
                    channel,
                    "Init".to_string(),
                )),
            ],
        )));
        self.let_go();
        self.channel_presets.remove(&channel);
        self.patch_cache = None;
        self.rebuild_graph();
        self.touch();
    }

    fn randomise_patch(&mut self, amount: f32) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.selected_patch() else {
            return;
        };
        if !fontelle_core::flopsynth::is_flopsynth(&patch) {
            return;
        }
        // The window's own catalogue says which controls are continuous —
        // the knobs — and the Voice card is skipped: the output level and
        // the voice count are the instrument's plumbing, not its sound.
        let view = crate::instrument::describe_flopsynth("", &patch, 0.0, 0.0);
        let mut seed = self.random_seed();
        for param in view.groups.iter().flat_map(|group| group.params.iter()) {
            let address = param.address.as_str();
            // Nor the tuning: a layer a fifth up is a different instrument,
            // not a variation of this one. Unison detune stays in play.
            let tuning = address.ends_with("/semitones")
                || address.ends_with("/tune")
                || address.ends_with("/octave");
            if param.kind != fontelle_ui::canvas::ParamKind::Knob
                || !address.starts_with("patch/")
                || address.starts_with("patch/voice/")
                || tuning
            {
                continue;
            }
            // xorshift64*: a coin nobody has to seed, good enough to move a
            // knob by.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let unit = (seed >> 11) as f32 / (1u64 << 53) as f32;
            let value = (param.value + amount * (unit * 2.0 - 1.0)).clamp(0.0, 1.0);
            fontelle_core::patch_params::set(&mut patch, address, value);
        }
        self.random_state = seed;
        self.store_patch_structural(channel, patch);
        self.touch();
    }

    fn preset_thumbnail(
        &self,
        device: fontelle_ui::canvas::PresetDevice,
        index: usize,
    ) -> Option<fontelle_ui::canvas::PresetThumbnail> {
        let kind = self.preset_device(device)?;
        let entry = self.preset_bank.for_device(&kind).into_iter().nth(index)?;
        self.pump_previews();
        self.thumbnail_of(&entry.name)
    }

    fn preset_sounds_like(
        &self,
        device: fontelle_ui::canvas::PresetDevice,
        index: usize,
    ) -> Vec<String> {
        let Some(kind) = self.preset_device(device) else {
            return Vec::new();
        };
        let Some(entry) = self.preset_bank.for_device(&kind).into_iter().nth(index) else {
            return Vec::new();
        };
        self.pump_previews();
        self.preview_index.borrow().sounds_like(&entry.name, 5)
    }

    fn step_preset(&mut self, device: fontelle_ui::canvas::PresetDevice, delta: i32) {
        Session::step_preset(self, device, delta);
    }

    fn save_preset(&mut self, device: fontelle_ui::canvas::PresetDevice) {
        Session::save_preset(self, device);
    }

    fn save_preset_as(
        &mut self,
        device: fontelle_ui::canvas::PresetDevice,
        name: &str,
        category: &str,
    ) {
        Session::save_preset_as(self, device, name, category);
    }

    fn toggle_preset_favorite(&mut self, device: fontelle_ui::canvas::PresetDevice) {
        Session::toggle_preset_favorite(self, device);
    }

    fn toggle_preset_star(&mut self, device: fontelle_ui::canvas::PresetDevice, index: usize) {
        Session::toggle_preset_star(self, device, index);
    }

    fn patch_effect_kinds(&self) -> Vec<fontelle_types::EffectKind> {
        fontelle_core::flopsynth::PATCH_FX_KINDS.to_vec()
    }

    fn add_patch_effect(&mut self, kind: fontelle_types::EffectKind) {
        Session::add_patch_effect(self, kind);
    }

    fn remove_patch_effect(&mut self, index: usize) {
        Session::remove_patch_effect(self, index);
    }

    fn move_patch_effect(&mut self, from: usize, to: usize) {
        Session::move_patch_effect(self, from, to);
    }

    fn flopsynth_scale(&self) -> f32 {
        Session::flopsynth_scale(self)
    }

    fn set_flopsynth_scale(&mut self, scale: f32) {
        Session::set_flopsynth_scale(self, scale);
    }

    fn instrument_param_preset_value(&self, address: &fontelle_types::ParamAddress) -> Option<f32> {
        Session::instrument_param_preset_value(self, address)
    }

    fn mod_source_values(&self) -> Vec<f32> {
        Session::mod_source_values(self)
    }

    fn macro_sources(&self) -> Vec<usize> {
        match self.matrix_patch() {
            Some(patch) => fontelle_core::flopsynth::sources(&patch)
                .iter()
                .enumerate()
                .filter(|(_, (source, _))| matches!(source, fontelle_core::ModSource::Macro(_)))
                .map(|(index, _)| index)
                .collect(),
            None => Vec::new(),
        }
    }

    fn instrument_param_default_value(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Option<f32> {
        Session::instrument_param_default_value(self, address)
    }

    fn instrument_param_from_text(
        &self,
        address: &fontelle_types::ParamAddress,
        text: &str,
    ) -> Option<f32> {
        Session::instrument_param_from_text(self, address, text)
    }

    fn automated_param(
        &self,
        address: &fontelle_types::ParamAddress,
        tick: fontelle_types::Tick,
    ) -> Option<(f32, String)> {
        Session::automated_param(self, address, tick)
    }

    fn automated_audio_clip(
        &self,
        clip: ClipId,
        tick: Tick,
    ) -> Option<fontelle_types::AudioClipData> {
        let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
            return None;
        };
        let mut data = data.clone();
        fontelle_model::clip_knobs_at(&self.project, clip, tick, &mut data).then_some(data)
    }

    fn automated_mixer(&self, strip: usize, tick: Tick) -> (Option<f32>, Option<f32>) {
        use fontelle_types::ParamTarget;
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return (None, None);
        };
        let gain = fontelle_model::automation_at(
            &self.project,
            &ParamTarget::TrackGain(id).address(),
            tick,
        )
        .map(|v| {
            let span = fontelle_engine::GAIN_MAX_DB - fontelle_engine::GAIN_MIN_DB;
            fontelle_engine::GAIN_MIN_DB + (v as f32).clamp(0.0, 1.0) * span
        });
        let pan = fontelle_model::automation_at(
            &self.project,
            &ParamTarget::TrackPan(id).address(),
            tick,
        )
        .map(|v| (v as f32).clamp(0.0, 1.0) * 2.0 - 1.0);
        (gain, pan)
    }

    fn insert_param_from_text(
        &self,
        strip: usize,
        slot: usize,
        param: &str,
        text: &str,
    ) -> Option<f32> {
        let config = self.insert_config(strip, slot)?;
        // The panel hands back a full address; the spec is named by the id
        // inside it.
        let id = match fontelle_types::ParamTarget::parse(&fontelle_types::ParamAddress::new(param))
        {
            Some(fontelle_types::ParamTarget::Insert { param, .. }) => param,
            _ => param.to_string(),
        };
        let spec = config.specs().iter().find(|spec| spec.id == id)?;
        let text = text.trim();
        // A stepped knob's positions by name: "phone", "off".
        if let Some(at) = spec
            .positions
            .iter()
            .position(|name| name.eq_ignore_ascii_case(text))
        {
            return Some(spec.normalise(spec.min + at as f32));
        }
        let typed = fontelle_ui::canvas::parse_typed(text)?;
        use fontelle_types::Unit;
        let plain = match (spec.unit, typed.unit.as_str()) {
            // "37%" on a percent knob is 37; on anything else, that share of
            // the knob's travel.
            (Unit::Percent, "%") => typed.value * 100.0,
            (_, "%") => return Some(typed.value.clamp(0.0, 1.0)),
            (Unit::Milliseconds, "s") => typed.value * 1000.0,
            (Unit::Seconds, "ms") => typed.value / 1000.0,
            (Unit::Switch, _) => {
                if typed.value >= 0.5 {
                    spec.max
                } else {
                    spec.min
                }
            }
            _ => typed.value,
        };
        Some(spec.normalise(spec.clamp(plain)))
    }

    fn instrument(&self) -> Option<InstrumentView> {
        let channel_id = self.selected_channel_id()?;
        let channel = self.project.channels.get(channel_id)?;
        // A vocal track's instrument is its singer's panel: the voice, the
        // expression a note without its own gets, the bank's settings and
        // the output (`crate::singer_panel`) — never blank.
        if channel.instrument == Some(fontelle_types::InstrumentKind::Vocal) {
            let (_, mut view) = self.vocal.panel(&self.project, channel_id)?;
            let automated = fontelle_model::automated_targets(&self.project);
            view.mark_automated(|address| automated.contains(address));
            return Some(view);
        }
        // A channel playing a plugin draws the plugin's own parameters. The
        // panel is the same panel — see `instrument::describe_plugin`.
        if channel.instrument == Some(fontelle_types::InstrumentKind::Plugin) {
            let slot = crate::PluginSlot::Channel(channel_id);
            let title = channel
                .plugin
                .as_ref()
                .map_or_else(|| channel.name.clone(), |state| state.name.clone());
            let mut view = crate::instrument::describe_plugin(
                &title,
                self.plugins.params(slot),
                |id| self.plugins.value(slot, id),
                |id| fontelle_types::ParamAddress::new(crate::plugins::param_address(id)),
                |id, _| self.plugins.display(slot, id).map(str::to_string),
            );
            // The channel's own level and placement, above the plugin's
            // knobs: they belong to the channel whatever is playing on it.
            view.groups.insert(
                0,
                crate::instrument::channel_group(channel.gain_db, channel.pan),
            );
            let automated = fontelle_model::automated_targets(&self.project);
            view.mark_automated(|address| automated.contains(address));
            return Some(view);
        }
        let patch = self.selected_patch()?;
        // **The channel's own level and placement**, not its mixer track's.
        // Every channel goes to the master until somebody routes it somewhere
        // else, so a panel reading the track was every panel reading one
        // fader — see `Channel::gain_db`.
        let mut view =
            crate::instrument::describe(&channel.name, &patch, channel.gain_db, channel.pan);
        // The ring §12.2 asks for. Marked here rather than inside `describe`,
        // which knows about patches and not about clips — and marked from one
        // set rather than one question per knob, since answering it walks
        // every clip in the project.
        // Built once for the whole panel: `automated_targets` walks every
        // clip in the project, and a closure that called it per knob would
        // walk them forty-nine times for an EQ.
        let automated = fontelle_model::automated_targets(&self.project);
        view.mark_automated(|address| automated.contains(address));
        // The kits used to be a row of chips here, and are files now: the
        // preset bar in the window's header chooses them, the same bar over
        // every other device (`docs/flopsynth-plan.md` §P.9). The recipes
        // stayed put — `DrumKitStyle` is what `cargo xtask
        // export-factory-presets` runs — they simply no longer sit behind a
        // panel of their own.
        Some(view)
    }

    fn load_wavetable(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        Session::load_wavetable(self, layer, path)
    }

    fn edit_wavetable(
        &mut self,
        layer: usize,
        edit: fontelle_types::WavetableEdit,
    ) -> Result<(), String> {
        Session::edit_wavetable(self, layer, edit)
    }

    fn adopt_wavetable(&mut self, layer: usize) -> Result<(), String> {
        Session::adopt_wavetable(self, layer)
    }

    fn apply_wavetable_formula(&mut self, layer: usize, text: &str) -> Result<(), String> {
        Session::apply_wavetable_formula(self, layer, text)
    }

    fn wavetable_formula(&self, layer: usize) -> String {
        Session::wavetable_formula(self, layer)
    }

    fn export_wavetable(&mut self, layer: usize) -> Result<String, String> {
        Session::export_wavetable(self, layer)
    }

    fn load_sample(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        Session::load_sample(self, layer, path)
    }

    fn load_sound(&mut self, layer: usize, path: &Path) -> Result<String, String> {
        Session::load_sound(self, layer, path)
    }

    fn load_import_into_oscillator(
        &mut self,
        layer: usize,
        index: usize,
    ) -> Result<String, String> {
        let path = self.import_audio_row(index)?;
        Session::load_sound(self, layer, &path)
    }

    fn audio_sounds(&self) -> Vec<String> {
        // The bank's own recordings first — a real piano to layer without a
        // file to find — then the folder.
        fontelle_core::factory_samples::FactorySampleSet::ALL
            .iter()
            .map(|set| set.label().to_string())
            .chain(
                self.audio_sound_bank()
                    .entries()
                    .iter()
                    .map(|entry| entry.name.clone()),
            )
            .collect()
    }

    fn load_audio_sound_into_oscillator(
        &mut self,
        layer: usize,
        index: usize,
    ) -> Result<String, String> {
        let factory = fontelle_core::factory_samples::FactorySampleSet::ALL;
        if let Some(set) = factory.get(index) {
            return Session::load_factory_sample(self, layer, *set);
        }
        let path = self
            .audio_sound_bank()
            .entries()
            .get(index - factory.len())
            .map(|entry| entry.path.clone())
            .ok_or_else(|| "that sound is not in the folder any more".to_string())?;
        Session::load_sound(self, layer, &path)
    }

    fn flopsynth(
        &self,
        page: fontelle_ui::canvas::FlopsynthPage,
    ) -> Option<fontelle_ui::canvas::FlopsynthView> {
        self.flopsynth_showing(page, Default::default())
    }

    fn flopsynth_inspecting(
        &self,
        page: fontelle_ui::canvas::FlopsynthPage,
        inspector: Option<usize>,
    ) -> Option<fontelle_ui::canvas::FlopsynthView> {
        self.flopsynth_showing(
            page,
            fontelle_ui::canvas::FlopsynthShowing {
                inspector,
                fx_slot: None,
                wave_tool: Default::default(),
            },
        )
    }

    fn flopsynth_showing(
        &self,
        page: fontelle_ui::canvas::FlopsynthPage,
        showing: fontelle_ui::canvas::FlopsynthShowing,
    ) -> Option<fontelle_ui::canvas::FlopsynthView> {
        let channel_id = self.selected_channel_id()?;
        let channel = self.project.channels.get(channel_id)?;
        // A channel playing a plugin draws the plugin's own parameters, even
        // if its patch happens to still be a Flopsynth's.
        if channel.instrument == Some(fontelle_types::InstrumentKind::Plugin) {
            return None;
        }
        let patch = self.selected_patch()?;
        if !fontelle_core::flopsynth::is_flopsynth(&patch) {
            return None;
        }
        // The bank goes with the Presets page and no other — see `describe`.
        let bank = match page {
            fontelle_ui::canvas::FlopsynthPage::Presets => {
                self.preset_choices(fontelle_ui::canvas::PresetDevice::Instrument)
            }
            _ => Vec::new(),
        };
        let mut view = crate::flopsynth::describe(
            &channel.name,
            &patch,
            channel.gain_db,
            channel.pan,
            page,
            crate::flopsynth::Heard {
                voices: Session::voice_count(self),
                lfo_phases: Session::lfo_phases(self).to_vec(),
                fx_levels: Session::fx_levels(self).to_vec(),
            },
            bank,
            showing,
        );
        view.scale = self.flopsynth_scale();
        view.on_b = channel.ab.on_b;
        if page == fontelle_ui::canvas::FlopsynthPage::Presets {
            view.sounds_like = self.sounds_like_loaded();
            let bar = Session::preset_bar(self, fontelle_ui::canvas::PresetDevice::Instrument);
            view.thumbnail = bar.name.as_deref().and_then(|name| self.thumbnail_of(name));
        }
        // The ring §12.2 asks for. Built once for the whole window rather than
        // one question per knob, since answering it walks every clip.
        let automated = fontelle_model::automated_targets(&self.project);
        for card in &mut view.cards {
            for param in &mut card.group.params {
                param.automated = automated.contains(&param.address);
            }
        }
        Some(view)
    }

    fn clip_clipboard_len(&self) -> usize {
        self.clip_clipboard.len()
    }

    fn key_style(&self) -> fontelle_ui::canvas::KeyStyle {
        let named = self
            .channel_ids()
            .get(self.selected)
            .and_then(|id| self.project.channels.get(*id))
            .is_some_and(|channel| channel.named_keys);
        if named {
            fontelle_ui::canvas::KeyStyle::Names
        } else {
            fontelle_ui::canvas::KeyStyle::Piano
        }
    }

    fn song_key(&self) -> Option<fontelle_types::KeyScale> {
        self.project.key_at(self.open_clip_start())
    }

    fn key_at_bar(&self, bar: u32) -> Option<fontelle_types::KeyScale> {
        self.project.key_at_bar(bar)
    }

    fn key_changes_in_clip(&self) -> Vec<(Tick, Option<fontelle_types::KeyScale>)> {
        let Some(clip) = self.project.clips.get(self.clip) else {
            return Vec::new();
        };
        let meter = self.project.meter();
        self.project
            .key_changes
            .iter()
            .map(|change| {
                (
                    meter.tick_of_bar(change.bar) - clip.start,
                    change.key.clone(),
                )
            })
            .filter(|(at, _)| *at > 0 && *at < clip.length)
            .collect()
    }

    fn key_changes(&self) -> Vec<fontelle_types::KeyChange> {
        self.project.key_changes.clone()
    }

    fn put_key_change(&mut self, bar: u32, key: Option<fontelle_types::KeyScale>) {
        self.run(Box::new(fontelle_model::SetKeyChange::put(bar, key)));
        self.let_go();
        self.touch();
    }

    fn remove_key_change(&mut self, bar: u32) {
        self.run(Box::new(fontelle_model::SetKeyChange::remove(bar)));
        self.let_go();
        self.touch();
    }

    fn move_key_change(&mut self, from: u32, to: u32) {
        self.run(Box::new(fontelle_model::MoveKeyChange::new(from, to)));
        self.let_go();
        self.touch();
    }

    fn set_song_key(
        &mut self,
        key: Option<fontelle_types::KeyScale>,
        fitted: Vec<(fontelle_types::NoteId, u8)>,
        paths: Vec<(fontelle_types::NoteId, Vec<fontelle_model::PathPoint>)>,
    ) {
        let label = key.as_ref().map_or_else(
            || "No scale".to_string(),
            |key| format!("Scale: {}", key.label()),
        );
        // The key where the open clip is: the song's own, or the key change
        // it is under (board report #59) — a clip at bar 9 after a change at
        // bar 5 sets bar 5's key, not bar 1's.
        let governing = self.governing_key_bar();
        let mut parts: Vec<Box<dyn fontelle_model::Command>> = vec![if governing == 0 {
            Box::new(fontelle_model::SetKey::new(key))
        } else {
            Box::new(fontelle_model::SetKeyChange::put(governing, key))
        }];
        if !fitted.is_empty() {
            let (ids, keys) = fitted.into_iter().unzip();
            parts.push(Box::new(fontelle_model::SetNoteKeys::new(
                self.note_target(),
                ids,
                keys,
            )));
        }
        // Each sliding note's path, fitted where it lands — the same undo.
        let target = self.note_target();
        for (id, path) in paths {
            parts.push(Box::new(fontelle_model::SetNotePath::new(target, id, path)));
        }
        self.run(Box::new(fontelle_model::Compound::new(label, parts)));
        self.let_go();
        self.touch();
    }

    fn set_key_style(&mut self, style: fontelle_ui::canvas::KeyStyle) {
        let Some(id) = self.channel_ids().get(self.selected).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetFlag::new(
            fontelle_model::FlagTarget::ChannelNamedKeys(id),
            style == fontelle_ui::canvas::KeyStyle::Names,
        )));
        self.let_go();
        // The strip is a different width in the two views, so the grid beside
        // it moves: the window has to lay the panel out again, and it does
        // that when the revision moves.
        self.touch();
    }

    fn key_map(&self) -> fontelle_ui::document::KeyMap {
        // The preset's name, or the channel's (a soundfont channel is called
        // what it plays): the surest word on whether it is a kit.
        let channel = self
            .selected_channel_id()
            .and_then(|id| self.project.channels.get(id));
        let preset = channel.map(|c| {
            c.preset
                .as_ref()
                .map_or(c.name.as_str(), |p| p.name.as_str())
        });
        self.selected_patch()
            .map_or_else(fontelle_ui::document::KeyMap::unknown, |patch| {
                crate::key_map_for(&patch, &self.library, preset)
            })
    }

    fn soundfont_suite(&self) -> Option<fontelle_ui::document::SoundfontSuiteView> {
        let (_, patch) = self.suite_patch()?;
        let store = self.library.store();
        let mut view = crate::suite::view(
            &patch,
            &store,
            |id| self.library.name(id).map(str::to_string),
            &mut self.suite_pictures.borrow_mut(),
        );
        let automated = fontelle_model::automated_targets(&self.project);
        for layer in &mut view.layers {
            for knob in &mut layer.knobs {
                knob.automated = automated.contains(&knob.address);
            }
        }
        Some(view)
    }

    fn suite_edit(&mut self, edit: fontelle_ui::document::SuiteEdit) -> Result<(), String> {
        use fontelle_ui::document::SuiteEdit;
        let (channel_id, mut patch) = self
            .suite_patch()
            .ok_or_else(|| "this channel is not playing a soundfont".to_string())?;
        let import = |session: &mut Self, file: &Path, preset: usize| {
            let imported = session
                .library
                .import_sf2(file, preset)
                .map_err(|e| format!("{}: {e}", file.display()))?;
            let preset_name = fontelle_assets::list_presets(file)
                .ok()
                .and_then(|presets| presets.into_iter().find(|p| p.index == preset))
                .map(|p| p.name)
                .unwrap_or_default();
            Ok::<_, String>((imported, crate::suite::layer_name(file, &preset_name)))
        };
        match edit {
            SuiteEdit::AddLayer { file, preset } => {
                if patch.groups.len() >= fontelle_core::MAX_LAYER_GROUPS {
                    return Err(format!(
                        "An instrument holds {} layers at most",
                        fontelle_core::MAX_LAYER_GROUPS
                    ));
                }
                let (imported, name) = import(self, &file, preset)?;
                // The layer ids this channel's lanes name.
                let prefix = fontelle_types::ParamTarget::ChannelPatch {
                    channel: channel_id,
                    param: "patch/group[".to_string(),
                }
                .address();
                let named: Vec<u32> = fontelle_model::automated_targets(&self.project)
                    .iter()
                    .filter_map(|target| {
                        let rest = target.as_str().strip_prefix(prefix.as_str())?;
                        rest.split(']').next()?.parse().ok()
                    })
                    .collect();
                crate::suite::add_layer(&mut patch, imported, name, &named)?;
            }
            SuiteEdit::ReplaceLayer { id, file, preset } => {
                let (imported, name) = import(self, &file, preset)?;
                crate::suite::replace_layer(&mut patch, id, imported, name)?;
            }
            SuiteEdit::RemoveLayer { id } => crate::suite::remove_layer(&mut patch, id)?,
            SuiteEdit::MoveLayer { id, to } => crate::suite::move_layer(&mut patch, id, to)?,
        }
        self.used_by_the_selected_instrument();
        self.store_patch_structural(channel_id, patch);
        self.touch();
        Ok(())
    }

    fn suite_searching(&self) -> bool {
        self.preset_index.running()
    }

    fn suite_preset_rows(&mut self, query: &str) -> Vec<fontelle_ui::document::SuitePresetRow> {
        use fontelle_ui::document::SuitePresetRow;
        /// Enough to choose from; a search that matches more wants a word more.
        const MOST: usize = 300;
        let query = query.trim();
        if query.is_empty() {
            let mut fonts = self
                .suite_patch()
                .map(|(_, patch)| self.suite_fonts(&patch))
                .unwrap_or_default();
            if let Some(open) = &self.open_file
                && !fonts.contains(open)
            {
                fonts.push(open.clone());
            }
            return fonts
                .iter()
                .flat_map(|file| {
                    fontelle_assets::list_presets(file)
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |preset| SuitePresetRow {
                            label: crate::suite::layer_name(file, &preset.name),
                            file: file.clone(),
                            preset: preset.index,
                        })
                })
                .take(MOST)
                .collect();
        }
        // The whole collection, read once on a thread (the browser's own
        // search index) — asked for here when the browser never has been.
        if !self.preset_index.ready && !self.preset_index.running() {
            let files: Vec<PathBuf> = self
                .bank
                .entries()
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            self.preset_index.start(files);
        }
        let labels: Vec<String> = self
            .preset_index
            .hits
            .iter()
            .map(|hit| format!("{} {}", hit.file_name, hit.name))
            .collect();
        crate::bank::matches_names(&labels, query)
            .into_iter()
            .take(MOST)
            .map(|index| {
                let hit = &self.preset_index.hits[index];
                SuitePresetRow {
                    label: format!("{} — {}", hit.file_name, hit.name),
                    file: hit.file.clone(),
                    preset: hit.index,
                }
            })
            .collect()
    }

    fn set_instrument_param(&mut self, address: &fontelle_types::ParamAddress, value: f32) {
        let Some(channel_id) = self.selected_channel_id() else {
            return;
        };
        self.reached(crate::install_ping::Milestone::InstrumentEdited);
        self.used(crate::install_ping::Feature::InstrumentEditor);
        self.used_by_the_selected_instrument();
        // The two that live on the **channel** rather than in its patch. Not
        // on its mixer track: a track is a destination several channels may
        // share, and a panel that wrote to one was two channels' panels
        // turning the same fader. See `Channel::gain_db`.
        match address.as_str() {
            crate::instrument::MIXER_GAIN => {
                let db = crate::instrument::GAIN_MIN_DB
                    + value.clamp(0.0, 1.0)
                        * (crate::instrument::GAIN_MAX_DB - crate::instrument::GAIN_MIN_DB);
                self.run(Box::new(fontelle_model::SetNumber::new(
                    fontelle_model::NumberTarget::ChannelGainDb(channel_id),
                    f64::from(db),
                )));
                self.rebuild_graph();
                self.touch();
                return;
            }
            crate::instrument::MIXER_PAN => {
                self.run(Box::new(fontelle_model::SetNumber::new(
                    fontelle_model::NumberTarget::ChannelPan(channel_id),
                    f64::from(value.clamp(0.0, 1.0) * 2.0 - 1.0),
                )));
                self.rebuild_graph();
                self.touch();
                return;
            }
            _ => {}
        }

        // A control on a vocal track's instrument panel: the channel's
        // style, one command (a drag merges into one undo step), and the
        // phrases sung again from it.
        if address.as_str().starts_with("vocal/") {
            let Some(channel) = self.project.channels.get(channel_id) else {
                return;
            };
            if channel.instrument != Some(fontelle_types::InstrumentKind::Vocal) {
                return;
            }
            let voice = channel.vocal.clone();
            let caps = self.vocal.capabilities_of(voice.as_ref());
            let backend = voice.map(|v| v.engine).unwrap_or_default();
            let mut style = channel.vocal_style.clone();
            if !crate::singer_panel::set(&mut style, &caps, &backend, address.as_str(), value)
                || style == channel.vocal_style
            {
                return;
            }
            self.run(Box::new(fontelle_model::SetVocalStyle::new(
                channel_id, style,
            )));
            self.touch();
            return;
        }

        // A knob on a hosted plugin's panel. Written to the document as the
        // plugin's own plain value and to the running plugin at once, which is
        // the same two-halves shape a fader has: the command is for the file
        // and the undo, the live write is so a drag can be heard.
        if let Some(id) = crate::plugins::param_id(address.as_str())
            && self
                .project
                .channels
                .get(channel_id)
                .is_some_and(|c| c.instrument == Some(fontelle_types::InstrumentKind::Plugin))
        {
            let which = crate::PluginSlot::Channel(channel_id);
            let Some(plain) = self
                .plugins
                .plugin(which)
                .and_then(|plugin| plugin.param(id))
                .map(|param| param.plain(f64::from(value)))
            else {
                return;
            };
            self.plugins.set_param(which, id, plain);
            self.run(Box::new(fontelle_model::SetPluginParam::channel(
                channel_id, id, plain,
            )));
            self.touch();
            return;
        }

        let Some(mut patch) = self.selected_patch() else {
            return;
        };
        // A soundfont layer's knob on an instrument that has no layers yet
        // (#64): the first one is made — every zone, the patch's envelope —
        // and set, as one undo that takes the stack away again. Through the
        // rebuild, because the patch's shape changed.
        if address.as_str().starts_with("patch/group[")
            && patch.groups.is_empty()
            && let Some((_, mut stacked)) = self.suite_patch()
        {
            if crate::instrument::set(&mut stacked, address.as_str(), value) {
                self.store_patch_structural(channel_id, stacked);
                self.touch();
            }
            return;
        }
        // An address this build does not recognise changes nothing and is not
        // an error (INVARIANT 7): a project naming a parameter a later build
        // dropped has to open rather than refuse.
        if !crate::instrument::set(&mut patch, address.as_str(), value) {
            return;
        }
        // **The line §2.3 draws.** Almost every patch parameter can be applied
        // to a running sampler between one block and the next, so the document
        // is written quietly and the value goes on the live wire — which is
        // what lets a cutoff be swept under a held chord without the note
        // being cut. The exception is a layer's *table*: choosing one means
        // resolving it, and resolving one locks the wavetable bank and may
        // build half a megabyte, so it goes through `prepare` like every other
        // structural change. `Sampler::is_live_param` is the one place that
        // knows which is which.
        //
        // This is applied to **every** built-in instrument's panel, not only
        // Flopsynth's, because it is the patch that changed and not the synth.
        if fontelle_core::Sampler::is_live_param(address.as_str()) {
            self.store_patch_quiet(channel_id, patch);
            self.send_patch_param(channel_id, address, value);
            self.touch();
        } else {
            self.store_patch(channel_id, patch);
        }
    }

    // --- the mixer (TDD §13) ---

    fn mixer_strips(&self) -> Vec<MixerStrip> {
        let ids = self.mixer_track_ids();
        // Built once for the whole rack rather than per insert: it walks every
        // clip in the project, and asking it per slot would walk them again
        // for each one.
        let automated = fontelle_model::automated_targets(&self.project);
        ids.iter()
            .copied()
            .filter_map(|id| {
                let track = self.project.mixer.tracks.get(id)?;
                Some(MixerStrip {
                    name: track.name.clone(),
                    gain_db: track.gain_db,
                    pan: track.pan,
                    mute: track.mute,
                    solo: track.solo,
                    is_master: Some(id) == self.project.mixer.master,
                    color: track.color,
                    inserts: track
                        .inserts
                        .iter()
                        .enumerate()
                        .map(|(index, slot)| fontelle_ui::canvas::InsertInfo {
                            label: slot.label().to_string(),
                            bypassed: slot.bypassed,
                            // A hosted plugin has no dry/wet of ours: the
                            // blend belongs to `EffectNode`, and a plugin is
                            // not one. Fully wet, which is what it is.
                            mix: slot.config().map_or(1.0, |config| config.mix()),
                            mix_automated: automated.contains(
                                &fontelle_types::ParamTarget::Insert {
                                    track: id,
                                    slot: index,
                                    param: fontelle_types::MIX.into(),
                                }
                                .address(),
                            ),
                            // Asked of the scan, not of the rack: a plugin
                            // that is installed and has not been opened yet
                            // is not missing.
                            missing: slot.plugin.as_ref().is_some_and(|state| {
                                self.plugins.scan().find(&state.key).is_none()
                            }),
                        })
                        .collect(),
                    sends: track
                        .sends
                        .iter()
                        .map(|send| {
                            // A send at a track that is not in the list can
                            // only be a document that got past the commands,
                            // and the panel says so rather than pointing at
                            // whichever strip happens to be first.
                            let target = ids.iter().position(|id| *id == send.target);
                            fontelle_ui::document::SendInfo {
                                target: target.unwrap_or(usize::MAX),
                                target_name: target
                                    .and_then(|index| ids.get(index))
                                    .and_then(|id| self.project.mixer.tracks.get(*id))
                                    .map(|track| track.name.clone())
                                    .unwrap_or_else(|| "\u{2014}".to_string()),
                                level_db: send.level_db,
                                pre_fader: send.pre_fader,
                            }
                        })
                        .collect(),
                })
            })
            .collect()
    }

    fn add_send(&mut self, strip: usize, target: usize) {
        let ids = self.mixer_track_ids();
        let (Some(id), Some(target)) = (ids.get(strip).copied(), ids.get(target).copied()) else {
            return;
        };
        // A loop is refused by the command and reported by `run`, which is
        // what puts the message in front of the user (§13.2).
        self.run(Box::new(fontelle_model::AddSend::new(id, target)));
        self.let_go();
        // A send is a node in the schedule, so this is the graph's shape
        // changing rather than a value in it.
        self.rebuild_graph();
    }

    fn remove_send(&mut self, strip: usize, index: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // Guarded here rather than left to the command: a panel and a document
        // disagree for a frame every time something is deleted, and a stale
        // index arriving from a click is ordinary rather than worth a message.
        if index >= self.sends_of(id) {
            return;
        }
        self.run(Box::new(fontelle_model::RemoveSend::new(id, index)));
        self.let_go();
        self.rebuild_graph();
    }

    fn set_send_level(&mut self, strip: usize, index: usize, level_db: f32) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        if index >= self.sends_of(id) {
            return;
        }
        // Both, like a fader: the command for undo and for the file, and the
        // atomic for the sound between now and the next rebuild.
        self.run(Box::new(fontelle_model::SetSendLevel::new(
            id, index, level_db,
        )));
        if let Some(live) = self.send_controls.get(&(id, index)) {
            live.set_level_db(level_db);
        }
        self.touch();
    }

    fn toggle_send_pre_fader(&mut self, strip: usize, index: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let Some(pre) = self
            .project
            .mixer
            .tracks
            .get(id)
            .and_then(|track| track.sends.get(index))
            .map(|send| send.pre_fader)
        else {
            return;
        };
        self.run(Box::new(fontelle_model::SetSendPreFader::new(
            id, index, !pre,
        )));
        self.let_go();
        // Where the tap is taken is where the node sits in the schedule.
        self.rebuild_graph();
    }

    fn live_keys(&self) -> u128 {
        self.live_keys.as_ref().map_or(0, |keys| keys.snapshot())
    }

    fn mixer_peaks(&mut self) -> Vec<[f32; 2]> {
        self.mixer_track_ids()
            .into_iter()
            .map(|id| {
                // A track whose graph has been replaced since the last frame
                // reads silence rather than the last graph's levels.
                self.track_controls
                    .get(&id)
                    .map_or([0.0, 0.0], |controls| controls.take_peaks())
            })
            .collect()
    }

    fn add_insert(&mut self, strip: usize, kind: fontelle_types::EffectKind) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // A notepad opens in the theme last chosen — the one thing about a
        // pad that outlives the project it is in
        // (`Settings::notepad_theme`). Written into the slot as it is made
        // rather than afterwards, so adding one is one history entry.
        let mut config = fontelle_types::EffectConfig::new(kind);
        if let fontelle_types::EffectConfig::Notepad(notepad) = &mut config {
            notepad.theme = self.preferred_notepad_theme();
        }
        self.run(Box::new(fontelle_model::AddInsert::with_config(id, config)));
        self.let_go();
        // A new node in the chain is the graph's *shape*, not a value in it,
        // so this one does need the rebuild that tuning a band does not.
        self.rebuild_graph();
    }

    fn remove_insert(&mut self, strip: usize, slot: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::RemoveInsert::new(id, slot)));
        self.let_go();
        self.rebuild_graph();
    }

    fn toggle_insert_bypass(&mut self, strip: usize, slot: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let Some(bypassed) = self
            .project
            .mixer
            .tracks
            .get(id)
            .and_then(|track| track.inserts.get(slot))
            .map(|insert| insert.bypassed)
        else {
            return;
        };
        self.run(Box::new(fontelle_model::SetInsertBypassed::new(
            id, slot, !bypassed,
        )));
        self.let_go();
        // Straight to the running graph: a bypass is a switch somebody flicks
        // while listening, and rebuilding the graph to flick it would reload
        // every soundfont in the project.
        if let Some(controls) = self.effect_controls.get_mut(&(id, slot)) {
            controls.set_bypassed(!bypassed);
        }
        // And the same for a slot holding a plugin, which has no
        // `EffectControls` because it has no `EffectConfig`.
        self.plugins
            .set_bypassed(crate::PluginSlot::Insert { track: id, slot }, !bypassed);
    }

    fn mixer_track_id(&self, strip: usize) -> Option<MixerTrackId> {
        self.mixer_track_ids().get(strip).copied()
    }

    fn create_automation(&mut self, address: &fontelle_types::ParamAddress, label: &str, at: Tick) {
        // The words come from the panel that asked; the document knows only
        // the address. Recorded first, so the block is captioned whichever
        // branch below is taken.
        self.automation_names
            .insert(address.clone(), label.to_string());

        // **Reused when this parameter already has a clip.** A right-click on
        // a control that already has one means "show me that one", not "give
        // me a second on top of the first" — two clips for one parameter over
        // the same bars is two curves fighting over one value, and the RT
        // side would apply whichever was compiled last. The one covering the
        // playhead wins where there are several.
        let mut fallback = None;
        let mut covering = None;
        for (id, clip) in self.project.clips.iter() {
            let ClipSource::Automation(data) = &clip.source else {
                continue;
            };
            if data.target != *address {
                continue;
            }
            fallback.get_or_insert(id);
            if clip.start <= at && at < clip.start + clip.length {
                covering = Some(id);
                break;
            }
        }
        if let Some(existing) = covering.or(fallback) {
            self.automation_clip = Some(existing);
            self.touch();
            return;
        }

        // **Over the time selection, or the whole song**, on a lane of its
        // own. *"it creates a new automation clip in my arrangement just flat
        // on the value that its currently at basically with the clip
        // extending the current length of the song or time selection."* A
        // one-bar clip at the playhead — which is what this used to make — is
        // a clip you have to stretch before you can draw anything worth
        // hearing in it.
        //
        // The lane is its own for the reason it always was: §12.4 says "the
        // current lane", and that reading put the curve on top of the notes,
        // which is one of them drawn over the other.
        let (start, length) = match self.project.loop_range {
            Some((from, to)) if to > from => (from, to - from),
            _ => (0, self.song_ticks()),
        };
        let length = length.max(1);

        // Two points at the value the control is at now, one at each end, so
        // the clip starts by changing nothing: an automation lane that jumped
        // the parameter the moment it was created would be a lane nobody
        // trusts.
        let value = self.parameter_now(address).unwrap_or(0.5);
        let mut points = fontelle_model::Arena::default();
        for tick in [0, length] {
            points.insert(fontelle_model::AutomationPoint {
                tick,
                value,
                curve: fontelle_model::CurveShape::Linear,
                tension: 0.0,
            });
        }

        let clip = Clip {
            name: None,
            lane: fontelle_types::LaneId::default(),
            start,
            length,
            source: ClipSource::Automation(fontelle_model::AutomationData {
                target: address.clone(),
                points,
            }),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        };
        // On a row of its own, made **by the same command** — one undo takes
        // both, and anybody sharing the song is sent both. The row used to be
        // a bare insert beside this (`docs/collab-plan.md` §5.2, F5), off the
        // undo stack, so taking the clip back left an empty row behind.
        //
        // A light lavender: a different hue from a note lane's blue, so the
        // two kinds of strip are tellable apart down the header column, and
        // **bright**, because on an automation block this colour is the curve
        // rather than the fill. The first attempt was a dim `0x7a6f9a` and the
        // curve was invisible on the block — see
        // `render::draw_automation_curve`.
        let command = AddClip::on_new_row(clip, label, [0xb4, 0xa2, 0xe8, 0xff]);
        if let Ok(command) = self.apply_for::<AddClip>(Box::new(command))
            && let Some(id) = command.id()
        {
            // It is the block in hand: you made it to draw in it, and the
            // drawing happens where it sits (§12.4).
            self.automation_clip = Some(id);
        }
        self.let_go();
        self.republish();
        self.touch();
    }

    fn loop_range(&self) -> Option<(Tick, Tick)> {
        self.project.loop_range
    }

    fn set_loop_range(&mut self, range: Option<(Tick, Tick)>) {
        self.run(Box::new(fontelle_model::SetLoopRange::new(range)));
        self.let_go();
        // `run` republished, which published the loop — but only if the
        // command was accepted, and this costs two atomic stores either way.
        self.publish_loop();
        self.touch();
    }

    fn play_mode(&self) -> PlayMode {
        self.play_mode
    }

    fn set_play_mode(&mut self, mode: PlayMode) {
        if self.play_mode == mode {
            return;
        }
        self.play_mode = mode;
        // Both halves, and `republish` is both: the timeline is recompiled to
        // carry one clip or all of them, and the transport is handed the
        // stretch to loop.
        self.republish();
        self.touch();
    }

    fn focused_clip_span(&self) -> Option<(Tick, Tick)> {
        self.clip_span()
    }

    fn is_automated(&self, address: &fontelle_types::ParamAddress) -> bool {
        fontelle_model::automated_targets(&self.project).contains(address)
    }

    fn insert_view(&self, strip: usize, slot: usize) -> Option<InstrumentView> {
        // An insert holding a plugin draws the plugin's own parameters, on the
        // same panel and through the same addresses.
        let track = self.mixer_track_ids().get(strip).copied();
        if let Some(track) = track
            && let Some(insert) = self
                .project
                .mixer
                .tracks
                .get(track)
                .and_then(|t| t.inserts.get(slot))
            && let Some(state) = &insert.plugin
        {
            let which = crate::PluginSlot::Insert { track, slot };
            let mut view = crate::instrument::describe_plugin(
                &state.name,
                self.plugins.params(which),
                |id| self.plugins.value(which, id),
                |id| {
                    fontelle_types::ParamTarget::Insert {
                        track,
                        slot,
                        param: id.to_string(),
                    }
                    .address()
                },
                |id, _| self.plugins.display(which, id).map(str::to_string),
            );
            // The key chips, when the plugin has a sidechain port to feed —
            // the host's knowledge, asked of the rack rather than the
            // document. The same row a compressor's panel has, built by the
            // same rule: "no key" first, then every strip.
            if self
                .plugins
                .plugin(which)
                .is_some_and(fontelle_host::HostedPlugin::takes_key)
            {
                let strips: Vec<String> = self
                    .mixer_track_ids()
                    .iter()
                    .map(|id| {
                        self.project
                            .mixer
                            .tracks
                            .get(*id)
                            .map_or_else(String::new, |track| track.name.clone())
                    })
                    .collect();
                view.keys = std::iter::once(fontelle_ui::canvas::NO_KEY.to_string())
                    .chain(strips)
                    .collect();
                view.key = Some(self.insert_key(strip, slot).map_or(0, |strip| strip + 1));
            }
            let automated = fontelle_model::automated_targets(&self.project);
            view.mark_automated(|address| automated.contains(address));
            return Some(view);
        }
        let config = self.insert_config(strip, slot)?;
        // The EQ draws itself, and so does the notepad — a page of words is
        // not a grid of knobs, and two panels for one insert would be two
        // places to change it. See the trait's docs.
        if matches!(
            config,
            fontelle_types::EffectConfig::Eq(_) | fontelle_types::EffectConfig::Notepad(_)
        ) {
            return None;
        }
        let id = self.mixer_track_ids().get(strip).copied()?;
        let name = self
            .project
            .mixer
            .tracks
            .get(id)
            .map_or_else(String::new, |track| track.name.clone());
        // `effect_view` was written for this and had no window to be drawn in:
        // it turns an effect's own `specs()` into a panel, so an effect added
        // later gets one without anybody writing it. Its addresses are the
        // full automation addresses, which is what makes right-clicking a knob
        // in it need no translation at all.
        // And the strips its detector could be pointed at, if it has one: the
        // window offers the key, the document validates it and the compiler
        // orders it. Every strip including this one — a track keying an
        // insert on itself is refused by the command with a message that says
        // what "no key" already means, which is more use than a name missing
        // from a list.
        let strips: Vec<String> = self
            .mixer_track_ids()
            .iter()
            .map(|id| {
                self.project
                    .mixer
                    .tracks
                    .get(*id)
                    .map_or_else(String::new, |track| track.name.clone())
            })
            .collect();
        let mut view = fontelle_ui::canvas::effect_view(
            &name,
            slot,
            id,
            &config,
            &strips,
            self.insert_key(strip, slot),
        );
        // Built once for the whole panel: `automated_targets` walks every
        // clip in the project, and a closure that called it per knob would
        // walk them forty-nine times for an EQ.
        let automated = fontelle_model::automated_targets(&self.project);
        view.mark_automated(|address| automated.contains(address));
        Some(view)
    }

    fn set_insert_param(&mut self, strip: usize, slot: usize, param: &str, value: f32) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // A knob on a hosted plugin's panel — see `set_instrument_param`,
        // which does the same thing one level up.
        if self
            .project
            .mixer
            .tracks
            .get(id)
            .and_then(|track| track.inserts.get(slot))
            .is_some_and(|insert| insert.is_plugin())
        {
            let Some(param_id) = crate::plugins::param_id(param) else {
                return;
            };
            let which = crate::PluginSlot::Insert { track: id, slot };
            let Some(plain) = self
                .plugins
                .plugin(which)
                .and_then(|plugin| plugin.param(param_id))
                .map(|spec| spec.plain(f64::from(value)))
            else {
                return;
            };
            self.plugins.set_param(which, param_id, plain);
            self.run(Box::new(fontelle_model::SetPluginParam::insert(
                id, slot, param_id, plain,
            )));
            self.touch();
            return;
        }
        // The panel hands back the **full** automation address it was built
        // with; the command names the parameter inside the effect. This is the
        // one place the two halves of §8.2's scheme meet, and it takes either.
        let param =
            match fontelle_types::ParamTarget::parse(&fontelle_types::ParamAddress::new(param)) {
                Some(fontelle_types::ParamTarget::Insert { param, .. }) => param,
                _ => param.to_string(),
            };
        let param = param.as_str();
        // No `break_gesture`: `SetInsertParam::merge_with` folds a whole drag
        // into one entry, and the window ends it on mouse-up like every other
        // knob.
        self.run(Box::new(fontelle_model::SetInsertParam::new(
            id, slot, param, value,
        )));
        // Straight to the running graph, not through a rebuild: an effect knob
        // is something somebody drags, and rebuilding deserialises every
        // channel's patch. Same path `set_eq_band` takes.
        if let Some(config) = self.insert_config(strip, slot)
            && let Some(controls) = self.effect_controls.get_mut(&(id, slot))
        {
            controls.publish(config);
        }
        // A notepad's theme is remembered for the *next* pad
        // (`docs/effects-catalogue.md` §2.8). Here rather than in the window
        // because this is the one road every way of setting it takes — the
        // chip, a preset, an automation lane — and three places to remember
        // it would be two to forget.
        if param == "theme"
            && let Some(fontelle_types::EffectConfig::Notepad(notepad)) =
                self.insert_config(strip, slot)
        {
            self.remember_notepad_theme(notepad.theme);
        }
        self.dirty = true;
        self.touch();
    }

    // `set_instrument_preset` and `set_insert_preset` were here.
    //
    // They were the panel's chip rows: the drum machine's twenty-two kits and
    // the three effects that shipped constructor presets. Both are files now
    // (`docs/flopsynth-plan.md` §P.9) and both go through
    // [`Session::apply_preset`], which is the same code for every device —
    // including the ones that never had a chip row, which is the point.

    fn set_insert_key(&mut self, strip: usize, slot: usize, key: Option<usize>) {
        let ids = self.mixer_track_ids();
        let Some(id) = ids.get(strip).copied() else {
            return;
        };
        // `None` is "listen to yourself", which is what an insert does with no
        // key; a strip index nobody has is the same answer rather than a
        // guess at the nearest one.
        let key = match key {
            Some(index) => match ids.get(index).copied() {
                Some(target) => Some(target),
                None => return,
            },
            None => None,
        };
        // A key is a routing edge, so this **rebuilds** the graph rather than
        // publishing to the live end: what changed is the order the schedule
        // runs in and which node fills which tap, neither of which a control
        // surface can carry. The same thing adding a send does.
        self.run(Box::new(fontelle_model::SetInsertKey::new(id, slot, key)));
        self.rebuild_graph();
        self.dirty = true;
        self.touch();
    }

    fn insert_key(&self, strip: usize, slot: usize) -> Option<usize> {
        let ids = self.mixer_track_ids();
        let id = ids.get(strip).copied()?;
        let key = self
            .project
            .mixer
            .tracks
            .get(id)?
            .inserts
            .get(slot)?
            .effective_key()?;
        ids.iter().position(|other| *other == key)
    }

    fn set_insert_notes(&mut self, strip: usize, slot: usize, notes: Option<usize>) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let channels = self.channel_ids();
        // `None` is "no MIDI", which is what a corrector does with no source;
        // a channel index nobody has is the same answer rather than a guess at
        // the nearest one.
        let notes = match notes {
            Some(index) => match channels.get(index).copied() {
                Some(channel) => Some(channel),
                None => return,
            },
            None => None,
        };
        // A **rebuild**, like the key one line up and for the same reason:
        // which node this insert listens to is wiring, and wiring is not a
        // thing a control surface can carry. Nothing about it is an edge in
        // the audio graph, though — see `EffectSlot::notes`.
        self.run(Box::new(fontelle_model::SetInsertNotes::new(
            id, slot, notes,
        )));
        self.rebuild_graph();
        self.dirty = true;
        self.touch();
    }

    fn insert_notes(&self, strip: usize, slot: usize) -> Option<usize> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let notes = self
            .project
            .mixer
            .tracks
            .get(id)?
            .inserts
            .get(slot)?
            .effective_notes()?;
        self.channel_ids().iter().position(|other| *other == notes)
    }

    /// Everything the corrector's console draws (`docs/tune-plan.md` §7.6).
    ///
    /// The layer allowed to see both halves: the document for the config and
    /// the rack, the tap for what the node is doing. `None` when the slot
    /// holds something that is not a corrector, which is how the window
    /// decides between the console, the EQ and the generic panel.
    fn tune_view(&self, strip: usize, slot: usize) -> Option<fontelle_ui::canvas::TuneView> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let track = self.project.mixer.tracks.get(id)?;
        let fontelle_types::EffectConfig::Tune(config) = track.inserts.get(slot)?.config else {
            return None; // this slot holds something else
        };
        let name = track.name.clone();
        let trace = self.tune_trace(strip, slot);
        // The channels in the rack's own order, so row *n* + 1 of the
        // drop-down is `channel_ids()[n]` — the order `set_insert_notes`
        // reads an index back in.
        let channels: Vec<String> = self
            .channel_ids()
            .into_iter()
            .filter_map(|channel| self.project.channels.get(channel))
            .map(|channel| channel.name.clone())
            .collect();
        let mut view = crate::tune::describe(
            &name,
            id,
            slot,
            &config,
            trace.clone(),
            held_classes(&trace),
            &channels,
            self.insert_notes(strip, slot),
            self.options.sample_rate as f32,
        );
        // Read after the trace, so it never counts a hop the trace lacks.
        view.frames_written = self
            .tune_taps
            .get(&(id, slot))
            .map_or(0, |tap| tap.frames_written());
        Some(view)
    }

    fn tune_trace(&self, strip: usize, slot: usize) -> Vec<fontelle_types::TuneFrame> {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return Vec::new();
        };
        let Some(tap) = self.tune_taps.get(&(id, slot)) else {
            return Vec::new();
        };
        // Everything the ring holds; the window trims it to the seconds it
        // draws, which depend on the mode's hop rather than on this number.
        tap.read(fontelle_engine::TUNE_TRACE_FRAMES)
    }

    fn spectrum(&mut self, strip: usize, slot: usize) -> Vec<f32> {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return Vec::new();
        };
        let Some(tap) = self.spectrum_taps.get(&(id, slot)).cloned() else {
            return Vec::new();
        };
        self.bands_of(&tap)
    }

    fn instrument_voices(&self) -> usize {
        Session::voice_count(self)
    }

    fn instrument_sound(&mut self) -> Option<fontelle_ui::sky::SkySound> {
        let tap = self
            .selected_channel_id()
            .and_then(|id| self.scope_taps.get(&id))
            .cloned()?;
        let bands_db = self.bands_of(&tap);
        if bands_db.is_empty() {
            return None;
        }
        // The newest stretch of the ring, for the aurora: a window's worth
        // of columns is all it draws.
        let wave = self
            .spectrum_scratch
            .iter()
            .rev()
            .take(SKY_WAVE_FRAMES)
            .rev()
            .copied()
            .collect();
        Some(fontelle_ui::sky::SkySound { bands_db, wave })
    }

    fn master_insert_meter(
        &self,
        strip: usize,
        slot: usize,
    ) -> Option<fontelle_ui::canvas::MasterMeterView> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let insert = self.project.mixer.tracks.get(id)?.inserts.get(slot)?;
        let fontelle_types::EffectConfig::Master(config) = insert.config else {
            return None; // this slot holds something else
        };
        // An insert nobody has played yet has no tap, or a fresh one: both
        // read as silence.
        let reading = self
            .master_taps
            .get(&(id, slot))
            .map_or(fontelle_fx::MasterReading::SILENT, |tap| tap.read());
        Some(fontelle_ui::canvas::MasterMeterView {
            momentary_lufs: reading.momentary_lufs,
            short_term_lufs: reading.short_term_lufs,
            integrated_lufs: reading.integrated_lufs,
            target_lufs: config.auto_level.then_some(config.target_lufs),
            level_db: reading.level_db,
            reduction_db: reading.reduction_db,
            peak_db: reading.peak_db,
            ceiling_db: config.ceiling_db,
            correlation: reading.correlation,
            song_lufs: config.song.map(|song| song.lufs),
            measured: config.song.is_some(),
            heard_s: reading.heard_s,
            measuring: self
                .job
                .as_ref()
                .is_some_and(|job| matches!(job.then, AfterBounce::Measure)),
        })
    }

    fn disgusting_beat_view(
        &self,
        strip: usize,
        slot: usize,
    ) -> Option<fontelle_ui::canvas::DisgustingBeatView> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let track = self.project.mixer.tracks.get(id)?;
        let insert = track.inserts.get(slot)?;
        let fontelle_types::EffectConfig::DisgustingBeat(config) = insert.config else {
            return None; // this slot holds something else
        };
        let bank = insert.disgusting_beat.as_ref()?;
        // The scene the *knob* names, and the window draws the one that
        // plays: a note that picked another one moves the chips too, which is
        // how somebody playing a kit sees which scene they are on.
        let scene = (config.scene as usize).min(bank.scenes.len().saturating_sub(1));
        let showing = bank.scenes.get(scene)?;
        // What the machine is doing, when anything is. An insert nobody has
        // played yet has a tap full of zeros, which draws as an empty memory
        // and a playhead at the top — which is what it is.
        let live = self
            .disgusting_beat_taps
            .get(&(id, slot))
            .map(|tap| tap.read());
        Some(fontelle_ui::canvas::DisgustingBeatView {
            track: track.name.clone(),
            config,
            scene,
            scene_names: bank.scenes.iter().map(|s| s.name.clone()).collect(),
            scene_used: bank.scenes.iter().map(|s| !s.is_flat()).collect(),
            lanes: fontelle_types::DisgustingBeatLaneKind::ALL
                .iter()
                .enumerate()
                .map(|(index, kind)| {
                    let lane = &showing.lanes[index];
                    fontelle_ui::canvas::LaneView {
                        kind: *kind,
                        length: lane.length,
                        on: lane.on,
                        points: lane.points.clone(),
                        open: lane.on,
                    }
                })
                .collect(),
            phase: live.as_ref().map_or(0.0, |v| v.frame.phase),
            offset: live.as_ref().map_or(0.0, |v| v.frame.offset),
            rate: live.as_ref().map_or(1.0, |v| v.frame.rate),
            clamped: live.as_ref().is_some_and(|v| v.frame.clamped),
            filled_seconds: live.as_ref().map_or(0.0, |v| v.frame.filled_seconds),
            trail: live.as_ref().map(|v| v.trail.clone()).unwrap_or_default(),
            memory: live.map(|v| v.buckets).unwrap_or_default(),
            // The bar the playhead is in: what the insert is counting in now.
            bar: {
                let at = self
                    .transport
                    .as_ref()
                    .map_or(0, |t| self.playhead_song_tick(t.position_sample()));
                let here = self.project.meter().here(at);
                fontelle_types::BarSize::of(here.top, here.bottom)
            },
            bpm: self.project.tempo_map.tempo_at(0) as f32,
            tool: self.disgusting_beat_tool,
            snap: self.disgusting_beat_snap,
            zoom: self.disgusting_beat_zoom,
            // A menu on a point that is no longer there — undone, or taken
            // away by a preset — closes itself rather than editing whatever
            // point moved into its index.
            menu: self.disgusting_beat_menu.filter(|menu| {
                showing
                    .lanes
                    .get(menu.lane)
                    .is_some_and(|lane| menu.index < lane.points.len())
            }),
        })
    }

    fn set_disgusting_beat_tool(&mut self, tool: fontelle_ui::canvas::DisgustingBeatTool) {
        self.disgusting_beat_tool = tool;
    }

    fn set_disgusting_beat_snap(&mut self, snap: fontelle_ui::canvas::DisgustingBeatSnap) {
        self.disgusting_beat_snap = snap;
    }

    fn set_disgusting_beat_zoom(&mut self, zoom: f32) {
        // Never above one: the lane reaches one lane-length either way, and
        // an axis with more range than the lane has is dead space at the
        // bottom of the grid.
        self.disgusting_beat_zoom = zoom.clamp(0.1, 1.0);
    }

    fn set_disgusting_beat_menu(&mut self, menu: Option<fontelle_ui::canvas::DisgustingBeatMenu>) {
        self.disgusting_beat_menu = menu;
    }

    fn notepad_view(&self, strip: usize, slot: usize) -> Option<fontelle_ui::canvas::NotepadView> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let track = self.project.mixer.tracks.get(id)?;
        let insert = track.inserts.get(slot)?;
        let fontelle_types::EffectConfig::Notepad(config) = insert.config else {
            return None; // this slot holds something else
        };
        // A slot that says it is a notepad and carries no pages is a document
        // somebody hand-edited; it opens on one blank page rather than on
        // nothing.
        let pages = insert.notepad.clone().unwrap_or_default();
        Some(fontelle_ui::canvas::NotepadView {
            track: track.name.clone(),
            theme: config.theme,
            size: config.size,
            page: pages.showing(),
            pages: pages.len(),
            // The showing page only — the window can draw no other, and the
            // rest are a copy to keep in step for nothing. What it *does*
            // carry for the others is a line each, so the pages menu can say
            // what they are about.
            text: pages.showing_text().to_string(),
            captions: (0..pages.len()).map(|page| pages.caption(page)).collect(),
        })
    }

    fn edit_disgusting_beat(
        &mut self,
        strip: usize,
        slot: usize,
        edit: fontelle_types::DisgustingBeatEdit,
    ) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::EditLapse::new(id, slot, edit)));
        // **And published**, which is where this differs from the notepad
        // above: the curves do reach the audio thread, and a curve editor
        // whose sound arrives on the next graph rebuild is one nobody can
        // use. Once per applied edit, never per frame — realising a bank is
        // 48 KB (`docs/disgusting-beat-plan.md` §3.3).
        self.publish_disgusting_beat(strip, slot);
        self.dirty = true;
        self.touch();
    }

    fn edit_notepad(&mut self, strip: usize, slot: usize, edit: fontelle_types::NotepadEdit) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // Through the history like every other edit. **No graph rebuild and
        // no publish**: nothing a notepad holds reaches the audio thread, so
        // there is nothing on the other side to tell.
        self.run(Box::new(fontelle_model::EditNotepad::new(id, slot, edit)));
        self.dirty = true;
        self.touch();
    }

    fn eq_config(&self, strip: usize, slot: usize) -> Option<fontelle_types::EqConfig> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let insert = self.project.mixer.tracks.get(id)?.inserts.get(slot)?;
        let fontelle_types::EffectConfig::Eq(eq) = insert.config else {
            return None; // this slot holds something else
        };
        Some(eq)
    }

    fn set_eq_band(
        &mut self,
        strip: usize,
        slot: usize,
        band: usize,
        value: fontelle_types::EqBand,
    ) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetEqBand::new(
            id, slot, band, value,
        )));
        // Both ends, exactly as a fader does: the command for undo and for the
        // file, and the live channel for the sound between now and the next
        // rebuild. See `fontelle_engine::effect_channel`.
        if let Some(config) = self.eq_config(strip, slot)
            && let Some(controls) = self.effect_controls.get_mut(&(id, slot))
        {
            controls.publish(fontelle_types::EffectConfig::Eq(config));
        }
        // And the window, which re-reads its lists only when this moves. Left
        // out, the sound changed and the curve did not — see
        // `tests/eq_editor.rs`, which is the report this line answers.
        self.touch();
    }

    fn set_insert_mix(&mut self, strip: usize, slot: usize, mix: f32) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(fontelle_model::SetInsertMix::new(id, slot, mix)));
        // Both ends, exactly as a band does and a fader does: the command for
        // undo and for the file, the live channel for the sound between now
        // and the next rebuild.
        if let Some(config) = self.insert_config(strip, slot)
            && let Some(controls) = self.effect_controls.get_mut(&(id, slot))
        {
            controls.publish(config);
        }
        self.touch();
    }

    fn set_track_gain_db(&mut self, strip: usize, gain_db: f32) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(SetNumber::new(
            NumberTarget::TrackGainDb(id),
            f64::from(gain_db),
        )));
        self.publish_mixer();
    }

    fn set_track_pan(&mut self, strip: usize, pan: f32) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        self.run(Box::new(SetNumber::new(
            NumberTarget::TrackPan(id),
            f64::from(pan),
        )));
        self.publish_mixer();
    }

    fn toggle_track_mute(&mut self, strip: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let now = self.project.mixer.tracks.get(id).is_some_and(|t| t.mute);
        self.run(Box::new(SetFlag::new(FlagTarget::TrackMute(id), !now)));
        self.let_go();
        self.publish_mixer();
    }

    fn toggle_track_solo(&mut self, strip: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        // This studio's own (`MixerTrack::solo`): set directly, so it is not
        // undoable and never reaches a collaborator.
        if let Some(track) = self.project.mixer.tracks.get_mut(id) {
            track.solo = !track.solo;
        }
        self.publish_mixer();
    }

    fn recording_notes(&self, now: Sample) -> Vec<fontelle_ui::document::NotePreview> {
        // Only what has been drained into the take so far — `pump` empties
        // the capture ring every pass, so this is at most a frame behind the
        // keys. Through `notes_from_capture`, the same reading `keep_take`
        // makes, so a note is drawn exactly where it will land: with `now`
        // as the take's end, whatever is still held is closed at the
        // playhead, which is what makes a held key grow.
        if self.capture.is_none() || self.take.is_empty() {
            return Vec::new();
        }
        let start = self
            .project
            .clips
            .get(self.clip)
            .map_or(0, |clip| clip.start);
        let ClipSource::Notes(data) =
            fontelle_model::notes_from_capture(&self.take, &self.project.tempo_map, start, now)
        else {
            return Vec::new();
        };
        let mut notes: Vec<fontelle_ui::document::NotePreview> = data
            .notes
            .values()
            .map(|note| fontelle_ui::document::NotePreview {
                start: note.start,
                length: note.length,
                key: note.key,
            })
            .collect();
        notes.sort_by_key(|note| (note.start, note.key));
        notes
    }

    fn ghost_notes(&self, filter: GhostFilter) -> Vec<GhostNote> {
        if filter == GhostFilter::Off {
            return Vec::new();
        }
        // The clip being edited is the frame of reference: a ghost's tick is
        // where it falls *in this clip*, so a part that starts two bars later
        // in the song is drawn two bars in.
        let Some(open) = self.project.clips.get(self.clip) else {
            return Vec::new();
        };
        let wanted = match filter {
            GhostFilter::Channel(index) => match self.channel_ids().get(index).copied() {
                Some(id) => Some(id),
                // A filter naming a channel that is gone shows nothing, which
                // is honest — the chip steps past it on the next press.
                None => return Vec::new(),
            },
            _ => None,
        };

        // Never the channel being edited, whatever the filter says: its own
        // notes are already drawn solid, and a ghost under every one of them
        // is a smear.
        let editing = self.selected_channel_id();
        let colours = self.instrument_colours();
        let mut ghosts = Vec::new();
        for (id, clip) in self.project.clips.iter() {
            let ClipSource::Notes(data) = &clip.source else {
                continue;
            };
            let offset = clip.start - open.start;
            let period = clip.loop_length.filter(|p| *p > 0);
            // **Every pass of a loop**, where it plays — and only what plays.
            // Ty: *"piano roll onion skinning does not show looped notes it
            // only shows the start of clips."* The ghosts were the clip's
            // notes once, so a bass line looped under four bars of melody was
            // a ghost in the first and nothing in the other three. The same
            // rules as `fontelle_sequencer::compile`: a note past the period
            // is not in the loop, one at or past the clip's end does not
            // sound, and one running over its pass or the clip is cut there.
            for pass in 0..clip.repeats() {
                let at = clip.repeat_start(pass);
                let pass_end = period.map_or(clip.length, |p| (at + p).min(clip.length));
                // **Per note**, and the open clip included: a clip holds
                // several instruments now, and the drums you are writing the
                // bass over are most often in the very clip you are writing
                // into.
                for note in data.notes.values() {
                    if period.is_some_and(|p| note.start >= p) {
                        continue;
                    }
                    let start = at + note.start;
                    if start >= clip.length {
                        continue;
                    }
                    let channel = note.channel_or(data.channel);
                    if Some(channel) == editing {
                        continue;
                    }
                    if wanted.is_some_and(|wanted| channel != wanted) {
                        continue;
                    }
                    ghosts.push(GhostNote {
                        start: start + offset,
                        length: note.length.min(pass_end - start),
                        key: note.key,
                        color: self.clip_color(id, clip, Some(channel), &colours),
                    });
                }
            }
        }
        ghosts
    }

    // ------------------------------------------------------ the arrangement ---

    fn lane_order(&self) -> Vec<LaneId> {
        self.lane_ids()
    }

    fn sounds_placed_notes(&self) -> bool {
        self.settings.sound_placed_notes
    }

    fn deselects_first(&self) -> bool {
        self.settings.deselect_first
    }

    fn follows_playhead(&self) -> bool {
        self.settings.follow_playhead
    }

    fn set_follows_playhead(&mut self, on: bool) {
        if self.settings.follow_playhead == on {
            return;
        }
        self.settings.follow_playhead = on;
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    fn new_setting_rows(&self) -> Vec<usize> {
        let rows = self.setting_rows();
        self.new_rows
            .iter()
            .filter_map(|new| rows.iter().position(|row| row == new))
            .collect()
    }

    fn scale_notes(&self) -> Vec<fontelle_types::ScaleNote> {
        let mut out = Vec::new();
        for clip in self.project.clips.values() {
            let ClipSource::Notes(data) = &clip.source else {
                continue;
            };
            for note in data.notes.values() {
                let channel = self
                    .project
                    .channels
                    .get(note.channel.unwrap_or(data.channel));
                // A kit's keys are drums, not pitches.
                let drums = channel.is_some_and(|c| {
                    c.named_keys
                        || c.instrument == Some(fontelle_types::InstrumentKind::DrumMachine)
                });
                if !drums {
                    out.push(fontelle_types::ScaleNote {
                        key: note.key,
                        start: clip.start + note.start,
                        length: note.length,
                    });
                }
            }
        }
        out
    }

    fn roll_clip(&self) -> Option<ClipId> {
        self.project
            .clips
            .contains_key(self.clip)
            .then_some(self.clip)
    }

    fn track_monitors(&self, strip: usize) -> bool {
        self.mixer_track_ids()
            .get(strip)
            .and_then(|id| self.project.mixer.tracks.get(*id))
            .is_none_or(|t| t.monitor)
    }

    fn toggle_track_monitor(&mut self, strip: usize) {
        let Some(id) = self.mixer_track_ids().get(strip).copied() else {
            return;
        };
        let now = self.project.mixer.tracks.get(id).is_none_or(|t| t.monitor);
        self.run(Box::new(SetFlag::new(FlagTarget::TrackMonitor(id), !now)));
        self.let_go();
        self.rebuild_graph();
        self.touch();
    }

    fn strip_tracks(&self) -> Vec<MixerTrackId> {
        self.mixer_track_ids()
    }

    fn lanes(&self) -> Vec<LaneInfo> {
        // **Through `lane_ids`**, which is the order the arrangement stacks
        // them — not the arena's. `clips()` below already indexes rows by
        // position in that list, so a row list built any other way would draw
        // every clip against the wrong row the moment somebody reordered one.
        // That is precisely the two-lists-that-must-agree defect this codebase
        // keeps finding, and it was live for exactly as long as it took a test
        // to move a row.
        self.lane_ids()
            .into_iter()
            .filter(|id| self.project.lanes.contains_key(*id))
            .map(|id| {
                let lane = &self.project.lanes[id];
                LaneInfo {
                    name: lane.name.clone(),
                    muted: lane.muted,
                    soloed: lane.soloed,
                    track_color: self
                        .lane_style()
                        .then(|| self.project.lane_track(id))
                        .flatten()
                        .and_then(|track| self.project.mixer.tracks.get(track))
                        .map(|track| track.color),
                }
            })
            .collect()
    }

    fn clips(&self) -> Vec<ClipInfo> {
        let lanes = self.lane_ids();
        let rack = self.channel_ids();
        let colours = self.instrument_colours();
        // A deleted clip's picture goes with it; the cache is otherwise only
        // ever added to.
        self.previews
            .borrow_mut()
            .retain(|id, _| self.project.clips.contains_key(*id));
        self.project
            .clips
            .iter()
            .map(|(id, clip)| {
                let mut audio = fontelle_ui::document::AudioPreview::default();
                let mut home = None;
                // **What this block holds**, which is not `clip.source` for a
                // place that follows a prefab — see `Project::clip_source`.
                // The arrangement draws the notes inside a block, so a place
                // that read its own source would be drawn empty.
                let held = self.project.clip_source(id);
                let source: &ClipSource = held.as_deref().unwrap_or(&clip.source);
                // And what it is a place *for*, by name.
                let prefab = clip.prefab_link.as_ref().and_then(|link| {
                    self.project
                        .prefabs
                        .get(link.prefab)
                        .map(|prefab| prefab.name.clone())
                });
                let (kind, name, curve, notes) = match source {
                    // A note block is captioned with the channel it plays, not
                    // with a clip name — a clip has none, and "what instrument
                    // is this" is what somebody scanning an arrangement asks.
                    ClipSource::Notes(data) => {
                        // **What plays in it**, not what it was drawn with:
                        // a clip whose notes are all the bass is the bass's
                        // block, captioned and coloured so, whatever the
                        // file's home channel says (`ClipChannels::face`).
                        let channels = fontelle_model::ClipChannels::of(data, &rack);
                        home = channels.face();
                        // The clip's own notes, in time order and **not**
                        // expanded across a loop's passes — the canvas tiles
                        // them the way it tiles the seams. See
                        // `fontelle_ui::document::ClipInfo::notes`.
                        // A note with a path is drawn as its holds and a
                        // staircase up each slide (`Note::preview_pieces`):
                        // the preview has no slant, and a slide drawn as
                        // the row it left would show a melody as one note.
                        let mut notes: Vec<fontelle_ui::document::NotePreview> = data
                            .notes
                            .values()
                            .flat_map(|note| {
                                note.preview_pieces().into_iter().map(|(at, length, key)| {
                                    fontelle_ui::document::NotePreview {
                                        start: note.start + at,
                                        length,
                                        key,
                                    }
                                })
                            })
                            .collect();
                        notes.sort_by_key(|note| (note.start, note.key));
                        // Captioned with the channel it is about — and, when
                        // its notes play others too, how many: "Drums +1" is
                        // a clip with a bass line in it, which is worth
                        // knowing from across the room.
                        let mut name = home
                            .and_then(|face| self.project.channels.get(face))
                            .map(|channel| channel.name.clone())
                            .unwrap_or_else(|| "Clip".to_string());
                        let others = channels.others();
                        if others > 0 {
                            name = format!("{name} +{others}");
                        }
                        // A **place** is captioned with the prefab's name
                        // rather than the instrument's. The difference
                        // between a copy and a place is invisible until you
                        // edit one and four other blocks change, so the block
                        // has to say which it is from across the room — and
                        // "Grand Piano" on a block that is really "Chorus
                        // riff" is the wrong answer to the question a caption
                        // exists to answer.
                        if let Some(prefab) = &prefab {
                            name = prefab.clone();
                        }
                        (ClipKind::Notes, name, Vec::new(), notes)
                    }
                    // And an automation block with the parameter it moves,
                    // which is the same question asked of the other kind.
                    ClipSource::Automation(data) => {
                        let mut points: Vec<CurvePoint> = data
                            .points
                            .iter()
                            .map(|(id, point)| CurvePoint {
                                id,
                                tick: point.tick,
                                value: point.value,
                                curve: point.curve,
                            })
                            .collect();
                        // In time order, so the canvas draws a polyline —
                        // and evaluates a curve — without having to sort a
                        // copy every frame.
                        points.sort_by_key(|point| point.tick);
                        (
                            ClipKind::Automation,
                            self.automation_name(&data.target),
                            points,
                            Vec::new(),
                        )
                    }
                    // A take or a loop, captioned with the file it came
                    // from — the same question the other two answer: what is
                    // this, at a glance, without opening it.
                    ClipSource::Audio(data) => {
                        audio = self.audio_preview(id, clip.start, data);
                        // Here rather than in the preview, which is cached
                        // per clip and would never see the percentage move.
                        audio.fetching = self
                            .collab
                            .as_ref()
                            .and_then(|collab| collab.fetching(data.asset.content_hash));
                        (
                            ClipKind::Audio,
                            crate::library::sound_name(&data.asset.path),
                            Vec::new(),
                            Vec::new(),
                        )
                    }
                };
                // A clip somebody has named is called that, whatever it
                // plays.
                let name = clip.name.clone().unwrap_or(name);
                // A vocal clip says who sings and what: "Alto · hello world".
                let name = match self.vocal.caption(&self.project, id) {
                    Some(sung) if clip.name.is_none() => sung,
                    _ => name,
                };
                ClipInfo {
                    id,
                    lane: lanes.iter().position(|l| *l == clip.lane).unwrap_or(0),
                    start: clip.start,
                    length: clip.length,
                    name,
                    muted: clip.muted,
                    // Either editor's open clip: the roll's, or the curve
                    // editor's. One mark, because there is one thing you are
                    // editing.
                    open: id == self.clip || Some(id) == self.automation_clip,
                    loop_length: clip.loop_length,
                    color: self.clip_color(id, clip, home, &colours),
                    kind,
                    curve,
                    notes,
                    audio,
                    prefab,
                }
            })
            .collect()
    }

    fn arrange(&mut self, edit: ArrangeEdit) -> Created {
        let lanes = self.lane_ids();
        let mut points: Vec<fontelle_types::PointId> = Vec::new();
        // Filled in by the two edits that make clips. Every other arm leaves
        // it empty, which is what "created none" means to the canvas.
        let mut created = Vec::new();
        match edit {
            ArrangeEdit::Move {
                ids,
                tick_delta,
                lane_delta,
            } => {
                let targets: Vec<Option<LaneId>> = ids
                    .iter()
                    .map(|id| {
                        (lane_delta != 0)
                            .then(|| {
                                let now = self.project.clips.get(*id)?.lane;
                                let index = lanes.iter().position(|l| *l == now)?;
                                let wanted = (index as i64 + i64::from(lane_delta)).max(0) as usize;
                                lanes
                                    .get(wanted.min(lanes.len().saturating_sub(1)))
                                    .copied()
                            })
                            .flatten()
                    })
                    .collect();
                // **One command for the whole selection.** It was one
                // `MoveClip` per clip, which was meant to coalesce each with
                // its own predecessor — but they alternate on the history, so
                // none ever did: Ty, *"when moving multiple clips at the same
                // time it freezes for a bit and when i try to undo its not one
                // action its a tonnn of tiny actions."* Every step of every
                // clip was an undo entry and a recompile of the song.
                if let [id] = ids[..] {
                    self.run(Box::new(MoveClip::new(id, tick_delta, targets[0])));
                } else if !ids.is_empty() {
                    self.run(Box::new(fontelle_model::MoveClips::new(
                        ids, tick_delta, targets,
                    )));
                }
            }
            // **One command for the whole selection**, as a move is: a
            // `ResizeClip` per clip alternated on the history and never
            // folded, so a drag of three ends was three undo entries a step.
            // A Shift-drag's first step makes the clips loop, each at its own
            // period, and the plain steps after it fold into that same entry.
            ArrangeEdit::Resize { ids, tick_delta } => {
                if !ids.is_empty() {
                    self.run(Box::new(fontelle_model::ResizeClips::new(ids, tick_delta)));
                }
            }
            ArrangeEdit::ResizeLooping {
                ids,
                tick_delta,
                loops,
            } => {
                if !ids.is_empty() {
                    self.run(Box::new(
                        fontelle_model::ResizeClips::new(ids, tick_delta).with_loops(loops),
                    ));
                }
            }
            ArrangeEdit::TrimStart { ids, tick_delta } => {
                // Audio and parts both: a part's front trims with its notes
                // kept in place (Ty, 2026-12-04). The command refuses a
                // prefab's instance with a sentence, which `run` says.
                for id in ids {
                    let fronted = self.project.clips.get(id).is_some_and(|clip| {
                        matches!(clip.source, ClipSource::Audio(_) | ClipSource::Notes(_))
                    });
                    if fronted {
                        self.run(Box::new(fontelle_model::TrimClipStart::new(id, tick_delta)));
                    }
                }
            }
            ArrangeEdit::Duplicate { ids, tick_offset } => {
                for id in ids {
                    // Through `apply_for` rather than `run`, because the id of
                    // the clip it mints exists only on the command itself.
                    match self
                        .apply_for::<DuplicateClip>(Box::new(DuplicateClip::new(id, tick_offset)))
                    {
                        Ok(command) => created.extend(command.id()),
                        Err(e) => {
                            eprintln!("Fontelle: {e}");
                            self.message = Some(e);
                        }
                    }
                }
                self.republish();
                self.let_go();
            }
            ArrangeEdit::Remove(ids) => {
                let opened = ids.contains(&self.clip);
                for id in ids {
                    self.run(Box::new(RemoveClip::new(id)));
                }
                self.let_go();
                // The roll cannot go on showing a clip that is not there.
                if opened && let Some(next) = Self::first_clip(&self.project) {
                    self.clip = next;
                }
                self.touch();
            }
            ArrangeEdit::SetMuted { ids, muted } => {
                for id in ids {
                    self.run(Box::new(SetFlag::new(FlagTarget::ClipMuted(id), muted)));
                }
                self.let_go();
            }
            ArrangeEdit::Add { lane, start } => {
                // Which lane, clamped: clicking below the last one means the
                // last one rather than nothing, because a press that lands in
                // the empty space under an arrangement is somebody aiming at
                // the row above it.
                let lanes = self.lane_ids();
                let Some(lane_id) = lanes.get(lane).or_else(|| lanes.last()).copied() else {
                    self.message = Some("this project has no lanes to draw on".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                // What the clip plays: **the rack's selection**. It used to
                // be whatever else was on the lane, and that was reported as
                // *"guessing what instrument i want based on the lane which
                // is super weird"* — a lane has no instrument (TDD §10.3),
                // and the instrument you mean is the one you selected.
                let Some(channel) = self
                    .selected_channel_id()
                    .or_else(|| self.project.channels.keys().next())
                else {
                    self.message =
                        Some("add an instrument first — a clip has to play something".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };

                // One bar of the signature it starts in.
                let meter = self.project.meter();
                let bar = meter.bar_ticks(meter.bar_at(start).0);
                let clip = Clip {
                    name: None,
                    lane: lane_id,
                    start,
                    length: bar,
                    source: ClipSource::Notes(NoteData {
                        channel,
                        notes: Arena::default(),
                        vocal: None,
                    }),
                    prefab_link: None,
                    color: None,
                    muted: false,
                    loop_length: None,
                };
                if let Ok(command) = self.apply_for::<AddClip>(Box::new(AddClip::new(clip)))
                    && let Some(id) = command.id()
                {
                    created.push(id);
                    // Drawn clips open in the roll, the same way clicked ones
                    // do: you made it to put notes in it. The rack stays
                    // where it is — it is what decided the instrument.
                    self.clip = id;
                }
                self.let_go();
                self.republish();
                self.touch();
            }
            // A step of a paint stroke: the stamp's copy, or the
            // double-click's blank, folded into the stroke's one undo entry.
            ArrangeEdit::Paint {
                source,
                lane,
                start,
            } => {
                let Some(lane_id) = lanes.get(lane).or_else(|| lanes.last()).copied() else {
                    self.message = Some("this project has no lanes to draw on".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                let clip = match source {
                    Some(source) => {
                        let Some(original) = self.project.clips.get(source) else {
                            self.message =
                                Some("the clip to paint is not there any more".to_string());
                            return Created {
                                clips: created,
                                points,
                            };
                        };
                        Clip {
                            lane: lane_id,
                            start,
                            ..original.clone()
                        }
                    }
                    None => {
                        // The double-click's blank: a bar of the rack's
                        // selection — see `ArrangeEdit::Add`.
                        let Some(channel) = self
                            .selected_channel_id()
                            .or_else(|| self.project.channels.keys().next())
                        else {
                            self.message = Some(
                                "add an instrument first \u{2014} a clip has to play something"
                                    .to_string(),
                            );
                            return Created {
                                clips: created,
                                points,
                            };
                        };
                        Clip {
                            name: None,
                            lane: lane_id,
                            start,
                            length: {
                                let meter = self.project.meter();
                                meter.bar_ticks(meter.bar_at(start).0)
                            },
                            source: ClipSource::Notes(NoteData {
                                channel,
                                notes: Arena::default(),
                                vocal: None,
                            }),
                            prefab_link: None,
                            color: None,
                            muted: false,
                            loop_length: None,
                        }
                    }
                };
                created.extend(self.paint_step(Box::new(AddClip::new(clip))));
                self.republish();
            }
            ArrangeEdit::Stamp {
                source,
                lane,
                start,
            } => {
                // *"a single click should instead place a exact copy of
                // whatever your last selection is."* The whole clip — notes,
                // curve or sound, loop and settings — on the row and at the
                // bar that was pressed. Through `AddClip` with a clone, so a
                // stamped copy is exactly what a pasted one is.
                let lanes = self.lane_ids();
                let Some(lane_id) = lanes.get(lane).or_else(|| lanes.last()).copied() else {
                    self.message = Some("this project has no lanes to draw on".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                let Some(original) = self.project.clips.get(source) else {
                    self.message = Some("the clip to copy is not there any more".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                let clip = Clip {
                    lane: lane_id,
                    start,
                    ..original.clone()
                };
                let is_notes = matches!(clip.source, ClipSource::Notes(_));
                if let Ok(command) = self.apply_for::<AddClip>(Box::new(AddClip::new(clip)))
                    && let Some(id) = command.id()
                {
                    created.push(id);
                    // Opened, as a drawn clip is: you put it down to work in
                    // it. A copied automation block is edited where it sits.
                    if is_notes {
                        self.clip = id;
                    }
                }
                self.let_go();
                self.republish();
                self.touch();
            }
            // A fade handle, dragged (TDD §15.2). The canvas speaks in
            // fractions of the block; the clip's fades are in frames of its
            // own audio, so the fraction is taken of the trimmed range —
            // which is the same conversion `audio_preview` makes the other
            // way, so the handle lands where the block draws the fade.
            // Through `SetAudioClip`, whose `merge_with` folds a drag into
            // one undo entry; no `break_gesture`, for the same reason a point
            // drag has none — the window says when the mouse came up.
            ArrangeEdit::SetFade {
                clip,
                end,
                fraction,
            } => {
                let Some(ClipSource::Audio(data)) = self.project.clips.get(clip).map(|c| &c.source)
                else {
                    self.message = Some("only an audio clip has a fade".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                let mut data = data.clone();
                let frames = (f64::from(fraction.clamp(0.0, 1.0)) * data.source_frames() as f64)
                    .round() as fontelle_types::Sample;
                match end {
                    fontelle_ui::canvas::FadeEnd::In => data.fade_in.frames = frames,
                    fontelle_ui::canvas::FadeEnd::Out => data.fade_out.frames = frames,
                }
                self.run(Box::new(fontelle_model::SetAudioClip::new(clip, data)));
            }
            // The same fade on several takes (board report #57): one
            // `SetAudioClips`, whose `merge_with` folds a whole drag into one
            // undo, as `SetAudioClip` does for one.
            ArrangeEdit::SetFades { end, fades } => {
                let items: Vec<(ClipId, fontelle_types::AudioClipData)> = fades
                    .into_iter()
                    .filter_map(|(clip, fraction)| {
                        let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
                            return None;
                        };
                        let mut data = data.clone();
                        let frames = (f64::from(fraction.clamp(0.0, 1.0))
                            * data.source_frames() as f64)
                            .round() as fontelle_types::Sample;
                        match end {
                            fontelle_ui::canvas::FadeEnd::In => data.fade_in.frames = frames,
                            fontelle_ui::canvas::FadeEnd::Out => data.fade_out.frames = frames,
                        }
                        Some((clip, data))
                    })
                    .collect();
                if !items.is_empty() {
                    self.run(Box::new(fontelle_model::SetAudioClips::new(items)));
                }
            }
            ArrangeEdit::SetFadeTensions {
                end,
                clips,
                tension,
            } => {
                let tension = tension.clamp(-1.0, 1.0);
                let items: Vec<(ClipId, fontelle_types::AudioClipData)> = clips
                    .into_iter()
                    .filter_map(|clip| {
                        let ClipSource::Audio(data) = &self.project.clips.get(clip)?.source else {
                            return None;
                        };
                        let mut data = data.clone();
                        match end {
                            fontelle_ui::canvas::FadeEnd::In => data.fade_in.tension = tension,
                            fontelle_ui::canvas::FadeEnd::Out => data.fade_out.tension = tension,
                        }
                        Some((clip, data))
                    })
                    .collect();
                if !items.is_empty() {
                    self.run(Box::new(fontelle_model::SetAudioClips::new(items)));
                }
            }
            ArrangeEdit::SetFadeTension { clip, end, tension } => {
                let Some(ClipSource::Audio(data)) = self.project.clips.get(clip).map(|c| &c.source)
                else {
                    self.message = Some("only an audio clip has a fade".to_string());
                    return Created {
                        clips: created,
                        points,
                    };
                };
                let mut data = data.clone();
                let tension = tension.clamp(-1.0, 1.0);
                match end {
                    fontelle_ui::canvas::FadeEnd::In => data.fade_in.tension = tension,
                    fontelle_ui::canvas::FadeEnd::Out => data.fade_out.tension = tension,
                }
                self.run(Box::new(fontelle_model::SetAudioClip::new(clip, data)));
            }
            ArrangeEdit::Split { cuts } => {
                // One command per clip, and **one gesture**: a line drawn
                // across four rows is one thing somebody did, so `break_gesture`
                // comes after the lot rather than between them.
                //
                // Deliberately no `created` here: the halves a cut makes are
                // not a new selection. `clips_inserted` would make them one,
                // and a cut that left you holding four clips you did not
                // choose is a cut you have to click somewhere to escape.
                for (id, at) in cuts {
                    self.run(Box::new(fontelle_model::SplitClip::new(id, at)));
                }
                self.let_go();
                self.republish();
                self.touch();
            }
            ArrangeEdit::SetStretch { ids, stretch } => {
                // No `break_gesture`, for the reason `SetLoop` gives: this is
                // the first step of an edge drag. A note clip in the list is
                // skipped rather than refused — the canvas does not name one,
                // and a stale id is not a reason to stop the audio clip
                // beside it hearing.
                for id in ids {
                    let Some(clip) = self.project.clips.get(id) else {
                        continue;
                    };
                    let ClipSource::Audio(data) = &clip.source else {
                        continue;
                    };
                    if data.stretch == stretch {
                        continue;
                    }
                    // Through `with_stretch`, which is what keeps the sound
                    // where it was when the switch goes off — see
                    // `fontelle_model::with_stretch`.
                    let data =
                        fontelle_model::with_stretch(data, clip, &self.project.tempo_map, stretch);
                    self.run(Box::new(fontelle_model::SetAudioClip::new(id, data)));
                }
            }
            ArrangeEdit::SetLoop { ids, loop_length } => {
                // No `break_gesture`: this arrives as the first step of a
                // Shift-drag on a clip's edge, and the resize steps that
                // follow it belong to the same gesture and the same undo
                // entry.
                for id in ids {
                    self.run(Box::new(fontelle_model::SetClipLoop::new(id, loop_length)));
                }
            }
            ArrangeEdit::Copy(ids) => {
                // In document order, so the shape of a multi-clip copy is the
                // shape it had — and taken *now*, whole, because a cut is
                // about to remove the originals.
                let mut taken: Vec<Clip> = ids
                    .iter()
                    .filter_map(|id| self.project.clips.get(*id).cloned())
                    .collect();
                taken.sort_by_key(|c| c.start);
                if !taken.is_empty() {
                    self.clip_clipboard = taken;
                }
                // A copy changes no document state, so no command and no undo
                // entry — and deliberately no `revision` bump either.
                return Created {
                    clips: created,
                    points,
                };
            }
            ArrangeEdit::Paste { at } => {
                if self.clip_clipboard.is_empty() {
                    return Created {
                        clips: created,
                        points,
                    };
                }
                let earliest = self.clip_clipboard.first().map_or(0, |c| c.start);
                // A lane the project no longer has would make every paste
                // fail; falling back to the first is the only other honest
                // answer, and it puts the clip somewhere the person can see.
                let lanes = self.lane_ids();
                let clips: Vec<Clip> = self
                    .clip_clipboard
                    .iter()
                    .map(|clip| {
                        let mut copy = clip.clone();
                        copy.start = (at + (clip.start - earliest)).max(0);
                        if self.project.lanes.get(copy.lane).is_none()
                            && let Some(first) = lanes.first()
                        {
                            copy.lane = *first;
                        }
                        copy
                    })
                    .collect();
                for clip in clips {
                    match self.apply_for::<AddClip>(Box::new(AddClip::new(clip))) {
                        Ok(command) => created.extend(command.id()),
                        Err(e) => {
                            eprintln!("Fontelle: {e}");
                            self.message = Some(e);
                        }
                    }
                }
                self.republish();
                self.let_go();
            }
            // --- the points of an automation block, edited where it sits ---
            ArrangeEdit::AddPoint { clip, tick, value } => {
                let point = fontelle_model::AutomationPoint {
                    tick,
                    value,
                    curve: fontelle_model::CurveShape::Linear,
                    tension: 0.0,
                };
                if let Ok(command) = self.apply_for::<fontelle_model::AddAutomationPoint>(Box::new(
                    fontelle_model::AddAutomationPoint::new(clip, point),
                )) {
                    // The point the click just made is the one the drag that
                    // follows moves — the same handshake drawing a note has.
                    points.extend(command.id());
                }
                self.let_go();
                self.republish();
            }
            ArrangeEdit::MovePoints {
                clip,
                ids,
                tick_delta,
                value_delta,
            } => {
                // No `break_gesture`: a drag is sixty of these and one entry
                // on the history, and only the window knows the mouse came up.
                self.run(Box::new(fontelle_model::MoveAutomationPoints::new(
                    clip,
                    ids,
                    tick_delta,
                    value_delta,
                )));
            }
            ArrangeEdit::RemovePoints { clip, ids } => {
                self.run(Box::new(fontelle_model::RemoveAutomationPoints::new(
                    clip, ids,
                )));
                self.let_go();
            }
            ArrangeEdit::SetPointCurve { clip, ids, curve } => {
                self.run(Box::new(fontelle_model::SetPointCurve::new(
                    clip, ids, curve,
                )));
                self.let_go();
            }
        }
        self.touch();
        Created {
            clips: created,
            points,
        }
    }

    fn open_clip(&mut self, clip: ClipId) {
        let Some(open) = self.project.clips.get(clip) else {
            return;
        };
        // A block opens what is in it, whichever kind it is — the same
        // handshake a note clip has always had, for the other kind of clip.
        if let ClipSource::Automation(_) = &open.source {
            // An automation block is edited where it sits, so opening one is
            // only a matter of saying which block is in hand.
            self.automation_clip = Some(clip);
            self.touch();
            return;
        }
        self.clip = clip;
        // The rack follows **what plays in the clip** — read off its notes,
        // never off the channel it was drawn with. Ty: *"clicking on that
        // clip to select it does not select the instrument thats actually
        // playing in the channel rack instead it selects the original
        // instrument that was tied to that clip."* One instrument in it is
        // that one; several keep a selection that already plays there (you
        // were writing that part) and otherwise take the one with the most
        // notes; an empty clip is the one it was drawn with. A second click
        // steps through them (`cycle_clip_channel`). The caption and the
        // colour read the same `ClipChannels`, so the block and the rack
        // cannot disagree about what a clip is.
        let current = self.selected_channel_id();
        let wanted = self
            .clip_channels(clip)
            .and_then(|channels| channels.on_open(current));
        self.select_channel_id(wanted);
        self.touch();
    }

    fn cycle_clip_channel(&mut self, clip: ClipId) {
        let current = self.selected_channel_id();
        let wanted = self
            .clip_channels(clip)
            .and_then(|channels| channels.cycled(current));
        self.select_channel_id(wanted);
        self.touch();
    }

    fn song_length(&self) -> Tick {
        self.song_ticks()
    }

    fn playhead_song_tick(&self, position_sample: Sample) -> Tick {
        self.effective_tempo.sample_to_tick(position_sample.max(0))
    }

    fn sample_of_song_tick(&self, tick: Tick) -> Sample {
        self.effective_tempo.tick_to_sample(tick.max(0))
    }

    fn toggle_lane_mute(&mut self, lane: usize) {
        let Some(id) = self.lane_ids().get(lane).copied() else {
            return;
        };
        let now = self.project.lanes.get(id).is_some_and(|l| l.muted);
        self.run(Box::new(SetFlag::new(FlagTarget::LaneMuted(id), !now)));
        self.let_go();
        self.touch();
    }

    fn lane_style(&self) -> bool {
        self.project.lane_routing.mode == fontelle_model::RoutingMode::Lane
    }

    fn toggle_lane_solo(&mut self, lane: usize) {
        let Some(id) = self.lane_ids().get(lane).copied() else {
            return;
        };
        // This studio's own (`Lane::soloed`): set directly, not undoable.
        if let Some(l) = self.project.lanes.get_mut(id) {
            l.soloed = !l.soloed;
        }
        self.republish();
        self.touch();
    }

    fn remove_lanes(&mut self, lanes: Vec<usize>) {
        let ids = self.lane_ids();
        let mut chosen: Vec<LaneId> = lanes.iter().filter_map(|i| ids.get(*i).copied()).collect();
        chosen.sort_unstable();
        chosen.dedup();
        // A song keeps a row: all of them chosen, the top one stays.
        if chosen.len() >= ids.len() {
            chosen.retain(|id| Some(id) != ids.first());
        }
        if chosen.is_empty() {
            return;
        }
        if chosen.len() == 1 {
            let index = ids.iter().position(|id| *id == chosen[0]).unwrap_or(0);
            self.remove_lane(index);
            return;
        }
        let opened = self
            .project
            .clips
            .get(self.clip)
            .is_some_and(|clip| chosen.contains(&clip.lane));
        let label = format!("Delete {} lanes", chosen.len());
        let parts: Vec<Box<dyn Command>> = chosen
            .into_iter()
            .map(|id| Box::new(fontelle_model::RemoveLane::new(id)) as Box<dyn Command>)
            .collect();
        self.run(Box::new(fontelle_model::Compound::new(label, parts)));
        self.let_go();
        if opened && let Some(next) = Self::first_clip(&self.project) {
            self.clip = next;
            self.selected = self.channel_index_of_clip().unwrap_or(self.selected);
        }
        self.dirty = true;
        self.rebuild_graph();
    }

    fn set_lanes_muted(&mut self, lanes: Vec<usize>, muted: bool) {
        let ids = self.lane_ids();
        let parts: Vec<Box<dyn Command>> = lanes
            .iter()
            .filter_map(|i| ids.get(*i).copied())
            .filter(|id| {
                self.project
                    .lanes
                    .get(*id)
                    .is_some_and(|l| l.muted != muted)
            })
            .map(|id| Box::new(SetFlag::new(FlagTarget::LaneMuted(id), muted)) as Box<dyn Command>)
            .collect();
        if parts.is_empty() {
            return;
        }
        let label = if muted { "Mute lanes" } else { "Unmute lanes" };
        self.run(Box::new(fontelle_model::Compound::new(label, parts)));
        self.let_go();
        self.touch();
    }

    fn set_lanes_soloed(&mut self, lanes: Vec<usize>, soloed: bool) {
        // This studio's own (`Lane::soloed`): set directly, not undoable.
        let ids = self.lane_ids();
        for id in lanes.iter().filter_map(|i| ids.get(*i)) {
            if let Some(l) = self.project.lanes.get_mut(*id) {
                l.soloed = soloed;
            }
        }
        self.republish();
        self.touch();
    }

    fn move_lanes(&mut self, lanes: Vec<usize>, delta: isize) {
        let count = self.lane_ids().len();
        let mut lanes = lanes;
        lanes.sort_unstable();
        lanes.dedup();
        // The block cannot leave the stack: refused whole rather than
        // squeezing at the edge.
        let fits = lanes.iter().all(|i| {
            let to = *i as isize + delta;
            to >= 0 && (to as usize) < count
        });
        if lanes.is_empty() || !fits || delta == 0 {
            return;
        }
        // Up, the top one first; down, the bottom one first — so each steps
        // into room the one before it has left.
        if delta > 0 {
            lanes.reverse();
        }
        let step = delta.signum();
        let mut parts: Vec<Box<dyn Command>> = Vec::new();
        for _ in 0..delta.abs() {
            for lane in &lanes {
                parts.push(Box::new(fontelle_model::MoveLane::new(*lane, step)));
            }
            for lane in &mut lanes {
                *lane = (*lane as isize + step) as usize;
            }
        }
        self.run(Box::new(fontelle_model::Compound::new("Move lanes", parts)));
        self.let_go();
        self.dirty = true;
        self.touch();
    }

    fn move_lane(&mut self, lane: usize, delta: isize) {
        self.run(Box::new(fontelle_model::MoveLane::new(lane, delta)));
        self.let_go();
        self.dirty = true;
        // The arrangement re-reads its rows only when this moves — a reorder
        // that forgot it would be a document that had changed and a window
        // that had not.
        self.touch();
    }

    fn keep_take(&mut self, end_sample: Sample) -> usize {
        // One last drain: the events between the previous pump and the stop
        // are the end of the performance, and they are the ones somebody just
        // played.
        if let Some(capture) = &mut self.capture {
            capture.drain_into(&mut self.take);
        }
        let events = std::mem::take(&mut self.take);
        if events.is_empty() {
            return 0;
        }
        self.used(crate::install_ping::Feature::Recording);

        // Read in **song** ticks first, by the clock the transport was
        // playing to, and only then decided where it goes. It used to be
        // read against the open clip's start, whatever that clip was — so a
        // take played before it was dropped, one played after it was kept
        // where it could not sound, and one with nothing open was refused,
        // each reported as "recorded N notes". *"One minute is deletes the
        // notes after the other it keeps them."*
        let looping = self.transport.as_ref().and_then(|transport| {
            transport
                .is_looping()
                .then(|| transport.loop_range_sample())
        });
        let source = fontelle_model::notes_from_looped_capture(
            &events,
            &self.effective_tempo,
            0,
            end_sample,
            looping,
        );
        let ClipSource::Notes(data) = source else {
            return 0; // a capture is always a note clip
        };
        let mut notes: Vec<Note> = data.notes.values().cloned().collect();
        let Some(first) = notes.iter().map(|note| note.start).min() else {
            // Played nothing, or only note-offs from a key that was already
            // down when recording began. Not a failure, and not an empty clip.
            return 0;
        };
        let last = notes
            .iter()
            .map(|note| note.start + note.length)
            .max()
            .unwrap_or(first);

        // Into the open clip when it is a clip of notes and the take began
        // over it; otherwise into a clip of its own, made where it was
        // played. An audio block that was clicked is "open" too, and a take
        // written into it was refused outright.
        let over = self.project.clips.get(self.clip).filter(|clip| {
            (clip.start..clip.start + clip.length).contains(&first)
                && self
                    .project
                    .clip_source(self.clip)
                    .is_some_and(|source| matches!(source.as_ref(), ClipSource::Notes(_)))
        });
        let (home, offset, end) = match over {
            Some(clip) => (self.note_target(), clip.start, clip.start + clip.length),
            None => match self.clip_for_take(first, last) {
                Some((clip, start, end)) => (fontelle_model::NoteHome::Clip(clip), start, end),
                None => return 0,
            },
        };
        let past = notes.iter().filter(|note| note.start >= end).count();
        for note in &mut notes {
            note.start -= offset;
        }
        // Through `AddNotes` like every other way notes arrive — so a take
        // is one undo entry and can be taken back like anything else — and
        // counted by what it *kept*, not by what was played.
        let kept = self.insert(home, notes).len();
        if kept > 0 && past > 0 {
            self.message = Some(format!(
                "{past} of the notes you played run past the clip's end and will not sound \
                 until it is lengthened"
            ));
        }
        self.touch();
        kept
    }

    fn discard_take(&mut self) {
        if let Some(capture) = &mut self.capture {
            capture.drain_into(&mut self.take);
        }
        self.take.clear();
    }

    fn pump(&mut self) {
        self.pump_install_ping();
        self.pump_previews();
        self.watch_output();
        // Lane-style's upkeep for an edit nobody let go of — a key press has
        // no mouse-up — once the history has stood still a moment.
        if let Some((generation, since)) = self.lanes_unsettled {
            if generation != self.history.generation() {
                self.lanes_unsettled = Some((self.history.generation(), std::time::Instant::now()));
            } else if since.elapsed() >= std::time::Duration::from_millis(1200) {
                self.settle_lanes(true);
            }
        }
        // **A project that names plugins is hosted on the first frame.** The
        // graph this session was handed was built with no rack (`main.rs`
        // realises before the session exists), so an LSP sampler in a
        // reopened project sat silent, with an empty panel, until the first
        // edit rebuilt the graph. Once, here: every builder has run and the
        // settings' plugin folders are known by the first pump.
        if !self.plugins_hosted {
            self.plugins_hosted = true;
            if !crate::plugin_slots(&self.project).is_empty() {
                self.rebuild_graph();
            }
        }
        // The same for a vocal track the graph has no player for yet — a
        // reopened song with one, or a channel turned into one by a
        // collaborator's edit.
        if self.vocal.needs_players(&self.project) {
            self.rebuild_graph();
        }
        let playhead = self.transport.as_ref().map(|t| {
            t.position_sample().max(0) as f64 / f64::from(self.options.sample_rate.max(1))
        });
        self.vocal.pump(playhead);
        self.vocal.pump_installs();
        if !self.vocal.messages.is_empty() {
            self.message = self.vocal.messages.pop();
            self.vocal.messages.clear();
            self.republish();
            self.touch();
        }
        self.pump_singer_editor();
        // Emptied every pass, so the ring never fills while a long take is
        // being played — the same rule the CLI's own recording loop follows.
        if let Some(capture) = &mut self.capture {
            capture.drain_into(&mut self.take);
        }
        // And the audio input's, for the same reason: a ring nobody empties
        // fills, and a full ring is a take with a hole in it. **Always
        // drained, kept only while recording** — the stream is open for as
        // long as a track names an input, so a microphone left plugged in
        // would otherwise grow a take for as long as the window stayed open.
        if let Some(input) = &mut self.input {
            let mut block = Vec::new();
            input.drain_into(&mut block);
            if self.capturing && !block.is_empty() {
                self.input_take.push(&block);
            }
        }
        // Where opening a project with an armed strip in it starts monitoring
        // without anybody pressing anything, and where clearing an input
        // closes the device. Cheap when nothing has changed.
        self.sync_audio_input();
        if let Some(graphs) = &mut self.graphs {
            // Where a `CompiledGraph` the audio thread stopped using is freed:
            // on this thread, never on that one (INVARIANT 1).
            graphs.pump();
        }
        // And where the collection's presets arrive while it is being read —
        // see [`PresetIndex`]. The revision moves so the list redraws with
        // what has landed, which is what makes a long scan look like a list
        // filling in rather than like a window that has stopped.
        if self.preset_index.drain() {
            self.touch();
        }
        // Only a comparison here; anything that touches the socket happens
        // on the presence's own thread, and only when this changes.
        let playing = self.transport.as_ref().is_some_and(|t| t.is_playing());
        let song = self
            .settings
            .discord_song_name
            .then_some(self.project.meta.name.as_str());
        self.discord
            .update(self.settings.discord_status, song, playing);
    }
}

/// One preset, somewhere in the collection — a row of the search index.
///
/// The *name* is what is searched and the path is what is opened. Kept flat
/// rather than as a map from file to presets, because the ordering the panel
/// wants (the open soundfont first, then everything else) is decided per
/// search and not once.
#[derive(Debug, Clone)]
pub struct PresetHit {
    pub file: PathBuf,
    /// What the browser calls the soundfont — its file stem.
    pub file_name: String,
    /// Which preset inside that file, as [`fontelle_assets::list_presets`]
    /// numbers them.
    pub index: usize,
    pub name: String,
    pub bank: u16,
    pub program: u16,
}

/// The collection's presets, read on a thread of its own.
///
/// Asked for from using the browser: *"we are not able to search for sounds
/// from within ALL of our soundfonts!"*.
///
/// **Why a thread.** Listing a soundfont's presets means reading and parsing
/// the whole file — `fontelle_assets::list_presets` does — and a collection is
/// hundreds of megabytes across dozens of files. Doing that on the UI thread
/// the first time somebody types a letter would freeze the window for seconds,
/// which is a worse feature than no feature. So the scan runs behind a channel
/// and the results arrive in [`Session::pump`], the same place the graph's
/// leavings are freed; the list fills in as they land.
#[derive(Default)]
struct PresetIndex {
    hits: Vec<PresetHit>,
    /// The receiving end while a scan is running. `None` when there is no scan
    /// — either because none has been asked for, or because the last one
    /// finished.
    incoming: Option<std::sync::mpsc::Receiver<Vec<PresetHit>>>,
    /// Whether what `hits` holds describes the bank as it is now. Cleared when
    /// the collection changes under it.
    ready: bool,
    /// How many files have been read, and how many there are — for the status
    /// line, which otherwise looks like a search that found nothing.
    scanned: usize,
    total: usize,
}

impl PresetIndex {
    /// Starts a scan of `files`, throwing away anything an earlier one found.
    fn start(&mut self, files: Vec<PathBuf>) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.hits.clear();
        self.ready = false;
        self.scanned = 0;
        self.total = files.len();
        self.incoming = Some(rx);
        std::thread::spawn(move || {
            for path in files {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                // A file that will not parse is not an error here: the browser
                // already says so where it lists it, and one bad soundfont
                // must not stop the other sixty being searchable.
                let presets = fontelle_assets::list_presets(&path).unwrap_or_default();
                let hits = presets
                    .into_iter()
                    .map(|preset| PresetHit {
                        file: path.clone(),
                        file_name: name.clone(),
                        index: preset.index,
                        name: preset.name,
                        bank: preset.bank,
                        program: preset.program,
                    })
                    .collect();
                // A send that fails is a window that has closed. Stop.
                if tx.send(hits).is_err() {
                    return;
                }
            }
        });
    }

    /// Takes whatever the scan has finished since the last call. Returns
    /// whether anything arrived, which is what decides a redraw.
    fn drain(&mut self) -> bool {
        let Some(rx) = &self.incoming else {
            return false;
        };
        let mut moved = false;
        loop {
            match rx.try_recv() {
                Ok(hits) => {
                    self.hits.extend(hits);
                    self.scanned += 1;
                    moved = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // The worker is done and gone.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.incoming = None;
                    self.ready = true;
                    moved = true;
                    break;
                }
            }
        }
        moved
    }

    fn running(&self) -> bool {
        self.incoming.is_some()
    }
}

/// One row of the browser's preset list.
enum PresetRow {
    /// A heading naming the soundfont the rows under it came from. Not
    /// something to click.
    Group { name: String, detail: String },
    /// A preset: which file it is in, and which preset of that file.
    Preset {
        file: PathBuf,
        index: usize,
        name: String,
        detail: String,
    },
}

/// A file size a person can read at a glance.
///
/// Rounded hard and never more than one decimal: the browser is a list, and the
/// question it answers is "is this the 4 MB one or the 300 MB one".
fn human_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb < 1.0 {
        format!("{} kB", (bytes as f64 / 1024.0).round() as u64)
    } else if mb < 10.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{} MB", mb.round() as u64)
    }
}

/// A `.mid` file that holds more than one part, waiting on the question
/// *"import them all as separate tracks, or only one of them?"*.
///
/// The survey is kept rather than the parts themselves: a survey builds
/// nothing, so a question that is never answered has cost a file read and no
/// document at all.
pub struct PendingImport {
    pub path: PathBuf,
    pub survey: fontelle_assets::MidiSurvey,
}

/// Enough distinct row colours that an imported file does not arrive as
/// sixteen identical rows.
/// The blue every lane and channel is made in — so the colour of nothing
/// in particular, which [`Session::clip_color`] looks past.
const UNCOLOURED: [u8; 4] = [0x4f, 0x8f, 0xd0, 0xff];

const IMPORT_COLOURS: [[u8; 4]; 8] = [
    [0x4f, 0x8f, 0xd0, 0xff],
    [0xd0, 0x7f, 0x4f, 0xff],
    [0x6f, 0xc0, 0x7f, 0xff],
    [0xc0, 0x6f, 0xb0, 0xff],
    [0xd0, 0xc0, 0x5f, 0xff],
    [0x5f, 0xc0, 0xc0, 0xff],
    [0x9f, 0x8f, 0xd0, 0xff],
    [0xa0, 0xa0, 0xa0, 0xff],
];

/// A file's name without its extension — what an import calls itself.
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The browser's rows, from a scan.
///
/// A free function rather than a method because both lists want it and neither
/// wants the other's: what can go on a channel and what can go in an insert
/// are two questions the scan already answers (`PluginInfo::is_instrument`).
fn listings<'a>(
    found: impl Iterator<Item = &'a fontelle_host::PluginInfo>,
) -> Vec<fontelle_ui::PluginListing> {
    found
        .map(|plugin| fontelle_ui::PluginListing {
            name: plugin.name.clone(),
            vendor: plugin.vendor.clone(),
            key: plugin.key.clone(),
        })
        .collect()
}

// ---------------------------------------------------------------- presets

/// The preset system's half of the session (`docs/flopsynth-plan.md` §P).
///
/// Everything here is device-agnostic on purpose. A device contributes two
/// things and nothing else — **what kind it is** and **what its state is** —
/// and the eight methods below are the same eight for a channel playing
/// Flopsynth, an insert holding a reverb and a slot hosting somebody's CLAP.
/// That is the whole argument of §P: a preset system for every device is a
/// type and a folder walk rather than a feature per plugin.
impl Session {
    /// Which device the bar is for, as the bank names one.
    fn preset_device(&self, device: PresetDevice) -> Option<fontelle_types::DeviceKind> {
        use fontelle_types::{DeviceKind, InstrumentKind};
        match device {
            PresetDevice::Instrument | PresetDevice::Channel { .. } => {
                let id = self.device_channel(device)?;
                let index = match device {
                    PresetDevice::Channel { index } => index,
                    _ => self.selected,
                };
                let channel = self.project.channels.get(id)?;
                let kind = channel.instrument.or_else(|| self.channel_kind(index))?;
                // A channel playing somebody else's plugin is a device named
                // by *which* plugin, not by the fact that it is one: a Diva
                // preset is no use to Surge.
                match (kind, &channel.plugin) {
                    (InstrumentKind::Plugin, Some(state)) => {
                        Some(DeviceKind::Plugin(state.key.clone()))
                    }
                    (InstrumentKind::Plugin, None) => None,
                    (kind, _) => Some(DeviceKind::Instrument(kind)),
                }
            }
            PresetDevice::Insert { strip, slot } => {
                let track = self.mixer_track_ids().get(strip).copied()?;
                let insert = self.project.mixer.tracks.get(track)?.inserts.get(slot)?;
                Some(match &insert.plugin {
                    Some(state) => DeviceKind::Plugin(state.key.clone()),
                    None => DeviceKind::Effect(insert.config.kind()),
                })
            }
            // One kind for every track, not one per track: a chain saved off a
            // vocal is exactly the thing you want on a different vocal.
            PresetDevice::Track { strip } => {
                self.mixer_track_ids().get(strip).copied()?;
                Some(DeviceKind::Track)
            }
        }
    }

    /// What this device's state is, in the shape a preset file holds.
    fn preset_payload(&self, device: PresetDevice) -> Option<fontelle_types::PresetPayload> {
        use fontelle_types::PresetPayload;
        match device {
            PresetDevice::Instrument | PresetDevice::Channel { .. } => {
                let id = self.device_channel(device)?;
                let channel = self.project.channels.get(id)?;
                if channel.instrument == Some(fontelle_types::InstrumentKind::Plugin) {
                    return channel.plugin.clone().map(PresetPayload::Plugin);
                }
                channel.patch_data.clone().map(PresetPayload::Patch)
            }
            PresetDevice::Insert { strip, slot } => {
                let track = self.mixer_track_ids().get(strip).copied()?;
                let insert = self.project.mixer.tracks.get(track)?.inserts.get(slot)?;
                Some(match (&insert.plugin, &insert.disgusting_beat) {
                    (Some(state), _) => PresetPayload::Plugin(state.clone()),
                    // A DisgustingBeat saves its curves with its knobs: a
                    // preset for this device with no curves in it is a preset
                    // for a wire.
                    (None, Some(bank)) => {
                        let fontelle_types::EffectConfig::DisgustingBeat(config) = insert.config
                        else {
                            return Some(PresetPayload::Effect(insert.config));
                        };
                        PresetPayload::DisgustingBeat(fontelle_types::DisgustingBeatPreset {
                            config,
                            bank: (**bank).clone(),
                        })
                    }
                    (None, None) => PresetPayload::Effect(insert.config),
                })
            }
            PresetDevice::Track { strip } => Some(PresetPayload::Track(self.track_chain(strip)?)),
        }
    }

    /// A track's chain, in the shape a preset holds it.
    ///
    /// **Hosted plugins are left out**, with the built-in inserts either side
    /// of them kept: a preset naming a plugin this machine has not got could
    /// only fail at load, and failing quietly part-way down a chain is the
    /// worst of the ways to fail. `save_track_chain` says how many it left.
    fn track_chain(&self, strip: usize) -> Option<fontelle_types::TrackChain> {
        let id = self.mixer_track_ids().get(strip).copied()?;
        let track = self.project.mixer.tracks.get(id)?;
        Some(fontelle_types::TrackChain {
            gain_db: track.gain_db,
            pan: track.pan,
            phase_invert: track.phase_invert,
            inserts: track
                .inserts
                .iter()
                .filter(|slot| slot.plugin.is_none())
                .map(|slot| fontelle_types::TrackInsert {
                    config: slot.config,
                    bypassed: slot.bypassed,
                    preset: slot.preset.clone(),
                    disgusting_beat: None,
                })
                .collect(),
        })
    }

    /// How many inserts a saved chain would leave behind, so the message can
    /// say so rather than the preset quietly being short.
    fn plugins_in_chain(&self, strip: usize) -> usize {
        self.mixer_track_ids()
            .get(strip)
            .copied()
            .and_then(|id| self.project.mixer.tracks.get(id))
            .map_or(0, |track| {
                track
                    .inserts
                    .iter()
                    .filter(|slot| slot.plugin.is_some())
                    .count()
            })
    }

    /// The preset this device says it was loaded from, if it says one.
    fn preset_ref(&self, device: PresetDevice) -> Option<fontelle_types::PresetRef> {
        match device {
            PresetDevice::Instrument | PresetDevice::Channel { .. } => {
                let id = self.device_channel(device)?;
                self.project.channels.get(id)?.preset.clone()
            }
            PresetDevice::Insert { strip, slot } => {
                let track = self.mixer_track_ids().get(strip).copied()?;
                self.project
                    .mixer
                    .tracks
                    .get(track)?
                    .inserts
                    .get(slot)?
                    .preset
                    .clone()
            }
            // A track does not remember which chain it came from. There is no
            // bar to say so in, and a `*` nobody can see is a fact nobody can
            // use — see `PresetDevice::Track`.
            PresetDevice::Track { .. } => None,
        }
    }

    /// Where a command writes this device.
    fn preset_target(&self, device: PresetDevice) -> Option<fontelle_model::PresetTarget> {
        match device {
            PresetDevice::Instrument | PresetDevice::Channel { .. } => self
                .device_channel(device)
                .map(fontelle_model::PresetTarget::Channel),
            PresetDevice::Insert { strip, slot } => self
                .mixer_track_ids()
                .get(strip)
                .copied()
                .map(|track| fontelle_model::PresetTarget::Insert { track, index: slot }),
            // A chain is not written by `ApplyPreset`: it replaces a rack
            // rather than one device's state, and `ApplyTrackChain` is the
            // command for that. `apply_preset_entry` branches before it gets
            // here.
            PresetDevice::Track { .. } => None,
        }
    }

    /// What this device is when it has just been made — what a `*` is measured
    /// against on a device that came from no preset at all (§P.6).
    ///
    /// `None` for the devices that have no such thing: a soundfont player with
    /// a soundfont loaded, a sampler with a sample in it and a hosted plugin
    /// are all in states nobody can call "untouched", and a bar that guessed
    /// would be a `*` that never goes out.
    fn preset_init(&self, device: PresetDevice) -> Option<fontelle_types::PresetPayload> {
        use fontelle_types::{DeviceKind, PresetPayload};
        match self.preset_device(device)? {
            DeviceKind::Instrument(kind) => self.starter_patch(kind).map(PresetPayload::Patch),
            // A fresh DisgustingBeat is its knobs *and* twelve flat scenes:
            // without the bank, the bar would call a drawn-on DisgustingBeat
            // untouched.
            DeviceKind::Effect(fontelle_types::EffectKind::DisgustingBeat) => Some(
                PresetPayload::DisgustingBeat(fontelle_types::DisgustingBeatPreset {
                    config: fontelle_types::DisgustingBeatConfig::new(),
                    bank: fontelle_types::DisgustingBeatBank::new(),
                }),
            ),
            DeviceKind::Effect(kind) => Some(PresetPayload::Effect(
                fontelle_types::EffectConfig::new(kind),
            )),
            DeviceKind::Plugin(_) => None,
            // A track with nothing on it, at unity — which is exactly what a
            // fresh track is, so a bare track reads as "no preset" rather
            // than as one that has drifted.
            DeviceKind::Track => Some(PresetPayload::Track(fontelle_types::TrackChain::new())),
        }
    }

    /// What the bar shows for this device.
    pub fn preset_bar(&self, device: PresetDevice) -> fontelle_ui::canvas::PresetBarView {
        use fontelle_ui::canvas::PresetBarView;
        let Some(kind) = self.preset_device(device) else {
            return PresetBarView::default();
        };
        let payload = self.preset_payload(device);
        let reference = self.preset_ref(device);
        // §P.6, in one expression. A device with a ref is dirty when it no
        // longer matches the file; a device with none is dirty when it is not
        // what it would be fresh. A ref whose file has gone is dirty too —
        // there is nothing left to be clean against.
        let dirty = match (&reference, &payload) {
            // The plugin's own library has nothing to compare with: its
            // preset is a file only the plugin reads. Clean, then — the
            // alternative is a `*` that never goes out.
            (Some(reference), Some(_))
                if matches!(
                    reference.origin,
                    fontelle_types::PresetOrigin::Plugin | fontelle_types::PresetOrigin::Soundfont
                ) =>
            {
                false
            }
            (Some(reference), Some(payload)) => self
                .preset_bank
                .find(&kind, reference)
                .and_then(|entry| self.preset_bank.load(entry).ok())
                .is_none_or(|preset| preset.payload != *payload),
            (None, Some(payload)) => self
                .preset_init(device)
                .is_some_and(|init| init != *payload),
            _ => false,
        };
        let favourite = reference.as_ref().is_some_and(|reference| {
            self.settings
                .is_favorite(&fontelle_types::Favorite::Preset {
                    device: kind.clone(),
                    name: reference.name.clone(),
                    origin: reference.origin,
                    category: Some(reference.category.clone()),
                })
        });
        PresetBarView {
            can_save: reference
                .as_ref()
                .is_some_and(|r| r.origin == fontelle_types::PresetOrigin::User),
            name: reference.as_ref().map(|r| r.name.clone()),
            category: reference
                .as_ref()
                .map(|r| r.category.clone())
                .unwrap_or_default(),
            origin: reference.as_ref().map(|r| r.origin),
            dirty,
            favourite,
        }
    }

    /// Every preset this device could be loaded with, in the bank's order.
    pub fn preset_choices(&self, device: PresetDevice) -> Vec<fontelle_ui::canvas::PresetChoice> {
        let Some(kind) = self.preset_device(device) else {
            return Vec::new();
        };
        self.preset_bank
            .for_device(&kind)
            .into_iter()
            .map(|entry| fontelle_ui::canvas::PresetChoice {
                favourite: self
                    .settings
                    .is_favorite(&fontelle_types::Favorite::Preset {
                        device: kind.clone(),
                        name: entry.name.clone(),
                        origin: entry.origin,
                        category: Some(entry.category.clone()),
                    }),
                name: entry.name.clone(),
                category: entry.category.clone(),
                origin: entry.origin,
                tags: entry.tags.clone(),
                notes: entry.notes.clone(),
            })
            .collect()
    }

    /// The categories this device has presets in — the Presets page's left
    /// column, and the list "Save as…" offers.
    pub fn preset_categories(&self, device: PresetDevice) -> Vec<String> {
        match self.preset_device(device) {
            Some(kind) => self.preset_bank.categories(&kind),
            None => Vec::new(),
        }
    }

    /// Loads the preset at `index` of [`preset_choices`](Self::preset_choices).
    ///
    /// **One undo entry**, which is what `ApplyPreset` is for, and for a
    /// channel it carries the rename too: a rack row still saying "SoundFont"
    /// over a synth preset is the loudest "nothing happened" it can give.
    pub fn apply_preset(&mut self, device: PresetDevice, index: usize) {
        if let Err(why) = self.try_apply_preset(device, index) {
            self.message = Some(why);
        }
    }

    fn try_apply_preset(&mut self, device: PresetDevice, index: usize) -> Result<(), String> {
        let kind = self
            .preset_device(device)
            .ok_or("there is no device here to load a preset onto")?;
        let entry = self
            .preset_bank
            .for_device(&kind)
            .into_iter()
            .nth(index)
            .ok_or("that preset is not in the bank")?
            .clone();
        self.apply_preset_entry(device, &entry)
    }

    /// Loads one entry of the bank onto `device`.
    ///
    /// **By entry rather than by position**, which is the half the browser
    /// needs: its rows are the whole bank, and a position in that list is not
    /// a position in the target device's own — a Flopsynth preset clicked
    /// while an Osc3 channel is selected would otherwise index the *Osc3*
    /// list and load whatever happened to be there. That defect is what this
    /// signature exists to make impossible.
    fn apply_preset_entry(
        &mut self,
        device: PresetDevice,
        entry: &crate::preset_bank::PresetEntry,
    ) -> Result<(), String> {
        // **A load ends a listen**, as choosing a channel does: the keys
        // went on playing the row last heard through the preview voice, and
        // the preset just loaded was not what sounded — *"stuck sounding
        // the same"* (2026-10-18).
        if self.previewing {
            self.previewing = false;
            self.publish_live_target();
        }
        // A plugin's own preset has no file this program can read: the
        // plugin loads it, below, once the target is known.
        let preset = match entry.origin {
            fontelle_types::PresetOrigin::Plugin => None,
            _ => Some(self.preset_bank.load(entry)?),
        };
        // **A chain is not a device's state**: it replaces the whole rack, so
        // it takes `ApplyTrackChain` rather than `ApplyPreset`, and it takes
        // it before `preset_target` is asked — a track has no `PresetTarget`
        // for the same reason.
        if let PresetDevice::Track { strip } = device {
            let Some(fontelle_types::Preset {
                payload: fontelle_types::PresetPayload::Track(chain),
                ..
            }) = preset
            else {
                return Err(format!("{} is not a track chain", entry.name));
            };
            let id = self
                .mixer_track_ids()
                .get(strip)
                .copied()
                .ok_or("that track is not there")?;
            self.run(Box::new(fontelle_model::ApplyTrackChain::new(id, chain)));
            self.let_go();
            self.dirty = true;
            self.rebuild_graph();
            self.touch();
            return Ok(());
        }
        let target = self
            .preset_target(device)
            .ok_or("that device is not there")?;
        // What is playing, into the document before the load replaces it, so
        // its undo goes back to that — see `capture_device_plugin`.
        if matches!(
            self.preset_device(device),
            Some(fontelle_types::DeviceKind::Plugin(_))
        ) {
            self.capture_device_plugin(device);
        }
        let preset = match preset {
            Some(preset) => preset,
            None => self.load_plugins_own(device, entry)?,
        };
        let name = preset.name.clone();
        let mut parts: Vec<Box<dyn Command>> = vec![Box::new(
            fontelle_model::ApplyPreset::from_bank(target, preset, entry.origin),
        )];
        if let fontelle_model::PresetTarget::Channel(channel) = target {
            parts.push(Box::new(fontelle_model::RenameChannel::new(
                channel,
                name.clone(),
            )));
        }
        self.run(Box::new(fontelle_model::Compound::new(
            "Load preset",
            parts,
        )));
        self.let_go();
        if let fontelle_model::PresetTarget::Channel(channel) = target {
            // A preset names no soundfont, so nothing goes in the map that
            // remembers which file a channel's sound came from.
            self.channel_presets.remove(&channel);
        }
        self.patch_cache = None;
        self.dirty = true;
        self.rebuild_graph();
        self.touch();
        Ok(())
    }

    /// The previous or next preset in this device's bank, wrapping.
    ///
    /// Wrapping because the bank is a **ring** with no ends: stopping at the
    /// last would mean knowing to go back through, which is `SettingRow`'s
    /// rule for a choice as against a number.
    pub fn step_preset(&mut self, device: PresetDevice, delta: i32) {
        let choices = self.preset_choices(device);
        if choices.is_empty() || delta == 0 {
            return;
        }
        let here = self.preset_ref(device).and_then(|reference| {
            choices.iter().position(|choice| {
                choice.name == reference.name
                    && choice.category == reference.category
                    && choice.origin == reference.origin
            })
        });
        let count = choices.len() as i32;
        let next = match here {
            Some(here) => (here as i32 + delta).rem_euclid(count),
            // From nowhere, a step forwards lands on the first and a step back
            // on the last — the same ring, entered at its seam.
            None if delta > 0 => 0,
            None => count - 1,
        };
        self.apply_preset(device, next as usize);
    }

    /// Writes this device's state over the file it was loaded from.
    ///
    /// Refused on a factory preset **here** as well as by the drawn-disabled
    /// button, because read-only is a rule and a disabled button is a
    /// courtesy.
    pub fn save_preset(&mut self, device: PresetDevice) {
        let reference = match self.preset_ref(device) {
            Some(reference) if reference.origin == fontelle_types::PresetOrigin::User => reference,
            Some(_) => {
                self.message =
                    Some("factory presets are read-only \u{2014} use Save as\u{2026}".to_string());
                return;
            }
            None => {
                self.message = Some(
                    "this has no preset to save over \u{2014} use Save as\u{2026}".to_string(),
                );
                return;
            }
        };
        self.save_preset_as(device, &reference.name, &reference.category);
    }

    /// Writes this device's state as a preset of the user's own.
    ///
    /// The document command runs **after** the file is on disk, so an undo of
    /// the save puts the old name back and leaves the file where it is: undo
    /// is not a delete (§P.5).
    pub fn save_preset_as(&mut self, device: PresetDevice, name: &str, category: &str) {
        if let Err(why) = self.try_save_preset_as(device, name, category) {
            self.message = Some(why);
        }
    }

    fn try_save_preset_as(
        &mut self,
        device: PresetDevice,
        name: &str,
        category: &str,
    ) -> Result<(), String> {
        let kind = self
            .preset_device(device)
            .ok_or("there is nothing here to save")?;
        if matches!(kind, fontelle_types::DeviceKind::Plugin(_)) {
            self.capture_device_plugin(device);
        }
        let payload = self
            .preset_payload(device)
            .ok_or("this device has no state to save")?;
        let preset = fontelle_types::Preset::new(kind, name, category, payload);
        // `true`: this is the one call that may replace a file, and both
        // buttons reach it — "Save" with the name it already has, "Save as…"
        // with a name the prompt has already asked about.
        let reference = self.preset_bank.save(&preset, true)?;
        // A track keeps no reference to the chain it was saved as: there is no
        // bar to show one in (`PresetDevice::Track`). What it does get is a
        // word about anything the save could not carry, because a chain that
        // came back two inserts short with nothing said would be blamed on the
        // load rather than on the save.
        if let PresetDevice::Track { strip } = device {
            let left = self.plugins_in_chain(strip);
            self.message = Some(match left {
                0 => format!("Saved track preset \u{201c}{name}\u{201d}"),
                1 => format!(
                    "Saved track preset \u{201c}{name}\u{201d} \u{2014} one hosted plugin left out"
                ),
                n => format!(
                    "Saved track preset \u{201c}{name}\u{201d} \u{2014} {n} hosted plugins left out"
                ),
            });
            self.dirty = true;
            self.touch();
            return Ok(());
        }
        let target = self
            .preset_target(device)
            .ok_or("that device is not there")?;
        self.run(Box::new(fontelle_model::SetPresetRef::new(
            target,
            Some(reference),
        )));
        self.let_go();
        self.dirty = true;
        self.touch();
        Ok(())
    }

    /// Stars one preset of this device's bank, by its place in
    /// [`Session::preset_choices`], or takes the star off — the Presets page's
    /// star on a row, which need not be the loaded preset.
    pub fn toggle_preset_star(&mut self, device: PresetDevice, index: usize) {
        let Some(kind) = self.preset_device(device) else {
            return;
        };
        let Some((name, origin, category)) = self
            .preset_bank
            .for_device(&kind)
            .get(index)
            .map(|entry| (entry.name.clone(), entry.origin, entry.category.clone()))
        else {
            return;
        };
        self.toggle_favorite(fontelle_types::Favorite::Preset {
            device: kind,
            name,
            origin,
            category: Some(category),
        });
    }

    /// Stars this device's preset, or takes the star off.
    pub fn toggle_preset_favorite(&mut self, device: PresetDevice) {
        let (Some(kind), Some(reference)) = (self.preset_device(device), self.preset_ref(device))
        else {
            // A star pressed with nothing to star said nothing, and read as a
            // star that did not work.
            self.message = Some("Load or save a preset to star it".to_string());
            self.touch();
            return;
        };
        self.toggle_favorite(fontelle_types::Favorite::Preset {
            device: kind,
            name: reference.name,
            origin: reference.origin,
            category: Some(reference.category),
        });
    }

    /// Deletes one of the user's presets, by position in
    /// [`preset_choices`](Self::preset_choices).
    pub fn delete_preset(&mut self, device: PresetDevice, index: usize) {
        let Some(kind) = self.preset_device(device) else {
            return;
        };
        let entry = self
            .preset_bank
            .for_device(&kind)
            .into_iter()
            .nth(index)
            .cloned();
        let Some(entry) = entry else { return };
        if let Err(why) = self.preset_bank.delete(&entry) {
            self.message = Some(why);
        }
        self.touch();
    }
}

// ------------------------------------------------------- the mod matrix ---

/// The modulation matrix, as the window asks about it
/// (`docs/flopsynth-plan.md` §8.4).
///
/// Every one of these is about the **selected channel's** patch, because the
/// matrix is per-voice and a voice belongs to a channel. An insert has no
/// matrix and never will: an effect is not per-voice (§3.6), which is why the
/// Effects page's knobs do not light up during a drag-to-assign.
impl Session {
    /// This patch, if it is one with a matrix.
    fn matrix_patch(&self) -> Option<fontelle_core::Patch> {
        self.selected_patch()
    }

    /// Puts an effect of `kind` on the end of the selected instrument's own
    /// chain (`docs/flopsynth-plan.md` §8.5). A kind the chain may not hold,
    /// or a chain that is full, is refused and nothing is written — the
    /// window only offers what would be taken, so neither is a case a person
    /// reaches from it.
    pub fn add_patch_effect(&mut self, kind: fontelle_types::EffectKind) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        if !fontelle_core::flopsynth::PATCH_FX_KINDS.contains(&kind)
            || patch.fx.len() >= fontelle_core::MAX_PATCH_FX
        {
            return;
        }
        patch.fx.push(fontelle_core::PatchFx {
            config: fontelle_types::EffectConfig::new(kind),
            enabled: true,
        });
        // Structural, like a route: the node's chain is rebuilt in `prepare`
        // rather than nudged down the live wire.
        self.store_patch_structural(channel, patch);
    }

    /// Takes slot `index` off the selected instrument's own chain.
    pub fn remove_patch_effect(&mut self, index: usize) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        if index >= patch.fx.len() {
            return;
        }
        patch.fx.remove(index);
        self.store_patch_structural(channel, patch);
    }

    /// Moves slot `from` to `to` along the selected instrument's own chain,
    /// the slots between sliding to make room — the drag by a card's header
    /// (`docs/flopsynth-next.md` §1.4(5); plan §8.5). The order is the order
    /// the sound goes through them, so this is a change to the sound and one
    /// undo entry, like adding a slot. A move to where it already is, or of
    /// a slot that is not there, writes nothing — an undo entry that does
    /// nothing is a lie about what happened.
    pub fn move_patch_effect(&mut self, from: usize, to: usize) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        if from == to || from >= patch.fx.len() || to >= patch.fx.len() {
            return;
        }
        let slot = patch.fx.remove(from);
        patch.fx.insert(to, slot);
        self.store_patch_structural(channel, patch);
    }

    /// Flopsynth's window scale, one of `canvas::SCALES` — a setting, so a
    /// person who chose 75 % for a small screen chose it for good
    /// (`docs/flopsynth-next.md` §3.2). A file holding a number the window
    /// does not offer reads as 100 % rather than as a window nobody can use.
    pub fn flopsynth_scale(&self) -> f32 {
        let scale = f32::from(self.settings.flopsynth_scale_percent) / 100.0;
        if fontelle_ui::canvas::SCALES
            .iter()
            .any(|offered| (offered - scale).abs() < 0.001)
        {
            scale
        } else {
            1.0
        }
    }

    pub fn set_flopsynth_scale(&mut self, scale: f32) {
        if !fontelle_ui::canvas::SCALES
            .iter()
            .any(|offered| (offered - scale).abs() < 0.001)
        {
            return;
        }
        self.settings.flopsynth_scale_percent = (scale * 100.0).round() as u16;
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
        self.touch();
    }

    /// The theme a new notepad opens in: the last one chosen on this
    /// machine, or the first if nobody has chosen.
    ///
    /// A name this build does not know — a settings file written by a newer
    /// Fontelle — reads as the first theme rather than as a file to refuse,
    /// the same answer `flopsynth_scale` gives a scale the window does not
    /// offer.
    pub fn preferred_notepad_theme(&self) -> fontelle_types::NotepadTheme {
        self.settings
            .notepad_theme
            .as_deref()
            .and_then(fontelle_types::NotepadTheme::from_slug)
            .unwrap_or(fontelle_types::NotepadTheme::Phosphor)
    }

    /// Keeps `theme` for the next pad. Nothing is written when it is already
    /// what the file says — the settings are not rewritten sixty times while
    /// an automation lane sweeps a chooser.
    pub fn remember_notepad_theme(&mut self, theme: fontelle_types::NotepadTheme) {
        if self.settings.notepad_theme.as_deref() == Some(theme.slug()) {
            return;
        }
        self.settings.notepad_theme = Some(theme.slug().to_string());
        if let Err(e) = self.save_settings() {
            self.message = Some(format!("could not write settings: {e}"));
        }
    }

    /// The value the loaded preset has for `address`, normalised — what
    /// Alt-click and *Reset to preset* put back (`docs/flopsynth-next.md`
    /// §3.3). `None` on a channel that came from no preset, or for an
    /// address the patch does not hold (the channel's own gain and pan).
    pub fn instrument_param_preset_value(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Option<f32> {
        let device = PresetDevice::Instrument;
        let kind = self.preset_device(device)?;
        let reference = self.preset_ref(device)?;
        let entry = self.preset_bank.find(&kind, &reference)?;
        let preset = self.preset_bank.load(entry).ok()?;
        let fontelle_types::PresetPayload::Patch(data) = preset.payload else {
            return None;
        };
        let loaded =
            fontelle_core::Patch::from_data(&data, |file| self.library.resolve(file)).ok()?;
        fontelle_core::patch_params::value(&loaded.patch, address.as_str())
    }

    /// What the selected vocal track's voice answers to, and its backend,
    /// when `address` is one of its instrument panel's controls.
    fn vocal_panel_voice(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Option<(fontelle_sing::Capabilities, String)> {
        if !address.as_str().starts_with("vocal/") {
            return None;
        }
        let channel = self.project.channels.get(self.selected_channel_id()?)?;
        let voice = channel.vocal.as_ref();
        Some((
            self.vocal.capabilities_of(voice),
            voice.map(|v| v.engine.clone()).unwrap_or_default(),
        ))
    }

    /// The value the Init patch has for `address` — *Reset to default*.
    pub fn instrument_param_default_value(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Option<f32> {
        if let Some((caps, backend)) = self.vocal_panel_voice(address) {
            return crate::singer_panel::default_value(&caps, &backend, address.as_str());
        }
        let init = fontelle_core::flopsynth::flopsynth_init();
        fontelle_core::patch_params::value(&init, address.as_str())
    }

    /// What the selected instrument's window would show for `address` if
    /// it held `value` — the read-out `describe_flopsynth` formats, which is
    /// the one inverse that cannot disagree with the knob.
    fn flopsynth_display_at(
        &self,
        patch: &fontelle_core::Patch,
        address: &fontelle_types::ParamAddress,
        value: f32,
    ) -> Option<(String, fontelle_ui::canvas::ParamKind)> {
        let mut probe = patch.clone();
        fontelle_core::patch_params::set(&mut probe, address.as_str(), value);
        let view = crate::instrument::describe_flopsynth("", &probe, 0.0, 0.0);
        view.groups
            .iter()
            .flat_map(|group| group.params.iter())
            .find(|param| param.address == *address)
            .map(|param| (param.display.clone(), param.kind.clone()))
    }

    /// The normalised value a typed entry means for `address`
    /// (`docs/flopsynth-next.md` §3.3: "2.4k", "-12", "1/8", "37%").
    ///
    /// A percentage is a share of the travel. Anything else is read
    /// **against the knob's own read-out**: the travel is sampled, each
    /// sample's read-out parsed the way the entry was, the nearest taken
    /// and refined — so "9 kHz" lands where the read-out says "9.00 kHz",
    /// in whatever taper the address has, with no second table of ranges
    /// to keep in step with the first. A unit the read-out does not speak
    /// reads as nothing. A chooser takes the option whose name reads the
    /// same number ("1/8").
    pub fn instrument_param_from_typed(
        &self,
        address: &fontelle_types::ParamAddress,
        typed: &fontelle_ui::canvas::Typed,
    ) -> Option<f32> {
        use fontelle_ui::canvas::{ParamKind, parse_typed};
        if typed.unit == "%" {
            return Some(typed.value.clamp(0.0, 1.0));
        }
        let patch = self.selected_patch()?;
        let (_, kind) = self.flopsynth_display_at(&patch, address, 0.0)?;
        match kind {
            ParamKind::Choice(options) => {
                let last = options.len().saturating_sub(1).max(1) as f32;
                let at = options.iter().position(|option| {
                    parse_typed(option).is_some_and(|read| {
                        (read.value - typed.value).abs() < 1e-4 && read.matches_unit(typed)
                    })
                })?;
                Some(at as f32 / last)
            }
            ParamKind::Switch => Some(if typed.value >= 0.5 { 1.0 } else { 0.0 }),
            // A button has no value to type.
            ParamKind::Action => None,
            ParamKind::Knob => {
                let read = |value: f32| -> Option<f32> {
                    let (display, _) = self.flopsynth_display_at(&patch, address, value)?;
                    let shown = parse_typed(&display)?;
                    shown.matches_unit(typed).then_some(shown.value)
                };
                const SAMPLES: usize = 64;
                let mut best: Option<(f32, f32)> = None;
                for step in 0..=SAMPLES {
                    let value = step as f32 / SAMPLES as f32;
                    if let Some(number) = read(value) {
                        let error = (number - typed.value).abs();
                        if best.is_none_or(|(_, e)| error < e) {
                            best = Some((value, error));
                        }
                    }
                }
                let (coarse, _) = best?;
                // Refined between the neighbours: the read-out is monotonic
                // in the travel for every knob here.
                let (mut lo, mut hi) = (
                    (coarse - 1.0 / SAMPLES as f32).max(0.0),
                    (coarse + 1.0 / SAMPLES as f32).min(1.0),
                );
                let rising = read(hi).zip(read(lo)).is_none_or(|(h, l)| h >= l);
                for _ in 0..20 {
                    let mid = (lo + hi) / 2.0;
                    let Some(number) = read(mid) else { break };
                    if (number < typed.value) == rising {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                Some(((lo + hi) / 2.0).clamp(0.0, 1.0))
            }
        }
    }

    /// [`instrument_param_from_typed`](Self::instrument_param_from_typed)
    /// from the text as typed — which for a chooser of words is the option's
    /// name, whole or begun, in any case.
    pub fn instrument_param_from_text(
        &self,
        address: &fontelle_types::ParamAddress,
        text: &str,
    ) -> Option<f32> {
        use fontelle_ui::canvas::{ParamKind, parse_typed};
        let text = text.trim();
        if let Some((caps, backend)) = self.vocal_panel_voice(address) {
            return crate::singer_panel::from_text(&caps, &backend, address.as_str(), text);
        }
        if let Some(typed) = parse_typed(text)
            && let Some(value) = self.instrument_param_from_typed(address, &typed)
        {
            return Some(value);
        }
        let patch = self.selected_patch()?;
        let (_, kind) = self.flopsynth_display_at(&patch, address, 0.0)?;
        let ParamKind::Choice(options) = kind else {
            return None;
        };
        let wanted = text.to_lowercase();
        let last = options.len().saturating_sub(1).max(1) as f32;
        let at = options
            .iter()
            .position(|option| option.to_lowercase() == wanted)
            .or_else(|| {
                options
                    .iter()
                    .position(|option| option.to_lowercase().starts_with(&wanted))
            })?;
        Some(at as f32 / last)
    }

    pub fn mod_sources(&self) -> Vec<String> {
        match self.matrix_patch() {
            Some(patch) => fontelle_core::flopsynth::sources(&patch)
                .into_iter()
                .map(|(_, label)| label)
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn routes_to(
        &self,
        address: &fontelle_types::ParamAddress,
    ) -> Vec<fontelle_ui::document::RouteInfo> {
        let Some(patch) = self.matrix_patch() else {
            return Vec::new();
        };
        let Some(dest) = fontelle_core::flopsynth::dest_for_address(&patch, address.as_str())
        else {
            return Vec::new();
        };
        let names: Vec<(fontelle_core::ModSource, String)> =
            fontelle_core::flopsynth::sources(&patch);
        patch
            .mod_matrix
            .routes
            .iter()
            .enumerate()
            .filter(|(_, route)| route.destination == dest)
            .map(|(index, route)| fontelle_ui::document::RouteInfo {
                source: names
                    .iter()
                    .find(|(source, _)| *source == route.source)
                    .map(|(_, label)| label.clone())
                    // A source the badge row does not list — one a patch from
                    // another build carries — is named rather than hidden: a
                    // route you cannot see is a route you cannot remove.
                    .unwrap_or_else(|| format!("{:?}", route.source)),
                depth: route.depth,
                depth_address: fontelle_types::ParamAddress::new(format!(
                    "patch/mod[{index}]/depth"
                )),
            })
            .collect()
    }

    pub fn is_mod_destination(&self, address: &fontelle_types::ParamAddress) -> bool {
        self.matrix_patch().is_some_and(|patch| {
            fontelle_core::flopsynth::dest_for_address(&patch, address.as_str()).is_some()
        })
    }

    /// Every destination the selected patch has, by address, with the depth
    /// of the newest route reaching it — [`routes_to`](Self::routes_to)'s
    /// last answer and [`is_mod_destination`](Self::is_mod_destination)'s,
    /// for every control at once.
    ///
    /// **One patch, one walk of its destinations.** The two per-control
    /// questions each take a copy of the patch and rebuild the destination
    /// list to answer, which is fine for the one knob under a dragged badge
    /// and was not fine for the hundred the window re-asked about on every
    /// revision (`tests/mod_marks.rs`).
    pub fn modulation_marks(&self) -> Vec<fontelle_ui::document::ModMark> {
        let Some(patch) = self.matrix_patch() else {
            return Vec::new();
        };
        let sources = fontelle_core::flopsynth::sources(&patch);
        fontelle_core::flopsynth::destinations(&patch)
            .into_iter()
            .filter_map(|(dest, _)| {
                let address = fontelle_core::flopsynth::dest_address_in(&patch, dest)?;
                // The routes are oldest first, so the last one to this
                // destination is the newest — the one `routes_to(..).last()`
                // names, and the one whose depth the ring shows.
                let depth = patch
                    .mod_matrix
                    .routes
                    .iter()
                    .rev()
                    .find(|route| route.destination == dest)
                    .map(|route| route.depth);
                // Every route to it, oldest first, each with its source's
                // family and index — one ring each (§3.3).
                let rings = patch
                    .mod_matrix
                    .routes
                    .iter()
                    .filter(|route| route.destination == dest)
                    .filter_map(|route| {
                        let source = sources.iter().position(|(s, _)| *s == route.source)?;
                        Some(fontelle_ui::document::ModRing {
                            family: crate::flopsynth::source_family(route.source),
                            depth: route.depth,
                            source,
                        })
                    })
                    .collect();
                Some(fontelle_ui::document::ModMark {
                    address: fontelle_types::ParamAddress::new(address),
                    depth,
                    rings,
                })
            })
            .collect()
    }

    /// Where every source is now — see `StudioHost::mod_source_values`.
    /// An LFO reads its wave at the phase the audio thread reports
    /// (`lfo_phases`), a macro reads the patch; the rest have no live
    /// reading yet.
    pub fn mod_source_values(&self) -> Vec<f32> {
        let Some(patch) = self.matrix_patch() else {
            return Vec::new();
        };
        let phases = Session::lfo_phases(self);
        fontelle_core::flopsynth::sources(&patch)
            .into_iter()
            .map(|(source, _)| match source {
                fontelle_core::ModSource::Lfo(index) => {
                    let index = usize::from(index);
                    match (patch.lfos.get(index), phases.get(index)) {
                        (Some(lfo), Some(phase)) => {
                            lfo.wave.value((phase + lfo.phase).rem_euclid(1.0))
                        }
                        _ => 0.0,
                    }
                }
                fontelle_core::ModSource::Macro(index) => patch
                    .macros
                    .get(usize::from(index))
                    .map_or(0.0, |m| m.value),
                _ => 0.0,
            })
            .collect()
    }

    pub fn add_route(&mut self, source: usize, address: &fontelle_types::ParamAddress) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        let Some(dest) = fontelle_core::flopsynth::dest_for_address(&patch, address.as_str())
        else {
            return;
        };
        let Some((source, _)) = fontelle_core::flopsynth::sources(&patch)
            .into_iter()
            .nth(source)
        else {
            return;
        };
        // A route that is already there is **moved to full depth** rather than
        // doubled: dropping the same source on the same knob twice is somebody
        // saying "more of that", not asking for two routes that add up.
        if let Some(existing) = patch
            .mod_matrix
            .routes
            .iter_mut()
            .find(|route| route.source == source && route.destination == dest)
        {
            existing.depth = NEW_ROUTE_DEPTH;
        } else {
            patch.mod_matrix.routes.push(fontelle_core::ModRoute {
                source,
                destination: dest,
                depth: NEW_ROUTE_DEPTH,
                curve: fontelle_core::Curve::Linear,
                via: None,
                invert: false,
                bypass: false,
            });
        }
        // Structural: the number of routes changed, so the running voice's
        // matrix has to be rebuilt rather than nudged down the live wire —
        // which is the same rule a wavetable swap follows (§2.3).
        self.store_patch_structural(channel, patch);
    }

    pub fn remove_route(&mut self, address: &fontelle_types::ParamAddress, index: usize) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        let Some(dest) = fontelle_core::flopsynth::dest_for_address(&patch, address.as_str())
        else {
            return;
        };
        // `index` counts the routes *to this destination*, which is what the
        // window listed; the matrix is indexed by all of them.
        let at = patch
            .mod_matrix
            .routes
            .iter()
            .enumerate()
            .filter(|(_, route)| route.destination == dest)
            .map(|(at, _)| at)
            .nth(index);
        let Some(at) = at else { return };
        patch.mod_matrix.routes.remove(at);
        self.store_patch_structural(channel, patch);
    }

    /// One edit to row `row` of the matrix (`docs/flopsynth-next.md` §3.4),
    /// stored as one structural change — one undo — when `edit` made one.
    /// A row that is not there, or a choice that is not, does nothing and
    /// leaves no undo behind.
    fn edit_route(
        &mut self,
        row: usize,
        edit: impl FnOnce(&fontelle_core::Patch, &mut fontelle_core::ModRoute) -> Option<()>,
    ) {
        self.edit_matrix(|patch, routes| {
            let Some(route) = routes.get(row).copied() else {
                return false;
            };
            let mut edited = route;
            if edit(patch, &mut edited).is_none() || edited == route {
                return false;
            }
            routes[row] = edited;
            true
        });
    }

    /// One edit to the matrix's rows — an add, a remove, a move, a sort —
    /// stored as one structural change when `edit` says it changed them.
    fn edit_matrix(
        &mut self,
        edit: impl FnOnce(&fontelle_core::Patch, &mut Vec<fontelle_core::ModRoute>) -> bool,
    ) {
        let Some(channel) = self.selected_channel_id() else {
            return;
        };
        let Some(mut patch) = self.matrix_patch() else {
            return;
        };
        let mut routes = patch.mod_matrix.routes.clone();
        if !edit(&patch, &mut routes) {
            return;
        }
        patch.mod_matrix.routes = routes;
        self.store_patch_structural(channel, patch);
    }
}

/// What a route made by dragging a badge onto a knob starts at.
///
/// §8.4: half depth, so it is audible the moment it is made. A route that
/// arrived at zero would look like a gesture that did nothing.
const NEW_ROUTE_DEPTH: f32 = 0.5;

// ----------------------------------------------------- the Presets tab ---

/// The browser's fifth tab (`docs/flopsynth-plan.md` §P.8).
///
/// **The Sounds tab's shape with a different list in it**: devices above,
/// that device's presets below, grouped by category. Reusing the shape rather
/// than inventing a folder walk of its own is why a fifth tab is a variant and
/// a few functions rather than a panel — the search, the virtualised list, the
/// stars and the click-to-apply are all already here.
impl Session {
    /// Every preset the tab can show, in the order its rows appear.
    ///
    /// One list, used by the row builder *and* by the click — so a row and
    /// what it does cannot come to disagree, which is the defect a menu of
    /// strings indexed into a second list has every time.
    fn preset_tab_entries(&self) -> Vec<&crate::preset_bank::PresetEntry> {
        let query = self.query.trim();
        if !query.is_empty() {
            // Searching runs across **every** device: you go looking for
            // "hall" without first deciding it is a reverb.
            return self.preset_bank.search(query);
        }
        match &self.preset_device_open {
            Some(device) => self.preset_bank.for_device(device),
            None => Vec::new(),
        }
    }

    /// The left-hand list: one row per device that has presets.
    fn preset_tab_devices(&self) -> Vec<fontelle_ui::document::LibraryEntry> {
        self.preset_bank
            .devices()
            .into_iter()
            .map(|device| {
                let count = self.preset_bank.for_device(&device).len();
                fontelle_ui::document::LibraryEntry {
                    name: self.device_label(&device),
                    detail: match count {
                        1 => "1 preset".to_string(),
                        n => format!("{n} presets"),
                    },
                    kind: fontelle_ui::document::LibraryKind::Folder,
                }
            })
            .collect()
    }

    /// The right-hand list: the open device's presets, under category
    /// headings — or, while searching, every device's, under device headings.
    fn preset_tab_rows(&self) -> Vec<PresetRow> {
        let entries = self.preset_tab_entries();
        let searching = !self.query.trim().is_empty();
        // What the device a press would load onto is playing, so it can be
        // marked: the plugin window's strip opens this list, and a long bank
        // of programs is otherwise a list with no "you are here".
        let playing = self.preset_device_open.as_ref().and_then(|kind| {
            let target = self.browser_target(kind).ok()?;
            (self.preset_device(target).as_ref() == Some(kind))
                .then(|| self.preset_ref(target))
                .flatten()
        });
        let mut rows = Vec::new();
        let mut heading: Option<String> = None;
        for (index, entry) in entries.iter().enumerate() {
            // A preset with no category — Cardinal's patches at the top of
            // its folder — is under the plugin's name, not a blank heading.
            let group = match searching {
                false if !entry.category.trim().is_empty() => entry.category.clone(),
                _ => self.device_label(&entry.device),
            };
            if heading.as_deref() != Some(group.as_str()) {
                rows.push(PresetRow::Group {
                    name: group.clone(),
                    detail: String::new(),
                });
                heading = Some(group);
            }
            rows.push(PresetRow::Preset {
                file: entry.path.clone(),
                index,
                name: entry.name.clone(),
                // Which bank it came from, so a preset of your own is
                // tellable from a factory one of the same name (§P.3).
                detail: {
                    let mine = entry.origin == fontelle_types::PresetOrigin::User;
                    let current = !searching
                        && playing
                            .as_ref()
                            .is_some_and(|playing| *playing == entry.reference());
                    match (mine, current) {
                        (true, true) => format!("mine \u{00b7} {}", crate::CURRENT_PRESET_MARK),
                        (true, false) => "mine".to_string(),
                        (false, true) => crate::CURRENT_PRESET_MARK.to_string(),
                        (false, false) => String::new(),
                    }
                },
            });
        }
        rows
    }

    /// Opens a device row.
    fn open_preset_device(&mut self, index: usize) -> Result<(), String> {
        let device = self
            .preset_bank
            .devices()
            .into_iter()
            .nth(index)
            .ok_or("that device is not in the bank")?;
        self.preset_device_open = Some(device);
        self.touch();
        Ok(())
    }

    /// Applies the preset at row `index` to whatever it is for.
    ///
    /// An **instrument** preset goes onto the selected channel, switching its
    /// kind if it has to (§P.5); an **effect** preset goes into the insert
    /// whose window is open, and is refused when none is — a preset that
    /// landed on whichever insert happened to be first would be a click that
    /// changed a sound nobody was looking at.
    fn install_bank_preset(&mut self, row: usize) -> Result<(), String> {
        // The **row**, which is what was clicked: the list has headings in it,
        // so a row number is not an entry number. The row carries the entry's
        // own index, exactly as a soundfont's preset row carries its place in
        // the file — which is what keeps the two from drifting apart.
        let index = match self.preset_tab_rows().into_iter().nth(row) {
            Some(PresetRow::Preset { index, .. }) => index,
            Some(PresetRow::Group { .. }) => {
                return Err("that row is a heading, not a preset".to_string());
            }
            None => return Err("that preset is not in the bank".to_string()),
        };
        let entry = self
            .preset_tab_entries()
            .into_iter()
            .nth(index)
            .ok_or("that preset is not in the bank")?
            .clone();
        let device = self.browser_target(&entry.device)?;
        // Through the same command every other route uses, by *entry*: this
        // list is the whole bank and the channel may be playing something
        // else entirely. A preset for an effect this slot is not is refused by
        // the command itself, which is where that rule lives.
        self.apply_preset_entry(device, &entry)
    }

    /// Where a preset of `device` pressed in the browser goes.
    fn browser_target(&self, device: &fontelle_types::DeviceKind) -> Result<PresetDevice, String> {
        Ok(match device {
            fontelle_types::DeviceKind::Effect(_) => {
                let (strip, slot) = self
                    .open_insert
                    .ok_or("open an effect\u{2019}s window first")?;
                PresetDevice::Insert { strip, slot }
            }
            // A plugin's preset goes to that plugin: the insert whose window
            // is open when it holds it, and otherwise the selected channel —
            // but only for an instrument. An effect's preset on a channel
            // would turn the channel into the effect.
            fontelle_types::DeviceKind::Plugin(key) => {
                let open = self.open_insert.filter(|&(strip, slot)| {
                    matches!(
                        self.preset_device(PresetDevice::Insert { strip, slot }),
                        Some(fontelle_types::DeviceKind::Plugin(held)) if &held == key
                    )
                });
                match open {
                    Some((strip, slot)) => PresetDevice::Insert { strip, slot },
                    None if self.plugin_is_effect(key) => {
                        return Err(format!(
                            "open {}\u{2019}s window first",
                            self.device_label(device)
                        ));
                    }
                    None => PresetDevice::Instrument,
                }
            }
            _ => PresetDevice::Instrument,
        })
    }

    /// What a device is called in the browser. A plugin by the name it
    /// gives itself — `com.u-he.diva` means nothing to anybody — from the
    /// scan when it is installed, and otherwise from a preset of its own,
    /// which wrote the name down when it was saved.
    fn device_label(&self, device: &fontelle_types::DeviceKind) -> String {
        let fontelle_types::DeviceKind::Plugin(key) = device else {
            return device.label();
        };
        if let Some(found) = self.plugins.scan().find(key) {
            return found.name.clone();
        }
        self.preset_bank
            .for_device(device)
            .into_iter()
            .find_map(|entry| match self.preset_bank.load(entry).ok()?.payload {
                fontelle_types::PresetPayload::Plugin(state) => Some(state.name),
                _ => None,
            })
            .unwrap_or_else(|| device.label())
    }

    /// One of a plugin's own presets, loaded into the plugin at `device` by
    /// the plugin, and the state it is in afterwards as the preset the
    /// document is to hold — so the load is one `ApplyPreset` like any other,
    /// its undo puts back what was playing, and a save of the song keeps the
    /// patch without the plugin's library.
    fn load_plugins_own(
        &mut self,
        device: PresetDevice,
        entry: &crate::preset_bank::PresetEntry,
    ) -> Result<fontelle_types::Preset, String> {
        let Some(fontelle_types::DeviceKind::Plugin(key)) = self.preset_device(device) else {
            return Err(format!(
                "\u{201c}{}\u{201d} belongs to a plugin that is not here",
                entry.name
            ));
        };
        if entry.device != fontelle_types::DeviceKind::Plugin(key.clone()) {
            return Err(format!(
                "\u{201c}{}\u{201d} is another plugin\u{2019}s preset",
                entry.name
            ));
        }
        let slot = self
            .plugin_slot_of(device)
            .ok_or("that plugin is not there")?;
        let own = self
            .plugins
            .own_preset(&key, &entry.name, &entry.category)
            .ok_or_else(|| {
                format!(
                    "\u{201c}{}\u{201d} is not in the plugin\u{2019}s library",
                    entry.name
                )
            })?;
        self.free_retired_graphs();
        let state = self.plugins.load_own_preset(slot, &own)?;
        Ok(fontelle_types::Preset::new(
            fontelle_types::DeviceKind::Plugin(key),
            entry.name.clone(),
            entry.category.clone(),
            fontelle_types::PresetPayload::Plugin(state),
        ))
    }

    /// The preset device a rack slot is: its insert, or its channel by place
    /// — never "the selected channel", which is a different one the moment
    /// somebody clicks another.
    fn device_of_slot(&self, slot: crate::PluginSlot) -> Option<PresetDevice> {
        match slot {
            crate::PluginSlot::Channel(id) => self
                .channel_ids()
                .iter()
                .position(|&channel| channel == id)
                .map(|index| PresetDevice::Channel { index }),
            crate::PluginSlot::Insert { track, slot } => self
                .mixer_track_ids()
                .iter()
                .position(|&held| held == track)
                .map(|strip| PresetDevice::Insert { strip, slot }),
        }
    }

    /// The channel a preset device names: the selected one, or the one at
    /// its place.
    fn device_channel(&self, device: PresetDevice) -> Option<ChannelId> {
        match device {
            PresetDevice::Instrument => self.selected_channel_id(),
            PresetDevice::Channel { index } => self.channel_ids().get(index).copied(),
            PresetDevice::Insert { .. } | PresetDevice::Track { .. } => None,
        }
    }

    /// Where the plugin a preset device names sits in the rack.
    fn plugin_slot_of(&self, device: PresetDevice) -> Option<crate::PluginSlot> {
        match device {
            PresetDevice::Instrument | PresetDevice::Channel { .. } => {
                self.device_channel(device).map(crate::PluginSlot::Channel)
            }
            PresetDevice::Insert { strip, slot } => {
                let track = self.mixer_track_ids().get(strip).copied()?;
                Some(crate::PluginSlot::Insert { track, slot })
            }
            PresetDevice::Track { .. } => None,
        }
    }

    /// Whether the installed plugin `key` names is an effect rather than an
    /// instrument. One that is not installed is taken for an instrument: its
    /// preset then goes where an instrument's would, and the channel says it
    /// is missing.
    fn plugin_is_effect(&self, key: &fontelle_types::PluginKey) -> bool {
        self.plugins
            .scan()
            .find(key)
            .is_some_and(|found| !found.is_instrument())
    }

    /// What the tab says along its bottom.
    fn preset_tab_status(&self) -> String {
        let (mut factory, mut user) = (0, 0);
        for entry in self.preset_bank.entries() {
            match entry.origin {
                // A plugin's own library counts with what shipped: it came
                // with something, and is nothing the person made.
                fontelle_types::PresetOrigin::Factory
                | fontelle_types::PresetOrigin::Plugin
                | fontelle_types::PresetOrigin::Soundfont => factory += 1,
                fontelle_types::PresetOrigin::User => user += 1,
            }
        }
        let query = self.query.trim();
        if !query.is_empty() {
            return match self.preset_tab_entries().len() {
                0 => format!("nothing matching \u{201c}{query}\u{201d}"),
                1 => format!("1 preset matching \u{201c}{query}\u{201d}"),
                n => format!("{n} presets matching \u{201c}{query}\u{201d}"),
            };
        }
        match self.preset_bank.user_dir() {
            Some(dir) => format!(
                "{factory} built in, {user} of yours in {}",
                crate::desktop::elide_path(dir, 2)
            ),
            None => format!("{factory} built in \u{2014} no folder for your own"),
        }
    }
}

impl Session {
    /// How many voices the **selected channel's** instrument is playing
    /// (`docs/flopsynth-plan.md` §11, phase 6).
    ///
    /// Zero for a channel with no meter — one whose graph has not been built
    /// yet, and every channel in an offline render, where nobody is watching.
    pub fn voice_count(&self) -> usize {
        self.selected_channel_id()
            .and_then(|id| self.voice_meters.get(&id))
            .map_or(0, |meter| meter.voices())
    }

    /// Where the selected channel's newest voice has its LFOs, 0..1 each.
    ///
    /// All zero when nothing is sounding, which is a dot parked at the start —
    /// honest about a synthesiser that is not playing.
    pub fn lfo_phases(&self) -> [f32; fontelle_core::MAX_LFOS] {
        self.selected_channel_id()
            .and_then(|id| self.voice_meters.get(&id))
            .map_or([0.0; fontelle_core::MAX_LFOS], |meter| meter.lfo_phases())
    }

    /// What each of the selected channel's effect slots put out this block
    /// (§3.6), for the rack's meters.
    pub fn fx_levels(&self) -> [f32; fontelle_core::MAX_PATCH_FX] {
        self.selected_channel_id()
            .and_then(|id| self.voice_meters.get(&id))
            .map_or([0.0; fontelle_core::MAX_PATCH_FX], |meter| {
                meter.fx_levels()
            })
    }
}

/// Which pitch classes MIDI is forcing right now, bit 0 = C.
///
/// Read off the newest frame the tap holds rather than from the node's own
/// `HeldKeys`, which lives on the audio thread behind the graph and has no
/// wire back. [`fontelle_types::TuneFrame`] is deliberately four aligned
/// words — that is what lets the node write one with four stores that cannot
/// tear — so a held mask does not go in it.
///
/// What this shows is therefore the note being **forced**, not every key
/// somebody is leaning on: a chord held on the source channel lights the one
/// note the corrector chose from it. That is the note the trace is drawn
/// against, so it is the one the keyboard should agree with; a keyboard
/// lighting three keys while the trace bent towards one of them would be a
/// picture disagreeing with itself.
fn held_classes(trace: &[fontelle_types::TuneFrame]) -> u16 {
    let Some(frame) = trace.last() else {
        return 0;
    };
    if frame.flags & fontelle_types::TUNE_FROM_MIDI == 0 {
        return 0;
    }
    let semitone = (frame.target_cents / 100.0).round();
    if !semitone.is_finite() || !(0.0..=127.0).contains(&semitone) {
        return 0;
    }
    1 << (semitone as u16 % 12)
}

impl Session {
    // ---------------------------------------------- sounds like (§5.2) ---

    /// Where the previews are kept: beside the settings, or beside a
    /// session's own settings path.
    fn previews_path(&self) -> Option<PathBuf> {
        let dir = self.settings_path.as_ref()?.parent()?.to_path_buf();
        Some(crate::preview_index::PreviewIndex::path_in(&dir))
    }

    /// The factory synth rows and the user's synth presets, each with the
    /// hash its preview is keyed by.
    fn preview_candidates(&self) -> Vec<(String, u64, Option<fontelle_core::Patch>)> {
        use fontelle_types::{DeviceKind, InstrumentKind, PresetPayload};
        let device = DeviceKind::Instrument(InstrumentKind::Flopsynth);
        self.preset_bank
            .for_device(&device)
            .into_iter()
            .filter_map(|entry| {
                let preset = self.preset_bank.load(entry).ok()?;
                let PresetPayload::Patch(data) = &preset.payload else {
                    return None;
                };
                let text = serde_json::to_string(data).ok()?;
                let hash = crate::preview_index::PreviewIndex::hash_of(&text);
                let patch = fontelle_core::Patch::from_data(data, |_| None)
                    .ok()
                    .map(|loaded| loaded.patch);
                Some((entry.name.clone(), hash, patch))
            })
            .collect()
    }

    /// Starts the worker on what the index lacks, once; reads the file
    /// first so a second launch renders nothing.
    fn start_previews(&self) {
        if self.previews_started.get() {
            return;
        }
        self.previews_started.set(true);
        if let Some(path) = self.previews_path() {
            *self.preview_index.borrow_mut() = crate::preview_index::PreviewIndex::load(&path);
        }
        let candidates = self.preview_candidates();
        let index = self.preview_index.borrow();
        let jobs: Vec<crate::preview_index::PreviewJob> = candidates
            .into_iter()
            .filter(|(name, hash, _)| !index.has(name, *hash))
            .filter_map(|(name, hash, patch)| patch.map(|p| (name, hash, p)))
            .collect();
        if !jobs.is_empty() {
            *self.preview_jobs.borrow_mut() =
                Some(crate::preview_index::render_in_background(jobs));
        }
    }

    /// Takes what the worker has rendered; saves the index when the worker
    /// is done.
    fn pump_previews(&self) {
        let mut done = false;
        {
            let jobs = self.preview_jobs.borrow();
            let Some(receiver) = jobs.as_ref() else {
                return;
            };
            let mut index = self.preview_index.borrow_mut();
            loop {
                match receiver.try_recv() {
                    Ok((name, hash, preview)) => {
                        index.insert_with_peaks(&name, hash, preview.vector, preview.peaks)
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            *self.preview_jobs.borrow_mut() = None;
            if let Some(path) = self.previews_path() {
                let _ = self.preview_index.borrow().save(&path);
            }
        }
    }

    /// The five presets that sound most like the loaded one, by name —
    /// empty until the previews are in. Starts the worker the first time
    /// it is asked.
    fn sounds_like_loaded(&self) -> Vec<String> {
        self.start_previews();
        // What the worker has sent so far, so the column fills as the bank
        // is rendered rather than all at once at the end.
        self.pump_previews();
        let bar = Session::preset_bar(self, fontelle_ui::canvas::PresetDevice::Instrument);
        let Some(name) = bar.name else {
            return Vec::new();
        };
        self.preview_index.borrow().sounds_like(&name, 5)
    }

    /// `name`'s thumbnail from the index, in the window's shape.
    fn thumbnail_of(&self, name: &str) -> Option<fontelle_ui::canvas::PresetThumbnail> {
        let (peaks, shape) = self.preview_index.borrow().thumbnail(name)?;
        Some(fontelle_ui::canvas::PresetThumbnail {
            peaks,
            bands: shape.to_vec(),
        })
    }

    /// The previews the session has, for a test to look at.
    pub fn preview_index(&self) -> crate::preview_index::PreviewIndex {
        self.preview_index.borrow().clone()
    }

    /// Whether the preview worker is still rendering.
    pub fn previews_rendering(&self) -> bool {
        self.preview_jobs.borrow().is_some()
    }
}

/// "Bob", "Bob and Carol", "Bob, Carol and Dan" — who the host's panel says is
/// in the room.
fn people_here(peers: &[fontelle_ui::document::SessionPeer]) -> String {
    let names: Vec<&str> = peers.iter().map(|p| p.name.as_str()).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => format!("{one} is"),
        [rest @ .., last] => format!("{} and {last} are", rest.join(", ")),
    }
}

/// What a relay says to a share: the lobby's transport and its code, or why
/// not.
type RelayAnswer = Result<(Box<dyn fontelle_net::Transport>, String), String>;

/// What the roll says when there is no clip for it to write into.
const NOTHING_OPEN: &str =
    "Draw a clip on the arrangement first \u{2014} the roll writes into the clip that is open";

/// The Picture position row's name for `anchor`, and its place in the list:
/// the nearest of the nine, so a hand-written anchor still reads as one.
fn picture_place(anchor: [f32; 2]) -> (&'static str, usize) {
    crate::settings::PICTURE_PLACES
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let d = |p: [f32; 2]| (p[0] - anchor[0]).powi(2) + (p[1] - anchor[1]).powi(2);
            d(a.1).total_cmp(&d(b.1))
        })
        .map(|(i, (name, _))| (*name, i))
        .unwrap_or(("Centre", 4))
}

/// The backends this build can play through, and one backend's devices —
/// see `Session::output_lists`.
struct OutputLists {
    default_host: String,
    hosts: Vec<String>,
    for_host: Option<String>,
    devices: Vec<String>,
}

/// How many dropouts are worth a word: a handful happen opening a device or
/// when the machine wakes up, and are not crackle.
const DROPOUTS_WORTH_SAYING: u64 = 8;

/// How often, at most, moving dropout counts are written to the log.
const AUDIO_LOG_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// What to say once the dropouts are worth a word: whose they were, and the
/// cure for that — a larger buffer for Fontelle's, another backend for the
/// device's.
pub fn dropout_words(health: &fontelle_engine::OutputHealth) -> String {
    if health.late >= health.device_xruns {
        format!(
            "Fontelle was late with {} audio buffers \u{2014} a larger buffer in Settings \
             \u{2192} Audio output stops the crackles",
            health.late
        )
    } else {
        format!(
            "The audio device dropped {} buffers while Fontelle was on time \u{2014} a driver \
             or USB problem; try another backend in Settings \u{2192} Audio output (WASAPI \
             low latency or exclusive, or ASIO)",
            health.device_xruns
        )
    }
}

/// What to say when the output chosen would not open and the default did.
fn fell_back_words(
    settings: &crate::settings::Settings,
    status: &fontelle_engine::OutputStatus,
) -> String {
    let asked = match (&settings.audio_output.host, &settings.audio_output.device) {
        (_, Some(device)) => device.clone(),
        (Some(host), None) => host.clone(),
        (None, None) => "the output".to_string(),
    };
    format!(
        "{asked} would not open ({}); playing through {} instead",
        status.fell_back.as_deref().unwrap_or("no reason given"),
        status.host
    )
}

/// What a file the song uses is, in a word or two for the panel.
fn file_kind(kind: fontelle_types::AssetKind) -> &'static str {
    use fontelle_types::AssetKind;
    match kind {
        AssetKind::Sf2 | AssetKind::Sf3 => "soundfont",
        AssetKind::Sfz => "SFZ instrument",
        AssetKind::Sample => "sound",
    }
}

impl Session {
    /// The Share panel's view, but for what is missing (`missing_here`).
    fn session_view(&self) -> fontelle_ui::document::SessionView {
        use fontelle_ui::document::{SessionPeer, SessionRole, SessionView};
        if self.sharing.is_some() {
            return SessionView {
                role: SessionRole::Starting,
                status: "Asking the relay for a code\u{2026}".to_string(),
                ..SessionView::default()
            };
        }
        let Some(collab) = self.collab.as_ref() else {
            return SessionView::default();
        };
        if let Some(why) = collab.ended() {
            return SessionView {
                status: why.to_string(),
                ..SessionView::default()
            };
        }
        let host = collab.host_name().unwrap_or_default().to_string();
        // A joiner lists who is sharing first, in the host's colour (F61):
        // the host is not one of the peers the session hands out.
        let mut peers: Vec<SessionPeer> = Vec::new();
        if !collab.is_host() && !host.is_empty() {
            peers.push(SessionPeer {
                peer: 0,
                name: host.clone(),
                colour: 0,
                view_only: false,
                permissions: Default::default(),
            });
        }
        peers.extend(collab.peers().into_iter().map(|p| SessionPeer {
            permissions: collab.permissions_of(p.peer),
            peer: p.peer,
            name: p.name,
            colour: p.colour,
            view_only: p.view_only,
        }));
        let role = if collab.is_host() {
            SessionRole::Hosting
        } else if collab.is_live() {
            SessionRole::Joined
        } else {
            SessionRole::Joining
        };
        let status = match role {
            SessionRole::Hosting if peers.is_empty() => {
                "Give somebody the code \u{2014} they join from their start menu".to_string()
            }
            SessionRole::Hosting => format!("{} here with you", people_here(&peers)),
            SessionRole::Joining if collab.password_wanted().is_some() => {
                "This session has a password\u{2026}".to_string()
            }
            SessionRole::Joining if collab.waiting_for_host().is_some() => format!(
                "Waiting for {} to let you in\u{2026}",
                collab.waiting_for_host().unwrap_or("the host")
            ),
            SessionRole::Joining if host.is_empty() => "Waiting for the song\u{2026}".to_string(),
            SessionRole::Joining => format!("{host} is sending the song\u{2026}"),
            _ => {
                let missing = self.missing_files().len();
                if collab.view_only() {
                    format!("{host} has made the song view only for you")
                } else if missing > 0 {
                    format!(
                        "Waiting for {missing} file{} from {host}",
                        if missing == 1 { "" } else { "s" }
                    )
                } else {
                    // What the host keeps this person off, on the line's
                    // second half, so a taken-back edit is no surprise.
                    let p = collab.my_permissions();
                    let kept: Vec<&str> = [
                        (!p.mixer).then_some("the mixer"),
                        (!p.sounds).then_some("sounds"),
                        (!p.plugins).then_some("new plugins"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    if kept.is_empty() {
                        format!("{host} is sharing this song")
                    } else {
                        format!(
                            "{host} is sharing this song \u{2014} you can't change {}",
                            kept.join(", ")
                        )
                    }
                }
            }
        };
        let chat = collab
            .chat()
            .into_iter()
            .map(|line| fontelle_ui::document::SaidLine {
                colour: peers
                    .iter()
                    .find(|p| p.peer == line.peer)
                    .map_or((line.peer % 8) as u8, |p| p.colour),
                peer: line.peer,
                name: line.name,
                text: line.text,
                mine: line.mine,
            })
            .collect();
        SessionView {
            role,
            code: collab.code(),
            host,
            peers,
            view_only: collab.view_only(),
            status,
            missing: Vec::new(),
            chat,
            unread: collab.chat_unread(),
            password_on: collab.has_password(),
            ask_first: collab.asks_first(),
            locked: collab.is_locked(),
            password_ask: collab
                .password_wanted()
                .map(|ask| fontelle_ui::document::PasswordAsk {
                    attempt: ask.attempt,
                    wrong: ask.wrong,
                }),
        }
    }
}

/// A session's ending as the card's lines: what happened, then what it means
/// for the copy — the two halves of the sentence the session gave
/// ("Alice stopped sharing — your copy is still open, and yours now.").
fn end_card_lines(why: &str) -> Vec<String> {
    match why.split_once(" \u{2014} ") {
        Some((what, then)) => {
            let mut then_chars = then.chars();
            let then = match then_chars.next() {
                Some(first) => first.to_uppercase().chain(then_chars).collect(),
                None => String::new(),
            };
            vec![format!("{what}."), then]
        }
        None => vec![why.to_string()],
    }
}

/// A MIDI file's keys as a song's: its key at the top and its key changes.
type FileKeys = (
    Option<fontelle_types::KeyScale>,
    Vec<fontelle_types::KeyChange>,
);
