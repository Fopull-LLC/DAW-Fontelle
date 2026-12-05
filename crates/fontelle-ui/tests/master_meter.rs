//! The Master's window (Ty, 2026-11-13: *"the master plugin needs a better
//! visual design make it have a better layout some more interesting and
//! immersive buttons and maybe some indicators and monitors and just useful
//! info they might want"*): a monitor deck — the loudness over the last half
//! minute against the target, six read-outs with meters, a sentence saying
//! how the gain is being set and a button to measure the song — over the
//! knobs, in a card per stage of the chain.

use fontelle_types::ParamAddress;
use fontelle_ui::canvas::{
    InstrumentGroup, InstrumentParam, InstrumentView, MasterHistory, MasterMeterView, ParamKind,
    master_hit, master_layout, master_status, master_tiles, master_window_size,
};
use fontelle_ui::layout::Rect;

fn view() -> MasterMeterView {
    MasterMeterView {
        momentary_lufs: -13.1,
        short_term_lufs: -14.24,
        integrated_lufs: -14.02,
        target_lufs: Some(-14.0),
        level_db: 3.16,
        reduction_db: 1.27,
        peak_db: -1.04,
        ceiling_db: -1.0,
        correlation: 0.92,
        song_lufs: Some(-17.2),
        measured: true,
        heard_s: 42.0,
        measuring: false,
    }
}

/// A Master's knobs as the window is handed them: six stages.
fn master_view() -> InstrumentView {
    let knob = |name: &str| InstrumentParam {
        address: ParamAddress::new(format!("insert/{name}")),
        label: name.to_string(),
        value: 0.5,
        display: "0".to_string(),
        kind: ParamKind::Knob,
        automated: false,
    };
    let group = |name: &str, params: &[&str]| InstrumentGroup {
        name: name.to_string(),
        params: params.iter().map(|p| knob(p)).collect(),
    };
    InstrumentView {
        keys: Vec::new(),
        key: None,
        title: "Master".to_string(),
        groups: vec![
            group("Clean", &["Low cut", "High cut"]),
            group("Tone", &["Low end", "Mud", "Presence", "Air"]),
            group("Glue", &["Glue", "Attack", "Release"]),
            group("Space", &["Width", "Mono bass"]),
            group("Speakers", &["Small speakers", "Check on"]),
            group(
                "Loudness",
                &[
                    "Auto level",
                    "Target LUFS",
                    "Ceiling",
                    "Limit release",
                    "Mix",
                ],
            ),
        ],
    }
}

#[test]
fn the_tiles_say_how_loud_the_song_the_leveler_the_ceiling_the_peak_and_the_stereo() {
    let tiles = master_tiles(&view());
    let said: Vec<(&str, &str)> = tiles
        .iter()
        .map(|t| (t.caption, t.value.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            ("Short-term", "-14.2 LUFS"),
            ("Song", "-14.0 LUFS"),
            ("Leveler", "+3.2 dB"),
            ("Ceiling", "-1.3 dB"),
            ("Peak", "-1.0 dBFS"),
            ("Stereo", "+0.92"),
        ]
    );
    // Each meter says the same as its number.
    let bar = |caption: &str| tiles.iter().find(|t| t.caption == caption).unwrap().bar;
    assert!(bar("Leveler").from_middle, "a gain goes either way");
    assert!(bar("Leveler").fill > 0.5, "up is right of the middle");
    assert!(bar("Stereo").from_middle);
    assert!(bar("Ceiling").fill > 0.0 && bar("Ceiling").fill < 0.5);
    assert!(bar("Peak").fill > 0.9, "a peak a dB under full scale");
    let ceiling = bar("Peak").mark.expect("the ceiling is marked on the peak");
    assert!(ceiling > 0.9 && ceiling < 1.0);
}

#[test]
fn silence_reads_as_dashes_not_numbers() {
    let tiles = master_tiles(&MasterMeterView::silent(-1.0));
    for caption in ["Short-term", "Song", "Peak"] {
        let tile = tiles.iter().find(|t| t.caption == caption).unwrap();
        assert_eq!(
            tile.value, "\u{2014}",
            "{caption}: nothing playing is not a number"
        );
        assert_eq!(tile.bar.fill, 0.0);
    }
    let ceiling = tiles.iter().find(|t| t.caption == "Ceiling").unwrap();
    assert_eq!(ceiling.value, "0.0 dB", "a ceiling holding nothing");
}

