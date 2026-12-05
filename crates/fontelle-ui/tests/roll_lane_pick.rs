//! Which note a press in the property lane edits when notes overlap (board
//! report #52, Ty, 2026-12-03: *"if you have notes higher and notes lower
//! overlapping at one point in time but different notes / heights on the
//! scale, trying to change the pan or velocity etc. of that note will often
//! just switch to editing that value of the other overlapping note instead
//! especially if its bigger than the note youre trying to do it makes it
//! impossible to get it to do what you want"*).
//!
//! The rule: a press takes **one** note — a selected one under the pointer
//! first, else the one whose bar's top is nearest the pointer — and a drag
//! straight up and down stays on it. Moving off sideways turns it into the
//! drawn stroke it always was, across whatever bars the hand passes.

use fontelle_model::{Arena, Note};
use fontelle_types::{NoteId, PPQN, Tick};
use fontelle_ui::canvas::{
    LaneProperty, PianoRoll, RollEdit, RollView, SnapDivision, lane_y_of_value, tick_to_x,
};
use fontelle_ui::layout::Rect;

fn view() -> RollView {
    RollView {
        scroll_tick: 0,
        top_key: 72,
        key_offset: 0.0,
        pixels_per_tick: 0.25,
        key_height: 12.0,
        snap: SnapDivision::Step,
    }
}

fn grid() -> Rect {
    Rect::new(60.0, 30.0, 800.0, 400.0)
}

fn lane() -> Rect {
    Rect::new(grid().x, 500.0, grid().width, 120.0)
}

fn note(start: Tick, length: Tick, key: u8, velocity: u8) -> Note {
    Note {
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
    }
}

/// A long low note and a short high one starting together — Ty's case —
/// plus one later note for a stroke to reach.
fn overlapping() -> (Arena<NoteId, Note>, NoteId, NoteId, NoteId) {
    let mut arena = Arena::default();
    let big = arena.insert(note(0, 4 * PPQN, 48, 120));
    let small = arena.insert(note(0, PPQN, 67, 40));
    let later = arena.insert(note(2 * PPQN, PPQN, 60, 80));
    (arena, big, small, later)
}

fn edited(edits: &[RollEdit]) -> Vec<NoteId> {
    let mut ids: Vec<NoteId> = edits
        .iter()
        .flat_map(|e| match e {
            RollEdit::SetProperty { ids, .. } => ids.clone(),
            _ => Vec::new(),
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn bar_top(velocity: i32) -> f32 {
    lane_y_of_value(LaneProperty::Velocity, lane(), velocity)
}

#[test]
fn a_press_near_the_short_bar_edits_that_note_and_not_the_tall_one_over_it() {
    let (arena, big, small, _) = overlapping();
    let mut roll = PianoRoll::new(view());
    let x = tick_to_x(&roll.view, grid(), 0);
    let edits = roll.press_lane(x, bar_top(40) - 2.0, lane(), grid(), &arena);
    assert_eq!(
        edited(&edits),
        vec![small],
        "the press took the bar it was nearest"
    );
    // Straight up: still that note, never the tall one beside it.
    for dy in [10.0, 25.0, 45.0] {
        let edits = roll.drag_lane(x + 1.0, bar_top(40) - dy, lane(), grid(), &arena);
        assert!(
            !edited(&edits).contains(&big),
            "a drag up from the short bar edited the tall one"
        );
    }
}

#[test]
fn a_press_near_the_tall_bar_edits_the_tall_note() {
    let (arena, big, _, _) = overlapping();
    let mut roll = PianoRoll::new(view());
    let x = tick_to_x(&roll.view, grid(), 0);
    let edits = roll.press_lane(x, bar_top(120) + 2.0, lane(), grid(), &arena);
    assert_eq!(edited(&edits), vec![big]);
}

#[test]
fn a_selected_note_under_the_pointer_wins_over_a_nearer_bar() {
    let (arena, big, small, _) = overlapping();
    let mut roll = PianoRoll::new(view());
    roll.select(vec![big]);
    let x = tick_to_x(&roll.view, grid(), 0);
    // Nearest the short bar, but the tall note is the one chosen.
    let edits = roll.press_lane(x, bar_top(40), lane(), grid(), &arena);
    assert_eq!(edited(&edits), vec![big]);
    let _ = small;
}

#[test]
fn moving_off_sideways_draws_the_stroke_across_the_bars_it_passes() {
    let (arena, _, small, later) = overlapping();
    let mut roll = PianoRoll::new(view());
    let x0 = tick_to_x(&roll.view, grid(), 0);
    roll.press_lane(x0, bar_top(40), lane(), grid(), &arena);
    let x1 = tick_to_x(&roll.view, grid(), 2 * PPQN);
    let edits = roll.drag_lane(x1, bar_top(90), lane(), grid(), &arena);
    let ids = edited(&edits);
    assert!(
        ids.contains(&later),
        "the stroke reached the later bar: {ids:?}"
    );
    let _ = small;
}
