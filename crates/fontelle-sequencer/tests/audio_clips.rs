//! What an audio clip compiles to (TDD §11.1 for §15's content).
//!
//! A note clip becomes **events**: a moment to start a voice and a moment to
//! stop it. An audio clip cannot, because it is not a moment — it is a
//! continuous stream that has to be at one place on the song and nowhere else.
//! So it compiles to an [`AudioPlacement`]: a node to play it, a range in
//! samples, and the clip's own properties along for the ride.
//!
//! The conversions are the point. Everything in the document is in **ticks**
//! and everything the audio thread does is in **samples**, and this pass
//! already owns every tick-to-sample conversion in the project — which is
//! exactly why the placement is built here rather than anywhere that would
//! have to work the tempo out a second time.

use std::collections::HashMap;

use fontelle_model::{Clip, ClipSource, Project, TempoMap};
use fontelle_sequencer::NodeMaps;
use fontelle_types::{AssetKind, AssetRef, AudioClipData, MixerTrackId, NodeId, PPQN, Tick};
use slotmap::KeyData;

const SR: f64 = 48_000.0;
const BPM: f64 = 120.0;
/// 120 BPM at 48 kHz is exactly 25 samples per tick.
const SAMPLES_PER_TICK: i64 = 25;

fn an_asset() -> AssetRef {
    AssetRef {
        id: fontelle_types::AssetId::default(),
        path: "take.wav".into(),
        content_hash: 0,
        size: 0,
        kind: AssetKind::Sample,
    }
}

fn node(n: u64) -> NodeId {
    NodeId::from(KeyData::from_ffi(n))
}

struct Rig {
    project: Project,
    track: MixerTrackId,
    player: NodeId,
}

fn rig() -> Rig {
    let mut project = Project::new("audio");
    project.tempo_map = TempoMap::new(BPM, SR);
    let track = project
        .mixer
        .tracks
        .insert(fontelle_model::MixerTrack::new("Mic"));
    Rig {
        project,
        track,
        player: node(7),
    }
}

impl Rig {
    /// Puts an audio clip at `start`, `length` long, on a fresh lane.
    fn place(
        &mut self,
        start: Tick,
        length: Tick,
        mut data: AudioClipData,
    ) -> fontelle_types::ClipId {
        data.mixer_track = Some(self.track);
        let lane = self.project.lanes.insert(fontelle_model::Lane {
            name: "row".into(),
            height: 32.0,
            color: [0; 4],
            muted: false,
            locked: false,
            soloed: false,
            order: 0,
        });
        self.project.clips.insert(Clip {
            name: None,
            lane,
            start,
            length,
            source: ClipSource::Audio(data),
            prefab_link: None,
            color: None,
            muted: false,
            loop_length: None,
        })
    }

    fn compile(&self) -> fontelle_types::CompiledTimeline {
        let audio: HashMap<Option<MixerTrackId>, NodeId> =
            [(Some(self.track), self.player)].into_iter().collect();
        fontelle_sequencer::compile_with(
            &self.project,
            &NodeMaps {
                audio: &audio,
                ..Default::default()
            },
            fontelle_sequencer::CompileScope::Song,
        )
    }
}

#[test]
fn an_audio_clip_becomes_a_placement_at_the_sample_the_tick_maps_to() {
    let mut r = rig();
    r.place(
        PPQN * 4,
        PPQN * 8,
        AudioClipData::whole(an_asset(), 100_000, 48_000),
    );
    let timeline = r.compile();

    assert_eq!(timeline.audio.len(), 1);
    let placed = &timeline.audio[0];
    assert_eq!(placed.range.start, PPQN * 4 * SAMPLES_PER_TICK);
    assert_eq!(placed.range.end, PPQN * 12 * SAMPLES_PER_TICK);
    assert_eq!(placed.target, r.player);
    assert_eq!(placed.repeat, 0);
}

#[test]
fn an_audio_clip_produces_no_events_at_all() {
    // It is not a note and it must not look like one to anything downstream.
    let mut r = rig();
    r.place(
        0,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 100_000, 48_000),
    );
    assert!(r.compile().events.is_empty());
}

