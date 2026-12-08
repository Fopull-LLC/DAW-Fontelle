//! Arranging with a performed feel (`docs/arranging-feel-round.md`).
//!
//! > *"I'm deliberately placing notes a little ahead of or behind the beat to
//! > get a performed feel, and I'd like to be able to move and repeat those
//! > phrases without losing that timing."* (a user's report, 2026-12-07)
//!
//! The grid places a phrase; it does not change its timing. A paste keeps the
//! phrase's lead off its grid line, a drag snaps how far a note moves rather
//! than where it lands, Shift on the velocity lane moves a selection by one
//! amount instead of flattening it, and — as a preference — a press on empty
//! grid with notes selected only lets go of them.

use fontelle_model::{Arena, Note};
use fontelle_types::{NoteId, PPQN, Tick};
use fontelle_ui::canvas::{
    LaneProperty, Modifiers, MouseButton, PianoRoll, RollEdit, RollView, SnapDivision, key_to_y,
    lane_y_of_value, tick_to_x,
};
use fontelle_ui::layout::Rect;

fn view(snap: SnapDivision) -> RollView {
    RollView {
        scroll_tick: 0,
        top_key: 72,
        key_offset: 0.0,
        pixels_per_tick: 0.25,
        key_height: 12.0,
        snap,
    }
}

fn grid() -> Rect {
    Rect::new(60.0, 30.0, 4000.0, 400.0)
}

fn lane() -> Rect {
    Rect::new(grid().x, 500.0, grid().width, 80.0)
}

fn note(start: Tick, length: Tick, key: u8) -> Note {
    Note {
        start,
        length,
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

/// The pixel `tick` ticks in, mid-row on `key`.
fn at(roll: &PianoRoll, tick: Tick, key: u8) -> (f32, f32) {
    (
        tick_to_x(&roll.view, grid(), tick),
        key_to_y(&roll.view, grid(), key) + 6.0,
    )
}

/// Applies a drag's moves, as the document would.
fn apply_moves(notes: &mut Arena<NoteId, Note>, edits: &[RollEdit]) {
    for edit in edits {
        if let RollEdit::Move {
            ids,
            tick_delta,
            key_delta,
        } = edit
        {
            for id in ids {
                let n = notes.get_mut(*id).expect("a moved note");
                n.start += tick_delta;
                n.key = (i16::from(n.key) + key_delta) as u8;
            }
        }
    }
}

fn apply_properties(notes: &mut Arena<NoteId, Note>, edits: &[RollEdit]) {
    for edit in edits {
        if let RollEdit::SetProperty {
            ids,
            property,
            value,
        } = edit
        {
            for id in ids {
                property.set(notes.get_mut(*id).expect("a note"), *value);
            }
        }
    }
}

/// Grabs the note at `from`, drags the pointer `by` ticks, and applies every
/// step, as the window does.
fn drag_by(roll: &mut PianoRoll, notes: &mut Arena<NoteId, Note>, from: Tick, by: Tick) {
    let (x, y) = at(roll, from, 60);
    roll.press(MouseButton::Left, x, y, grid(), notes);
    // In a few steps, so the drag is measured from the press each time.
    for part in 1..=4 {
        let (x, y) = at(roll, from + by * part / 4, 60);
        let edits = roll.drag(x, y, grid(), notes);
        apply_moves(notes, &edits);
    }
    roll.release();
}

// ------------------------------------------------------------ the paste ---

const STEP: Tick = PPQN / 4;
const TRIPLET: Tick = PPQN / 3;

#[test]
fn a_phrase_that_starts_late_pastes_just_as_late_after_the_line() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    // Thirty ticks behind beat 1, and a second note on its own feel.
    let a = notes.insert(note(PPQN * 4 + 30, STEP, 60));
    let b = notes.insert(note(PPQN * 5 + 12, STEP, 62));
    roll.select(vec![a, b]);
    assert_eq!(roll.copy(&notes), 2);
    assert_eq!(roll.clipboard().lead(), 30, "the lead off the grid is kept");

    // Asked for somewhere a pointer would be: a little past bar 3's line.
    let edits = roll.paste(PPQN * 8 + 17);
    let [RollEdit::Insert(pasted)] = &edits[..] else {
        panic!("one insert, got {edits:?}");
    };
    assert_eq!(
        pasted[0].start,
        PPQN * 8 + 30,
        "the grid places, the feel stays"
    );
    assert_eq!(
        pasted[1].start,
        PPQN * 9 + 12,
        "and the phrase keeps its shape"
    );
}

#[test]
fn a_phrase_that_starts_early_pastes_just_as_early_before_the_line() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let a = notes.insert(note(PPQN * 4 - 20, STEP, 60));
    roll.select(vec![a]);
    roll.copy(&notes);
    assert_eq!(
        roll.clipboard().lead(),
        -20,
        "measured from the nearest line"
    );

    let edits = roll.paste(PPQN * 8);
    let [RollEdit::Insert(pasted)] = &edits[..] else {
        panic!("one insert");
    };
    assert_eq!(pasted[0].start, PPQN * 8 - 20);
}

