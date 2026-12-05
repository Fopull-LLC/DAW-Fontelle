//! The document as a stream of edits (docs/collab-plan.md §5, §12.1).
//!
//! Two machines can only work on one song if they agree about what every id
//! in it names. These tests hold the pieces that agreement is built from: ids
//! that survive a trip to disk, an edit that can cross a wire and land as the
//! same edit, an outbox that sees what the history saw, and a hash that says
//! two documents are the same.

use std::path::PathBuf;

use fontelle_model::{
    AddAudioClip, AddAutomationPoint, AddChannel, AddClip, AddInsert, AddLane, AddMarker,
    AddMixerTrack, AddNotes, AddPluginInsert, AddPrefab, AddPrefabInstance, AddSend, ApplyPreset,
    ApplyTrackChain, Arena, AutomationData, AutomationPoint, Clip, ClipSource, Command, Compound,
    CopyChannelAb, CurveShape, DetachPrefab, DuplicateChannel, DuplicateClip, DuplicateMixerTrack,
    Edit, EditLapse, EditNotepad, FlagTarget, History, ImportPart, ImportParts, LaneCurve, LaneKey,
    MakePrefabFromClip, MoveAutomationPoints, MoveClip, MoveClips, MoveInsert, MoveLane,
    MoveMixerTrack, MoveNotes, NoteData, NoteProperty, NoteVoice, NudgeNoteProperty, NumberTarget,
    PROJECT_FILE, PresetTarget, Project, RemoveAutomationPoints, RemoveChannel, RemoveClip,
    RemoveInsert, RemoveLane, RemoveMarker, RemoveMixerTrack, RemoveNotes, RemovePrefab,
    RemoveSend, RenameChannel, RenameClip, RenameLane, RenameMixerTrack, RenamePrefab,
    RenameProject, ResizeClip, ResizeClips, ResizeNotes, RestoreInsert, SetAudioClip,
    SetAudioClips, SetChannelKind, SetChannelPatch, SetChannelPlugin, SetChannelRoute, SetClipLoop,
    SetEqBand, SetFlag, SetInsertBypassed, SetInsertKey, SetInsertMix, SetInsertNotes,
    SetInsertParam, SetKey, SetLoopRange, SetLyrics, SetMixerOrder, SetMixerTrackColor,
    SetNoteKeys, SetNoteLengths, SetNoteMuted, SetNotePath, SetNoteProperty, SetNotePropertyEach,
    SetNoteSlide, SetNoteVelocity, SetNoteVoices, SetNumber, SetPluginParam, SetPluginState,
    SetPointCurve, SetPresetRef, SetSendLevel, SetSendPreFader, SetSinger, SetTrackInput,
    SetTrackOutput, SetVocalLane, SetVocalSettings, SetVocalState, SliceNotes, SplitClip,
    SwitchChannelAb, TrimClipStart, VocalVoice, load_project, peek_meta, save_project,
};
use fontelle_model::{FreezeVocal, ImportVocal, UnfreezeVocal, VocalClipImport, VocalLanding};
use fontelle_types::{
    AssetKind, AssetRef, AudioClipData, BandChannel, BandType, ChannelId, ClipId, DeviceKind,
    DisgustingBeatEdit, EffectConfig, EffectKind, EqBand, InstrumentKind, LaneId, MixerTrackId,
    NoteId, NotepadEdit, PPQN, ParamAddress, PatchData, PersistentId, PluginKey, PluginState,
    PointId, PrefabId, Preset, PresetOrigin, PresetPayload, PresetRef, TrackChain, TrackInsert,
};

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "fontelle-wire-{name}-{}.fontelle",
        std::process::id()
    ));
    std::fs::remove_dir_all(&path).ok();
    path
}

/// The document as it would be saved. Two projects are the same project when
/// these match.
fn snapshot(project: &Project) -> serde_json::Value {
    serde_json::to_value(project).expect("a project must serialise")
}

fn a_note(start: i64, key: u8) -> fontelle_model::Note {
    fontelle_model::Note {
        start,
        length: PPQN,
        key,
        velocity: 100,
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
    }
}

fn a_patch(marker: &str) -> PatchData {
    PatchData {
        format_version: 1,
        body: serde_json::json!({ "marker": marker }),
    }
}

fn an_asset(name: &str) -> AssetRef {
    AssetRef {
        id: fontelle_types::AssetId::default(),
        path: name.into(),
        content_hash: 0x5eed,
        size: 1024,
        kind: AssetKind::Sample,
    }
}

fn a_band(freq_hz: f32, gain_db: f32) -> EqBand {
    EqBand {
        band_type: BandType::Bell,
        freq_hz,
        gain_db,
        q: 1.0,
        enabled: true,
        solo: false,
        channel: BandChannel::Stereo,
    }
}

fn applied<C: Command>(mut command: C, project: &mut Project) -> C {
    command
        .apply(project)
        .expect("the fixture's own edits apply");
    command
}

// The insert chain on the part's strip, by position.
const GATE: usize = 0;
const EQ: usize = 1;
const PAD: usize = 2;
const LAPSE: usize = 3;
const TUNE: usize = 4;
const PLUGIN: usize = 5;

/// A song with one of everything a command can reach: two strips and the
/// master, a chain of six inserts (one of them somebody else's plugin), a
/// send, two channels (one hosting a plugin), two rows, a clip of notes, an
/// automation clip, an audio clip, a prefab with a place, and a marker.
struct Studio {
    project: Project,
    master: MixerTrackId,
    part: MixerTrackId,
    bus: MixerTrackId,
    /// A strip the part does not feed, so it can key the part's gate.
    side: MixerTrackId,
    keys: ChannelId,
    drums: ChannelId,
    lanes: [LaneId; 2],
    notes_clip: ClipId,
    notes: Vec<NoteId>,
    auto_clip: ClipId,
    points: Vec<PointId>,
    audio_clip: ClipId,
    prefab: PrefabId,
    place: ClipId,
    marker: fontelle_types::MarkerId,
    study: fontelle_types::StudyId,
}

fn a_studio() -> Studio {
    let mut project = Project::new("wire");
    // A signature change for `MoveMeterChange` to move.
    project.meter_changes = vec![fontelle_types::MeterChange::new(3, 5, 8)];
    // And a key change for `MoveKeyChange`.
    project.key_changes = vec![fontelle_types::KeyChange::new(
        3,
        Some(fontelle_types::KeyScale::new(2, "minor")),
    )];
    let master = project.mixer.master.unwrap();
    let part = applied(AddMixerTrack::new("Part"), &mut project)
        .track()
        .unwrap();
    let bus = applied(AddMixerTrack::new("Bus"), &mut project)
        .track()
        .unwrap();
    let side = applied(AddMixerTrack::new("Side"), &mut project)
        .track()
        .unwrap();
    for kind in [
        EffectKind::Gate,
        EffectKind::Eq,
        EffectKind::Notepad,
        EffectKind::DisgustingBeat,
        EffectKind::Tune,
    ] {
        applied(AddInsert::new(part, kind), &mut project);
    }
    applied(
        AddPluginInsert::new(
            part,
            PluginState::new(PluginKey::clap("com.u-he.diva"), "Diva"),
        ),
        &mut project,
    );
    applied(AddSend::new(part, bus), &mut project);

    let keys = applied(
        AddChannel::new("Keys", Some(a_patch("keys")))
            .of_kind(InstrumentKind::Flopsynth)
            .routed_to(Some(part)),
        &mut project,
    )
    .channel()
    .unwrap();
    let drums = applied(
        AddChannel::new("Drums", None).routed_to(Some(part)),
        &mut project,
    )
    .channel()
    .unwrap();
    applied(
        SetChannelPlugin::new(
            drums,
            Some(PluginState::new(PluginKey::clap("org.surge"), "Surge XT")),
        ),
        &mut project,
    );

    let lanes = [
        applied(AddLane::new("One"), &mut project).id().unwrap(),
        applied(AddLane::new("Two"), &mut project).id().unwrap(),
    ];
    let notes_clip = applied(
        AddClip::new(Clip {
            name: None,
            lane: lanes[0],
            start: 0,
            length: PPQN * 4,
            source: ClipSource::Notes(NoteData {
                channel: keys,
                notes: Arena::default(),
                vocal: None,
            }),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        }),
        &mut project,
    )
    .id()
    .unwrap();
    let notes = applied(
        AddNotes::new(
            notes_clip,
            vec![a_note(0, 60), a_note(PPQN, 64), a_note(PPQN * 2, 67)],
        ),
        &mut project,
    )
    .ids()
    .to_vec();

    let mut curve = Arena::default();
    for (tick, value) in [(0, 0.25), (PPQN * 4, 0.75)] {
        curve.insert(AutomationPoint {
            tick,
            value,
            curve: CurveShape::Linear,
            tension: 0.0,
        });
    }
    let auto_clip = applied(
        AddClip::new(Clip {
            name: None,
            lane: lanes[1],
            start: 0,
            length: PPQN * 4,
            source: ClipSource::Automation(AutomationData {
                target: ParamAddress::new("track:gain"),
                points: curve,
            }),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        }),
        &mut project,
    )
    .id()
    .unwrap();
    let points = match &project.clips[auto_clip].source {
        ClipSource::Automation(data) => data.points.keys().collect(),
        _ => unreachable!(),
    };

    let audio_clip = applied(
        AddAudioClip::new(
            "take.wav",
            AudioClipData::whole(an_asset("/home/alice/take.wav"), 48_000, 48_000),
            PPQN * 4,
            PPQN * 2,
        )
        .on_lane(lanes[1]),
        &mut project,
    )
    .clip()
    .unwrap();

    let prefab = applied(
        AddPrefab::new(
            "Riff",
            ClipSource::Notes(NoteData {
                channel: keys,
                notes: [a_note(0, 48)].into_iter().collect(),
                vocal: None,
            }),
        ),
        &mut project,
    )
    .prefab()
    .unwrap();
    let place = applied(
        AddPrefabInstance::new(prefab, lanes[0], PPQN * 8, PPQN * 4),
        &mut project,
    )
    .clip()
    .unwrap();
    let study = applied(
        fontelle_model::AddStudy::new(fontelle_types::Study::new(
            "Vox",
            fontelle_types::StudySource::Clip(audio_clip),
            an_asset("take.wav"),
        )),
        &mut project,
    )
    .id()
    .unwrap();
    let marker = applied(AddMarker::new("Chorus", PPQN * 16), &mut project)
        .id()
        .unwrap();

    project.view_state.zoom = 3.0;
    project.view_state.scroll = 7.0;
    Studio {
        project,
        master,
        part,
        bus,
        side,
        keys,
        drums,
        lanes,
        notes_clip,
        notes,
        auto_clip,
        points,
        audio_clip,
        prefab,
        place,
        marker,
        study,
    }
}