#[test]
fn a_muted_clip_is_not_placed() {
    let mut r = rig();
    let id = r.place(0, PPQN * 4, AudioClipData::whole(an_asset(), 1000, 48_000));
    r.project.clips[id].muted = true;
    assert!(r.compile().audio.is_empty());
}

#[test]
fn a_clip_on_a_muted_lane_is_not_placed() {
    let mut r = rig();
    let id = r.place(0, PPQN * 4, AudioClipData::whole(an_asset(), 1000, 48_000));
    let lane = r.project.clips[id].lane;
    r.project.lanes[lane].muted = true;
    assert!(r.compile().audio.is_empty());
}

#[test]
fn a_clip_routed_to_a_track_with_no_player_is_left_out_rather_than_panicking() {
    // The document can name a mixer track before the graph has caught up with
    // it — a clip dropped on a track made the same frame.
    let mut r = rig();
    let id = r.place(0, PPQN * 4, AudioClipData::whole(an_asset(), 1000, 48_000));
    let elsewhere = r
        .project
        .mixer
        .tracks
        .insert(fontelle_model::MixerTrack::new("Other"));
    let ClipSource::Audio(data) = &mut r.project.clips[id].source else {
        unreachable!()
    };
    data.mixer_track = Some(elsewhere);
    assert!(r.compile().audio.is_empty());
}

#[test]
fn a_looped_clip_carries_its_period_in_samples() {
    // Not unrolled into several placements, which is what the note compiler
    // does: a note is a moment and has to be emitted per pass, and a stream is
    // one range that comes round. Unrolling it would also make a sixteen-bar
    // one-bar loop sixteen filter states instead of one.
    let mut r = rig();
    let id = r.place(
        0,
        PPQN * 16,
        AudioClipData::whole(an_asset(), 100_000, 48_000),
    );
    r.project.clips[id].loop_length = Some(PPQN * 4);
    let timeline = r.compile();

    assert_eq!(timeline.audio.len(), 1, "a loop is one placement");
    assert_eq!(timeline.audio[0].repeat, PPQN * 4 * SAMPLES_PER_TICK);
}

#[test]
fn the_placement_carries_the_clips_own_properties() {
    // The player reads them on the audio thread and has no way to ask the
    // document anything (INVARIANT 4), so they travel with the placement.
    let mut r = rig();
    let mut data = AudioClipData::whole(an_asset(), 100_000, 48_000);
    data.gain_db = -4.5;
    data.reverse = true;
    r.place(0, PPQN * 4, data);
    let timeline = r.compile();
    assert_eq!(timeline.audio[0].data.gain_db, -4.5);
    assert!(timeline.audio[0].data.reverse);
}

#[test]
fn clip_mode_leaves_out_every_clip_but_the_one_being_edited() {
    let mut r = rig();
    let first = r.place(0, PPQN * 4, AudioClipData::whole(an_asset(), 1000, 48_000));
    r.place(
        PPQN * 8,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 1000, 48_000),
    );

    let audio: HashMap<Option<MixerTrackId>, NodeId> =
        [(Some(r.track), r.player)].into_iter().collect();
    let timeline = fontelle_sequencer::compile_with(
        &r.project,
        &NodeMaps {
            audio: &audio,
            ..Default::default()
        },
        fontelle_sequencer::CompileScope::Clip(first),
    );
    assert_eq!(timeline.audio.len(), 1);
    assert_eq!(timeline.audio[0].range.start, 0);
}

#[test]
fn a_clip_on_the_master_is_placed_on_whatever_plays_the_master() {
    // `None` is the master, matching `Channel::mixer_track`, and a file dropped
    // on the arrangement before anybody has built a mixer track has to sound.
    let mut r = rig();
    let id = r.place(0, PPQN * 4, AudioClipData::whole(an_asset(), 1000, 48_000));
    let ClipSource::Audio(data) = &mut r.project.clips[id].source else {
        unreachable!()
    };
    data.mixer_track = None;

    let master = node(99);
    let audio: HashMap<Option<MixerTrackId>, NodeId> = [(None, master)].into_iter().collect();
    let timeline = fontelle_sequencer::compile_with(
        &r.project,
        &NodeMaps {
            audio: &audio,
            ..Default::default()
        },
        fontelle_sequencer::CompileScope::Song,
    );
    assert_eq!(timeline.audio.len(), 1);
    assert_eq!(timeline.audio[0].target, master);
}