#[test]
fn a_phrase_on_the_grid_pastes_exactly_where_it_always_did() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let a = notes.insert(note(PPQN * 4, STEP, 60));
    roll.select(vec![a]);
    roll.copy(&notes);
    assert_eq!(roll.clipboard().lead(), 0);
    let edits = roll.paste(PPQN * 8 + 17);
    let [RollEdit::Insert(pasted)] = &edits[..] else {
        panic!("one insert");
    };
    assert_eq!(pasted[0].start, PPQN * 8);
}

#[test]
fn an_early_phrase_pasted_at_the_very_start_does_not_land_before_the_clip() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let a = notes.insert(note(PPQN * 4 - 20, STEP, 60));
    roll.select(vec![a]);
    roll.copy(&notes);
    let edits = roll.paste(0);
    let [RollEdit::Insert(pasted)] = &edits[..] else {
        panic!("one insert");
    };
    assert!(
        pasted[0].start >= 0,
        "nothing before the clip: {}",
        pasted[0].start
    );
}

#[test]
fn with_the_snap_off_there_is_no_grid_to_keep_a_lead_from() {
    let mut roll = PianoRoll::new(view(SnapDivision::None));
    let mut notes = Arena::default();
    let a = notes.insert(note(PPQN * 4 + 30, STEP, 60));
    roll.select(vec![a]);
    roll.copy(&notes);
    assert_eq!(roll.clipboard().lead(), 0);
    let edits = roll.paste(PPQN * 8 + 17);
    let [RollEdit::Insert(pasted)] = &edits[..] else {
        panic!("one insert");
    };
    assert_eq!(
        pasted[0].start,
        PPQN * 8 + 17,
        "free, where it was asked for"
    );
}

#[test]
fn a_new_phrase_put_on_the_clipboard_from_elsewhere_has_no_lead() {
    let mut clip = fontelle_ui::canvas::NoteClipboard::new();
    clip.put(vec![note(30, STEP, 60)], None);
    clip.set_lead(30);
    clip.put(vec![note(500, STEP, 60)], None);
    assert_eq!(clip.lead(), 0, "a put forgets the last phrase's lead");
}

// ------------------------------------------------------------- the drag ---

#[test]
fn a_late_note_dragged_to_another_triplet_stays_just_as_late() {
    let mut roll = PianoRoll::new(view(SnapDivision::Triplet));
    let mut notes = Arena::default();
    let id = notes.insert(note(TRIPLET * 3 + 25, STEP, 60));
    // Grabbed in its body and carried two triplets on, a little past.
    drag_by(&mut roll, &mut notes, TRIPLET * 3 + 60, TRIPLET * 2 + 40);
    assert_eq!(notes[id].start, TRIPLET * 5 + 25);
}

#[test]
fn crossing_many_grid_lines_does_not_by_itself_erase_the_offset() {
    let mut roll = PianoRoll::new(view(SnapDivision::Triplet));
    let mut notes = Arena::default();
    let id = notes.insert(note(TRIPLET * 3 - 25, STEP, 60));
    drag_by(&mut roll, &mut notes, TRIPLET * 3 + 10, TRIPLET * 9 - 60);
    assert_eq!(notes[id].start, TRIPLET * 12 - 25, "still 25 ticks early");
}

#[test]
fn pulling_the_note_onto_a_line_snaps_it_there() {
    let mut roll = PianoRoll::new(view(SnapDivision::Triplet));
    let mut notes = Arena::default();
    let id = notes.insert(note(TRIPLET * 3 + 60, STEP, 60));
    // The pointer carried so the note's own start comes to rest on a line.
    drag_by(&mut roll, &mut notes, TRIPLET * 3 + 80, TRIPLET * 2 - 60);
    assert_eq!(
        notes[id].start,
        TRIPLET * 5,
        "deliberately pulled into the snap"
    );
}

#[test]
fn a_note_on_the_grid_still_moves_from_line_to_line() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let id = notes.insert(note(STEP * 4, STEP, 60));
    drag_by(&mut roll, &mut notes, STEP * 4 + 20, STEP * 3 + 30);
    assert_eq!(notes[id].start, STEP * 7);
}