fn a_chain() -> TrackChain {
    TrackChain {
        gain_db: -6.0,
        pan: -0.5,
        phase_invert: true,
        inserts: vec![TrackInsert {
            config: EffectConfig::new(EffectKind::Compressor),
            bypassed: false,
            preset: Some(PresetRef::new("Vocal Glue", "Vocal", PresetOrigin::User)),
            disgusting_beat: None,
        }],
    }
}

type Make = fn(&Studio) -> Box<dyn Command>;

/// One of every command the window can reach, each built against the studio.
///
/// Every public command is here, and every `Restore*` is reached by
/// inverting one of these — the tests below run the inverse too.
fn every_command() -> Vec<(&'static str, Make)> {
    vec![
        // --- channels
        ("AddChannel", |s| {
            Box::new(
                AddChannel::new("Bass", Some(a_patch("bass")))
                    .of_kind(InstrumentKind::Osc3)
                    .with_pan(-0.25)
                    .routed_to(Some(s.bus)),
            )
        }),
        ("RemoveChannel", |s| Box::new(RemoveChannel::new(s.drums))),
        ("DeleteChannel", |s| {
            Box::new(fontelle_model::DeleteChannel::new(s.drums))
        }),
        ("DuplicateChannel", |s| {
            Box::new(DuplicateChannel::new(s.keys))
        }),
        ("SetChannelRoute", |s| {
            Box::new(SetChannelRoute::new(s.keys, Some(s.bus)))
        }),
        ("SetChannelKind", |s| {
            Box::new(SetChannelKind::new(s.keys, InstrumentKind::Osc3))
        }),
        ("SetChannelPatch", |s| {
            Box::new(SetChannelPatch::new(s.keys, Some(a_patch("other"))))
        }),
        ("RenameChannel", |s| {
            Box::new(RenameChannel::new(s.keys, "Piano"))
        }),
        ("SetChannelPlugin", |s| {
            Box::new(SetChannelPlugin::new(
                s.keys,
                Some(PluginState::new(PluginKey::clap("com.u-he.diva"), "Diva")),
            ))
        }),
        ("SetPluginParam channel", |s| {
            Box::new(SetPluginParam::channel(s.drums, 3, 0.5))
        }),
        ("SetPluginState channel", |s| {
            let mut state = PluginState::new(PluginKey::clap("org.surge"), "Surge XT");
            state.blob = Some("AAEC".to_string());
            state.set_param(3, 0.75);
            Box::new(SetPluginState::channel(s.drums, state))
        }),
        ("SwitchChannelAb", |s| {
            Box::new(SwitchChannelAb::new(s.keys))
        }),
        ("CopyChannelAb", |s| Box::new(CopyChannelAb::new(s.keys))),
        ("ApplyPreset channel", |s| {
            Box::new(ApplyPreset::new(
                PresetTarget::Channel(s.keys),
                Preset::new(
                    DeviceKind::Instrument(InstrumentKind::Flopsynth),
                    "Glass",
                    "Pad",
                    PresetPayload::Patch(a_patch("glass")),
                ),
            ))
        }),
        ("SetPresetRef channel", |s| {
            Box::new(SetPresetRef::new(
                PresetTarget::Channel(s.keys),
                Some(PresetRef::new("Glass", "Pad", PresetOrigin::Factory)),
            ))
        }),
        // --- rows
        ("AddLane", |_| Box::new(AddLane::new("Three"))),
        ("AddLane at", |_| Box::new(AddLane::at("Zero", 0))),
        ("MoveLane", |_| Box::new(MoveLane::down(0))),
        ("RemoveLane", |s| Box::new(RemoveLane::new(s.lanes[1]))),
        ("RenameLane", |s| {
            Box::new(RenameLane::new(s.lanes[0], "Verse"))
        }),
        // --- the mixer
        ("AddMixerTrack", |_| Box::new(AddMixerTrack::new("Aux"))),
        ("RemoveMixerTrack", |s| {
            Box::new(RemoveMixerTrack::new(s.bus))
        }),
        ("MoveMixerTrack", |_| Box::new(MoveMixerTrack::new(0, 1))),
        ("SetMixerOrder", |s| {
            Box::new(SetMixerOrder::new(vec![(s.part, 5), (s.bus, 2)]))
        }),
        ("DuplicateMixerTrack", |s| {
            Box::new(DuplicateMixerTrack::new(s.part))
        }),
        ("RenameMixerTrack", |s| {
            Box::new(RenameMixerTrack::new(s.part, "Lead"))
        }),
        ("SetMixerTrackColor", |s| {
            Box::new(SetMixerTrackColor::new(
                s.part,
                fontelle_model::TRACK_PALETTE[4],
            ))
        }),
        ("SetTrackOutput", |s| {
            Box::new(SetTrackOutput::new(s.part, Some(s.bus)))
        }),
        ("AddSend", |s| Box::new(AddSend::new(s.bus, s.master))),
        ("RemoveSend", |s| Box::new(RemoveSend::new(s.part, 0))),
        ("SetSendLevel", |s| {
            Box::new(SetSendLevel::new(s.part, 0, -3.0))
        }),
        ("SetSendPreFader", |s| {
            Box::new(SetSendPreFader::new(s.part, 0, true))
        }),
        ("SetTrackInput", |s| {
            Box::new(SetTrackInput::new(s.part, Some("mic".into())))
        }),
        ("SetNumber gain", |s| {
            Box::new(SetNumber::new(NumberTarget::TrackGainDb(s.part), -3.0))
        }),
        ("SetNumber tempo", |_| {
            Box::new(SetNumber::new(NumberTarget::Tempo, 140.0))
        }),
        ("SetFlag", |s| {
            Box::new(SetFlag::new(FlagTarget::TrackMute(s.part), true))
        }),
        ("ApplyTrackChain", |s| {
            Box::new(ApplyTrackChain::new(s.part, a_chain()))
        }),
        // --- inserts
        ("AddInsert", |s| {
            Box::new(AddInsert::new(s.part, EffectKind::Reverb))
        }),
        ("RemoveInsert", |s| {
            Box::new(RemoveInsert::new(s.part, GATE))
        }),
        ("RestoreInsert", |s| {
            Box::new(RestoreInsert::new(
                s.bus,
                0,
                fontelle_model::EffectSlot::new(EffectKind::Delay),
            ))
        }),
        ("MoveInsert", |s| {
            Box::new(MoveInsert::new(s.part, GATE, TUNE))
        }),
        ("SetInsertBypassed", |s| {
            Box::new(SetInsertBypassed::new(s.part, GATE, true))
        }),
        ("SetInsertParam", |s| {
            let param = EffectConfig::new(EffectKind::Gate).specs()[0].id;
            Box::new(SetInsertParam::new(s.part, GATE, param, 0.3))
        }),
        ("SetInsertNotes", |s| {
            Box::new(SetInsertNotes::new(s.part, TUNE, Some(s.keys)))
        }),
        ("SetInsertKey", |s| {
            Box::new(SetInsertKey::new(s.part, GATE, Some(s.side)))
        }),
        ("SetInsertMix", |s| {
            Box::new(SetInsertMix::new(s.part, GATE, 0.5))
        }),
        ("EditNotepad", |s| {
            Box::new(EditNotepad::new(
                s.part,
                PAD,
                NotepadEdit::Write {
                    page: 0,
                    text: "verse one".into(),
                },
            ))
        }),
        ("EditLapse", |s| {
            Box::new(EditLapse::new(
                s.part,
                LAPSE,
                DisgustingBeatEdit::RenameScene {
                    scene: 0,
                    name: "Drop".into(),
                },
            ))
        }),
        ("SetEqBand", |s| {
            Box::new(SetEqBand::new(s.part, EQ, 0, a_band(800.0, 5.0)))
        }),
        ("AddPluginInsert", |s| {
            Box::new(AddPluginInsert::new(
                s.bus,
                PluginState::new(PluginKey::clap("org.lsp"), "LSP"),
            ))
        }),
        ("SetPluginParam insert", |s| {
            Box::new(SetPluginParam::insert(s.part, PLUGIN, 7, 0.25))
        }),
        ("SetPluginState insert", |s| {
            let mut state = PluginState::new(PluginKey::clap("com.u-he.diva"), "Diva");
            state.blob = Some("AwQF".to_string());
            Box::new(SetPluginState::insert(s.part, PLUGIN, state))
        }),
        ("ApplyPreset insert", |s| {
            let config = EffectConfig::new(EffectKind::Gate);
            Box::new(ApplyPreset::new(
                PresetTarget::Insert {
                    track: s.part,
                    index: GATE,
                },
                Preset::new(
                    DeviceKind::Effect(config.kind()),
                    "Tight",
                    "Drums",
                    PresetPayload::Effect(config),
                ),
            ))
        }),
        ("SetPresetRef insert", |s| {
            Box::new(SetPresetRef::new(
                PresetTarget::Insert {
                    track: s.part,
                    index: GATE,
                },
                Some(PresetRef::new("Tight", "Drums", PresetOrigin::User)),
            ))
        }),
        // --- notes
        ("AddNotes", |s| {
            Box::new(AddNotes::new(s.notes_clip, vec![a_note(PPQN * 3, 72)]))
        }),
        ("RemoveNotes", |s| {
            Box::new(RemoveNotes::new(s.notes_clip, vec![s.notes[1]]))
        }),
        ("MoveNotes", |s| {
            Box::new(MoveNotes::new(s.notes_clip, s.notes.clone(), PPQN / 2, 2))
        }),
        ("ResizeNotes", |s| {
            Box::new(ResizeNotes::new(s.notes_clip, s.notes.clone(), -PPQN / 4))
        }),
        ("SetNoteVelocity", |s| {
            Box::new(SetNoteVelocity::new(s.notes_clip, s.notes.clone(), 64))
        }),
        ("SetLyrics", |s| {
            let words = vec!["a-".to_string(); s.notes.len()];
            Box::new(SetLyrics::new(s.notes_clip, s.notes.clone(), words))
        }),
        ("SetSinger", |s| {
            Box::new(SetSinger::new(
                s.keys,
                Some(VocalVoice::new("Engine", "alto", "en")),
            ))
        }),
        ("SetNoteVoices", |s| {
            Box::new(SetNoteVoices::new(
                s.notes_clip,
                vec![s.notes[0]],
                vec![Some(NoteVoice {
                    vibrato: Some(fontelle_sing::Vibrato::default()),
                    ..NoteVoice::default()
                })],
                "Vibrato",
            ))
        }),
        ("SetVocalLane", |s| {
            let mut curve = LaneCurve::default();
            curve.write(0, PPQN, 10, |_| 0.5, 0.0);
            Box::new(SetVocalLane::new(
                s.notes_clip,
                LaneKey::Standard(fontelle_sing::Lane::Breathiness),
                Some(curve),
            ))
        }),
        ("SetVocalSettings", |s| {
            Box::new(SetVocalSettings::new(
                s.notes_clip,
                "Engine",
                std::collections::BTreeMap::from([("steps".to_string(), 4.0)]),
            ))
        }),
        ("SetVocalState", |s| {
            Box::new(SetVocalState::new(
                s.notes_clip,
                "Engine",
                Some(vec![1, 2, 3]),
            ))
        }),
        ("ImportVocal", |_| {
            Box::new(
                ImportVocal::new(
                    "song.ustx",
                    vec![VocalClipImport {
                        name: "Lead".into(),
                        start: PPQN,
                        length: PPQN * 4,
                        notes: vec![fontelle_model::Note {
                            start: 0,
                            length: PPQN,
                            key: 60,
                            velocity: 100,
                            pan: 0,
                            fine_pitch: 0,
                            release: 0,
                            mod_x: 0,
                            mod_y: 0,
                            slide: false,
                            path: Vec::new(),
                            channel: None,
                            lyric: "la".into(),
                            voice: None,
                            muted: false,
                        }],
                        vocal: None,
                    }],
                    VocalLanding::NewTracks {
                        at: None,
                        voice: Some(VocalVoice::new("Engine", "alto", "en")),
                    },
                )
                .with_tempo(
                    vec![fontelle_model::TempoSegment {
                        start_tick: 0,
                        bpm: 90.0,
                    }],
                    fontelle_types::Signature::new(3, 4),
                ),
            )
        }),
        ("FreezeVocal", |s| {
            Box::new(Compound::new(
                "Freeze",
                vec![
                    Box::new(SetChannelKind::new(s.keys, InstrumentKind::Vocal)),
                    Box::new(FreezeVocal::new(
                        s.keys,
                        "Keys (frozen)",
                        AudioClipData::whole(
                            AssetRef {
                                id: fontelle_types::AssetId::default(),
                                path: "renders/Keys (frozen).wav".into(),
                                content_hash: 0,
                                size: 0,
                                kind: AssetKind::Sample,
                            },
                            48_000,
                            48_000,
                        ),
                        0,
                        PPQN * 4,
                        1,
                    )),
                ],
            ))
        }),
        ("UnfreezeVocal", |s| {
            Box::new(Compound::new(
                "Freeze and unfreeze",
                vec![
                    Box::new(SetChannelKind::new(s.keys, InstrumentKind::Vocal)),
                    Box::new(FreezeVocal::new(
                        s.keys,
                        "Keys (frozen)",
                        AudioClipData::whole(
                            AssetRef {
                                id: fontelle_types::AssetId::default(),
                                path: "renders/Keys (frozen).wav".into(),
                                content_hash: 0,
                                size: 0,
                                kind: AssetKind::Sample,
                            },
                            48_000,
                            48_000,
                        ),
                        0,
                        PPQN * 4,
                        1,
                    )),
                    Box::new(UnfreezeVocal::new(s.keys)),
                ],
            ))
        }),
        ("SetNoteSlide", |s| {
            Box::new(SetNoteSlide::new(s.notes_clip, vec![s.notes[0]], true))
        }),
        ("SetNotePath", |s| {
            Box::new(SetNotePath::new(
                s.notes_clip,
                s.notes[0],
                vec![
                    fontelle_model::PathPoint {
                        at: PPQN / 4,
                        offset: 0,
                    },
                    fontelle_model::PathPoint {
                        at: PPQN / 2,
                        offset: 5,
                    },
                ],
            ))
        }),
        ("SliceNotes", |s| {
            Box::new(SliceNotes::new(s.notes_clip, vec![(s.notes[0], PPQN / 2)]))
        }),
        ("SetNoteProperty", |s| {
            Box::new(SetNoteProperty::new(
                s.notes_clip,
                s.notes.clone(),
                NoteProperty::Pan,
                10,
            ))
        }),
        ("NudgeNoteProperty", |s| {
            Box::new(NudgeNoteProperty::new(
                s.notes_clip,
                s.notes.clone(),
                NoteProperty::Velocity,
                -5,
            ))
        }),
        ("SetNotePropertyEach", |s| {
            Box::new(SetNotePropertyEach::new(
                s.notes_clip,
                s.notes.clone(),
                NoteProperty::FinePitch,
                vec![1, 2, 3],
            ))
        }),
        ("SetMeterChange", |_| {
            Box::new(fontelle_model::SetMeterChange::new(
                3,
                Some(fontelle_types::Signature::new(7, 8).with_groups(vec![3, 2, 2])),
            ))
        }),
        ("MoveMeterChange", |_| {
            Box::new(fontelle_model::MoveMeterChange::new(3, 5))
        }),
        ("SetKey", |_| {
            Box::new(SetKey::new(Some(fontelle_types::KeyScale::new(
                4,
                "phrygian-dominant",
            ))))
        }),
        ("SetKey none", |_| Box::new(SetKey::new(None))),
        ("SetKeyChange", |_| {
            Box::new(fontelle_model::SetKeyChange::put(
                5,
                Some(fontelle_types::KeyScale::new(9, "dorian")),
            ))
        }),
        ("SetKeyChange no key", |_| {
            Box::new(fontelle_model::SetKeyChange::put(6, None))
        }),
        ("SetKeyChange remove", |_| {
            Box::new(fontelle_model::SetKeyChange::remove(3))
        }),
        ("MoveKeyChange", |_| {
            Box::new(fontelle_model::MoveKeyChange::new(3, 7))
        }),
        ("SetNoteKeys", |s| {
            Box::new(SetNoteKeys::new(
                s.notes_clip,
                s.notes.clone(),
                vec![61, 62, 63],
            ))
        }),
        ("SetNoteMuted", |s| {
            Box::new(SetNoteMuted::new(
                s.notes_clip,
                s.notes.clone(),
                vec![true, false, true],
            ))
        }),
        ("SetNoteLengths", |s| {
            Box::new(SetNoteLengths::new(
                s.notes_clip,
                s.notes.clone(),
                vec![PPQN / 2, PPQN / 3, PPQN / 4],
            ))
        }),
        ("ImportParts", |_| {
            Box::new(ImportParts::new(
                "song.mid",
                vec![ImportPart {
                    name: "Strings".into(),
                    notes: vec![a_note(0, 55)],
                    pan: 0.1,
                    volume_db: -2.0,
                    color: [1, 2, 3, 255],
                }],
            ))
        }),
        // --- clips
        ("AddClip", |s| {
            Box::new(AddClip::new(Clip {
                name: None,
                lane: s.lanes[1],
                start: PPQN * 8,
                length: PPQN * 4,
                source: ClipSource::Notes(NoteData {
                    channel: s.drums,
                    notes: Arena::default(),
                    vocal: None,
                }),
                prefab_link: None,
                color: None,
                muted: false,
                loop_length: None,
            }))
        }),
        ("AddClip on a new row", |s| {
            Box::new(AddClip::on_new_row(
                Clip {
                    name: None,
                    lane: s.lanes[0],
                    start: 0,
                    length: PPQN * 4,
                    source: ClipSource::Automation(AutomationData {
                        target: ParamAddress::new("track:pan"),
                        points: Arena::default(),
                    }),
                    prefab_link: None,
                    color: None,
                    muted: false,
                    loop_length: None,
                },
                "Part \u{2014} pan",
                [0xb4, 0xa2, 0xe8, 0xff],
            ))
        }),
        ("RemoveClip", |s| Box::new(RemoveClip::new(s.audio_clip))),
        ("MoveClip", |s| {
            Box::new(MoveClip::new(s.notes_clip, PPQN, Some(s.lanes[1])))
        }),
        ("MoveClips", |s| {
            Box::new(MoveClips::new(
                vec![s.notes_clip],
                PPQN,
                vec![Some(s.lanes[1])],
            ))
        }),
        ("SetClipLoop", |s| {
            Box::new(SetClipLoop::new(s.notes_clip, Some(PPQN * 2)))
        }),
        ("ResizeClip", |s| {
            Box::new(ResizeClip::new(s.notes_clip, PPQN))
        }),
        ("RenameClip", |s| {
            Box::new(RenameClip::new(s.notes_clip, Some("Hook".to_string())))
        }),
        ("ResizeClips", |s| {
            Box::new(
                ResizeClips::new(vec![s.notes_clip, s.audio_clip], PPQN)
                    .with_loops(vec![Some(PPQN * 2), None]),
            )
        }),
        ("TrimClipStart", |s| {
            Box::new(TrimClipStart::new(s.audio_clip, PPQN / 2))
        }),
        ("DuplicateClip", |s| {
            Box::new(DuplicateClip::new(s.notes_clip, PPQN * 16))
        }),
        ("SplitClip", |s| {
            Box::new(SplitClip::new(s.notes_clip, PPQN * 2))
        }),
        ("AddAudioClip", |s| {
            Box::new(
                AddAudioClip::new(
                    "hit.wav",
                    AudioClipData::whole(an_asset("/home/alice/hit.wav"), 4_800, 48_000),
                    0,
                    PPQN,
                )
                .at_row(1)
                .on_lane(s.lanes[0]),
            )
        }),
        ("SetAudioClip", |s| {
            Box::new(SetAudioClip::new(
                s.audio_clip,
                AudioClipData::whole(an_asset("/home/alice/other.wav"), 96_000, 48_000),
            ))
        }),
        ("SetAudioClips", |s| {
            Box::new(SetAudioClips::new(vec![(
                s.audio_clip,
                AudioClipData::whole(an_asset("/home/alice/other.wav"), 96_000, 48_000),
            )]))
        }),
        ("SetLoopRange", |_| {
            Box::new(SetLoopRange::new(Some((0, PPQN * 4))))
        }),
        // --- automation
        ("AddAutomationPoint", |s| {
            Box::new(AddAutomationPoint::new(
                s.auto_clip,
                AutomationPoint {
                    tick: PPQN * 2,
                    value: 0.9,
                    curve: CurveShape::SCurve,
                    tension: 0.0,
                },
            ))
        }),
        ("MoveAutomationPoints", |s| {
            Box::new(MoveAutomationPoints::new(
                s.auto_clip,
                vec![s.points[0]],
                PPQN,
                0.1,
            ))
        }),
        ("RemoveAutomationPoints", |s| {
            Box::new(RemoveAutomationPoints::new(s.auto_clip, vec![s.points[1]]))
        }),
        ("SetPointCurve", |s| {
            Box::new(SetPointCurve::new(
                s.auto_clip,
                vec![s.points[0]],
                CurveShape::Exponential,
            ))
        }),
        // --- prefabs
        ("AddPrefab", |s| {
            Box::new(AddPrefab::new(
                "Hook",
                ClipSource::Notes(NoteData {
                    channel: s.drums,
                    notes: [a_note(0, 36)].into_iter().collect(),
                    vocal: None,
                }),
            ))
        }),
        ("AddPrefabInstance", |s| {
            Box::new(AddPrefabInstance::new(
                s.prefab,
                s.lanes[1],
                PPQN * 12,
                PPQN * 4,
            ))
        }),
        ("RenamePrefab", |s| {
            Box::new(RenamePrefab::new(s.prefab, "Lick"))
        }),
        ("DetachPrefab", |s| Box::new(DetachPrefab::new(s.place))),
        ("RemovePrefab", |s| Box::new(RemovePrefab::new(s.prefab))),
        ("MakePrefabFromClip", |s| {
            Box::new(MakePrefabFromClip::new(s.notes_clip, "Made"))
        }),
        // --- the song
        ("RenameProject", |_| Box::new(RenameProject::new("Song v2"))),
        ("RelocateAssets", |_| {
            Box::new(fontelle_model::RelocateAssets::new(vec![(
                "/home/alice/take.wav".into(),
                "assets/abc.wav".into(),
                0xabc,
                1024,
            )]))
        }),
        ("AddMarker", |_| {
            Box::new(AddMarker::new("Bridge", PPQN * 32))
        }),
        ("RemoveMarker", |s| Box::new(RemoveMarker::new(s.marker))),
        // --- Analyze Musically's studies
        ("AddStudy", |_| {
            Box::new(fontelle_model::AddStudy::new(fontelle_types::Study::new(
                "Take 2",
                fontelle_types::StudySource::Standalone,
                an_asset("take 2.wav"),
            )))
        }),
        ("RemoveStudy", |s| {
            Box::new(fontelle_model::RemoveStudy::new(s.study))
        }),
        ("SetStudyEdits", |s| {
            Box::new(fontelle_model::SetStudyEdits::new(
                s.study,
                vec![fontelle_types::PitchEdit {
                    shift_cents: 30.0,
                    flatten: 0.7,
                    ..fontelle_types::PitchEdit::none((4_800, 24_000))
                }],
            ))
        }),
        ("SetStudyRender", |s| {
            Box::new(fontelle_model::SetStudyRender::new(
                s.study,
                Some(an_asset("renders/take (edited 1).wav")),
            ))
        }),
        ("SetStudyMarkers", |s| {
            Box::new(fontelle_model::SetStudyMarkers::new(
                s.study,
                vec![fontelle_types::StudyMarker {
                    id: 1,
                    at: 4_800,
                    name: "Verse".to_string(),
                }],
            ))
        }),
        ("SetStudyClean", |s| {
            let mut clean = fontelle_types::StudyClean {
                trim: Some((480, 40_000)),
                fade_in: 480,
                gain_db: -3.0,
                ..Default::default()
            };
            clean.denoise.on = true;
            clean.denoise.noise = Some(fontelle_types::StudyNoise {
                magnitudes: vec![0.002, 0.004],
                sample_rate: 48_000,
                level_db: -60.0,
            });
            Box::new(fontelle_model::SetStudyClean::new(s.study, clean))
        }),
        ("SetStudyTakes", |s| {
            Box::new(fontelle_model::SetStudyTakes::new(
                s.study,
                vec![fontelle_types::StudyTake {
                    id: 1,
                    asset: an_asset("recordings/Take 1.wav"),
                    name: "Take 1".to_string(),
                    song_sample: Some(96_000),
                    frames: 48_000,
                    sample_rate: 48_000,
                    starred: true,
                    dropped_frames: 0,
                }],
                vec![fontelle_types::StudyCompSpan {
                    take: 1,
                    start: 0,
                    end: 48_000,
                }],
            ))
        }),
        ("SetStudyOriginal", |s| {
            Box::new(fontelle_model::SetStudyOriginal::new(
                s.study,
                an_asset("recordings/Take 1.wav"),
                Some(1),
            ))
        }),
        ("Compound", |s| {
            Box::new(Compound::new(
                "two at once",
                vec![
                    Box::new(RenameLane::new(s.lanes[1], "Hats")),
                    Box::new(AddNotes::new(s.notes_clip, vec![a_note(PPQN * 3, 59)])),
                ],
            ))
        }),
    ]
}

