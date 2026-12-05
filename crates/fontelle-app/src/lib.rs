//! The DAW binary's non-UI guts, in a library so they're testable — a `[[bin]]`
//! can't be imported by an integration test, and "the thing we demo" deserves
//! coverage as much as anything else does.

pub mod analyze;
pub mod bank;
mod bundle;
pub mod captions;
pub mod collab;
pub mod crashlog;
pub mod daw_folders;
pub mod desktop;
pub mod discord;
pub mod distribution;
pub mod extensions;
pub mod flopsynth;
pub mod insert_takes;
pub mod install_ping;
pub mod instrument;
mod keymap;
mod library;
pub mod logs;
mod plugin_files;
mod plugins;
pub mod preset_bank;
pub mod preview_index;
mod projects;
mod realise;
pub mod relaunch;
pub mod sampling;
mod session;
pub mod settings;
pub mod singer_panel;
pub mod slices;
mod suite;
pub mod supporter_pack;
pub mod themes;
pub mod tour;
pub mod tune;
pub mod updates;
mod vocal;
pub mod vocal_part;
mod window;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use fontelle_engine::{BLOCK_SIZE, CompiledGraph};
use fontelle_model::{
    AddChannel, AddClip, Arena, Clip, ClipSource, Command, Lane, Note, NoteData, Project, TempoMap,
};
use fontelle_types::{CompiledTimeline, PPQN, Tick};

pub use analyze::analysis_cache_dir;
pub use bundle::{
    MissingAsset, OpenError, OpenedProject, open_project, open_project_with, resolve,
    resolve_checked, save_project,
};
pub use keymap::{HIT_SPAN_KEYS, MAX_NAMED_BAND_KEYS, key_map, key_map_for};
pub use library::{ImportedAudio, SampleLibrary};
pub use plugins::{
    EditorHeader, PluginRack, PluginSlot, PluginWiring, plugin_formats_label, plugin_slots,
};
pub use projects::{
    ProjectEntry, ProjectLibrary, ProjectOrder, SHARED_DIR, find_by_id, unique_name,
};
pub use realise::{
    KeptTaps, MonitorPlan, RealiseError, RealiseOptions, Realised, apply_mixer_controls,
    apply_send_controls, beat_samples, channel_nodes, realise, realise_hosting, realise_monitoring,
    realise_previewing, realise_reusing, realise_with, set_channel_patch,
};
pub use session::{PLUGIN_WINDOW_QUIET, Session, dropout_words};
pub use vocal::vocal_takes_dir;
pub use window::EngineHost;

/// Why `--play-sf2` couldn't produce a usable path.
#[derive(Debug, PartialEq, Eq)]
pub enum Sf2PathError {
    /// No `--play-sf2` flag at all, or nothing after it.
    NotRequested,
    /// The path doesn't exist. `rejoined` is `Some` when the surrounding
    /// arguments look like a single path containing spaces that the shell
    /// split apart — by far the most common way this goes wrong, since
    /// soundfont libraries live in directories like `FL 2026 Linux/`.
    NotFound {
        tried: PathBuf,
        rejoined: Option<PathBuf>,
    },
}

impl std::fmt::Display for Sf2PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRequested => f.write_str("--play-sf2 requires a file path argument"),
            Self::NotFound {
                tried,
                rejoined: Some(actual),
            } => write!(
                f,
                "no such file: {}\n\n\
                 That path contains spaces, so your shell split it into separate arguments \
                 before Fontelle saw it. Quote it:\n    --play-sf2 \"{}\"",
                tried.display(),
                actual.display()
            ),
            Self::NotFound {
                tried,
                rejoined: None,
            } => write!(f, "no such file: {}", tried.display()),
        }
    }
}

impl std::error::Error for Sf2PathError {}