/// In a lane-style project an audio clip plays through its lane's track, not
/// the track it names (`docs/ux-routing-and-learning-plan.md` §1).
#[test]
fn in_lane_style_an_audio_clip_goes_to_its_lanes_player() {
    use fontelle_model::Command;
    let mut r = rig();
    let clip = r.place(
        0,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 100_000, 48_000),
    );
    fontelle_model::SetRoutingMode::new(fontelle_model::RoutingMode::Lane)
        .apply(&mut r.project)
        .unwrap();
    fontelle_model::LaneUpkeep::due(&r.project)
        .unwrap()
        .apply(&mut r.project)
        .unwrap();
    let lane_track = r
        .project
        .lane_track(r.project.clips[clip].lane)
        .expect("the lane's track");
    let lane_player = node(8);
    let audio: HashMap<Option<MixerTrackId>, NodeId> =
        [(Some(r.track), r.player), (Some(lane_track), lane_player)]
            .into_iter()
            .collect();
    let timeline = fontelle_sequencer::compile_with(
        &r.project,
        &NodeMaps {
            audio: &audio,
            ..Default::default()
        },
        fontelle_sequencer::CompileScope::Song,
    );
    assert_eq!(timeline.audio.len(), 1);
    assert_eq!(timeline.audio[0].target, lane_player);
}

// --- following the tempo inside a clip (board report #60) -------------------
//
// Ty, 2026-12-03: *"when changing your tempo … with automation … audio clips
// they do not change their stretching in real time to reflect the tempo like
// fl studio does"*. A clip that follows its block already ends where its
// last tick lands; but read at one even rate across the block, a tempo
// change *inside* it put every beat after the change in the wrong place
// until the end caught up. So a following clip carries where each tempo
// change falls in it — its warp — and the player reads its file by tick.

fn slowing_at(project: &mut Project, tick: Tick) {
    project.tempo_map = TempoMap::from_segments(
        vec![
            fontelle_model::TempoSegment {
                start_tick: 0,
                bpm: BPM,
            },
            fontelle_model::TempoSegment {
                start_tick: tick,
                bpm: BPM / 2.0,
            },
        ],
        SR,
    );
}

#[test]
fn a_following_clip_over_a_tempo_change_is_read_by_its_ticks() {
    let mut r = rig();
    // Eight beats long; the tempo halves after four of them.
    slowing_at(&mut r.project, PPQN * 4);
    let mut data = AudioClipData::whole(an_asset(), 96_000, 48_000);
    data.stretch = fontelle_types::ClipStretch::Stretch;
    r.place(0, PPQN * 8, data);
    let placed = &r.compile().audio[0];
    // Four beats at 120 is 2 s, four at 60 is 4 s.
    assert_eq!(placed.range, 0..6 * 48_000);
    // Half the file is the first four beats: by the change, not by a third
    // of the way through the block.
    let at_change = 2 * 48_000;
    assert!(
        (placed.content_fraction(at_change) - 0.5).abs() < 1e-6,
        "{}",
        placed.content_fraction(at_change)
    );
    assert!((placed.content_fraction(48_000) - 0.25).abs() < 1e-6);
    assert!((placed.content_fraction(4 * 48_000) - 0.75).abs() < 1e-6);
    assert!((placed.content_fraction(6 * 48_000) - 1.0).abs() < 1e-6);
}

#[test]
fn a_clip_at_its_own_rate_or_at_one_tempo_is_read_evenly() {
    // Off, at the tempo it was made at: the file's own rate.
    let mut r = rig();
    r.place(
        0,
        PPQN * 8,
        AudioClipData::whole(an_asset(), 96_000, 48_000),
    );
    // Following, but the change is after it.
    let mut data = AudioClipData::whole(an_asset(), 96_000, 48_000);
    data.stretch = fontelle_types::ClipStretch::Resample;
    let mut steady = rig();
    steady.place(0, PPQN * 4, data);
    slowing_at(&mut steady.project, PPQN * 4);
    for placed in [&r.compile().audio[0], &steady.compile().audio[0]] {
        assert!(placed.warp.is_empty(), "{:?}", placed.warp);
        let end = placed.range.end - placed.range.start;
        assert!((placed.content_fraction(end / 4) - 0.25).abs() < 1e-6);
    }
}