/// A snapshot with each row's `order` replaced by its place in the stack.
///
/// Adding a row in the middle renumbers the stack densely and taking it away
/// again does not, so an undone insert leaves the rows in the same order under
/// different numbers — the same arrangement, and on both machines alike.
fn by_rank(mut json: serde_json::Value) -> serde_json::Value {
    let lanes = json["lanes"].as_array_mut().unwrap();
    let mut orders: Vec<u64> = lanes
        .iter()
        .map(|pair| pair[1]["order"].as_u64().unwrap())
        .collect();
    orders.sort_unstable();
    for pair in lanes.iter_mut() {
        let order = pair[1]["order"].as_u64().unwrap();
        pair[1]["order"] = orders.iter().position(|o| *o == order).unwrap().into();
    }
    json
}

/// `command`, applied, over a wire and back: the bytes are what another
/// machine would be handed.
fn across_the_wire(command: &dyn Command) -> Box<dyn Command> {
    let bytes = command.to_edit().to_bytes();
    let edit = Edit::from_bytes(&bytes).expect("an edit reads back from its own bytes");
    assert_eq!(
        edit.to_bytes(),
        bytes,
        "{}: an edit is the same bytes after a round trip",
        command.label()
    );
    edit.into_command()
}

/// Applies `command` on `here`, sends it, and applies what arrives on a copy
/// of `here` from before: the two must be the same document.
fn lands_the_same(
    name: &str,
    mut command: Box<dyn Command>,
    here: &mut Project,
) -> Box<dyn Command> {
    let mut there = here.clone();
    command
        .apply(here)
        .unwrap_or_else(|e| panic!("{name} must apply to the studio: {e}"));
    across_the_wire(command.as_ref())
        .apply(&mut there)
        .unwrap_or_else(|e| panic!("{name} must apply on the other machine: {e}"));
    assert_eq!(
        snapshot(here),
        snapshot(&there),
        "{name}: the edit that crossed the wire made a different document"
    );
    command
}

