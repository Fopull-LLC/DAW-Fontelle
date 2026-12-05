//! The SoundFont suite's host half (board report #64): a soundfont channel
//! shown as a stack of layers, each the zones of one font's preset, and the
//! commands that change the stack — every one of them an override kept in
//! the project, never a write to the `.sf2`, and every one undoable.
//!
//! `docs/soundfont-suite.md` §6 is the design.

mod common;

use fontelle_app::Session;
use fontelle_types::ParamAddress;
use fontelle_ui::document::{DocumentHost, StudioHost, SuiteEdit};

struct Studio {
    session: Session,
    dir: std::path::PathBuf,
}

impl Drop for Studio {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// A studio whose bank holds a two-hit kit and a two-preset brass font,
/// with the kit on the selected channel.
fn studio(name: &str) -> Studio {
    use fontelle_assets::fixtures::{build_drum_kit_sf2, build_multi_preset_sf2};
    let dir = std::env::temp_dir().join(format!(
        "fontelle-suite-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("Kit.sf2"),
        build_drum_kit_sf2(&[("Kick", 36), ("Snare", 38)]),
    )
    .unwrap();
    std::fs::write(
        dir.join("Brass Pack.sf2"),
        build_multi_preset_sf2(&[("Tuba", 0, 0, 60), ("Trumpet", 0, 1, 60)]),
    )
    .unwrap();
    let mut session = common::a_session_for(common::a_clip_project(8))
        .with_settings_path(dir.join("settings.json"));
    session.add_soundfont_dir(&dir);
    session.open_bank();
    session.set_browser_mode(fontelle_ui::canvas::BrowserMode::Sounds);
    let kit = session
        .library_files()
        .iter()
        .position(|f| f.name.starts_with("Kit"))
        .expect("the kit is in the bank");
    session.open_file(kit).expect("the kit opens");
    session
        .set_channel_instrument(0)
        .expect("the kit goes on the channel");
    Studio { session, dir }
}

fn brass(s: &Studio) -> std::path::PathBuf {
    s.dir.join("Brass Pack.sf2")
}

fn set(s: &mut Studio, address: &str, value: f32) {
    s.session
        .set_instrument_param(&ParamAddress::new(address.to_string()), value);
}

#[test]
fn a_soundfont_channel_shows_as_one_layer_of_its_zones() {
    let s = studio("view");
    let view = s
        .session
        .soundfont_suite()
        .expect("a soundfont channel has a suite");
    assert_eq!(view.layers.len(), 1);
    let layer = &view.layers[0];
    assert!(layer.name.contains("Kit"), "{}", layer.name);
    assert!(
        layer.name.contains("Test Kit"),
        "the preset too: {}",
        layer.name
    );
    let labels: Vec<&str> = layer.knobs.iter().map(|k| k.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "Volume", "Pan", "Tune", "Start", "Attack", "Decay", "Sustain", "Release"
        ]
    );
    let zones: Vec<(&str, (u8, u8))> = layer
        .zones
        .iter()
        .map(|z| (z.name.as_str(), z.keys))
        .collect();
    assert_eq!(zones, vec![("Kick", (36, 36)), ("Snare", (38, 38))]);
    assert!(
        layer.overview.iter().any(|v| *v > 0.05),
        "the averaged picture has something in it"
    );
    assert!(layer.zones.iter().all(|z| !z.peaks.is_empty()));
    assert!(view.can_add);
}

#[test]
fn a_channel_that_is_not_a_soundfont_has_no_suite() {
    let mut s = studio("not");
    s.session
        .set_channel_kind(0, fontelle_types::InstrumentKind::Flopsynth);
    assert!(s.session.soundfont_suite().is_none());
}

#[test]
fn the_first_edit_makes_the_stack_and_one_undo_takes_it_back() {
    let mut s = studio("first");
    assert!(
        s.session.selected_patch().unwrap().groups.is_empty(),
        "an untouched instrument is written as it always was"
    );
    set(&mut s, "patch/group[0]/gain", 0.3);
    let patch = s.session.selected_patch().unwrap();
    assert_eq!(patch.groups.len(), 1, "the zones became one layer");
    assert!(
        patch.groups[0].gain_db < -1.0,
        "{}",
        patch.groups[0].gain_db
    );
    s.session.undo();
    assert!(s.session.selected_patch().unwrap().groups.is_empty());
}

#[test]
fn a_layer_is_added_from_any_font_in_the_bank_as_one_undo() {
    let mut s = studio("add");
    s.session
        .suite_edit(SuiteEdit::AddLayer {
            file: brass(&s),
            preset: 1,
        })
        .expect("a layer from another font");
    let view = s.session.soundfont_suite().unwrap();
    assert_eq!(view.layers.len(), 2);
    assert!(
        view.layers[1].name.contains("Brass Pack"),
        "{}",
        view.layers[1].name
    );
    assert!(
        view.layers[1].name.contains("Trumpet"),
        "{}",
        view.layers[1].name
    );
    assert_eq!(view.layers[0].zones.len(), 2, "the kit keeps its zones");
    assert_eq!(view.layers[1].zones.len(), 1);
    s.session.undo();
    assert_eq!(s.session.soundfont_suite().unwrap().layers.len(), 1);
}

#[test]
fn layers_move_are_replaced_and_are_removed_with_their_zones() {
    let mut s = studio("stack");
    s.session
        .suite_edit(SuiteEdit::AddLayer {
            file: brass(&s),
            preset: 0,
        })
        .unwrap();
    let ids: Vec<u32> = s
        .session
        .soundfont_suite()
        .unwrap()
        .layers
        .iter()
        .map(|l| l.id)
        .collect();
    s.session
        .suite_edit(SuiteEdit::MoveLayer { id: ids[1], to: 0 })
        .unwrap();
    let order: Vec<u32> = s
        .session
        .soundfont_suite()
        .unwrap()
        .layers
        .iter()
        .map(|l| l.id)
        .collect();
    assert_eq!(order, vec![ids[1], ids[0]]);

    // Replacing a layer's preset keeps how it was set up.
    set(&mut s, &format!("patch/group[{}]/pan", ids[1]), 0.75);
    s.session
        .suite_edit(SuiteEdit::ReplaceLayer {
            id: ids[1],
            file: brass(&s),
            preset: 1,
        })
        .unwrap();
    let view = s.session.soundfont_suite().unwrap();
    assert!(
        view.layers[0].name.contains("Trumpet"),
        "{}",
        view.layers[0].name
    );
    assert_eq!(view.layers[0].id, ids[1], "the same layer");
    let patch = s.session.selected_patch().unwrap();
    assert!((patch.groups[0].pan - 0.5).abs() < 1e-3, "its pan stayed");

    let zones_before = patch.layers.len();
    s.session
        .suite_edit(SuiteEdit::RemoveLayer { id: ids[1] })
        .unwrap();
    let patch = s.session.selected_patch().unwrap();
    assert_eq!(patch.groups.len(), 1);
    assert_eq!(
        patch.layers.len(),
        zones_before - 1,
        "its zone went with it"
    );
    assert!(patch.layers.iter().all(|l| l.group == ids[0]));
}

#[test]
fn a_zones_own_start_moves_its_line_on_the_sample_page() {
    let mut s = studio("zone");
    let zone = s.session.soundfont_suite().unwrap().layers[0].zones[1].layer;
    set(&mut s, &format!("patch/layer[{zone}]/start"), 0.5);
    let view = s.session.soundfont_suite().unwrap();
    let start = view.layers[0].zones[1].start;
    assert!((start - 0.5).abs() < 0.01, "{start}");
    assert!(
        view.layers[0].zones[0].start < 0.01,
        "the other zone's stayed"
    );
}

#[test]
fn the_picker_lists_the_instruments_own_fonts_and_searches_the_bank() {
    let mut s = studio("picker");
    let own = s.session.suite_preset_rows("");
    assert!(
        own.iter().any(|r| r.label.contains("Test Kit")),
        "{:?}",
        own.iter().map(|r| &r.label).collect::<Vec<_>>()
    );
    // A search across the bank: the index is read in the background.
    let mut found = Vec::new();
    for _ in 0..2_000 {
        s.session.pump();
        found = s.session.suite_preset_rows("trum");
        if !found.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        found
            .iter()
            .any(|r| r.label.contains("Trumpet") && r.file == brass(&s) && r.preset == 1),
        "{:?}",
        found.iter().map(|r| &r.label).collect::<Vec<_>>()
    );
}

#[test]
fn nothing_the_suite_does_writes_to_the_soundfont() {
    let mut s = studio("untouched");
    let kit = s.dir.join("Kit.sf2");
    let before = std::fs::read(&kit).unwrap();
    let brass_before = std::fs::read(brass(&s)).unwrap();
    set(&mut s, "patch/group[0]/release", 0.9);
    s.session
        .suite_edit(SuiteEdit::AddLayer {
            file: brass(&s),
            preset: 1,
        })
        .unwrap();
    let zone = s.session.soundfont_suite().unwrap().layers[0].zones[0].layer;
    set(&mut s, &format!("patch/layer[{zone}]/zone_tune"), 0.6);
    set(&mut s, &format!("patch/layer[{zone}]/start"), 0.2);
    assert_eq!(std::fs::read(&kit).unwrap(), before);
    assert_eq!(std::fs::read(brass(&s)).unwrap(), brass_before);
}

#[test]
fn a_stack_is_full_at_its_ceiling() {
    let mut s = studio("full");
    for _ in 1..fontelle_core::MAX_LAYER_GROUPS {
        s.session
            .suite_edit(SuiteEdit::AddLayer {
                file: brass(&s),
                preset: 0,
            })
            .unwrap();
    }
    let view = s.session.soundfont_suite().unwrap();
    assert_eq!(view.layers.len(), fontelle_core::MAX_LAYER_GROUPS);
    assert!(!view.can_add);
    assert!(
        s.session
            .suite_edit(SuiteEdit::AddLayer {
                file: brass(&s),
                preset: 0,
            })
            .is_err()
    );
}

/// The loudness of the demo song played on the selected channel's patch,
/// through a saved round trip and the real graph.
fn loudness(s: &Studio) -> f32 {
    let patch = s.session.selected_patch().unwrap();
    let (mut realised, timeline) = common::realise_at(
        &common::demo_with(&patch, s.session.library()),
        s.session.library(),
        fontelle_app::PLAYBACK_QUALITY,
    );
    let out = fontelle_app::render_offline(&timeline, &mut realised.graph, 48_000);
    (out.iter().map(|v| v * v).sum::<f32>() / out.len() as f32).sqrt()
}

/// A font whose one zone loops across the whole keyboard — one that can be
/// heard (the brass fixture's recordings are four frames long).
fn a_looping_font(dir: &std::path::Path) -> std::path::PathBuf {
    use fontelle_assets::fixtures::{
        GEN_KEY_RANGE, GEN_OVERRIDING_ROOT_KEY, GEN_SAMPLE_MODES, Sf2Fixture, ZoneSpec, build_sf2,
        gen_range, gen_val,
    };
    let fixture = Sf2Fixture {
        samples: (0..64)
            .map(|i| ((i as f32 / 64.0 * std::f32::consts::TAU).sin() * 16_000.0) as i16)
            .collect(),
        sample_rate: 44_100,
        header_start: 0,
        header_end: 64,
        header_loop_start: 0,
        header_loop_end: 64,
        origpitch: 60,
        pitchadj: 0,
        zone: ZoneSpec {
            generators: vec![
                gen_range(GEN_KEY_RANGE, 0, 127),
                gen_val(GEN_OVERRIDING_ROOT_KEY, 60),
                gen_val(GEN_SAMPLE_MODES, 1),
            ],
        },
        extra_zones: Vec::new(),
    };
    let path = dir.join("Lead.sf2");
    std::fs::write(&path, build_sf2(&fixture)).unwrap();
    path
}

/// An added layer is heard — its recordings reach the graph with it — and
/// its header's mute takes it away again. The demo plays round middle C,
/// where the kit has nothing.
#[test]
fn an_added_layer_is_heard_and_its_mute_silences_it() {
    let mut s = studio("heard");
    let kit_alone = loudness(&s);
    let lead = a_looping_font(&s.dir);
    s.session
        .suite_edit(SuiteEdit::AddLayer {
            file: lead,
            preset: 0,
        })
        .unwrap();
    let with_brass = loudness(&s);
    assert!(
        with_brass > kit_alone * 4.0 + 1e-4,
        "kit {kit_alone}, with the lead {with_brass}"
    );
    set(&mut s, "patch/group[1]/mute", 1.0);
    let muted = loudness(&s);
    assert!(muted < with_brass * 0.1, "muted {muted} vs {with_brass}");
}

/// A song written before a channel said what it was — or by `--play-sf2`,
/// which still does not say — plays a soundfont all the same, and shows as
/// one: its recordings come out of a `.sf2`. Found on `:99`, where such a
/// channel opened on the old wall of knobs.
#[test]
fn a_channel_that_never_said_its_kind_is_a_soundfont_by_its_files() {
    let mut s = studio("kindless");
    let mut project = s.session.project().clone();
    for channel in project.channels.values_mut() {
        channel.instrument = None;
    }
    let bundle = s.dir.join("old.fontelle");
    fontelle_model::save_project(&project, &bundle).unwrap();
    s.session.open_project_path(&bundle).unwrap();
    let view = s
        .session
        .soundfont_suite()
        .expect("a kit read out of a .sf2 is a soundfont");
    assert_eq!(view.layers[0].zones.len(), 2);
}

/// Once an instrument is a stack of layers, each layer's envelope is the
/// one heard, so the whole panel (*All controls*) no longer offers the
/// patch's amp envelope — a knob that moves nothing — and calls its zones
/// zones, not layers, which are the suite's word now. Seen on `:99`.
#[test]
fn the_whole_panel_drops_the_envelope_a_stack_does_not_use() {
    let mut s = studio("panel");
    let names = |s: &Studio| -> Vec<String> {
        s.session
            .instrument()
            .unwrap()
            .groups
            .iter()
            .map(|g| g.name.clone())
            .collect()
    };
    assert!(
        names(&s).iter().any(|n| n == "Amp envelope"),
        "{:?}",
        names(&s)
    );
    set(&mut s, "patch/group[0]/release", 0.5);
    let after = names(&s);
    assert!(!after.iter().any(|n| n == "Amp envelope"), "{after:?}");
    assert!(after.iter().any(|n| n.starts_with("Zones")), "{after:?}");
    assert!(!after.iter().any(|n| n.starts_with("Layers")), "{after:?}");
}

/// A layer's knobs are addressed by the layer, not by its place: an
/// automation lane drawn for one keeps driving it after the stack is
/// reordered, rather than whichever layer moved into its place.
#[test]
fn a_layers_addresses_follow_it_when_the_stack_is_reordered() {
    let mut s = studio("addresses");
    s.session
        .suite_edit(SuiteEdit::AddLayer {
            file: brass(&s),
            preset: 0,
        })
        .unwrap();
    let view = s.session.soundfont_suite().unwrap();
    let brass_id = view.layers[1].id;
    let before = view.layers[1].knobs[0].address.clone();
    s.session
        .suite_edit(SuiteEdit::MoveLayer {
            id: brass_id,
            to: 0,
        })
        .unwrap();
    let view = s.session.soundfont_suite().unwrap();
    assert_eq!(view.layers[0].id, brass_id);
    assert_eq!(view.layers[0].knobs[0].address, before, "the same address");
    // And it reaches that layer.
    s.session.set_instrument_param(&before, 0.2);
    let patch = s.session.selected_patch().unwrap();
    let brass = patch.groups.iter().find(|g| g.id == brass_id).unwrap();
    let kit = patch.groups.iter().find(|g| g.id != brass_id).unwrap();
    assert!(brass.gain_db < -10.0, "{}", brass.gain_db);
    assert!(kit.gain_db.abs() < 0.01, "{}", kit.gain_db);
}

/// A song whose instrument is a stack of layers needs a build that knows
/// what a layer is: a format-3 build would open it and play every zone
/// with no layer's level, envelope or mute — and save it back without them.
#[test]
fn a_song_with_layers_is_format_4() {
    let mut s = studio("format");
    assert!(s.session.project().format_needed() < 4);
    set(&mut s, "patch/group[0]/gain", 0.4);
    assert_eq!(s.session.project().format_needed(), 4);
}