/// An Off take is a recording at the song's tempo, so when the tempo changes
/// under it, it follows at its own pitch the way the notes do (Ty,
/// 2026-12-04: *"change the tempo and make sure everything lines up right
/// to fit the new tempo similar to how fl just automatically restretches
/// everything"*). Before the change it reads at its own rate; after, at the
/// new tempo's share of the one it was made at.
#[test]
fn an_off_clip_over_a_tempo_change_follows_it() {
    let mut r = rig();
    slowing_at(&mut r.project, PPQN * 4);
    r.place(
        0,
        PPQN * 8,
        AudioClipData::whole(an_asset(), 96_000, 48_000),
    );
    let placed = &r.compile().audio[0];
    assert!(!placed.warp.is_empty(), "it follows the change");
    let change = placed.warp[0].0;
    assert!((placed.warp_speed(change / 2) - 1.0).abs() < 1e-6);
    let after = placed.warp_speed(change + 1000);
    assert!(after < 1.0, "slower after the change: {after}");
}

// --- automating a clip's own knobs (board report #54) -----------------------
//
// Ty, 2026-12-03: *"right now you cant automate stats on audio clips and
// stuff like a clips pan or volume etc. which is a very important thing to
// do in daws"*. A lane aimed at `clip:<id>/gain` or `/pan` is compiled into
// the clip's placement as a curve in song samples — the clip is the thing
// that plays, so the curve goes with it rather than to a parameter node.

fn automate(r: &mut Rig, target: fontelle_types::ParamTarget, points: &[(Tick, f64)]) {
    let lane = r.project.lanes.insert(fontelle_model::Lane {
        name: "auto".into(),
        height: 32.0,
        color: [0; 4],
        muted: false,
        locked: false,
        soloed: false,
        order: 1,
    });
    let mut arena = fontelle_model::Arena::default();
    for (tick, value) in points {
        arena.insert(fontelle_model::AutomationPoint {
            tick: *tick,
            value: *value,
            curve: fontelle_model::CurveShape::Linear,
            tension: 0.0,
        });
    }
    r.project.clips.insert(Clip {
        name: None,
        lane,
        start: 0,
        length: PPQN * 16,
        source: ClipSource::Automation(fontelle_model::AutomationData {
            target: target.address(),
            points: arena,
        }),
        prefab_link: None,
        color: None,
        muted: false,
        loop_length: None,
    });
}

#[test]
fn a_lane_on_a_clips_gain_rides_along_on_its_placement() {
    let mut r = rig();
    let clip = r.place(
        PPQN * 4,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 96_000, 48_000),
    );
    // From silence at beat 4 to the top of the knob at beat 8.
    automate(
        &mut r,
        fontelle_types::ParamTarget::ClipGain(clip),
        &[(PPQN * 4, 0.0), (PPQN * 8, 1.0)],
    );
    let placed = &r.compile().audio[0];
    let start = placed.range.start;
    let quiet = placed.gain_at(start + 10).expect("a curve");
    let middle = placed.gain_at(start + PPQN * 2 * SAMPLES_PER_TICK).unwrap();
    let late = placed.gain_at(placed.range.end - 10).unwrap();
    assert!(quiet < 0.01, "{quiet}");
    assert!(middle > quiet && late > middle, "{quiet} {middle} {late}");
    let top = 10f32.powf(fontelle_types::MAX_CLIP_GAIN_DB / 20.0);
    assert!((late - top).abs() / top < 0.05, "{late} against {top}");
}