/// F2. Every command crosses a wire and lands as the same edit — ids and all,
/// which is what makes it redo's path on the other machine rather than a
/// second, different edit. And so does its inverse, which is how the
/// `Restore*` commands are reached.
#[test]
fn every_command_has_a_wire_form() {
    for (name, make) in every_command() {
        let studio = a_studio();
        let mut here = studio.project.clone();
        let command = lands_the_same(name, make(&studio), &mut here);
        lands_the_same(&format!("{name}, inverted"), command.invert(), &mut here);
        assert_eq!(
            by_rank(snapshot(&here)),
            by_rank(snapshot(&studio.project)),
            "{name}: the inverse that crossed the wire did not put the studio back"
        );
    }
}

/// F2. The wire names an edit by its variant, so a name, once shipped, is
/// forever: these literals are edits as this build writes them, and every
/// later build has to read them as the same edit. A rename fails here.
#[test]
fn wire_variant_order_is_pinned() {
    let pinned = [
        (r#"{"MoveLane":{"from":2,"delta":-1}}"#, "MoveLane"),
        (
            r#"{"SetLoopRange":{"range":[0,960],"previous":null}}"#,
            "SetLoopRange",
        ),
        (
            r#"{"RenameProject":{"name":"Song","previous":null}}"#,
            "RenameProject",
        ),
        (
            r#"{"Compound":{"label":"both","parts":[{"MoveLane":{"from":0,"delta":1}}],"applied":false}}"#,
            "Compound",
        ),
        (
            r#"{"SetStudyEdits":{"study":{"idx":1,"version":1},"edits":[],"before":null}}"#,
            "SetStudyEdits",
        ),
        (
            r#"{"SetLyrics":{"home":{"Clip":{"idx":1,"version":1}},"ids":[{"idx":1,"version":1}],"lyrics":["la"],"previous":null,"label":"Set a note's lyric"}}"#,
            "SetLyrics",
        ),
        (
            r#"{"SetSinger":{"channel":{"idx":1,"version":1},"voice":{"engine":"E","singer":"s","language":"ja"},"previous":null}}"#,
            "SetSinger",
        ),
        (
            r#"{"SetNoteVoices":{"home":{"Clip":{"idx":1,"version":1}},"ids":[{"idx":1,"version":1}],"voices":[{"vibrato":{"depth":25.0,"rate":5.5,"delay":0.4,"fade_in":0.3,"fade_out":0.2}}],"previous":null,"label":"Vibrato"}}"#,
            "SetNoteVoices",
        ),
        (
            r#"{"SetVocalLane":{"home":{"Clip":{"idx":1,"version":1}},"key":{"Standard":"Breathiness"},"curve":[[0,0.5],[960,0.5]],"previous":null,"label":"Draw breathiness"}}"#,
            "SetVocalLane",
        ),
        (
            r#"{"SetVocalSettings":{"home":{"Clip":{"idx":1,"version":1}},"backend":"E","settings":{"steps":4.0},"previous":null}}"#,
            "SetVocalSettings",
        ),
        (
            r#"{"SetVocalState":{"home":{"Clip":{"idx":1,"version":1}},"backend":"E","state":"AQID","previous":null}}"#,
            "SetVocalState",
        ),
        (
            r#"{"ImportVocal":{"parts":[],"landing":{"NewTracks":{"at":null,"voice":null}},"made":[],"label":"Import song.ust"}}"#,
            "ImportVocal",
        ),
        (
            r#"{"UnimportVocal":{"made":[],"tempo":null,"label":"Import song.ust"}}"#,
            "UnimportVocal",
        ),
        (
            r#"{"UnfreezeVocal":{"channel":{"idx":1,"version":1}}}"#,
            "UnfreezeVocal",
        ),
        (
            r#"{"FreezeVocal":{"channel":{"idx":1,"version":1},"row_name":"V (frozen)","data":{"asset":{"id":{"idx":1,"version":1},"path":"renders/V (frozen).wav","content_hash":0,"size":0,"kind":"Sample"},"source_start":0,"source_end":48000,"sample_rate":48000},"start":0,"length":960,"at_row":1,"made":null}}"#,
            "FreezeVocal",
        ),
        (
            r#"{"DeleteChannel":{"channel":{"idx":1,"version":1},"removed":null}}"#,
            "DeleteChannel",
        ),
        (
            r#"{"SetNoteMuted":{"home":{"Clip":{"idx":1,"version":1}},"ids":[{"idx":1,"version":1}],"muted":[true],"previous":[],"label":"Mute a note"}}"#,
            "SetNoteMuted",
        ),
    ];
    for (json, tag) in pinned {
        let edit = Edit::from_bytes(json.as_bytes())
            .unwrap_or_else(|e| panic!("{tag} no longer reads as it was written: {e}"));
        assert_eq!(edit.tag(), tag);
    }
    // And every name is one edit's: two variants sharing a tag would read
    // one as the other.
    let mut tags: Vec<&str> = Edit::TAGS.to_vec();
    let all = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(tags.len(), all, "two edits share a name on the wire");
}

/// F11. Zoom and scroll live in the document, and they are each person's
/// own: an edit that moved them would scroll somebody else's screen.
#[test]
fn no_command_touches_view_state() {
    for (name, make) in every_command() {
        let studio = a_studio();
        let mut project = studio.project.clone();
        let mut command = make(&studio);
        command.apply(&mut project).unwrap();
        let mut inverse = command.invert();
        inverse.apply(&mut project).unwrap();
        assert_eq!(
            (project.view_state.zoom, project.view_state.scroll),
            (3.0, 7.0),
            "{name} moved the view"
        );
    }
}

// ------------------------------------------------------------- the history

fn moved_by(project: &Project, clip: ClipId, note: NoteId) -> i64 {
    match &project.clips[clip].source {
        ClipSource::Notes(data) => data.notes[note].start,
        _ => unreachable!(),
    }
}

/// F4. A drag is four hundred commands folded into one history entry, and it
/// crosses the wire once — as the folded entry, when the gesture breaks.
#[test]
fn the_outbox_sees_a_drag_once() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let before = project.clone();
    let mut history = History::new();
    history.open_outbox();
    let note = studio.notes[0];
    for _ in 0..400 {
        history
            .apply(
                Box::new(MoveNotes::new(studio.notes_clip, vec![note], 1, 0)),
                &mut project,
            )
            .unwrap();
    }
    assert!(
        history.take_outbox().is_empty(),
        "a drag still in the hand has not happened yet as far as anyone else knows"
    );
    history.break_gesture();
    let sent = history.take_outbox();
    assert_eq!(sent.len(), 1, "one drag, one edit");
    assert!(history.take_outbox().is_empty(), "taken is gone");

    let mut there = before;
    sent.into_iter()
        .next()
        .unwrap()
        .into_command()
        .apply(&mut there)
        .unwrap();
    assert_eq!(moved_by(&there, studio.notes_clip, note), 400);
    assert_eq!(snapshot(&there), snapshot(&project));
}