#[test]
fn the_status_says_how_the_gain_is_being_set_in_words() {
    let measured = master_status(&view());
    assert!(
        measured.contains("-17.2") && measured.contains("+3.2") && measured.contains("-14"),
        "{measured}"
    );

    let listening = master_status(&MasterMeterView {
        song_lufs: None,
        measured: false,
        heard_s: 12.4,
        ..view()
    });
    assert!(listening.contains("12 s"), "{listening}");
    assert!(listening.to_lowercase().contains("measure"), "{listening}");

    let measuring = master_status(&MasterMeterView {
        measuring: true,
        ..view()
    });
    assert!(measuring.starts_with("Measuring"), "{measuring}");

    let off = master_status(&MasterMeterView {
        target_lufs: None,
        ..view()
    });
    assert!(off.to_lowercase().contains("off"), "{off}");
}

#[test]
fn the_deck_sits_over_the_cards_and_every_knob_is_inside_its_card() {
    let metrics = fontelle_ui::theme::Theme::dark_default().metrics;
    let view = master_view();
    let (w, h) = master_window_size(&metrics, &view);
    let body = fontelle_ui::layout::editor_window_layout(w as f32, h as f32, &metrics).body;
    let (layout, deck) = master_layout(body, &metrics, &view);

    // The deck: the graph, the six tiles beside it, the status under both.
    assert!(
        deck.graph.width > deck.tiles[0].width * 2.0,
        "the graph is the big thing"
    );
    for tile in deck.tiles {
        assert!(
            tile.x >= deck.graph.right(),
            "{tile:?} beside {:?}",
            deck.graph
        );
        assert!(tile.bottom() <= deck.status.y + 0.5);
    }
    assert!(deck.graph.bottom() <= deck.status.y + 0.5);
    assert!(
        deck.status
            .contains(deck.measure.x + 1.0, deck.measure.y + 1.0)
    );
    assert!(
        deck.measure.right() <= deck.status.right() + 0.5,
        "at the strip's right"
    );
    assert!(deck.measure.width >= 100.0, "a button, not a dot");

    // A card per stage, under the deck, inside the body, none overlapping.
    assert_eq!(deck.cards.len(), 6);
    for (i, (_, card)) in deck.cards.iter().enumerate() {
        assert!(card.y >= deck.status.bottom(), "{card:?}");
        assert!(
            card.x >= body.x - 0.5 && card.right() <= body.right() + 0.5,
            "{card:?}"
        );
        assert!(card.bottom() <= body.bottom() + 0.5, "{card:?} in {body:?}");
        for (_, other) in &deck.cards[i + 1..] {
            assert!(card.intersection(other).is_empty(), "{card:?} / {other:?}");
        }
    }
    // Every knob is in the layout, inside its own stage's card, under its
    // heading.
    assert_eq!(layout.cells.len(), 18);
    for (group, _, cell) in &layout.cells {
        let card = deck.cards.iter().find(|(g, _)| g == group).unwrap().1;
        let heading = layout.headings.iter().find(|(g, _)| g == group).unwrap().1;
        assert!(
            cell.x >= card.x && cell.right() <= card.right() + 0.5,
            "{cell:?} in {card:?}"
        );
        assert!(cell.y >= heading.bottom() && cell.bottom() <= card.bottom() + 0.5);
    }
    assert!(
        layout.content_height <= body.height + 0.5,
        "it all fits, no scrolling"
    );
}

#[test]
fn the_measure_button_is_hit_and_nothing_else_is() {
    let metrics = fontelle_ui::theme::Theme::dark_default().metrics;
    let view = master_view();
    let (w, h) = master_window_size(&metrics, &view);
    let body = fontelle_ui::layout::editor_window_layout(w as f32, h as f32, &metrics).body;
    let (_, deck) = master_layout(body, &metrics, &view);
    let m = deck.measure;
    assert!(master_hit(&deck, m.x + m.width / 2.0, m.y + m.height / 2.0));
    assert!(!master_hit(&deck, deck.graph.x + 5.0, deck.graph.y + 5.0));
}

#[test]
fn the_history_runs_left_to_right_and_louder_is_higher() {
    let graph = Rect::new(0.0, 0.0, 300.0, 100.0);
    let mut history = MasterHistory::default();
    assert!(
        history.trace(graph).is_empty(),
        "nothing heard, nothing drawn"
    );
    for i in 0..50 {
        history.push(-30.0 + i as f32 * 0.4, -30.0);
    }
    let trace = history.trace(graph);
    assert_eq!(trace.len(), 50);
    let (first, last) = (trace[0], trace[trace.len() - 1]);
    assert!(last.0 > first.0, "newest on the right");
    assert!(
        (last.0 - graph.right()).abs() < 0.5,
        "the newest at the right edge"
    );
    assert!(last.1 < first.1, "louder is higher up the graph");
    for (x, y) in &trace {
        assert!(graph.contains(*x, *y) || (*x - graph.right()).abs() < 0.5);
    }
    // It keeps half a minute, not everything.
    for _ in 0..10_000 {
        history.push(-20.0, -20.0);
    }
    assert!(history.trace(graph).len() <= 300);
}