/// Pulls the `--play-sf2` path out of `args`, diagnosing the unquoted-path
/// case rather than reporting a confusing "no such file" for a fragment the
/// user never typed.
///
/// `exists` is injected so this is testable without touching the filesystem;
/// `main` passes `Path::exists`.
pub fn resolve_sf2_path(
    args: &[String],
    exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf, Sf2PathError> {
    let flag = args
        .iter()
        .position(|a| a == "--play-sf2")
        .ok_or(Sf2PathError::NotRequested)?;
    let first = args.get(flag + 1).ok_or(Sf2PathError::NotRequested)?;

    let tried = PathBuf::from(first);
    if exists(&tried) {
        return Ok(tried);
    }

    // The value didn't resolve. If the arguments that follow it aren't flags,
    // they're very likely the rest of one space-containing path the shell
    // split up — rejoin and see whether *that* is the file the user meant.
    let fragments: Vec<&str> = args[flag + 1..]
        .iter()
        .take_while(|a| !a.starts_with("--"))
        .map(String::as_str)
        .collect();
    let rejoined = (fragments.len() > 1).then(|| PathBuf::from(fragments.join(" ")));

    Err(Sf2PathError::NotFound {
        tried,
        rejoined: rejoined.filter(|p| exists(p)),
    })
}

/// The demo phrase `--play-sf2` plays, as a document: an ascending
/// root-third-fifth run in eighth notes, then the full triad held as a chord.
///
/// The chord matters more than it looks: three notes starting on the *same*
/// tick is the case that exercises real polyphony, and it is what caught the
/// voice-mixing bug where each new voice re-enveloped the ones already mixed
/// into the shared output buffer.
///
/// The one channel comes back with no instrument on it — `set_channel_patch`
/// puts one there once the caller has imported a soundfont. That order is not
/// an accident: it is the order the UI will do it in.
pub fn demo_project(root_key: u8, bpm: f64, sample_rate: u32) -> Project {
    let eighth = PPQN / 2;
    let major_third = 4;
    let fifth = 7;

    let mut project = Project::new("Fontelle demo");
    project.tempo_map = TempoMap::new(bpm, sample_rate as f64);

    // Through commands, like every other mutation (INVARIANT 9). There is no
    // history to record into while a document is being built, but going
    // through the same path is what keeps the command set honest about being
    // able to express everything the app does.
    let mut add_channel = AddChannel::new("Imported SF2", None);
    add_channel
        .apply(&mut project)
        .expect("a fresh project must take a channel");
    let channel = add_channel.channel().expect("just applied");

    let lane = project.lanes.insert(Lane {
        name: "Lane 1".to_string(),
        height: 32.0,
        color: [0x4f, 0x8f, 0xd0, 0xff],
        muted: false,
        locked: false,
        soloed: false,
        order: 0,
    });

    let mut notes = Arena::default();
    let mut add = |start: Tick, length: Tick, key: u8, velocity: u8| {
        notes.insert(Note {
            start,
            length,
            key,
            velocity,
            pan: 0,
            fine_pitch: 0,
            release: 0,
            mod_x: 0,
            mod_y: 0,
            slide: false,
            path: Vec::new(),
            channel: None,
            lyric: String::new(),
            voice: None,
            muted: false,
        });
    };

    // Ascending run: root, third, fifth as eighth notes, crescendo. The
    // velocities are the point as much as the pitches — SF2's default
    // velocity -> attenuation curve is quadratic, so 40/80/120 is roughly
    // -10 dB / -4 dB / -0.5 dB, an obvious swell rather than a subtle one.
    for (step, (interval, velocity)) in [(0, 40), (major_third, 80), (fifth, 120)]
        .iter()
        .enumerate()
    {
        add(
            step as Tick * eighth,
            eighth,
            root_key.saturating_add(*interval),
            *velocity,
        );
    }
    // Then the whole triad together, held for a half note, at a middling
    // velocity so it sits below the run's peak.
    let chord_start = 3 * eighth;
    let chord_length = PPQN * 2;
    for interval in [0, major_third, fifth] {
        add(
            chord_start,
            chord_length,
            root_key.saturating_add(interval),
            100,
        );
    }

    AddClip::new(Clip {
        name: None,
        lane,
        start: 0,
        length: chord_start + chord_length,
        source: ClipSource::Notes(NoteData {
            channel,
            notes,
            vocal: None,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    })
    .apply(&mut project)
    .expect("a fresh project must take a clip");

    project
}

/// An empty project with one channel and one empty clip, ready to be written
/// in.
///
/// `demo_project` exists to *demonstrate* — it arrives with a phrase already on
/// it, which is right for `--play-sf2` and wrong for someone who opened the
/// window to write something. This is the same shape with nothing in it: one
/// instrument, one clip long enough to fill the roll, and a piano roll pointed
/// at it.
/// How many rows a new project opens with.
///
/// Ten rather than one — see the comment where they are made. Public because
/// the window's default arrangement height is sized against it
/// (`fontelle_ui::layout::DEFAULT_TIMELINE_HEIGHT`): rows nobody can see are
/// not rows.
pub const STARTING_LANES: usize = 10;

/// A project on one Flopsynth channel, playing `preset` — what
/// `--play-flopsynth` opens (`docs/flopsynth-plan.md` §11, phases 1 and 3).
///
/// **The only way to hear the bank without the window**, and the plan is
/// explicit that three numbers are necessary and not sufficient: a preset can
/// pass "audibly apart" on spectral centroid and still be a preset nobody
/// wants. So the gate on the bank is partly Ty listening to a walk through it,
/// and this is what makes that possible.
///
/// `None` is the Init patch.
pub fn flopsynth_project(
    preset: Option<&str>,
    bars: i64,
    bpm: f64,
    sample_rate: u32,
) -> Result<Project, String> {
    let patch = match preset {
        None => fontelle_core::flopsynth::flopsynth_init(),
        Some(name) => {
            let row = fontelle_core::flopsynth::presets::FACTORY
                .iter()
                .find(|row| row.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("no preset called {name:?} — try --play-flopsynth list"))?;
            (row.build)()
        }
    };
    // The demo phrase rather than an empty clip: a run and then a held triad,
    // which is what makes a bounce audible and what exercises the polyphony a
    // preset's headroom is measured against. See `demo_project`.
    let mut project = demo_project(60, bpm, sample_rate);
    let _ = bars;
    let channel = project
        .channels
        .keys()
        .next()
        .ok_or_else(|| "the demo project has one channel".to_string())?;
    let data = patch
        .to_data(&Default::default())
        .map_err(|e| e.to_string())?;
    fontelle_model::SetChannelPatch::new(channel, Some(data))
        .apply(&mut project)
        .map_err(|e| e.to_string())?;
    fontelle_model::SetChannelKind::new(channel, fontelle_types::InstrumentKind::Flopsynth)
        .apply(&mut project)
        .map_err(|e| e.to_string())?;
    if let Some(name) = preset
        && let Some(channel) = project.channels.get_mut(channel)
    {
        // The rack says what is playing: a channel that goes on saying
        // "Channel 1" over a preset somebody chose is the loudest "nothing
        // happened" a rack can give.
        channel.name = name.to_string();
    }
    Ok(project)
}

/// The preset a new project opens on.
///
/// > *"instead of starting with a 3osc it starts you with a flopsynth
/// > instrument on a grand piano preset"*
///
/// A bare three-oscillator saw is what a synth sounds like before anybody has
/// designed anything, and handing somebody that on open is handing them a
/// starting point they have to leave before they can begin. A named preset
/// from the bank is a sound somebody chose.
///
/// It names a **row of the factory bank** rather than a patch built here, so
/// there is one Grand Piano and not two that drift apart (INVARIANT 7's
/// spirit). If the bank ever loses the row, the Init patch is the fallback —
/// a new project that would not open is a worse answer than one that opens on
/// something plain.
pub const STARTING_PRESET: &str = "Grand Piano";

/// What the browser's preset list says beside the preset the device it
/// would load onto is playing.
pub const CURRENT_PRESET_MARK: &str = "\u{2713} playing";

pub fn blank_project(bars: i64, bpm: f64, sample_rate: u32) -> Project {
    let _ = bars;
    let mut project = Project::new("Untitled");
    project.tempo_map = TempoMap::new(bpm, sample_rate as f64);

    // The built-in synth on a named preset, so a brand new project has
    // something worth playing the moment it opens. The patch references no
    // samples, so there is no provenance to give it and no way for this to
    // fail on a fresh document; if it somehow did, an instrument-less channel
    // is exactly what a project used to start with, so the fallback is the old
    // behaviour rather than a refusal to make a project.
    let starter = fontelle_core::flopsynth::presets::FACTORY
        .iter()
        .find(|row| row.name == STARTING_PRESET);
    let patch = match starter {
        Some(row) => (row.build)(),
        None => fontelle_core::flopsynth::flopsynth_init(),
    };
    let patch = patch.to_data(&Default::default()).ok();
    // The channel is **named after the preset**: the rack is what says what is
    // playing, and a row reading "Channel 1" over a grand piano is the loudest
    // "nothing happened" a rack can give (see `flopsynth_project`).
    let name = starter.map_or("Channel 1", |row| row.name);
    let mut add_channel = AddChannel::new(name, patch);
    add_channel
        .apply(&mut project)
        .expect("a fresh project must take a channel");
    let channel = add_channel.channel().expect("just applied");
    // The *choice*, stored beside the patch rather than read back off its
    // layers — see `Channel::instrument` and `tests/instrument_kinds.rs`.
    fontelle_model::SetChannelKind::new(channel, fontelle_types::InstrumentKind::Flopsynth)
        .apply(&mut project)
        .expect("a channel that was just made must take a kind");
    // And the **choice** itself, the way `ApplyPreset` records one: without it
    // the bar read *"— no preset —\*"* and the About column said "edited
    // since it was loaded" on a project nobody had touched
    // (`docs/flopsynth-next.md` §1.4(1)). The `*` is measured against the
    // bank's file for this ref, so a preset that is what it says it is comes
    // up clean.
    if let Some(row) = starter
        && let Some(channel) = project.channels.get_mut(channel)
    {
        channel.preset = Some(fontelle_types::PresetRef::new(
            row.name,
            row.category.label(),
            fontelle_types::PresetOrigin::Factory,
        ));
    }

    // **A stack, not a row.** *"instead of only starting with 1 lane in a new
    // arrangement make it like 10 or something just not one its too barren."*
    // Empty rows are room to work in — somewhere to drop a take, somewhere to
    // draw a second part — and a project that starts with one is a project
    // whose first act is always housekeeping. They cost nothing to carry: a
    // lane with no clips on it compiles to nothing at all.
    let mut rows = Vec::with_capacity(STARTING_LANES);
    for index in 0..STARTING_LANES {
        rows.push(project.lanes.insert(Lane {
            name: format!("Lane {}", index + 1),
            height: 32.0,
            color: [0x4f, 0x8f, 0xd0, 0xff],
            muted: false,
            locked: false,
            soloed: false,
            order: index as u32,
        }));
    }
    let _ = rows;

    // **And nothing in the arrangement.** > *"instead of there being a clip in
    // the arrangement already make there be no clip yet."*
    //
    // An empty clip is still a clip: it is on a particular row, it names a
    // particular instrument, and it is a particular number of bars long. Every
    // one of those is a decision, and a project that arrives having made them
    // has made them for somebody who has not decided anything yet — so the
    // first thing they do is undo it. The rows stay, because a row is room to
    // work in rather than content (see `STARTING_LANES`).
    project
}

/// Wraps an imported MIDI file so it plays through the same document ->
/// realisation -> sequencer -> engine path everything else does. A second
/// playback route for files would be a second route none of this project's
/// invariants cover.
///
/// All this has left to do is the sample rate: the importer builds the whole
/// document, including a mixer track per part carrying the file's own CC7 and
/// the channel pan from its CC10.
pub fn project_from_midi(import: fontelle_assets::MidiImport, sample_rate: u32) -> Project {
    let mut project = import.project;
    // `set_sample_rate`, not a fresh `TempoMap`: the import carries the file's
    // whole tempo curve, and building a constant map from `import.bpm` would
    // throw every tempo change away again.
    project.tempo_map.set_sample_rate(sample_rate as f64);
    project
}

/// How long a project runs, in samples, including a tail so the last note's
/// release is not cut off mid-ring.
///
/// The end of the last thing that **sounds** — see [`song_end_tick`]. It
/// used to be the end of the last note and nothing else, so a project of
/// audio clips was as long as its notes, which was none: *"it wasnt
/// accounting for my audio clips ... it was now only exporting about the
/// first few seconds."*
pub fn project_duration_samples(project: &Project, release_tail: Tick) -> i64 {
    project
        .tempo_map
        .tick_to_sample(song_end_tick(project) + release_tail)
}

/// The tick the last thing that sounds ends on, or zero for a silent
/// project.
///
/// Each clip by what it plays, and through `Project::clip_source` so a
/// place for a prefab counts the prefab's notes rather than its own empty
/// source:
///
/// - **An audio block** sounds for its whole length, looping or not — the
///   block is the window on the file, and the file runs to the window's
///   edge.
/// - **A note block that loops** sounds again every pass to its end, so its
///   end is the end.
/// - **A note block that does not** ends with its last note — or at its
///   own edge if a note runs past it, since the sequencer cuts a note off
///   at the clip's end.
/// - An automation block makes no sound of its own.
pub fn song_end_tick(project: &Project) -> Tick {
    project
        .clips
        .iter()
        .filter_map(|(id, clip)| {
            let end = clip.start + clip.length;
            let source = project.clip_source(id)?;
            match source.as_ref() {
                ClipSource::Audio(_) => Some(end),
                ClipSource::Notes(_) if clip.loop_length.is_some_and(|p| p > 0) => Some(end),
                ClipSource::Notes(data) => data
                    .notes
                    .values()
                    .map(|note| (clip.start + note.start + note.length).min(end))
                    .max(),
                ClipSource::Automation(_) => None,
            }
        })
        .max()
        .unwrap_or(0)
}

/// Where a rendered stretch's **tail** ends: the frame after the last one
/// that is not silence past `end`, plus a breath, in frames of
/// interleaved-stereo `pcm` — and never before `end` itself.
///
/// What "silence" means here is −80 dBFS: a reverb's last wisps are well
/// above it and dither is below it. The breath is a tenth of a second, so
/// a file does not end on the very sample the sound crosses the floor.
pub fn tail_end(pcm: &[f32], end: usize, sample_rate: u32) -> usize {
    const SILENCE: f32 = 1e-4;
    let frames = pcm.len() / 2;
    let last_sound = pcm
        .iter()
        .rposition(|s| s.abs() > SILENCE)
        .map_or(0, |i| i / 2 + 1);
    let breath = sample_rate as usize / 10;
    (last_sound + breath).clamp(end.min(frames), frames)
}

/// The rate everything in the demo path runs at: the device is asked for it,
/// the tempo map converts against it, and offline renders match it exactly.
pub const SAMPLE_RATE: u32 = 48_000;

/// The two halves of TDD §7.6's independent quality settings.
///
/// A user works at `PLAYBACK_QUALITY` and bounces at `RENDER_QUALITY` without
/// thinking about it: an export is not real-time, so it can afford the better
/// kernel. Applied via `Sampler::set_quality`, which is session state — the
/// document is never touched, and a layer that pins its own mode keeps it.
pub const PLAYBACK_QUALITY: fontelle_dsp::Interpolation = fontelle_dsp::Interpolation::Normal;
/// See [`PLAYBACK_QUALITY`].
pub const RENDER_QUALITY: fontelle_dsp::Interpolation = fontelle_dsp::Interpolation::High;

/// The master fader's default: **unity**.
///
/// It was -12 dB of headroom chosen by hand, because a whole arrangement
/// summing onto one bus peaks wherever the material puts it and a gain that
/// neither clips nor throws away 20 dB is a judgement about the piece. The
/// master limiter makes that judgement unnecessary, so the fader is a fader
/// again. `--gain-db` writes it onto the project's master track, and the
/// render reports both its peak and how hard the limiter had to work.
pub const DEMO_TRACK_GAIN_DB: f32 = 0.0;

/// Renders `song` through `graph` offline, as fast as the CPU allows, into
/// interleaved stereo `f32`.
///
/// Drives the graph exactly the way `AudioDevice`'s callback does — same
/// block size, same `events_for_block` cursor walk — so what comes out is
/// what the device would have played. That equivalence is the point: it makes
/// the audio inspectable (and diffable, and testable) without a sound card,
/// which is the only practical way to debug "it sounds wrong" and the
/// foundation of the offline bounce in TDD §22's M6.
pub fn render_offline(
    timeline: &CompiledTimeline,
    graph: &mut CompiledGraph,
    total_samples: i64,
) -> Vec<f32> {
    let transport = fontelle_engine::Transport::new();
    // `Rendering`, not `Playing`: same processing, and the difference is
    // visible to any node that asks — a bounce is not real time, and a node
    // that behaves differently when nobody is listening (a live input, a
    // random source that should be reproducible) needs to be able to tell.
    transport.set_state(fontelle_engine::TransportState::Rendering);
    render_offline_with_transport(timeline, graph, total_samples, &transport)
}

/// [`render_offline`], telling `progress` how many frames are done after
/// every block — what a bounce running beside the window reads its bar off.
pub fn render_offline_reporting(
    timeline: &CompiledTimeline,
    graph: &mut CompiledGraph,
    total_samples: i64,
    progress: &mut dyn FnMut(i64),
) -> Vec<f32> {
    let transport = fontelle_engine::Transport::new();
    transport.set_state(fontelle_engine::TransportState::Rendering);
    render_offline_driven(timeline, graph, total_samples, &transport, progress)
}

/// What a bounce is told: the interpolation to render at and how much
/// audio to produce — see [`render_offline_with_transport`] for why the
/// latter is not "how far the playhead goes".
pub struct BounceOptions {
    pub quality: fontelle_dsp::Interpolation,
    pub total_samples: i64,
}

/// What a bounce hands back beside the audio: what the render reported
/// about itself, for the command line to print.
pub struct Bounced {
    /// Interleaved stereo, `total_samples` frames.
    pub pcm: Vec<f32>,
    /// How hard the master limiter worked, in dB, at its hardest.
    pub reduction_db: f32,
    /// Layers that had no audio to play — TDD §17.4's placeholders.
    pub unresolved: Vec<(fontelle_types::ChannelId, fontelle_core::UnresolvedSample)>,
    /// What the rack had to say — a plugin the project names that is not
    /// installed, or one that would not open. The channel is silent and the
    /// bounce goes on, which is §17.4's rule for a missing file applied to a
    /// missing plugin; but silence *about* it is a bounce somebody listens
    /// to twice before they find out why the lead is missing.
    pub message: Option<String>,
}

/// What the studio reads plugin bundles with: **itself**, in a child
/// process per bundle (`fontelle --fontelle-scan-bundle`), remembering what
/// it read in the settings folder. See [`fontelle_host::BundleProber`] for
/// why a scan is not done in the studio's own process any more.
///
/// `None` when this binary cannot say where it is, which leaves the scan in
/// this process as before.
pub fn studio_prober() -> Option<std::sync::Arc<fontelle_host::BundleProber>> {
    let helper = std::env::current_exe().ok()?;
    let mut prober = fontelle_host::BundleProber::new(helper);
    if let Some(dir) = crate::settings::Settings::config_dir() {
        prober = prober.with_cache_file(dir.join("plugin-scan.json"));
    }
    Some(std::sync::Arc::new(prober))
}

/// What the studio asks before a plugin's own editor opens: itself, in a
/// child process (`fontelle --fontelle-egl-probe`), whether this machine's
/// EGL can draw an editor like Vital's — see [`fontelle_host::alpha_egl`].
/// Asked the first time such an editor is opened, once a session. Refuses
/// nothing when this binary cannot say where it is.
pub fn studio_editor_gate() -> fontelle_host::EditorGate {
    match std::env::current_exe() {
        Ok(helper) => fontelle_host::EditorGate::probing(
            helper,
            fontelle_host::gui::compatible_graphics_active(),
        ),
        Err(_) => fontelle_host::EditorGate::off(),
    }
}

/// An offline bounce of `project` **with its plugins in it**.
///
/// `--render-wav` used to realise its graph with no rack at all, so a channel
/// playing a plugin rendered as silence — the one path in the program where
/// the document's plugins were not hosted, and a mistake nobody would notice
/// until they listened to the file. This is the same three steps the studio's
/// `rebuild_graph` takes — open what the document names, build the graph
/// around it, play — followed by the one a headless run needs and a window
/// never does: when the graph is dropped every processor goes back to its
/// bay, so the rack can be closed cleanly afterwards
/// (`PluginRack::close_all`).
///
/// `transport` is the caller's, so a bounce can honour a loop or a cue point
/// the way the device path does; it is put into `Rendering` here, because a
/// bounce is not real time and a node that behaves differently when nobody
/// is listening needs to be able to tell.
pub fn bounce(
    project: &Project,
    library: &SampleLibrary,
    plugins: &mut PluginRack,
    transport: &fontelle_engine::Transport,
    options: BounceOptions,
) -> Result<Bounced, RealiseError> {
    let realise_options = RealiseOptions {
        sample_rate: SAMPLE_RATE,
        block_size: BLOCK_SIZE,
        quality: options.quality,
    };
    let wiring = plugins.realise(project, f64::from(SAMPLE_RATE), BLOCK_SIZE as u32);
    let message = plugins.take_message();
    let mut realised = realise_hosting(
        project,
        library,
        realise_options,
        &HashMap::new(),
        None,
        &Default::default(),
        None,
        None,
        &wiring,
    )?;
    let timeline =
        fontelle_sequencer::compile(project, &realised.channel_nodes, &Default::default());
    transport.set_state(fontelle_engine::TransportState::Rendering);
    let pcm = render_offline_with_transport(
        &timeline,
        &mut realised.graph,
        options.total_samples,
        transport,
    );
    let reduction_db = realised.master.take_max_reduction_db();
    // The graph goes here, on the main thread, and every `PluginNode` in it
    // parks its processor on the way out — which is what lets the caller
    // close the rack rather than leak it.
    let Realised { unresolved, .. } = realised;
    Ok(Bounced {
        pcm,
        reduction_db,
        unresolved,
        message,
    })
}

/// [`render_offline`] driven by a caller-supplied transport, so an offline
/// render can honour a loop, start from a cue point, or be stopped — the same
/// controls the device path has, through the same code.
///
/// `total_samples` is how much audio to *produce*. With a loop enabled that is
/// no longer the same thing as how far the playhead travels, which is the
/// point: bouncing four bars of a one-bar loop is a render of 4x the loop
/// length.
pub fn render_offline_with_transport(
    timeline: &CompiledTimeline,
    graph: &mut CompiledGraph,
    total_samples: i64,
    transport: &fontelle_engine::Transport,
) -> Vec<f32> {
    render_offline_driven(timeline, graph, total_samples, transport, &mut |_| {})
}

fn render_offline_driven(
    timeline: &CompiledTimeline,
    graph: &mut CompiledGraph,
    total_samples: i64,
    transport: &fontelle_engine::Transport,
    progress: &mut dyn FnMut(i64),
) -> Vec<f32> {
    let mut reader = fontelle_engine::TransportReader::new();

    let mut out = Vec::with_capacity(total_samples as usize * 2);
    let mut produced = 0i64;

    while produced < total_samples {
        let remaining = (total_samples - produced) as usize;
        let step = reader.next_step(transport, timeline, remaining, BLOCK_SIZE, false);
        // Silence is served whole, so it can be longer than a block; the graph
        // never renders more than one.
        let frames = step.frames.min(remaining);
        if step.reset {
            graph.reset_sequenced();
        }
        if step.process {
            // **With the audio clips**, or an offline bounce is the song
            // without any of its takes in it — a mistake nobody would notice
            // until they listened to the file.
            graph.process_block_with_audio(
                step.events,
                &[],
                step.audio,
                step.snapshot,
                step.range.clone(),
            );
            for i in 0..frames {
                out.push(graph.buffer_pool.buffer_mut(0)[i]);
                out.push(graph.buffer_pool.buffer_mut(1)[i]);
            }
        } else {
            out.extend(std::iter::repeat_n(0.0, frames * 2));
        }
        produced += frames as i64;
        progress(produced);
    }

    out
}

/// Writes interleaved `f32` samples as a 16-bit PCM WAV.
///
/// Samples outside `-1.0..=1.0` are **clamped, and the count is returned** —
/// silently wrapping them would turn clipping into noise that looks like a
/// synthesis bug, which is exactly the confusion this function exists to
/// resolve.
pub fn write_wav16(
    path: &Path,
    interleaved: &[f32],
    channels: u16,
    sample_rate: u32,
) -> std::io::Result<usize> {
    use std::io::Write;

    let bits = 16u16;
    let block_align = channels * bits / 8;
    let data_len = interleaved.len() as u32 * 2;

    let mut buf = Vec::with_capacity(44 + data_len as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVE");

    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // format = PCM
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * block_align as u32).to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits.to_le_bytes());

    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());

    let mut clipped = 0;
    for &s in interleaved {
        if s.abs() > 1.0 {
            clipped += 1;
        }
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        buf.extend_from_slice(&v.to_le_bytes());
    }

    std::fs::File::create(path)?.write_all(&buf)?;
    Ok(clipped)
}