/// F4 and §1.9. Nothing in the studio behaves differently when no session is
/// open: a history nobody opened an outbox on keeps no copies.
#[test]
fn the_outbox_is_shut_until_a_session_opens_it() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut history = History::new();
    history
        .apply(
            Box::new(RenameLane::new(studio.lanes[0], "Verse")),
            &mut project,
        )
        .unwrap();
    history.break_gesture();
    assert!(history.take_outbox().is_empty());
}

/// §5.7. An undo is an edit like any other and goes out as one — and an
/// undo of a gesture nobody has heard about yet sends the gesture first, so
/// the other side never inverts a thing it was never given.
#[test]
fn an_undo_goes_to_the_outbox_after_what_it_undoes() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let before = project.clone();
    let mut history = History::new();
    history.open_outbox();
    history
        .apply(
            Box::new(RenameLane::new(studio.lanes[0], "Verse")),
            &mut project,
        )
        .unwrap();
    history.undo(&mut project).unwrap().unwrap();
    let sent = history.take_outbox();
    assert_eq!(sent.len(), 2, "the rename, then its undo");

    let mut there = before.clone();
    for edit in sent {
        edit.into_command().apply(&mut there).unwrap();
    }
    assert_eq!(snapshot(&there), snapshot(&before));

    history.redo(&mut project).unwrap().unwrap();
    let redone = history.take_outbox();
    assert_eq!(redone.len(), 1, "a redo goes out too");
}

