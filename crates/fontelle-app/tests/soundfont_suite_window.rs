//! The SoundFont suite's window (board report #64): a soundfont channel's
//! instrument window as a stack of layer cards — a header (grip, name,
//! mute, solo, remove), eight knobs and a picture of every sample averaged
//! with a start line to drag — then a page of the layer's samples, and the
//! old wall of knobs one tab away.
//!
//! Driven through the window the way a person would.

mod common;

use fontelle_ui::canvas::{SuiteHit, SuiteTab};
use fontelle_ui::document::StudioHost;
use fontelle_ui::layout::{EditorKind, Rect};

fn centre(r: Rect) -> (f32, f32) {
    (r.x + r.width / 2.0, r.y + r.height / 2.0)
}

struct Studio {
    w: fontelle_ui::Windowless,
    dir: std::path::PathBuf,
}

impl Drop for Studio {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// A font whose one zone loops across the keyboard.
fn a_looping_font(path: &std::path::Path) {
    use fontelle_assets::fixtures::{
        GEN_KEY_RANGE, GEN_OVERRIDING_ROOT_KEY, GEN_SAMPLE_MODES, Sf2Fixture, ZoneSpec, build_sf2,
        gen_range, gen_val,
    };
    let fixture = Sf2Fixture {
        samples: (0..4_410)
            .map(|i| ((i as f32 / 64.0 * std::f32::consts::TAU).sin() * 16_000.0) as i16)
            .collect(),
        sample_rate: 44_100,
        header_start: 0,
        header_end: 4_410,
        header_loop_start: 0,
        header_loop_end: 4_410,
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
    std::fs::write(path, build_sf2(&fixture)).unwrap();
}

/// A studio with a two-hit kit on the selected channel and a lead font in
/// the bank, its instrument window open at the size it opens at.
fn studio(name: &str) -> Studio {
    use fontelle_assets::fixtures::build_drum_kit_sf2;
    let dir = std::env::temp_dir().join(format!(
        "fontelle-suite-window-{name}-{}-{:?}",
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
    a_looping_font(&dir.join("Lead.sf2"));
    let mut session = common::a_session_for(common::a_clip_project(4))
        .with_settings_path(dir.join("settings.json"));
    session.add_soundfont_dir(&dir);
    session.open_bank();
    session.set_browser_mode(fontelle_ui::canvas::BrowserMode::Sounds);
    let kit = session
        .library_files()
        .iter()
        .position(|f| f.name.starts_with("Kit"))
        .expect("the kit is in the bank");
    session.open_file(kit).unwrap();
    session.set_channel_instrument(0).unwrap();
    let mut w = fontelle_ui::Windowless::new(
        Box::new(session),
        fontelle_ui::theme::Theme::dark_default(),
        (1280, 800),
    );
    w.open_instrument_panel((980.0, 700.0));
    let mut s = Studio { w, dir };
    s.refit();
    s
}

impl Studio {
    fn refit(&mut self) {
        let (w, h) = self.w.editor_open_size(EditorKind::Instrument);
        self.w.open_instrument_panel((w as f32, h as f32));
    }

    fn suite(&self) -> fontelle_ui::document::SoundfontSuiteView {
        self.w.document().soundfont_suite().expect("a suite")
    }

    fn click(&mut self, r: Rect) {
        let (x, y) = centre(r);
        self.w.click_instrument_panel(x, y);
        self.refit();
    }

    /// The first rect the window answers `hit` for, searched on a grid.
    fn find(&self, hit: SuiteHit) -> Rect {
        let l = self.w.suite_layout();
        l.rect_of(hit)
            .unwrap_or_else(|| panic!("{hit:?} is not on the window: {l:#?}"))
    }

    fn cell(&self, address: &str) -> Rect {
        self.w
            .instrument_cell(address)
            .unwrap_or_else(|| panic!("no {address} on the window"))
    }

    fn choose(&mut self, starts: &str) {
        let row = self
            .w
            .menu_rows()
            .into_iter()
            .find(|(_, label)| label.contains(starts))
            .unwrap_or_else(|| panic!("no {starts:?} in {:?}", self.w.menu_rows()))
            .0;
        self.click(row);
    }
}

#[test]
fn a_soundfont_channel_opens_on_its_layers_with_the_knobs_one_tab_away() {
    let mut s = studio("open");
    let layout = s.w.suite_layout().clone();
    assert_eq!(layout.cards.len(), 1, "one layer: the kit's zones");
    // The layer's eight knobs are on the window, each where a press finds it.
    for knob in [
        "gain", "pan", "tune", "start", "attack", "decay", "sustain", "release",
    ] {
        s.cell(&format!("patch/group[0]/{knob}"));
    }
    // And the channel's own level, on the instrument's card.
    s.cell("mixer/gain");
    assert!(s.w.instrument_cell("patch/filter[0]/cutoff").is_none());
    let cut = s.w.editor_overflow(EditorKind::Instrument);
    assert!(cut.is_empty(), "{cut:?}");

    s.click(s.find(SuiteHit::Tab(SuiteTab::Controls)));
    assert!(
        s.w.instrument_cell("patch/group[0]/gain").is_none(),
        "the layers are put away"
    );
    assert!(
        s.w.instrument_cell("mixer/gain").is_some(),
        "and the whole panel is there"
    );
    s.click(s.find(SuiteHit::Tab(SuiteTab::Layers)));
    s.cell("patch/group[0]/gain");
}

#[test]
fn a_layers_volume_knob_drags_like_every_knob() {
    let mut s = studio("knob");
    let before = s.suite().layers[0].knobs[0].value;
    let (x, y) = centre(s.cell("patch/group[0]/gain"));
    s.w.drag_instrument_panel((x, y), (x, y + 60.0));
    let after = s.suite().layers[0].knobs[0].value;
    assert!(after < before - 0.05, "{before} -> {after}");
}

#[test]
fn the_add_button_offers_the_banks_fonts_and_adds_the_one_chosen() {
    let mut s = studio("add");
    s.click(s.find(SuiteHit::Add));
    // The instrument's own font is offered straight away; a search finds
    // the rest of the collection.
    assert!(
        s.w.menu_rows().iter().any(|(_, l)| l.contains("Test Kit")),
        "{:?}",
        s.w.menu_rows()
    );
    s.w.type_into_prompt("lead");
    for _ in 0..400 {
        s.w.tick();
        if s.w.menu_rows().iter().any(|(_, l)| l.contains("Lead")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.choose("Lead");
    let view = s.suite();
    assert_eq!(view.layers.len(), 2);
    assert!(
        view.layers[1].name.starts_with("Lead"),
        "{}",
        view.layers[1].name
    );
    assert_eq!(s.w.suite_layout().cards.len(), 2, "a card for it");
    s.cell("patch/group[1]/release");
    let cut = s.w.editor_overflow(EditorKind::Instrument);
    assert!(cut.is_empty(), "{cut:?}");
}

#[test]
fn a_layers_header_mutes_solos_removes_and_reorders_it() {
    let mut s = studio("header");
    let lead = s.dir.join("Lead.sf2");
    s.w.document_mut()
        .suite_edit(fontelle_ui::document::SuiteEdit::AddLayer {
            file: lead,
            preset: 0,
        })
        .unwrap();
    s.w.tick();
    s.refit();
    let ids: Vec<u32> = s.suite().layers.iter().map(|l| l.id).collect();

    s.click(s.find(SuiteHit::Mute(ids[0])));
    assert!(s.suite().layers[0].muted);
    s.click(s.find(SuiteHit::Mute(ids[0])));
    assert!(!s.suite().layers[0].muted);
    s.click(s.find(SuiteHit::Solo(ids[1])));
    assert!(s.suite().layers[1].soloed);

    // The second's grip, dragged above the first's header.
    let from = centre(s.find(SuiteHit::Grip(ids[1])));
    let to = s.find(SuiteHit::Grip(ids[0]));
    s.w.drag_instrument_panel(from, (from.0, to.y - 4.0));
    s.refit();
    let order: Vec<u32> = s.suite().layers.iter().map(|l| l.id).collect();
    assert_eq!(order, vec![ids[1], ids[0]]);

    s.click(s.find(SuiteHit::Remove(ids[1])));
    let order: Vec<u32> = s.suite().layers.iter().map(|l| l.id).collect();
    assert_eq!(order, vec![ids[0]]);
    // The last layer cannot go: there is no remove on it.
    assert!(
        s.w.suite_layout()
            .rect_of(SuiteHit::Remove(ids[0]))
            .is_none()
    );
}

#[test]
fn a_layers_name_opens_the_picker_that_replaces_it() {
    let mut s = studio("replace");
    let id = s.suite().layers[0].id;
    s.click(s.find(SuiteHit::Name(id)));
    s.w.type_into_prompt("lead");
    for _ in 0..400 {
        s.w.tick();
        if s.w.menu_rows().iter().any(|(_, l)| l.contains("Lead")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.choose("Lead");
    let view = s.suite();
    assert_eq!(view.layers.len(), 1);
    assert_eq!(view.layers[0].id, id, "the same layer");
    assert!(
        view.layers[0].name.starts_with("Lead"),
        "{}",
        view.layers[0].name
    );
}

#[test]
fn dragging_across_the_picture_moves_the_layers_start() {
    let mut s = studio("start");
    let picture = s.find(SuiteHit::Overview(s.suite().layers[0].id));
    let y = picture.y + picture.height / 2.0;
    s.w.drag_instrument_panel((picture.x + 2.0, y), (picture.x + picture.width * 0.5, y));
    let view = s.suite();
    assert!(view.layers[0].start_ms > 1.0, "{}", view.layers[0].start_ms);
    // Where the line is drawn is where it was let go.
    let at = view.layers[0].start_ms / view.layers[0].span_ms;
    assert!((at - 0.5).abs() < 0.08, "{at}");
}

#[test]
fn click_to_edit_samples_opens_the_layers_samples_and_back_returns() {
    let mut s = studio("samples");
    let id = s.suite().layers[0].id;
    s.click(s.find(SuiteHit::Edit(id)));
    let layout = s.w.suite_layout().clone();
    assert_eq!(layout.zones.len(), 2, "a row per sample");
    assert!(layout.cards.is_empty(), "the layer cards are put away");
    let zone = s.suite().layers[0].zones[1].layer;
    s.cell(&format!("patch/layer[{zone}]/zone_tune"));
    s.cell(&format!("patch/layer[{zone}]/gain"));

    // A sample's own start, dragged on its waveform.
    let wave = s.find(SuiteHit::Zone(zone));
    let y = wave.y + wave.height / 2.0;
    s.w.drag_instrument_panel((wave.x + 1.0, y), (wave.x + wave.width * 0.25, y));
    let start = s.suite().layers[0].zones[1].start;
    assert!((start - 0.25).abs() < 0.05, "{start}");
    assert!(s.suite().layers[0].zones[0].start < 0.01, "only that one");

    s.click(s.find(SuiteHit::Back));
    assert_eq!(s.w.suite_layout().cards.len(), 1);
    assert!(s.w.suite_layout().zones.is_empty());
}

#[test]
fn a_tall_stack_scrolls_and_the_add_button_follows_a_new_layer() {
    let mut s = studio("tall");
    let lead = s.dir.join("Lead.sf2");
    for _ in 1..fontelle_core::MAX_LAYER_GROUPS - 1 {
        s.w.document_mut()
            .suite_edit(fontelle_ui::document::SuiteEdit::AddLayer {
                file: lead.clone(),
                preset: 0,
            })
            .unwrap();
    }
    s.w.tick();
    s.refit();
    let (_, h) = s.w.editor_open_size(EditorKind::Instrument);
    assert!(h <= 900, "it stopped growing at {h}");
    let first = s.suite().layers[0].id;
    assert!(s.w.suite_layout().rect_of(SuiteHit::Mute(first)).is_some());
    let body = s.w.suite_layout().body;
    for _ in 0..40 {
        s.w.wheel_instrument_panel(body.x + 40.0, body.y + 40.0, -3.0);
    }
    assert!(
        s.w.suite_layout().rect_of(SuiteHit::Add).is_some(),
        "scrolled down to the button"
    );
    assert!(
        s.w.suite_layout().rect_of(SuiteHit::Mute(first)).is_none(),
        "and the first card is above the fold"
    );
}

/// > *"soundfont window looks squished when i open it and i have to resize
/// > it to make it look right"* (Ty, 2026-12-05)
///
/// The channel's edit button selects the channel and opens its window in
/// one press. The window was made before the studio had read the newly
/// selected channel, so at the size of the one selected before — a knob
/// grid — and set right by a resize a pass later, which a Wayland
/// compositor can drop for a window it has not shown yet.
#[test]
fn the_edit_button_makes_the_window_at_the_size_of_the_channel_it_opens() {
    let mut s = studio("made-size");
    s.w.close_instrument_panel();
    s.w.document_mut().add_channel().expect("a second channel");
    let piano = s.w.document().selected_channel();
    assert_ne!(piano, 0, "the new channel is selected");
    s.w.tick();
    assert!(
        s.w.document().soundfont_suite().is_none(),
        "not a soundfont"
    );

    let edit = s.w.rack_edit_button(0).expect("the kit's row is on screen");
    s.w.click_studio_unsettled(edit.x + edit.width / 2.0, edit.y + edit.height / 2.0);
    let made = s.w.make_pending_editors();
    s.w.tick();
    assert!(
        s.w.document().soundfont_suite().is_some(),
        "the kit is open"
    );
    let wanted = s.w.editor_open_size(EditorKind::Instrument);
    assert_eq!(made, vec![(EditorKind::Instrument, wanted)]);
}

/// > *"to add a layer in a soundfont id like the ability to click and drag a
/// > soundfont from the soundfont browser on the left into the + new layer
/// > button to add it as a new layer instead of having to always just
/// > maually search through a list that pops up"* (Ty, 2026-12-05)
#[test]
fn a_preset_dropped_on_add_layer_is_a_new_layer_and_one_undo() {
    let mut s = studio("dropped-layer");
    assert_eq!(s.suite().layers.len(), 1);
    let button = s.find(SuiteHit::Add);
    assert!(
        !s.w.document().library_presets().is_empty(),
        "the kit's preset"
    );
    s.w.drop_preset_in_instrument_window(0, button.x + 10.0, button.y + button.height / 2.0);
    s.w.tick();
    assert_eq!(s.suite().layers.len(), 2, "a second layer");
    fontelle_ui::document::DocumentHost::undo(s.w.document_mut());
    s.w.tick();
    assert_eq!(s.suite().layers.len(), 1, "one undo takes it away");
}