#[test]
fn a_lane_on_a_clips_pan_rides_along_and_a_clip_without_one_has_none() {
    let mut r = rig();
    let clip = r.place(
        0,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 96_000, 48_000),
    );
    let other = r.place(
        0,
        PPQN * 4,
        AudioClipData::whole(an_asset(), 96_000, 48_000),
    );
    automate(
        &mut r,
        fontelle_types::ParamTarget::ClipPan(clip),
        &[(0, 0.0)],
    );
    let timeline = r.compile();
    let panned = timeline.audio.iter().find(|p| p.clip == clip).unwrap();
    let plain = timeline.audio.iter().find(|p| p.clip == other).unwrap();
    let pan = panned.pan_at(1000).expect("a curve");
    assert!((pan + 1.0).abs() < 1e-3, "hard left: {pan}");
    assert_eq!(plain.gain_at(1000), None);
    assert_eq!(plain.pan_at(1000), None);
}

// --- a loop's pass is a length in beats ---------------------------------------
//
// Ty, 2026-12-04: *"looped clips should handle [a tempo automation] fine how
// the user would expect it to"*. A one-bar loop over a tempo change comes
// round on every bar — after the change too, where a bar is twice as long —
// not every two seconds.

#[test]
fn a_loop_over_a_tempo_change_comes_round_on_every_bar() {
    for mode in [
        fontelle_types::ClipStretch::Off,
        fontelle_types::ClipStretch::Stretch,
        fontelle_types::ClipStretch::Resample,
    ] {
        let mut r = rig();
        let mut data = AudioClipData::whole(an_asset(), 96_000, 48_000);
        data.stretch = mode;
        let id = r.place(0, PPQN * 16, data);
        r.project.clips[id].loop_length = Some(PPQN * 4);
        // Halfway through the second pass, the song halves its tempo.
        slowing_at(&mut r.project, PPQN * 6);
        let placed = &r.compile().audio[0];
        let tempo = &r.project.tempo_map;
        for bar in 0..4 {
            let at = tempo.tick_to_sample(bar * PPQN * 4);
            let into = placed.position(at).unwrap();
            assert!(
                into <= 1 || placed.pass() - into <= 1,
                "{mode:?}: bar {} starts {into} samples into a pass of {}",
                bar + 1,
                placed.pass()
            );
            // Half a bar on, half a pass on.
            let mid = tempo.tick_to_sample(bar * PPQN * 4 + PPQN * 2);
            let half = placed.position(mid).unwrap() as f64 / placed.pass() as f64;
            assert!(
                (half - 0.5).abs() < 1e-3,
                "{mode:?}: half a bar into bar {} is {half} of the pass",
                bar + 1
            );
        }
    }
}

// --- a lane on one of a clip's filters (#63) ----------------------------------

#[test]
fn a_lane_on_a_filter_blocks_cutoff_rides_along_for_that_block() {
    let mut r = rig();
    let mut data = AudioClipData::whole(an_asset(), 96_000, 48_000);
    let _first = data.add_filter().unwrap();
    let second = data.add_filter().unwrap();
    let clip = r.place(0, PPQN * 4, data);
    automate(
        &mut r,
        fontelle_types::ParamTarget::ClipFilter {
            clip,
            block: second,
            param: fontelle_types::ClipFilterParam::Cutoff,
        },
        &[(0, 0.0), (PPQN * 4, 1.0)],
    );
    let placed = &r.compile().audio[0];
    assert_eq!(placed.filter_curves.len(), 1, "{:?}", placed.filter_curves);
    let curve = &placed.filter_curves[0];
    assert_eq!(curve.block, second);
    assert_eq!(curve.param, fontelle_types::ClipFilterParam::Cutoff);
    let first = curve.points.first().unwrap().1;
    let last = curve.points.last().unwrap().1;
    assert!(first < 0.05 && last > 0.95, "{first} .. {last}");
}

#[test]
fn a_filter_lane_address_reads_back() {
    let mut keys: slotmap::SlotMap<fontelle_types::ClipId, ()> = slotmap::SlotMap::with_key();
    let clip = keys.insert(());
    for param in fontelle_types::ClipFilterParam::ALL {
        let target = fontelle_types::ParamTarget::ClipFilter {
            clip,
            block: 7,
            param,
        };
        assert_eq!(
            fontelle_types::ParamTarget::parse(&target.address()),
            Some(target.clone()),
            "{}",
            target.address().as_str()
        );
    }
}