/// F16's first half, in the model: a foreign edit changes the document and
/// is not yours to undo.
#[test]
fn a_foreign_edit_does_not_enter_the_undo_stack() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut history = History::new();
    history.open_outbox();

    let mut elsewhere = project.clone();
    let mut theirs = RenameLane::new(studio.lanes[0], "Theirs");
    theirs.apply(&mut elsewhere).unwrap();

    history
        .apply_foreign(theirs.to_edit(), &mut project)
        .unwrap();
    assert_eq!(project.lanes[studio.lanes[0]].name, "Theirs");
    assert_eq!(
        history.depth(),
        0,
        "somebody else's edit is not on my stack"
    );
    assert!(history.undo(&mut project).is_none());
    assert!(
        history.take_outbox().is_empty(),
        "an edit that came in is not sent back out"
    );
}

/// F16's second half: with mine and theirs interleaved, undo takes back mine
/// and leaves theirs.
#[test]
fn undo_after_a_foreign_edit_undoes_only_mine() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut history = History::new();

    history
        .apply(
            Box::new(AddNotes::new(studio.notes_clip, vec![a_note(PPQN * 3, 71)])),
            &mut project,
        )
        .unwrap();
    history.break_gesture();

    // The host had my note when it made its own; that is the order it sends.
    let mut host = project.clone();
    let mut theirs = AddNotes::new(studio.notes_clip, vec![a_note(PPQN * 3, 52)]);
    theirs.apply(&mut host).unwrap();
    history
        .apply_foreign(theirs.to_edit(), &mut project)
        .unwrap();

    history.undo(&mut project).unwrap().unwrap();
    let keys: Vec<u8> = match &project.clips[studio.notes_clip].source {
        ClipSource::Notes(data) => data.notes.values().map(|n| n.key).collect(),
        _ => unreachable!(),
    };
    assert!(keys.contains(&52), "their note stays");
    assert!(!keys.contains(&71), "mine is undone");
}

// --------------------------------------------------------------- the hash

/// F11 and §5.6. Two documents are the same song when everything but the
/// view, the bundle's own label and where each machine keeps its files is
/// the same.
#[test]
fn sync_hash_ignores_view_state_and_paths() {
    let studio = a_studio();
    let here = studio.project.clone();

    let mut there = here.clone();
    there.view_state.zoom = 0.5;
    there.view_state.scroll = 99.0;
    // The joiner's copy may be "Song (2)" in its own Shared folder.
    there.meta.name = "wire (2)".into();
    there.meta.saved_revision = 12;
    if let ClipSource::Audio(data) = &mut there.clips[studio.audio_clip].source {
        data.asset.path = "C:\\Users\\bob\\Music\\take.wav".into();
    }
    assert_eq!(
        here.sync_hash(),
        there.sync_hash(),
        "the view, the label and the paths are each machine's own"
    );

    let mut edited = here.clone();
    MoveNotes::new(studio.notes_clip, vec![studio.notes[0]], 1, 0)
        .apply(&mut edited)
        .unwrap();
    assert_ne!(
        here.sync_hash(),
        edited.sync_hash(),
        "a moved note is a different song"
    );

    let mut other_file = here.clone();
    if let ClipSource::Audio(data) = &mut other_file.clips[studio.audio_clip].source {
        data.asset.content_hash = 0xbeef;
    }
    assert_ne!(
        here.sync_hash(),
        other_file.sync_hash(),
        "a different recording is a different song"
    );
}

// ------------------------------------------------------ the project's id

/// A format-0 bundle as a build before 2026-09-25 wrote it: no id, markers a
/// plain list, and no ids on inserts or sends.
fn a_format_0_bundle(name: &str, created: &str) -> PathBuf {
    let studio = a_studio();
    let mut json = snapshot(&studio.project);
    json["meta"] = serde_json::json!({
        "name": "Old Song",
        "created": created,
        "app_version": "0.15.0",
        "format_version": 0,
    });
    json["markers"] = serde_json::json!([{ "name": "Chorus", "tick": 7680 }]);
    for (_, track) in json["mixer"]["tracks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|pair| {
            let pair = pair.as_array_mut().unwrap();
            (pair[0].clone(), &mut pair[1])
        })
    {
        for slot in track["inserts"].as_array_mut().unwrap() {
            slot.as_object_mut().unwrap().remove("id");
        }
        for send in track["sends"].as_array_mut().unwrap() {
            send.as_object_mut().unwrap().remove("id");
        }
    }
    let bundle = scratch(name);
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(
        bundle.join(PROJECT_FILE),
        serde_json::to_string_pretty(&json).unwrap(),
    )
    .unwrap();
    bundle
}

/// F1. A project written before ids existed is given one derived from its
/// birth — its `created` and its `name` — so two copies of it on two machines
/// agree about who they are, and two loads of the same bytes agree about
/// every id in it.
#[test]
fn a_format_0_project_gets_an_id_derived_from_its_birth() {
    let bundle = a_format_0_bundle("v0", "2026-08-01T10:00:00Z");
    let first = load_project(&bundle).expect("a format-0 project opens");
    let second = load_project(&bundle).expect("and opens again");
    assert_eq!(first.meta.id, second.meta.id);
    assert_eq!(
        snapshot(&first),
        snapshot(&second),
        "every id a migration gives out is the same on every load"
    );
    assert_eq!(
        first.meta.format_version,
        fontelle_model::PROJECT_FORMAT_VERSION
    );
    assert_eq!(first.markers.len(), 1, "the marker came through");
    assert_eq!(
        peek_meta(&bundle).expect("the head reads alone").id,
        first.meta.id,
        "a peek and a load agree"
    );

    let other = a_format_0_bundle("v0-other", "2026-08-02T10:00:00Z");
    assert_ne!(
        load_project(&other).unwrap().meta.id,
        first.meta.id,
        "a different birth is a different song"
    );
    std::fs::remove_dir_all(&bundle).ok();
    std::fs::remove_dir_all(&other).ok();

    assert_ne!(
        Project::new("a").meta.id,
        Project::new("a").meta.id,
        "from format 1 on an id is minted, never derived"
    );
}

/// F1. The id and the save stamps survive a trip to disk, and `peek_meta`
/// reads them without the body.
#[test]
fn the_id_and_the_save_stamps_are_kept() {
    let mut project = a_studio().project;
    project.meta.stamp_save("alice");
    project.meta.stamp_save("alice");
    assert_eq!(project.meta.saved_revision, 2);
    assert_eq!(project.meta.saved_by, "alice");
    assert!(!project.meta.saved_at.is_empty());

    let bundle = scratch("stamps");
    save_project(&project, &bundle).unwrap();
    let head = peek_meta(&bundle).unwrap();
    assert_eq!(head.id, project.meta.id);
    assert_eq!(head.saved_revision, 2);
    assert_eq!(load_project(&bundle).unwrap().meta.id, project.meta.id);
    std::fs::remove_dir_all(&bundle).ok();
}

/// §15 decision 2: a Save As is a new song that remembers where it came from.
#[test]
fn a_fork_is_a_new_song_that_remembers_its_parent() {
    let mut project = a_studio().project;
    let parent = project.meta.id;
    project.meta.fork();
    assert_ne!(project.meta.id, parent);
    assert_eq!(project.meta.forked_from, Some(parent));
    assert_eq!(project.meta.shared_revision, None);
}

// ------------------------------------------------------------- slot ids

/// F8 and F90. A command names an insert by its place in the chain, and
/// remembers which insert was there when it was made. If another edit has
/// moved a different insert into that place, the command follows its own
/// insert to where it went — never the neighbour — and is refused only when
/// its insert is gone.
#[test]
fn a_slot_command_follows_its_slot_and_refuses_when_it_is_gone() {
    let studio = a_studio();
    let mut here = studio.project.clone();
    let mut there = studio.project.clone();

    let mut mine = SetInsertBypassed::new(studio.part, EQ, true);
    mine.apply(&mut here).unwrap();
    let eq = here.mixer.tracks[studio.part].inserts[EQ].id;

    // Meanwhile, on the other machine, the gate moved below the EQ.
    MoveInsert::new(studio.part, GATE, EQ)
        .apply(&mut there)
        .unwrap();

    across_the_wire(&mine)
        .apply(&mut there)
        .expect("the EQ is still in the chain");
    for slot in &there.mixer.tracks[studio.part].inserts {
        assert_eq!(
            slot.bypassed,
            slot.id == eq,
            "the EQ is bypassed where it went, and nothing else in its stead"
        );
    }

    // A send that is gone is refused, never another send in its place.
    let mut level = SetSendLevel::new(studio.part, 0, -12.0);
    let mut here = studio.project.clone();
    level.apply(&mut here).unwrap();
    let mut there = studio.project.clone();
    RemoveSend::new(studio.part, 0).apply(&mut there).unwrap();
    AddSend::new(studio.part, studio.master)
        .apply(&mut there)
        .unwrap();
    let untouched = snapshot(&there);
    assert!(
        across_the_wire(&level).apply(&mut there).is_err(),
        "the send at that place is a different send"
    );
    assert_eq!(snapshot(&there), untouched);
}