#[test]
fn a_chord_keeps_each_notes_feel_when_dragged() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let a = notes.insert(note(STEP * 4 + 10, STEP, 60));
    let b = notes.insert(note(STEP * 4 + 22, STEP, 64));
    roll.select(vec![a, b]);
    drag_by(&mut roll, &mut notes, STEP * 4 + 30, STEP * 8);
    assert_eq!(notes[a].start, STEP * 12 + 10);
    assert_eq!(notes[b].start, STEP * 12 + 22);
}

// ----------------------------------------------- the velocity, unflattened ---

#[test]
fn shift_dragging_a_selections_bar_moves_every_velocity_by_the_same_amount() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let loud = notes.insert(note(0, PPQN, 60));
    let soft = notes.insert(Note {
        velocity: 60,
        ..note(0, PPQN, 64)
    });
    roll.select(vec![loud, soft]);
    roll.set_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    let x = tick_to_x(&roll.view, grid(), PPQN / 2);
    let from = lane_y_of_value(LaneProperty::Velocity, lane(), 100);
    let edits = roll.press_lane(x, from, lane(), grid(), &notes);
    apply_properties(&mut notes, &edits);
    assert_eq!(
        (notes[loud].velocity, notes[soft].velocity),
        (100, 60),
        "the press alone changes nothing"
    );
    let to = lane_y_of_value(LaneProperty::Velocity, lane(), 110);
    let edits = roll.drag_lane(x, to, lane(), grid(), &notes);
    apply_properties(&mut notes, &edits);
    let raised = notes[loud].velocity;
    assert!(
        (109..=111).contains(&raised),
        "the grabbed bar follows: {raised}"
    );
    assert_eq!(
        i32::from(notes[soft].velocity),
        60 + (i32::from(raised) - 100),
        "the chord keeps its balance"
    );
}

#[test]
fn shift_dragging_clamps_each_note_on_its_own() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let loud = notes.insert(Note {
        velocity: 120,
        ..note(0, PPQN, 60)
    });
    let soft = notes.insert(Note {
        velocity: 60,
        ..note(0, PPQN, 64)
    });
    roll.select(vec![loud, soft]);
    roll.set_modifiers(Modifiers {
        shift: true,
        ..Modifiers::default()
    });
    let x = tick_to_x(&roll.view, grid(), PPQN / 2);
    let from = lane_y_of_value(LaneProperty::Velocity, lane(), 120);
    let edits = roll.press_lane(x, from, lane(), grid(), &notes);
    apply_properties(&mut notes, &edits);
    let to = lane().y - 40.0; // far over the top
    let edits = roll.drag_lane(x, to, lane(), grid(), &notes);
    apply_properties(&mut notes, &edits);
    assert_eq!(notes[loud].velocity, 127);
    assert_eq!(notes[soft].velocity, 67, "moved by the same seven");
}

#[test]
fn without_shift_the_selection_still_flattens() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    let mut notes = Arena::default();
    let loud = notes.insert(note(0, PPQN, 60));
    let soft = notes.insert(Note {
        velocity: 60,
        ..note(0, PPQN, 64)
    });
    roll.select(vec![loud, soft]);
    let x = tick_to_x(&roll.view, grid(), PPQN / 2);
    let y = lane_y_of_value(LaneProperty::Velocity, lane(), 80);
    let edits = roll.press_lane(x, y, lane(), grid(), &notes);
    apply_properties(&mut notes, &edits);
    assert_eq!(notes[loud].velocity, notes[soft].velocity);
}

// --------------------------------------------- deselect without drawing ---

#[test]
fn with_the_preference_on_a_press_on_empty_grid_only_lets_go_of_the_selection() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    roll.deselect_first = true;
    let mut notes = Arena::default();
    let id = notes.insert(note(0, STEP, 60));
    roll.select(vec![id]);
    let (x, y) = at(&roll, PPQN * 2, 64);
    let edits = roll.press(MouseButton::Left, x, y, grid(), &notes);
    roll.release();
    assert!(edits.is_empty(), "nothing drawn: {edits:?}");
    assert!(roll.selection().is_empty(), "and nothing selected");

    // With nothing selected, the next press draws as ever.
    let edits = roll.press(MouseButton::Left, x, y, grid(), &notes);
    assert!(matches!(edits[..], [RollEdit::Add { .. }]), "{edits:?}");
}

#[test]
fn with_the_preference_off_a_press_on_empty_grid_draws_as_it_always_did() {
    let mut roll = PianoRoll::new(view(SnapDivision::Step));
    assert!(!roll.deselect_first, "off by default");
    let mut notes = Arena::default();
    let id = notes.insert(note(0, STEP, 60));
    roll.select(vec![id]);
    let (x, y) = at(&roll, PPQN * 2, 64);
    let edits = roll.press(MouseButton::Left, x, y, grid(), &notes);
    assert!(matches!(edits[..], [RollEdit::Add { .. }]));
}