/// F8. Every insert and every send has an id of its own, and a copy of a
/// chain is a copy with ids of its own.
#[test]
fn every_slot_has_an_id_of_its_own() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    DuplicateChannel::new(studio.keys)
        .apply(&mut project)
        .unwrap();
    ApplyTrackChain::new(studio.bus, a_chain())
        .apply(&mut project)
        .unwrap();
    let mut seen = std::collections::HashSet::new();
    for track in project.mixer.tracks.values() {
        for slot in &track.inserts {
            assert!(seen.insert(slot.id), "two inserts share {:?}", slot.id);
        }
        for send in &track.sends {
            assert!(seen.insert(send.id), "two sends share {:?}", send.id);
        }
    }
    assert!(seen.len() >= 8);
    let _: PersistentId = *seen.iter().next().unwrap();
}

/// F10. `prefab.rs` said a `NoteId` "is minted fresh every session", and the
/// arena's serde keeps `(index, version)` pairs. A join is only possible if
/// the second is true: a note named by an edit on one machine has to be the
/// same note on the other, and the other got its copy through a file.
///
/// The ids are made awkward on purpose: a hole where a note was deleted, and
/// a slot whose version has moved past one because it was reused.
#[test]
fn note_ids_survive_save_and_load() {
    let studio = a_studio();
    let (mut project, clip) = (studio.project, studio.notes_clip);
    let note_ids = |project: &Project| -> Vec<(NoteId, u8)> {
        match &project.clips[clip].source {
            ClipSource::Notes(data) => data.notes.iter().map(|(id, n)| (id, n.key)).collect(),
            _ => panic!("a note clip"),
        }
    };
    let first = note_ids(&project);
    RemoveNotes::new(clip, vec![first[0].0, first[1].0])
        .apply(&mut project)
        .unwrap();
    // Reuses a freed slot, so its version is past the first.
    AddNotes::new(clip, vec![a_note(PPQN * 3, 67)])
        .apply(&mut project)
        .unwrap();
    let before = note_ids(&project);
    assert_eq!(before.len(), 2);

    let bundle = scratch("note-ids");
    save_project(&project, &bundle).expect("save");
    let mut back = load_project(&bundle).expect("load");
    std::fs::remove_dir_all(&bundle).ok();

    assert_eq!(
        note_ids(&back),
        before,
        "a note is the same note, under the same id, after a trip to disk"
    );
    // And an edit written against the ids before the save finds its notes
    // after it — which is what a joiner's copy has to do with the host's edits.
    RemoveNotes::new(clip, vec![before[1].0])
        .apply(&mut back)
        .expect("an id from before the save names a note after it");
    assert_eq!(note_ids(&back), vec![before[0]]);
}

/// F53. A prefab's overrides are a map keyed by (element, property) and a
/// set of elements. As a `HashMap` the map could not be written as JSON at
/// all once it held anything — a tuple is not an object key — so the first
/// override ever made would have failed the save; and a `HashSet` writes in
/// whatever order it iterates, which would give two copies of one song two
/// hashes. Both are empty in every project today; this holds the shape for
/// the day they are not.
#[test]
fn an_override_map_writes_one_way_whatever_order_it_was_filled_in() {
    use fontelle_model::{ElementId, OverrideMap, PropKey, PropValue};
    let ids: Vec<ElementId> = (0..4).map(|_| ElementId(PersistentId::new())).collect();
    let fill = |order: &[usize]| {
        let mut map = OverrideMap::default();
        for &i in order {
            map.props
                .insert((ids[i], PropKey::Velocity), PropValue::Int(i as i64));
            map.props
                .insert((ids[i], PropKey::Transpose), PropValue::Float(i as f64));
            map.removed.insert(ids[i]);
        }
        map
    };
    let one = serde_json::to_string(&fill(&[0, 1, 2, 3])).expect("an override map writes");
    let other = serde_json::to_string(&fill(&[3, 1, 0, 2])).unwrap();
    assert_eq!(one, other, "the same overrides are the same bytes");

    let back: OverrideMap = serde_json::from_str(&one).expect("and reads back");
    assert_eq!(serde_json::to_string(&back).unwrap(), one);

    // Every project written so far has an empty map as a JSON object.
    let old: OverrideMap =
        serde_json::from_str(r#"{"props":{},"added":[],"removed":[]}"#).expect("old files read");
    assert!(old.props.is_empty() && old.removed.is_empty());
}

// ------------------------------------------------------------ Phase 1

/// §8.2. The session's own messages are postcard, numbered by declaration
/// order like the relay's `RelayMsg`: a new one goes at the end, and these
/// tags are what every later build has to read.
#[test]
fn msg_variant_order_is_pinned() {
    use fontelle_model::wire::Msg;
    let tag = |msg: &Msg| msg.to_bytes()[0];
    assert_eq!(
        tag(&Msg::Hello {
            protocol: 1,
            fontelle: "0.16.0".into(),
            name: "Bob".into(),
            install: PersistentId::new(),
        }),
        0
    );
    assert_eq!(
        tag(&Msg::Refuse {
            reason: "no".into()
        }),
        2
    );
    assert_eq!(tag(&Msg::ResyncRequest), 8);
    assert_eq!(tag(&Msg::Left { peer: 3 }), 14);
    assert_eq!(tag(&Msg::Bye), 15);
    // Phase 4 (F49): the host's two controls on a person's row.
    assert_eq!(tag(&Msg::ViewOnly { view_only: true }), 16);
    assert_eq!(tag(&Msg::Removed { by: "Alice".into() }), 17);
    // v0.25.1: a link that dropped and came back. The host says which of a
    // joiner's edits it has had, and a joiner says which session it is, so
    // a rejoin is known for one.
    assert_eq!(tag(&Msg::Resumed { handled: 4 }), 18);
    assert_eq!(
        tag(&Msg::Session {
            id: PersistentId::new()
        }),
        19
    );
    // F93: the singers a song uses, and how to get each.
    assert_eq!(
        tag(&Msg::Singers {
            singers: Vec::new()
        }),
        20
    );
    // The next update: where everybody is in the song.
    assert_eq!(
        tag(&Msg::Presence {
            peer: 0,
            presence: Default::default()
        }),
        21
    );
    // And what they say to each other.
    assert_eq!(
        tag(&Msg::Chat {
            peer: 0,
            text: "hi".into()
        }),
        22
    );
    assert_eq!(
        tag(&Msg::Permissions {
            permissions: Default::default()
        }),
        23
    );
    // Who may come in (Ty, 2026-10-19: *"we should try our best to implement
    // security so that users can be blocked from sessions"*): the host's
    // challenge, the joiner's proof, and the wait while the host decides.
    // Each side's half of the connection's key exchange rides in the first
    // two (unshipped, so the fields were added rather than new variants).
    // After `Hello`, never instead of it — an older build still reads its
    // version refusal.
    assert_eq!(
        tag(&Msg::Challenge {
            nonce: vec![7; 32],
            password: true,
            exchange: vec![4; 32],
        }),
        24
    );
    assert_eq!(
        tag(&Msg::Answer {
            key: vec![1; 32],
            signature: vec![2; 64],
            proof: None,
            exchange: vec![5; 32],
        }),
        25
    );
    assert_eq!(
        tag(&Msg::Waiting {
            host: "Alice".into()
        }),
        26
    );
}

/// The three messages of the join's handshake come out as they went in, and
/// a sealed frame can never be mistaken for one of them: its first byte is
/// no message's tag.
#[test]
fn the_handshake_crosses_the_wire_and_a_sealed_frame_is_no_message() {
    use fontelle_model::wire::{Msg, SEALED};
    let answer = Msg::Answer {
        key: vec![9; 32],
        signature: vec![8; 64],
        proof: Some(vec![3; 32]),
        exchange: vec![6; 32],
    };
    match Msg::from_bytes(&answer.to_bytes()).unwrap() {
        Msg::Answer {
            key,
            signature,
            proof,
            exchange,
        } => {
            assert_eq!(exchange, vec![6; 32]);
            assert_eq!(key, vec![9; 32]);
            assert_eq!(signature, vec![8; 64]);
            assert_eq!(proof, Some(vec![3; 32]));
        }
        other => panic!("{other:?}"),
    }
    assert!(SEALED[0] >= 0x80, "a postcard tag under 128 is one byte");
    assert!(Msg::from_bytes(&[SEALED[0], SEALED[1], 0, 0, 0]).is_err());
}

/// Where somebody is goes across as the song's own positions — a lane and a
/// tick, a clip and a key — never as pixels, so each studio draws it through
/// its own zoom and scroll; and it comes out as it went in.
#[test]
fn whereabouts_cross_the_wire_in_the_songs_terms() {
    use fontelle_model::wire::{Msg, Pointer, Presence, Seen, SeenEditor};
    let studio = a_studio();
    let lane = studio.project.lane_ids()[0];
    let presence = Presence {
        pointer: Some(Pointer::Arrangement {
            tick: 1234.5,
            lane,
            down: 0.25,
        }),
        seen: Seen {
            first_tick: 960.0,
            ticks: 15_360.0,
            top_lane: Some(lane),
            lane_offset: 0.5,
            editor: SeenEditor::Roll {
                clip: studio.notes_clip,
                first_tick: 0.0,
                ticks: 3840.0,
                top_key: 84.0,
            },
        },
        playhead: 480.0,
        playing: true,
    };
    let msg = Msg::Presence {
        peer: 2,
        presence: presence.clone(),
    };
    let _ = &msg;
    let bytes = msg.to_bytes();
    assert!(bytes.len() < 120, "small enough to send 15 times a second");
    let Ok(Msg::Presence {
        peer,
        presence: back,
    }) = Msg::from_bytes(&bytes)
    else {
        panic!("not whereabouts");
    };
    assert_eq!((peer, back), (2, presence));
}

/// §8.2 and F52: an edit rides inside a postcard message as the JSON the
/// document survives, and comes out the edit it went in as.
#[test]
fn a_message_carries_an_edit_across() {
    use fontelle_model::wire::Msg;
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut command = AddNotes::new(studio.notes_clip, vec![a_note(PPQN * 3, 72)]);
    command.apply(&mut project).unwrap();
    let msg = Msg::Applied {
        seq: 7,
        author: 2,
        author_seq: 3,
        edit: command.to_edit(),
        hash: Some(project.sync_hash()),
    };
    let back = Msg::from_bytes(&msg.to_bytes()).expect("a message reads back");
    let Msg::Applied {
        seq, edit, hash, ..
    } = back
    else {
        panic!("the same message");
    };
    assert_eq!(seq, 7);
    let mut there = studio.project.clone();
    edit.into_command().apply(&mut there).unwrap();
    assert_eq!(Some(there.sync_hash()), hash);
}

/// F55. A joiner mints ids in a space of its own, so an edit it makes and
/// one the host makes at the same moment can never claim the same id — and
/// the host can take a joiner's edits with the ids they came with, including
/// a second edit that names what the first one made.
#[test]
fn a_joiner_mints_where_nobody_else_can() {
    let studio = a_studio();
    let clip = studio.notes_clip;
    let key_of = |project: &Project, key: u8| match &project.clips[clip].source {
        ClipSource::Notes(data) => data
            .notes
            .iter()
            .find(|(_, n)| n.key == key)
            .map(|(id, _)| id),
        _ => unreachable!(),
    };

    // At the same moment, each adds a note to the same clip, and a row.
    let mut host = studio.project.clone();
    AddNotes::new(clip, vec![a_note(0, 40)])
        .apply(&mut host)
        .unwrap();
    AddLane::new("Host row").apply(&mut host).unwrap();

    let mut joiner = studio.project.clone();
    let mut mine = History::new();
    mine.set_mint_space(Some(1));
    mine.open_outbox();
    mine.apply(
        Box::new(AddNotes::new(clip, vec![a_note(0, 80)])),
        &mut joiner,
    )
    .unwrap();
    mine.apply(Box::new(AddLane::new("Joiner row")), &mut joiner)
        .unwrap();
    mine.break_gesture();
    let drawn = key_of(&joiner, 80).unwrap();
    assert_ne!(Some(drawn), key_of(&host, 40), "two notes, two ids");

    // Draw, then drag — before anybody has heard of the first.
    mine.apply(
        Box::new(MoveNotes::new(clip, vec![drawn], PPQN, 0)),
        &mut joiner,
    )
    .unwrap();
    mine.break_gesture();

    for edit in mine.take_outbox() {
        edit.into_command()
            .apply(&mut host)
            .expect("a joiner's ids never collide with the host's");
    }
    let start = |project: &Project, id| match &project.clips[clip].source {
        ClipSource::Notes(data) => data.notes[id].start,
        _ => unreachable!(),
    };
    assert_eq!(
        start(&host, drawn),
        PPQN,
        "the host moved the note the joiner drew"
    );
    assert!(key_of(&host, 40).is_some(), "and kept its own");
    assert_eq!(host.lanes.len(), studio.project.lanes.len() + 2);
}

/// F55. What a mint space makes survives a trip to disk under its own ids,
/// and the dense range goes on as before.
#[test]
fn a_mint_space_survives_save_and_load() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut history = History::new();
    history.set_mint_space(Some(3));
    history
        .apply(Box::new(AddLane::new("Far")), &mut project)
        .unwrap();
    let far = project
        .lane_ids()
        .into_iter()
        .find(|id| project.lanes[*id].name == "Far")
        .unwrap();

    let bundle = scratch("mint-space");
    save_project(&project, &bundle).unwrap();
    let mut back = load_project(&bundle).unwrap();
    std::fs::remove_dir_all(&bundle).ok();
    assert_eq!(back.lanes[far].name, "Far");
    assert_eq!(back.sync_hash(), project.sync_hash(), "the same song");

    // Somebody not sharing adds a row: it lands in the ordinary range.
    let mut near = AddLane::new("Near");
    near.apply(&mut back).unwrap();
    assert_ne!(near.id(), Some(far));
    assert_eq!(back.lanes.len(), project.lanes.len() + 1);
}

/// The joiner's session needs to know which history entry each edit it sends
/// came from, so a refused one can be forgotten — and whether a gesture is
/// still in the hand, so nothing is rebased under it (F17).
#[test]
fn the_outbox_names_each_edits_entry_and_an_entry_can_be_forgotten() {
    let studio = a_studio();
    let mut project = studio.project.clone();
    let mut history = History::new();
    history.open_outbox();
    assert!(!history.gesture_in_hand());
    history
        .apply(
            Box::new(MoveNotes::new(
                studio.notes_clip,
                vec![studio.notes[0]],
                1,
                0,
            )),
            &mut project,
        )
        .unwrap();
    assert!(history.gesture_in_hand(), "a drag not yet let go");
    history.break_gesture();
    assert!(!history.gesture_in_hand());
    history
        .apply(
            Box::new(RenameLane::new(studio.lanes[0], "A")),
            &mut project,
        )
        .unwrap();
    history.break_gesture();

    let sent = history.take_outgoing();
    assert_eq!(sent.len(), 2);
    assert_ne!(sent[0].entry, sent[1].entry);
    assert_eq!(history.depth(), 2);

    // The move was refused somewhere: its entry goes, the rename's stays.
    history.forget(sent[0].entry);
    assert_eq!(history.depth(), 1);
    assert_eq!(history.undo_label(), Some("Rename lane"));

    // An undo's edit names the entry it undid.
    history.undo(&mut project).unwrap().unwrap();
    let undone = history.take_outgoing();
    assert_eq!(undone[0].entry, sent[1].entry);
}

/// What an edit reaches when it arrives from somebody else, which decides what
/// it costs: **the timeline** (republished, as a local edit is), **the live
/// values** (set in place, as a fader drag is), or **the graph** (rebuilt —
/// which drops every voice that was sounding).
///
/// > *"when the other person makes changes it pauses my audio playback so
/// > cuts my notes short"* (2026-10-18): every arriving edit rebuilt the
/// > graph. The rule is the local one — what the studio does when this
/// > studio makes the same edit — and anything not known to be lighter is a
/// > rebuild.
#[test]
fn what_an_arriving_edit_reaches_follows_what_the_same_local_edit_does() {
    use fontelle_model::wire::Reach;
    let studio = a_studio();
    let reach = |name: &str| {
        let (_, make) = every_command()
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("{name} is in every_command"));
        make(&studio).to_edit().reach()
    };
    for name in [
        "AddNotes",
        "RemoveNotes",
        "MoveNotes",
        "ResizeNotes",
        "SetNoteKeys",
        "SetNoteVelocity",
        "AddClip",
        "MoveClips",
        "ResizeClips",
        "SplitClip",
        "SetClipLoop",
        "AddAutomationPoint",
        "MoveAutomationPoints",
        "AddMarker",
        "RenameLane",
        "RenameClip",
        "SetAudioClip",
        "SetLoopRange",
        "EditNotepad",
    ] {
        assert_eq!(reach(name), Reach::Timeline, "{name}");
    }
    for name in [
        "SetSendLevel",
        "SetInsertParam",
        "SetInsertMix",
        "SetEqBand",
        "SetInsertBypassed",
    ] {
        assert_eq!(reach(name), Reach::Values, "{name}");
    }
    for name in [
        "AddChannel",
        "AddInsert",
        "RemoveInsert",
        "AddMixerTrack",
        "SetTrackOutput",
        "SetChannelRoute",
        "AddSend",
        "SetChannelPatch",
        "AddAudioClip",
    ] {
        assert_eq!(reach(name), Reach::Graph, "{name}");
    }
}

/// `SetNumber` and `SetFlag` reach different places by what they name.
#[test]
fn a_number_or_a_flag_reaches_where_its_target_lives() {
    use fontelle_model::wire::Reach;
    use fontelle_model::{FlagTarget, NumberTarget, SetFlag, SetNumber};
    let studio = a_studio();
    let number = |target| SetNumber::new(target, 0.5).to_edit().reach();
    let flag = |target| SetFlag::new(target, true).to_edit().reach();
    assert_eq!(number(NumberTarget::TrackGainDb(studio.bus)), Reach::Values);
    assert_eq!(number(NumberTarget::TrackPan(studio.bus)), Reach::Values);
    assert_eq!(number(NumberTarget::Tempo), Reach::Timeline);
    // The channel's own level is rebuilt locally too (`set_instrument_param`).
    assert_eq!(
        number(NumberTarget::ChannelGainDb(studio.drums)),
        Reach::Graph
    );
    assert_eq!(flag(FlagTarget::TrackMute(studio.bus)), Reach::Values);
    assert_eq!(
        flag(FlagTarget::ClipMuted(studio.notes_clip)),
        Reach::Timeline
    );
    assert_eq!(flag(FlagTarget::TrackOutputOn(studio.bus)), Reach::Graph);
}
