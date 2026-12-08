//! The piano roll (TDD §16.4, §16.5; items 8 and 9 of
//! `docs/first-usable-plan.md`).
//!
//! A direct-draw canvas, not a widget tree. Almost all of it is here, as pure
//! functions and one small state machine, because §2.5 says so and because the
//! alternative — geometry and drag logic tangled into an event handler — is the
//! part of a GUI that is impossible to test and easy to get subtly wrong.
//!
//! **Virtualisation is mandatory** (§16.4): [`visible_ticks`] and
//! [`visible_keys`] depend on the viewport and the zoom and on nothing else, so
//! a project with 100 000 notes costs the same per frame as a project with ten.
//!
//! **The roll is a view, never a mutator** (INVARIANT 2). It reads notes and
//! returns [`RollEdit`]s; turning those into `Command`s and applying them is
//! `fontelle-app`'s job. That is why this file can be tested with an `Arena`
//! and no document at all.
//!
//! # The shape of a gesture
//!
//! One thing here is not obvious and is load-bearing. Drawing a note and
//! sizing it is **one** mouse gesture, the way it is in FL Studio: press on
//! empty grid, and the same drag that follows sets the length. But the roll
//! does not own the document, so at the moment of the press it does not know
//! the id of the note it just asked for. So the press leaves a *pending* add,
//! the host applies the edit and calls [`PianoRoll::note_added`] with the id it
//! minted, and the gesture becomes a resize of that note. Without that
//! handshake the drag has nothing to resize, which is exactly what the first
//! version of this file did and exactly why it felt wrong to use.

use std::ops::Range;

use fontelle_model::{Arena, Note, NoteProperty};
use fontelle_types::{NoteId, PPQN, Tick};

use crate::layout::Rect;
use crate::theme::Metrics;

/// The lowest and highest MIDI keys, and the count between them.
const KEY_COUNT: i32 = 128;

/// What an arrow key moves a note by when the snap is off — a sixty-fourth.
///
/// Free positioning turns the *grid* off, not the keyboard.
const FINE_STEP: Tick = PPQN / 16;

/// How wide a note's resize handle is, in pixels.
///
/// Eight rather than six: this is the control people reach for most often after
/// the note body itself, and a six-pixel target at a normal zoom is a target
/// you miss. [`hit_test`] still shrinks it for notes too short to spare it.
const HANDLE_PX: f32 = 8.0;

/// Zoom limits. Both ends matter: `pixels_per_tick` at zero is a division by
/// zero in every conversion here, and a key row taller than the panel is not a
/// zoom, it is a broken window.
pub const MIN_PIXELS_PER_TICK: f32 = 0.002;
pub const MAX_PIXELS_PER_TICK: f32 = 4.0;
pub const MIN_KEY_HEIGHT: f32 = 5.0;
pub const MAX_KEY_HEIGHT: f32 = 40.0;

/// Which modifier keys are down.
///
/// Pushed in by the window rather than passed to every method: §16.5 gives Alt
/// and Shift meanings that apply to whatever gesture is in progress, and
/// threading two booleans through nine entry points is how one of them ends up
/// forgotten.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    /// §16.5: free positioning — the snap is bypassed for as long as it is
    /// held.
    pub alt: bool,
}

/// Where the roll is looking, and how closely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RollView {
    /// The tick at the left edge of the grid.
    pub scroll_tick: Tick,
    /// The MIDI key whose row is at the *top* of the grid. Pitch increases
    /// upwards, which is the one thing everybody gets backwards once.
    pub top_key: u8,
    /// How much of the key **above** `top_key` shows at the top of the
    /// grid, 0..1 — so the keys can be scrolled by less than a key, and
    /// glided (`canvas::Glide`). Zero is `top_key`'s row flush with the grid.
    pub key_offset: f32,
    /// Horizontal zoom.
    pub pixels_per_tick: f32,
    /// Row height — the vertical zoom. §16.4: continuous, and independent of
    /// the horizontal one.
    pub key_height: f32,
    pub snap: SnapDivision,
}

impl Default for RollView {
    fn default() -> Self {
        Self {
            scroll_tick: 0,
            // C6 at the top puts middle C comfortably in view on a normal
            // window without anyone having to scroll to find it.
            top_key: 84,
            key_offset: 0.0,
            pixels_per_tick: 0.125,
            // Tall enough for a key's name to fit beside it and for a note to
            // be an easy target. Twelve was neither.
            key_height: 16.0,
            snap: SnapDivision::Step,
        }
    }
}

/// The roll's parts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RollLayout {
    pub frame: Rect,
    /// The tools, the snap chip and the zoom buttons — the answer to "I cannot
    /// see what this can do".
    pub toolbar: Rect,
    /// The bar ruler across the top, above the grid.
    pub ruler: Rect,
    /// The keyboard down the left, beside the grid.
    pub keys: Rect,
    /// Where the notes are.
    pub grid: Rect,
    /// The label strip beside the property lane, lined up with the keyboard.
    pub velocity_keys: Rect,
    /// The property lane (§16.5's note property lanes — velocity, pan, and the
    /// rest, one at a time). Empty when it is hidden, and then the grid has the
    /// room instead.
    pub velocity: Rect,
    /// The seam between the grid and the lane, which is the thing you drag to
    /// make the lane taller. Empty when the lane is hidden — there is no seam.
    pub lane_grip: Rect,
}

/// How the strip down the side of the roll is drawn (TDD §16.4).
///
/// Asked for from using the roll: *"there should also be view options to switch
/// between a piano visual view or just a plain list of names... this would be
/// useful for drums since like right now if a drum sound if on a black key i
/// cant even read it."*
///
/// The two are not decoration. A piano is the right picture for a melodic
/// instrument, where the pattern of blacks and whites is how you find your
/// place; it is the wrong one for a kit, where the keys are a list of sounds
/// and the black ones are the ones you cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyStyle {
    /// Naturals and accidentals, drawn as a keyboard — but **on even rows**,
    /// which is the fix for "the E key is smaller": a real keyboard's whites
    /// are not all the same height and a grid's rows are.
    #[default]
    Piano,
    /// One even band per key, each carrying the name of what is on it. No
    /// black keys, because there is nothing to find your place by in a kit.
    Names,
}

impl KeyStyle {
    /// What the toolbar chip says.
    pub fn label(self) -> &'static str {
        match self {
            Self::Piano => "keys",
            Self::Names => "list",
        }
    }

    /// The other one. There are two, so a press is a toggle.
    pub fn next(self) -> Self {
        match self {
            Self::Piano => Self::Names,
            Self::Names => Self::Piano,
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            Self::Piano => "The keyboard down the side. Click for a list of names instead",
            Self::Names => "A name per key. Click for the keyboard instead",
        }
    }
}

/// Wide enough for a key name and narrow enough not to eat the song.
pub const KEYBOARD_WIDTH: f32 = 56.0;

/// And the width for an instrument whose keys have names of their own — a drum
/// kit, where the row is not "C2" but "Kick".
///
/// A second width rather than one width that fits everything, because the
/// widest thing the strip ever has to hold is the *rare* case. Making every
/// session pay 76 pixels of song for a label only a kit has would be the
/// familiar mistake of designing the common case around the uncommon one.
/// Only a key map with names asks for this — see [`keyboard_width`].
pub const NAMED_KEYBOARD_WIDTH: f32 = 132.0;

/// How wide the key strip should be for `map`.
///
/// A pure function of the key map so the decision is made once and tested
/// without a window, rather than being a comparison the window does twice —
/// once to lay out and once to draw — and gets subtly different answers from.
pub fn keyboard_width(map: &crate::document::KeyMap) -> f32 {
    keyboard_width_for(map, KeyStyle::Piano)
}

/// The same, for a strip drawn in a given style.
///
/// The list view always takes the wider strip: a column of names on 56 pixels
/// is a column of first syllables, and the whole reason to switch to it is to
/// read them.
pub fn keyboard_width_for(map: &crate::document::KeyMap, style: KeyStyle) -> f32 {
    if map.is_named() || style == KeyStyle::Names {
        NAMED_KEYBOARD_WIDTH
    } else {
        KEYBOARD_WIDTH
    }
}

/// How tall the property lane is until somebody drags it.
pub const DEFAULT_LANE_HEIGHT: f32 = 78.0;

/// The shortest a lane may be dragged. Below this the bars are too short to
/// aim at, which makes the lane a decoration rather than a control.
pub const MIN_LANE_HEIGHT: f32 = 32.0;

/// The most of the space under the ruler the lane may take. The grid is what
/// the panel is for; a lane that can eat it is a lane that will.
pub const MAX_LANE_FRACTION: f32 = 0.7;

/// How tall the drag target on the seam is.
///
/// Reported as *"the velocity / pan etc. section at the bottom does have a
/// knob to drag it but i am unable to drag it"*. It was five, which is three
/// physical rows on a scaled display — thin enough to miss every time and then
/// conclude the thing is not draggable at all. The extra pixels come out of
/// the **grid**, never the lane: a grip over the top of the bars would eat the
/// clicks that set a velocity to its loudest.
const LANE_GRIP: f32 = 9.0;

/// The lane height a drag of the grip to `y` is asking for, clamped to what a
/// lane may be.
///
/// Its own function, and pure, because "the lane cannot be dragged shut and
/// cannot swallow the grid" is exactly the kind of rule that gets written once
/// in an event handler and then not held.
pub fn lane_height_at(layout: &RollLayout, y: f32) -> f32 {
    let below = (layout.frame.bottom() - layout.grid.y).max(0.0);
    let ceiling = (below * MAX_LANE_FRACTION).max(0.0);
    (layout.frame.bottom() - y).clamp(MIN_LANE_HEIGHT.min(ceiling), ceiling)
}

/// Lays the roll out with a property lane `lane_height` pixels tall. **Zero
/// hides the lane**, and then the grid has the room instead.
///
/// The keyboard is [`KEYBOARD_WIDTH`]. See [`roll_layout_with_keys`] for the
/// wider strip a named key map asks for.
pub fn roll_layout(frame: Rect, metrics: &Metrics, lane_height: f32) -> RollLayout {
    roll_layout_with_keys(frame, metrics, lane_height, KEYBOARD_WIDTH)
}

/// [`roll_layout`], with the key strip a given width.
///
/// The width is a parameter rather than a constant because it depends on the
/// instrument: a drum kit's rows carry names and a piano's do not (see
/// [`keyboard_width`]). It comes out of the **grid's** room and nothing
/// else's — the ruler, the toolbar and the property lane are all where they
/// were — which is what keeps widening the strip from reflowing the panel.
pub fn roll_layout_with_keys(
    frame: Rect,
    metrics: &Metrics,
    lane_height: f32,
    keys_width: f32,
) -> RollLayout {
    let (toolbar, under_toolbar) = frame.split_top(metrics.row_height.min(frame.height.max(0.0)));

    let ruler_height = metrics.row_height;
    // Clamped to the panel: a strip wider than the window is a window with no
    // grid in it, which is not a keyboard, it is a bug.
    let keys_width = keys_width.max(0.0).min(under_toolbar.width.max(0.0));

    let (ruler, below) = under_toolbar.split_top(ruler_height);

    // The lane comes out of the bottom before the grid is measured, so the
    // grid never has to be shrunk after the fact — which is the version of
    // this that leaves a one-pixel seam.
    let lane_height = if lane_height > 0.0 && below.height > 0.0 {
        lane_height
            .max(MIN_LANE_HEIGHT)
            .min((below.height * MAX_LANE_FRACTION).max(0.0))
    } else {
        0.0
    };
    let grid_area = Rect::new(
        below.x,
        below.y,
        below.width,
        (below.height - lane_height).max(0.0),
    )
    .clamped();
    let lane_area = Rect::new(
        below.x,
        grid_area.bottom(),
        below.width,
        below.bottom() - grid_area.bottom(),
    )
    .clamped();

    let keys = Rect::new(grid_area.x, grid_area.y, keys_width, grid_area.height).clamped();
    let grid = Rect::new(
        keys.right(),
        grid_area.y,
        grid_area.width - keys.width,
        grid_area.height,
    )
    .clamped();

    let velocity_keys = Rect::new(lane_area.x, lane_area.y, keys_width, lane_area.height).clamped();
    let velocity = Rect::new(
        velocity_keys.right(),
        lane_area.y,
        lane_area.width - velocity_keys.width,
        lane_area.height,
    )
    .clamped();

    // Above the lane, never inside it: the seam belongs to the boundary, and a
    // grip drawn over the top row of bars is a grip that eats clicks meant for
    // them.
    let lane_grip = if lane_area.is_empty() {
        Rect::ZERO
    } else {
        Rect::new(
            below.x,
            (lane_area.y - LANE_GRIP).max(below.y),
            below.width,
            LANE_GRIP.min((lane_area.y - below.y).max(0.0)),
        )
        .clamped()
    };

    RollLayout {
        frame,
        toolbar,
        keys,
        ruler,
        grid,
        velocity_keys,
        velocity,
        lane_grip,
    }
}

// ------------------------------------------------------------- geometry ---

pub fn tick_to_x(view: &RollView, grid: Rect, tick: Tick) -> f32 {
    grid.x + (tick - view.scroll_tick) as f32 * view.pixels_per_tick
}

/// Clamped at zero: scrubbing left of bar 1 is the start of the song, not a
/// negative tick that every downstream conversion would have to defend against.
pub fn x_to_tick(view: &RollView, grid: Rect, x: f32) -> Tick {
    if view.pixels_per_tick <= 0.0 {
        return view.scroll_tick.max(0);
    }
    let tick = view.scroll_tick as f32 + (x - grid.x) / view.pixels_per_tick;
    (tick.round() as Tick).max(0)
}

/// The top of `key`'s row.
pub fn key_to_y(view: &RollView, grid: Rect, key: u8) -> f32 {
    grid.y + ((i32::from(view.top_key) - i32::from(key)) as f32 + view.key_offset) * view.key_height
}

/// The middle of the line a note at `key` bent by `pitch` semitones sits
/// on — a fraction of a row when the pitch is partway along a slide.
///
/// What a path's ribbon is drawn along and hit-tested against, so the two
/// cannot disagree about where a slide is.
pub fn pitch_y(view: &RollView, grid: Rect, key: u8, pitch: f32) -> f32 {
    key_to_y(view, grid, key) + view.key_height / 2.0 - pitch * view.key_height
}

/// Where on screen each point of `note`'s path is, `(index, x, y)` — the
/// handles a slide is reshaped by. Points past the note's end are not
/// played and not shown, so they are not here.
pub fn path_handles<'a>(
    view: &RollView,
    grid: Rect,
    note: &'a Note,
) -> impl Iterator<Item = (usize, f32, f32)> + 'a {
    let (view, grid) = (*view, grid);
    note.path
        .iter()
        .enumerate()
        .filter(|(_, point)| point.at <= note.length)
        .map(move |(index, point)| {
            (
                index,
                tick_to_x(&view, grid, note.start + point.at),
                pitch_y(&view, grid, note.key, f32::from(point.offset)),
            )
        })
}

/// The line a note with a path sits on, on screen: its start, each point it
/// reaches before its end, and its end — where a point past the end has cut
/// a slide partway. What the ribbon is drawn along, what the cut tool
/// crosses and what a selection box catches, so the three agree.
pub fn path_line(view: &RollView, grid: Rect, note: &Note) -> Vec<(f32, f32)> {
    let mut line = vec![(0, 0.0)];
    for point in note.path.iter().filter(|point| point.at < note.length) {
        line.push((point.at, f32::from(point.offset)));
    }
    line.push((note.length, note.pitch_at(note.length)));
    line.into_iter()
        .map(|(at, pitch)| {
            (
                tick_to_x(view, grid, note.start + at),
                pitch_y(view, grid, note.key, pitch),
            )
        })
        .collect()
}

/// How near a point of a path the pointer has to be to catch it, in screen
/// points either way. The same reach as a note's edge handle.
pub const PATH_HANDLE_PX: f32 = 6.0;

/// The rectangle one key's row occupies, **snapped to whole pixels**.
///
/// This is what the keyboard, the grid's rows and the notes in them are all
/// drawn against, so none of the three can disagree with the others by a
/// pixel. Two things make the rows even:
///
/// - the top is rounded, so a grid that starts on half a pixel does not put
///   every row on half a pixel; and
/// - the height is [`RollView::key_height`], which [`zoom_y`] keeps a whole
///   number — so every row is the same height rather than alternating between
///   two of them as a fractional zoom is rounded off.
///
/// Reported as *"inconsistant sizing on the notes in the piano roll"*, which
/// is what a row height of 23.04 looks like once it has been rasterised.
/// The part of the grid that is **past the clip's end**, or `None` when the
/// end is off the right edge and there is nothing to show.
///
/// A clip's length is the window on its content: a note beyond it does not
/// sound, and the clip does not grow to swallow it (TDD §11.4). So the end
/// has to be visible, or a note drawn out there is silent for no reason
/// anybody can see.
///
/// Clamped to the grid at both ends: scrolled past the end, the whole grid
/// is outside the clip, and a rectangle that started off the left edge would
/// paint over the keyboard.
pub fn roll_past_end(view: &RollView, grid: Rect, clip_length: Tick) -> Option<Rect> {
    if grid.width <= 0.0 || grid.height <= 0.0 {
        return None;
    }
    let x = tick_to_x(view, grid, clip_length.max(0)).max(grid.x);
    if x >= grid.right() {
        return None;
    }
    Some(Rect::new(x, grid.y, grid.right() - x, grid.height))
}

pub fn key_row(view: &RollView, grid: Rect, key: u8) -> Rect {
    let height = view.key_height.round().max(1.0);
    Rect::new(
        grid.x,
        key_to_y(view, grid, key).round(),
        grid.width,
        height,
    )
}

pub fn y_to_key(view: &RollView, grid: Rect, y: f32) -> u8 {
    if view.key_height <= 0.0 {
        return view.top_key;
    }
    let rows = ((y - grid.y) / view.key_height - view.key_offset).floor() as i32;
    (i32::from(view.top_key) - rows).clamp(0, KEY_COUNT - 1) as u8
}

/// The tick range the grid can show, inclusive of the partly-visible column on
/// the right — build geometry for this and for nothing else (§16.4).
pub fn visible_ticks(view: &RollView, grid: Rect) -> Range<Tick> {
    if view.pixels_per_tick <= 0.0 || grid.width <= 0.0 {
        return view.scroll_tick..view.scroll_tick;
    }
    let span = (grid.width / view.pixels_per_tick).ceil() as Tick;
    view.scroll_tick..view.scroll_tick + span + 1
}

/// The keys the grid can show, high to low, clamped to what MIDI has.
///
/// Returned as `i32` rather than `u8` so an exclusive end of 128 can be said at
/// all.
pub fn visible_keys(view: &RollView, grid: Rect) -> Range<i32> {
    if view.key_height <= 0.0 || grid.height <= 0.0 {
        return 0..0;
    }
    let rows = (grid.height / view.key_height).ceil() as i32;
    // The key above the top one shows when the top one is part-way up —
    // and the bottom then reaches one key further too, since the rows
    // start part-way up.
    let top = i32::from(view.top_key) + i32::from(view.key_offset > 0.0);
    let bottom = i32::from(view.top_key) - rows + 1;
    bottom.max(0)..(top + 1).min(KEY_COUNT)
}

/// A pointer position brought back inside the grid.
///
/// **This is the fix for the roll feeling broken near bar 1.** Dragging a note
/// towards the start of a clip walks the pointer off the left of the grid and
/// onto the keyboard, and dragging one upwards walks it onto the ruler — both
/// of them one small movement away at any normal zoom. Converted unclamped,
/// left of the grid gave a negative tick that [`x_to_tick`] flattened to zero
/// and above the grid gave a negative row count that ran the key up to 127, so
/// a gesture that strayed a few pixels teleported the note. Clamping first
/// means a drag that leaves the grid keeps meaning the nearest cell inside it,
/// which is what it looks like it means.
///
/// The far edges are half-open, like every other [`Rect`] test here, so the
/// clamp lands a hair inside them rather than on a row that is outside.
pub fn clamp_to_grid(grid: Rect, x: f32, y: f32) -> (f32, f32) {
    if grid.is_empty() {
        return (grid.x, grid.y);
    }
    const INSIDE: f32 = 0.5;
    (
        x.clamp(grid.x, grid.right() - INSIDE),
        y.clamp(grid.y, grid.bottom() - INSIDE),
    )
}

/// The fastest a drag held off the edge may carry the view, in **pixels per
/// second**.
///
/// Per second, and that is the whole point. This used to be per *event*, and
/// the window applied it once per `CursorMoved` — so the speed of the scroll
/// was the mouse's report rate, which nobody chose and which differs by an
/// order of magnitude between one mouse and the next. A 1000 Hz mouse scrolled
/// ten times faster than a 100 Hz one for the same gesture, which is
/// *"when i drag things they often go wayyyy off into infinity for me like
/// with the slightest mouse movement"*.
const EDGE_SCROLL_MAX_PX_PER_SEC: f32 = 2200.0;

/// The slowest, so that a pointer a hair outside the grid still creeps rather
/// than sitting there doing nothing.
const EDGE_SCROLL_MIN_PX_PER_SEC: f32 = 60.0;

/// How much speed each pixel of overshoot buys. A nudge is a nudge and a shove
/// is a shove, between the two bounds above.
const EDGE_SCROLL_GAIN: f32 = 12.0;

/// The longest step [`EdgeScroll::step`] will believe, in seconds.
///
/// `dt` is wall-clock, and wall-clock has holes in it: a frame the compositor
/// sat on, a laptop resumed from sleep, a breakpoint. Edge scrolling is a
/// gesture rather than a physics simulation, so a gap is worth one step and
/// not the travel it "should" have accumulated — catching up thirty seconds of
/// scroll at once is the runaway this whole change is about, arriving by
/// another door.
const EDGE_SCROLL_MAX_STEP: f32 = 0.1;

/// How fast the view should move because a drag is being held outside the
/// grid, as `(ticks per second, key rows per second)`.
///
/// The other half of [`clamp_to_grid`]: clamping alone means a drag towards
/// bar 1 stops at the left edge and stays there. Every roll worth using
/// scrolls instead, and the speed rises with how far out the pointer is —
/// bounded at both ends, and expressed in **time** so that the mouse is not
/// the thing deciding how far a drag goes. [`EdgeScroll`] integrates it.
///
/// Positive ticks are forwards in time; positive rows are *up* the keyboard,
/// matching [`RollView::top_key`].
pub fn edge_scroll_rate(view: &RollView, grid: Rect, x: f32, y: f32) -> (f32, f32) {
    if grid.is_empty() {
        return (0.0, 0.0);
    }
    let speed = |over: f32| {
        (over * EDGE_SCROLL_GAIN).clamp(EDGE_SCROLL_MIN_PX_PER_SEC, EDGE_SCROLL_MAX_PX_PER_SEC)
    };
    let per_tick = view.pixels_per_tick.max(f32::EPSILON);
    let ticks = if x < grid.x {
        -speed(grid.x - x) / per_tick
    } else if x >= grid.right() {
        speed(x - grid.right()) / per_tick
    } else {
        0.0
    };
    let per_row = view.key_height.max(f32::EPSILON);
    let rows = if y < grid.y {
        speed(grid.y - y) / per_row
    } else if y >= grid.bottom() {
        -speed(y - grid.bottom()) / per_row
    } else {
        0.0
    };
    (ticks, rows)
}

/// Turns an [`edge_scroll_rate`] into whole ticks and rows as time passes,
/// keeping what has not yet added up to one of either.
///
/// The remainder is the point. A view scrolls in whole ticks and whole rows,
/// and a step of a millisecond at a fine zoom is a fraction of a tick — so
/// truncating each step on its own would scroll **nothing at all** on a fast
/// mouse, which is the same bug as the one being fixed wearing the opposite
/// coat. What is left over is carried to the next step instead.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeScroll {
    ticks: f32,
    rows: f32,
}

impl EdgeScroll {
    /// Advances by `dt` seconds at `rate`, and hands back whatever whole ticks
    /// and rows that came to.
    pub fn step(&mut self, rate: (f32, f32), dt: f32) -> (Tick, i32) {
        if !dt.is_finite() {
            return (0, 0);
        }
        let dt = dt.clamp(0.0, EDGE_SCROLL_MAX_STEP);
        let take = |carried: &mut f32, rate: f32| -> f32 {
            if !rate.is_finite() {
                return 0.0;
            }
            *carried += rate * dt;
            // Towards zero, so a backwards scroll keeps its remainder the same
            // way a forwards one does.
            let whole = carried.trunc();
            *carried -= whole;
            whole
        };
        let ticks = take(&mut self.ticks, rate.0);
        let rows = take(&mut self.rows, rate.1);
        (ticks as Tick, rows as i32)
    }

    /// Forgets the fraction that has not added up yet.
    ///
    /// Called when a gesture ends: a part of a tick left over from one drag
    /// turning up at the front of the next is a clip that jumps as you take
    /// hold of it.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

// ----------------------------------------------------------------- zoom ---

/// Zooms time about `anchor_x`, so whatever is under the pointer stays under
/// it (§16.4).
///
/// Zooming about the left edge — which is what the first version did — throws
/// away where you were looking every time you turn the wheel, and is the
/// difference between navigating a song and hunting for your place in it.
///
/// The arithmetic is in `f64`: the anchor is recomputed from the live view on
/// every call, so the only error is `scroll_tick` being a whole tick, and that
/// is worth less than a pixel at any zoom this allows.
pub fn zoom_x(view: &mut RollView, grid: Rect, anchor_x: f32, factor: f32) {
    if view.pixels_per_tick <= 0.0 || !factor.is_finite() || factor <= 0.0 {
        return;
    }
    let offset = f64::from(anchor_x - grid.x);
    let anchor_tick = view.scroll_tick as f64 + offset / f64::from(view.pixels_per_tick);

    view.pixels_per_tick =
        (view.pixels_per_tick * factor).clamp(MIN_PIXELS_PER_TICK, MAX_PIXELS_PER_TICK);

    let scroll = anchor_tick - offset / f64::from(view.pixels_per_tick);
    view.scroll_tick = (scroll.round() as Tick).max(0);
}

/// Zooms pitch about `anchor_y`. See [`zoom_x`]; the only difference is that
/// `top_key` is a key rather than a fraction of one, so the anchor holds to
/// within a row.
pub fn zoom_y(view: &mut RollView, grid: Rect, anchor_y: f32, factor: f32) {
    if view.key_height <= 0.0 || !factor.is_finite() || factor <= 0.0 {
        return;
    }
    let offset = f64::from(anchor_y - grid.y);
    let anchor_key = f64::from(view.top_key) - offset / f64::from(view.key_height);

    // A **whole number** of pixels, always. A fractional row height draws some
    // rows a pixel taller than others once the rasteriser has rounded them,
    // which is the reported "inconsistant sizing" — see [`key_row`]. Rounded
    // away from where it started, so a zoom step at the small end still moves:
    // 5 × 1.2 is 6, and 6 / 1.2 rounds to 5 rather than back to 6.
    let wanted = view.key_height * factor;
    let stepped = if factor > 1.0 {
        wanted.ceil()
    } else {
        wanted.floor()
    };
    view.key_height = stepped.clamp(MIN_KEY_HEIGHT, MAX_KEY_HEIGHT);

    let top = anchor_key + offset / f64::from(view.key_height);
    view.top_key = (top.round() as i32).clamp(0, KEY_COUNT - 1) as u8;
}

// ----------------------------------------------------------------- snap ---

/// The standard divisions (§16.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapDivision {
    Bar,
    Beat,
    /// A sixteenth — the step sequencer's grid, hence the name.
    Step,
    /// One `n`th of a beat.
    Division(u8),
    Triplet,
    None,
}

/// Every division the chip offers, in the order the menu lists them and the
/// order [`SnapDivision::next`] walks them.
///
/// One list rather than two. The chip used to *only* cycle, which is what
/// *"options that could be ... dropdowns for some reason are instead shown as
/// buttons you click to toggle through a list of options in order
/// iteratively"* is about: reaching `none` from `bar` was six presses through
/// five grids you did not want. Pressing the chip now drops this list;
/// `S` still steps it, because a key that opened a menu would be a key that
/// needed the mouse afterwards.
pub const SNAP_DIVISIONS: [SnapDivision; 7] = [
    SnapDivision::Bar,
    SnapDivision::Beat,
    SnapDivision::Division(2),
    SnapDivision::Step,
    SnapDivision::Division(8),
    SnapDivision::Triplet,
    SnapDivision::None,
];

impl SnapDivision {
    /// What the snap chip on the toolbar says.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Beat => "beat",
            Self::Step => "1/16",
            Self::Division(2) => "1/8",
            Self::Division(8) => "1/32",
            Self::Division(_) => "1/n",
            Self::Triplet => "trip",
            Self::None => "none",
        }
    }

    /// The cycle `B` walks, in the order a person would want them.
    pub fn next(self) -> Self {
        match self {
            Self::Bar => Self::Beat,
            Self::Beat => Self::Division(2),
            Self::Division(2) => Self::Step,
            Self::Step => Self::Division(8),
            Self::Division(8) => Self::Triplet,
            Self::Triplet => Self::None,
            _ => Self::Bar,
        }
    }
}

/// The finest grid the roll *draws*, as a note value counted from each bar
/// line — which is not the same thing as the snap.
///
/// Reported from using the window: *"it's kind of hard to tell the time right
/// now so ensure between bars or measures there's more dividers so I can see
/// the on and offbeats."* The roll drew its finest lines at the snap division,
/// so setting the snap to bars — or turning it off — removed every line
/// between the bars and left a bar-wide empty box to place notes in by eye.
///
/// The grid is the ruler you read the time off; the snap is where a note is
/// allowed to land. They are related and they are not the same, so this shows
/// the snap when it is a note value fine enough to be useful as a ruler, and
/// **eighths** otherwise. An eighth is the coarsest division that still shows
/// an offbeat, which is what the report is actually asking for. The bars and
/// the signature's own beats are drawn from the meter, on top.
///
/// The renderer drops any level whose lines would be a few pixels apart, so
/// this being fine at a very low zoom costs nothing.
pub fn subdivision_unit(snap: SnapDivision) -> Tick {
    let eighth = PPQN / 2;
    match super::grid_step(snap) {
        Some(fontelle_types::GridStep::Ticks(unit)) if unit > 0 && unit < eighth => unit,
        _ => eighth,
    }
}

/// The length and path that the points placed so far and the pointer's
/// live end make: the note ends at the live end, and a hold to the end is
/// the note running on rather than a point — so a trailing point level with
/// the one before it is dropped, and S-then-let-go leaves a plain note.
fn drawn_shape(
    fixed: &[fontelle_model::PathPoint],
    live: fontelle_model::PathPoint,
) -> (Tick, Vec<fontelle_model::PathPoint>) {
    let mut path = fixed.to_vec();
    if path.last() != Some(&live) {
        path.push(live);
    }
    let length = path.last().map_or(1, |point| point.at).max(1);
    while let Some(last) = path.last() {
        let before = path.len().checked_sub(2).map_or(0, |i| path[i].offset);
        if last.offset != before {
            break;
        }
        path.pop();
    }
    (length, path)
}

/// Where notes on one key sound over each other: `(key, from, to)` for each
/// stretch where two or more do, merged, in key then time order.
///
/// Ty, 2026-10-20: *"add subtle cross pattern showing when notes overlap in
/// the piano roll."* Two overlapping notes on a key draw as one long block,
/// and the second strike cannot be seen; the roll hatches these stretches.
/// Notes that only touch do not overlap.
pub fn note_overlaps(notes: &Arena<NoteId, Note>) -> Vec<(u8, Tick, Tick)> {
    let mut by_key: std::collections::BTreeMap<u8, Vec<(Tick, i32)>> = Default::default();
    for note in notes.values() {
        let events = by_key.entry(note.key).or_default();
        events.push((note.start, 1));
        events.push((note.start + note.length.max(1), -1));
    }
    let mut out: Vec<(u8, Tick, Tick)> = Vec::new();
    for (key, mut events) in by_key {
        // An end before a start on the same tick: touching is not sharing.
        events.sort_by_key(|(at, step)| (*at, *step));
        let mut depth = 0;
        let mut from = 0;
        for (at, step) in events {
            let was = depth;
            depth += step;
            if was < 2 && depth >= 2 {
                from = at;
            } else if was >= 2 && depth < 2 && at > from {
                match out.last_mut() {
                    Some(last) if last.0 == key && last.2 >= from => last.2 = at,
                    _ => out.push((key, from, at)),
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------- hit-testing ---

/// Which bit of a note is under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotePart {
    Body,
    LeftEdge,
    RightEdge,
    /// One of the points of the note's [path](fontelle_model::Note::path),
    /// by its index there — the handle a slide is reshaped by.
    Point(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollHit {
    Note(NoteId, NotePart),
    /// Bare grid. The tick is **unsnapped** — snapping is the caller's
    /// decision, because Alt-drag bypasses it (§16.5) and a hit test that had
    /// already snapped could not offer that.
    Empty {
        tick: Tick,
        key: u8,
    },
    Outside,
}

pub fn hit_test(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    x: f32,
    y: f32,
) -> RollHit {
    if !grid.contains(x, y) {
        return RollHit::Outside;
    }
    let key = y_to_key(view, grid, y);

    // Last match wins: later notes are drawn over earlier ones, so the one on
    // top is the one that was clicked.
    let mut found = None;
    for (id, note) in notes.iter() {
        // A note with a path is where its line is, not on the row it started
        // on: after a slide up a fifth, the row it left is empty grid. Its
        // points come first, so a handle sitting on the note's end is the
        // handle rather than the resize edge.
        if note.has_path()
            && let Some((index, _, _)) = path_handles(view, grid, note).find(|&(_, hx, hy)| {
                (x - hx).abs() <= PATH_HANDLE_PX && (y - hy).abs() <= PATH_HANDLE_PX
            })
        {
            found = Some(RollHit::Note(id, NotePart::Point(index)));
            continue;
        }
        let left = tick_to_x(view, grid, note.start);
        let right = tick_to_x(view, grid, note.start + note.length);
        if x < left || x >= right {
            continue;
        }
        if note.has_path() {
            let along = x_to_tick(view, grid, x) - note.start;
            let line = pitch_y(view, grid, note.key, note.pitch_at(along));
            if (y - line).abs() > view.key_height / 2.0 {
                continue;
            }
        } else if note.key != key {
            continue;
        }
        // A note narrower than two handles has none: dragging a note is more
        // common than resizing one, and a note you cannot grab is worse than
        // one you cannot resize without zooming in.
        let handle = HANDLE_PX.min((right - left) / 3.0);
        found = Some(RollHit::Note(
            id,
            if x >= right - handle {
                NotePart::RightEdge
            } else if x < left + handle {
                NotePart::LeftEdge
            } else {
                NotePart::Body
            },
        ));
    }

    found.unwrap_or(RollHit::Empty {
        tick: x_to_tick(view, grid, x),
        key,
    })
}

/// The note covering the column at `x`, whatever its pitch.
///
/// What the velocity lane hit-tests against: the lane has no pitch axis, so a
/// column is the whole of the question. The topmost note wins, the same rule
/// [`hit_test`] uses.
pub fn note_at_tick(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    x: f32,
) -> Option<NoteId> {
    let tick = x_to_tick(view, grid, x);
    let mut found = None;
    for (id, note) in notes.iter() {
        if tick >= note.start && tick < note.start + note.length {
            found = Some(id);
        }
    }
    found
}

/// How far either side of the pointer a bar in the property lane is caught,
/// in screen points.
///
/// A bar is drawn three points wide (see `render::draw_property_lane`), so
/// this is a little wider than what is on screen: the lane is a thing you
/// **draw on**, and a stroke that only took the bars it hit dead centre would
/// leave holes wherever the hand was a pixel out.
pub const LANE_BRUSH_PX: f32 = 5.0;

/// How close two bars' tops are, in points, to count as one level: a
/// press on one takes the other with it.
const LEVEL_BARS_PX: f32 = 2.0;

/// Every note whose bar in the property lane stands between `from` and `to`.
///
/// > *"its hard to actually edit multiple notes velocities at once or in a
/// > long string or if notes are overlapping eachother or start at the same
/// > time."*
///
/// The lane draws **one bar per note, at the note's own start** — so a column
/// of it is a question about note *starts*, not about which note covers that
/// tick. Answering it the other way is what made a chord unreachable (three of
/// its four bars are behind the topmost) and what made a held pad answer for
/// every column it lay under.
///
/// Two x-coordinates rather than one, because a mouse reports about a hundred
/// times a second and a hand crosses several bars in less than that: a stroke
/// takes the bars it *passed over*, not only the column it happened to land
/// in. Pass the same value twice for a press.
///
/// **The fallback is deliberate.** With no bar anywhere near the brush, the
/// note covering that tick is taken instead ([`note_at_tick`]) — with nothing
/// else in the column there is no ambiguity to protect, and a lone held note
/// whose bar you could only hit at its exact start is a bar nobody can hit.
pub fn notes_in_lane_span(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    from: f32,
    to: f32,
) -> Vec<NoteId> {
    let (low, high) = if from <= to { (from, to) } else { (to, from) };
    let (low, high) = (low - LANE_BRUSH_PX, high + LANE_BRUSH_PX);
    let mut found: Vec<NoteId> = notes
        .iter()
        .filter(|(_, note)| {
            let x = tick_to_x(view, grid, note.start);
            x >= low && x <= high
        })
        .map(|(id, _)| id)
        .collect();
    if found.is_empty() {
        found.extend(note_at_tick(view, grid, notes, to));
    }
    found
}

/// Which of a note's properties the lane under the grid is showing (§16.5's
/// note property lanes).
///
/// One lane rather than a stack of them, cycled by a chip on the toolbar: the
/// panel has room for one, and a stack of six would leave the grid a strip.
/// `Note` carries all of these already — the lane is the only thing that was
/// missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneProperty {
    Velocity,
    Pan,
    /// Cents off the note's own pitch, as `Note::fine_pitch` stores it.
    FinePitch,
    Release,
    ModX,
    ModY,
}

/// Every property the lane can show, in the order the menu lists them and the
/// chip cycles them.
///
/// One list rather than two, because two lists of the same six things is one
/// list to forget to update — and the menu existing at all is what fixed
/// *"I'm still not seeing panning options"*: the cycle could always reach pan,
/// and nothing on screen said so.
pub const LANE_PROPERTIES: [LaneProperty; 6] = [
    LaneProperty::Velocity,
    LaneProperty::Pan,
    LaneProperty::FinePitch,
    LaneProperty::Release,
    LaneProperty::ModX,
    LaneProperty::ModY,
];

impl LaneProperty {
    /// What the chip says, and the strip beside the lane.
    pub fn label(self) -> &'static str {
        match self {
            Self::Velocity => "vel",
            Self::Pan => "pan",
            Self::FinePitch => "tune",
            Self::Release => "rel",
            Self::ModX => "mod x",
            Self::ModY => "mod y",
        }
    }

    /// The cycle the chip walks, most-used first.
    pub fn next(self) -> Self {
        match self {
            Self::Velocity => Self::Pan,
            Self::Pan => Self::FinePitch,
            Self::FinePitch => Self::Release,
            Self::Release => Self::ModX,
            Self::ModX => Self::ModY,
            Self::ModY => Self::Velocity,
        }
    }

    /// The document's name for the same property.
    ///
    /// The lane is a view of a note, so what a note may *hold* is the model's
    /// to say — every range and clamp below comes from there rather than being
    /// written down twice and left to drift.
    pub fn property(self) -> NoteProperty {
        match self {
            Self::Velocity => NoteProperty::Velocity,
            Self::Pan => NoteProperty::Pan,
            Self::FinePitch => NoteProperty::FinePitch,
            Self::Release => NoteProperty::Release,
            Self::ModX => NoteProperty::ModX,
            Self::ModY => NoteProperty::ModY,
        }
    }

    /// The lowest and highest the property may be, in the units `Note` stores.
    pub fn range(self) -> (i32, i32) {
        self.property().range()
    }

    /// Whether the lane's zero is in the middle rather than at the bottom.
    ///
    /// A signed property reads as a deviation from centre; an unsigned one is a
    /// quantity and reads from the floor up. Asked of the range rather than
    /// listed here, so a property whose range changes cannot end up drawn one
    /// way and edited the other.
    pub fn bipolar(self) -> bool {
        self.range().0 < 0
    }

    /// What the property is worth on a lane with no room to read it.
    pub fn neutral(self) -> i32 {
        match self {
            Self::Velocity => 100,
            _ => 0,
        }
    }

    pub fn of(self, note: &Note) -> i32 {
        self.property().get(note)
    }

    /// Writes `value` onto `note`, clamped into [`range`](Self::range) — so a
    /// lane that has been dragged off its own end cannot produce a note the
    /// document would refuse.
    pub fn set(self, note: &mut Note, value: i32) {
        self.property().set(note, value);
    }
}

/// What a point in the lane means: the top of the range at the top, and for a
/// bipolar property zero exactly half-way down.
pub fn lane_value_of_y(property: LaneProperty, lane: Rect, y: f32) -> i32 {
    let (min, max) = property.range();
    if lane.height <= 0.0 {
        return property.neutral();
    }
    let value = if property.bipolar() {
        let half = lane.height / 2.0;
        let t = ((lane.y + half - y) / half).clamp(-1.0, 1.0);
        // Measured against whichever end of the range the pointer is on, so a
        // range that is not symmetric — pan is -127..=127 in a byte that
        // reaches -128 — still puts its zero in the middle.
        let span = if t >= 0.0 { max as f32 } else { -(min as f32) };
        (t * span).round() as i32
    } else {
        let t = ((y - lane.y) / lane.height).clamp(0.0, 1.0);
        (max as f32 - t * (max - min) as f32).round() as i32
    };
    value.clamp(min, max)
}

/// The other direction: where a value sits in the lane.
pub fn lane_y_of_value(property: LaneProperty, lane: Rect, value: i32) -> f32 {
    let (min, max) = property.range();
    let value = value.clamp(min, max);
    if lane.height <= 0.0 {
        return lane.y;
    }
    if property.bipolar() {
        let half = lane.height / 2.0;
        let span = if value >= 0 {
            max as f32
        } else {
            -(min as f32)
        };
        let t = if span > 0.0 { value as f32 / span } else { 0.0 };
        lane.y + half - t * half
    } else {
        let t = (max - value) as f32 / (max - min).max(1) as f32;
        lane.y + t.clamp(0.0, 1.0) * lane.height
    }
}

/// Where a bar in the lane grows *from* — the bottom for a quantity, the middle
/// for a deviation.
pub fn lane_baseline_y(property: LaneProperty, lane: Rect) -> f32 {
    if property.bipolar() {
        lane.y + lane.height / 2.0
    } else {
        lane.bottom()
    }
}

/// The height of the line from `from` to `to` at the x-coordinate `at`,
/// clamped to the segment's own ends.
///
/// What makes a stroke across the property lane a *line* rather than a row of
/// bars all set to wherever the pointer finished. A vertical step — the
/// commonest one, since a hand setting a single note's velocity does not move
/// sideways — has no run to divide by and is simply the pointer's own height.
fn height_along(from: (f32, f32), to: (f32, f32), at: f32) -> f32 {
    let run = to.0 - from.0;
    if run.abs() < f32::EPSILON {
        return to.1;
    }
    let t = ((at - from.0) / run).clamp(0.0, 1.0);
    from.1 + (to.1 - from.1) * t
}

/// [`lane_value_of_y`] for velocity, which is the lane's default and the one
/// every other part of the roll already spoke in.
pub fn velocity_of_y(lane: Rect, y: f32) -> u8 {
    lane_value_of_y(LaneProperty::Velocity, lane, y) as u8
}

/// Where a note's velocity bar reaches in the lane.
pub fn velocity_to_y(lane: Rect, velocity: u8) -> f32 {
    lane_y_of_value(LaneProperty::Velocity, lane, i32::from(velocity))
}

// -------------------------------------------------------------- editing ---

/// What the roll wants done to the document.
///
/// Values, not commands: this crate cannot see `fontelle_model::Command` being
/// applied and should not want to. `fontelle-app` turns each of these into the
/// matching command and puts it through `History`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollEdit {
    /// One note, drawn. Separate from [`RollEdit::Insert`] because the host
    /// hands the id back for it (see [`PianoRoll::note_added`]) and the drag
    /// that follows sizes it.
    ///
    /// A whole [`Note`] rather than four fields: what you draw is a copy of the
    /// last note you drew or clicked, all of its properties included, which is
    /// FL Studio's behaviour and the one thing people miss immediately when it
    /// is absent. See [`PianoRoll::template`].
    Add {
        note: Note,
    },
    /// One note's length and path, together: what drawing a path with S and
    /// dragging one of its points both change. Together because a path that
    /// ends on the note's end moves the end with it, and two edits would
    /// have one undo entry stand between them.
    Shape {
        id: NoteId,
        length: Tick,
        path: Vec<fontelle_model::PathPoint>,
    },
    /// Cuts notes in two, each at its own tick — the cut tool. See
    /// [`slice_cuts`] for where the ticks come from, and why they differ per
    /// note on a diagonal stroke.
    Slice {
        cuts: Vec<(NoteId, Tick)>,
    },
    /// A phrase, pasted or duplicated, already positioned.
    Insert(Vec<Note>),
    /// A roll tool's whole answer, as **one** entry in the history
    /// (`docs/roll-tools-plan.md` §3.1): the notes it rewrites keep their
    /// ids, the ones it removes go, the new ones arrive — and one undo takes
    /// all of it back. The host answers with the new notes' ids.
    ///
    /// The arpeggiator used to answer with a `Remove` and an `Insert`, which
    /// the history could not merge: one Ctrl+Z took the run away and left
    /// the clip empty (seen on `:99`, 2026-10-20).
    Apply {
        label: String,
        result: fontelle_model::ToolResult,
    },
    Remove(Vec<NoteId>),
    /// Deltas, and **relative to the previous step of the same drag** — that is
    /// what `MoveNotes` takes and what lets `merge_with` coalesce a drag into
    /// one history entry.
    Move {
        ids: Vec<NoteId>,
        tick_delta: Tick,
        key_delta: i16,
    },
    Resize {
        ids: Vec<NoteId>,
        tick_delta: Tick,
    },
    /// One **length** per named note, in `ids` order.
    ///
    /// Not [`RollEdit::Resize`], which is one delta over all of them: the
    /// legato tool works out a length per note from where the note after it
    /// starts, and a delta cannot say "these three become a beat and that one
    /// a sixteenth" in a single edit. One edit is the point — a tool that left
    /// an entry per note would need as many presses of Ctrl+Z to take back.
    SetLengths {
        ids: Vec<NoteId>,
        lengths: Vec<Tick>,
    },
    /// A start and a length per named note, in `ids` order, as one edit —
    /// what Quantize makes. Each note moves by its own amount, which is
    /// what neither [`RollEdit::Move`] (one delta for all) nor
    /// [`RollEdit::SetLengths`] can say.
    Retime {
        ids: Vec<NoteId>,
        starts: Vec<Tick>,
        lengths: Vec<Tick>,
    },
    /// A key for each named note, as one edit — fitting notes to a scale,
    /// where each moves by its own amount. See `canvas::scale_fit`.
    SetKeys {
        ids: Vec<NoteId>,
        keys: Vec<u8>,
        /// And each sliding note's path, fitted where its points land
        /// (`canvas::scale_fit_paths`) — in the same edit, so one undo.
        paths: Vec<(NoteId, Vec<fontelle_model::PathPoint>)>,
    },
    /// One value for every named note — the property lane's whole vocabulary.
    ///
    /// The property comes with the edit because the lane can be showing any of
    /// them (see [`LaneProperty`]), and a host that had to ask the roll which
    /// one would be reading state at a different moment from the one that
    /// produced the value.
    SetProperty {
        ids: Vec<NoteId>,
        property: LaneProperty,
        value: i32,
    },
    /// Every named note's property moved by the **same amount**, each from
    /// wherever it already was.
    ///
    /// Not [`RollEdit::SetProperty`], which writes one value over all of them
    /// and so flattens exactly the differences somebody adjusting a phrase is
    /// adjusting. The Tools panel's *Add* and *Take off* are this.
    ///
    /// Named with `fontelle_model::NoteProperty` rather than
    /// [`LaneProperty`]: this does not come off the lane, so there is no lane
    /// to ask.
    NudgeProperty {
        ids: Vec<NoteId>,
        property: fontelle_model::NoteProperty,
        delta: i32,
    },
    /// One value **per note**, in `ids` order — what the randomizer makes.
    ///
    /// One edit rather than one per note, so a roll is one entry in the
    /// history and one press of Ctrl+Z takes it back.
    SetPropertyEach {
        ids: Vec<NoteId>,
        property: fontelle_model::NoteProperty,
        values: Vec<i32>,
    },
}

/// [`PianoRoll::legato`] over any list of notes — the shape the Tools menu's
/// own entry needs, since it is handed a selection rather than the roll.
///
/// One implementation with two ways in, so the keyboard and the menu can never
/// come to mean different things.
pub fn legato_edits(ids: &[NoteId], notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
    legato_edits_to(ids, notes, None)
}

/// [`legato_edits`], with the last notes carried to `end` — the open clip's
/// end, as Ctrl+L and the Tools menu ask (`fontelle_model::legato_lengths_to`).
pub fn legato_edits_to(
    ids: &[NoteId],
    notes: &Arena<NoteId, Note>,
    end: Option<Tick>,
) -> Vec<RollEdit> {
    let named: Vec<NoteId> = ids
        .iter()
        .copied()
        .filter(|id| notes.get(*id).is_some())
        .collect();
    let spans: Vec<(Tick, Tick)> = named
        .iter()
        .filter_map(|id| notes.get(*id).map(|note| (note.start, note.length)))
        .collect();
    let lengths = fontelle_model::legato_lengths_to(&spans, end);
    // A phrase already joined up is not an edit. The rule every tool here
    // keeps, and the reason a second press of Ctrl+L costs nothing.
    if lengths
        .iter()
        .zip(&spans)
        .all(|(length, (_, was))| length == was)
    {
        return Vec::new();
    }
    vec![RollEdit::SetLengths {
        ids: named,
        lengths,
    }]
}

/// The onion-skin chip's list: off, every other instrument, or one by name.
///
/// > *"piano roll onion skinning does not show looped notes ... please make
/// > it show all notes or like make it have filters you can control"*
///
/// The chip used to step Off → all → ch1 → ch2…, so reaching the bass meant
/// counting presses against a number the rack never shows. Now it drops this
/// list (`O` still steps). `names` are the rack's, `editing` the one the roll
/// is showing — never offered, since its notes are already drawn solid. The
/// second list says what each row chooses; the heading chooses nothing.
pub fn ghost_menu(
    filter: crate::document::GhostFilter,
    names: &[String],
    editing: usize,
) -> (
    Vec<super::MenuEntry>,
    Vec<Option<crate::document::GhostFilter>>,
) {
    use super::menu::CHOSEN_MARK;
    use crate::document::GhostFilter;
    let row = |label: &str, this: GhostFilter| {
        if this == filter {
            format!("{CHOSEN_MARK}{label}")
        } else {
            format!("   {label}")
        }
    };
    let mut entries = vec![super::MenuEntry::disabled("Onion skin")];
    let mut rows = vec![None];
    entries.push(super::MenuEntry::new(row("Off", GhostFilter::Off)));
    rows.push(Some(GhostFilter::Off));
    entries.push(super::MenuEntry::new(row(
        "Every other instrument",
        GhostFilter::All,
    )));
    rows.push(Some(GhostFilter::All));
    let mut first = true;
    for (index, name) in names.iter().enumerate() {
        if index == editing {
            continue;
        }
        let entry =
            super::MenuEntry::new(row(&format!("Only {name}"), GhostFilter::Channel(index)));
        // A rule between "all" and the instruments, one by one.
        entries.push(if first { entry.after_rule() } else { entry });
        first = false;
        rows.push(Some(GhostFilter::Channel(index)));
    }
    (entries, rows)
}

/// A key the roll wants sounded, and how long the thing it came from is.
///
/// The length is the fix for *"clicking a note I'm still not hearing it
/// cleanly, just a flicker"*: the roll has always known how long the note under
/// the pointer was and was throwing it away at the door, so every audition —
/// a click on a whole note, a click on a thirty-second — got the same flat
/// minimum. What you click should sound for as long as it is.
///
/// **Ticks, not seconds.** The roll has no tempo and should not want one; the
/// window converts, because it is the half that can ask the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Audition {
    pub key: u8,
    /// The note's length. Zero for an audition with no note behind it — the
    /// on-screen keyboard — which then gets the floor and nothing more.
    pub ticks: Tick,
}

/// What the drag *after* drawing a note does.
///
/// Reported from using the window: *"if I click to place a note, then my cursor
/// moves to drag it, it shouldn't change the note length it should move the
/// note."*
///
/// FL Studio's habit is [`Resize`](Self::Resize) — press on empty grid and the
/// same drag sets the length — and it is a real habit, but it has a sharp edge:
/// a press is never perfectly still, so *every* drawn note is a resize in
/// progress and the smallest wobble of the hand changes a length nobody meant
/// to change. [`Move`](Self::Move) is the default because that is what was
/// asked for and because the right edge resizes a note either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawDrag {
    /// The drag carries the note you just drew, in both axes.
    #[default]
    Move,
    /// The drag sets the length of the note you just drew.
    Resize,
}

/// The tools §16.5 names. The gate needs the first four.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Draw,
    /// Draw, and keep drawing across every cell the pointer crosses.
    Paint,
    Delete,
    Select,
    Slice,
}

impl Tool {
    /// What a hover tip says about this tool (see [`crate::tooltip`]).
    pub fn tip(self) -> &'static str {
        match self {
            Self::Draw => "Draw notes; drag one out to length",
            Self::Paint => "Paint notes along a row; hold Shift to cross rows",
            Self::Delete => "Erase notes you press or sweep over",
            Self::Select => "Select notes; drag on empty grid to marquee",
            Self::Slice => "Cut notes in two where you drag across them",
        }
    }

    /// The toolbar caption, and the key that picks it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Draw => "Draw",
            Self::Paint => "Paint",
            Self::Delete => "Del",
            Self::Select => "Sel",
            Self::Slice => "Slice",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

// -------------------------------------------------------------- toolbar ---

/// Something on the roll's toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollControl {
    Tool(Tool),
    /// Cycles the snap division; the chip says which one is on.
    Snap,
    ZoomOutX,
    ZoomInX,
    ZoomOutY,
    ZoomInY,
    /// Shows and hides the property lane.
    Velocity,
    /// Opens the menu of properties the lane can show. The chip says which
    /// one is on **and carries a caret**, because a small box containing the
    /// word "vel" is a read-out and nothing about it says the other five are
    /// behind it — which is how a lane that could always draw pan came to be
    /// reported as not having it. See [`lane_caption`].
    Lane,
    /// Cycles the onion skin: which other instruments show through.
    Ghost,
    /// Switches the strip down the side between the keyboard and a list of
    /// names. The chip says which one is on — see [`KeyStyle`].
    Keys,
    /// Drops the list of roots for the song's key.
    Root,
    /// Drops the scale chooser — see `canvas::scale_menu`.
    Scale,
    /// The smart-chord strip on a placed note, on or off — lit when on.
    Chords,
    /// Keeps notes in the key (lit), or lets them go out of it: the latched
    /// form of holding Alt. The rows stay shaded either way.
    Lock,
    /// The roll pages with the playhead while the song plays — lit when on
    /// (a user's report, 2026-12-07: *"a toggle to scroll the piano roll
    /// with playback ... I'd also want to turn it off when I'm editing one
    /// spot"*). Kept in the settings.
    Follow,
    /// Opens the Tools panel: the transposer, the property offset, the
    /// randomizer, and the two importers. Carries a caret for the reason the
    /// lane chip does — a small box with a word in it is a read-out, and
    /// nothing about one says a panel is behind it.
    Tools,
}

impl RollControl {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool(tool) => tool.label(),
            Self::Snap => "snap",
            Self::ZoomOutX => "-",
            Self::ZoomInX => "+",
            Self::ZoomOutY => "\u{2193}",
            Self::ZoomInY => "\u{2191}",
            Self::Velocity => "lane",
            Self::Lane => "vel",
            Self::Ghost => "skin",
            // The chip carries the view it will *give you*, like every other
            // read-out on this bar: what it says is what is on.
            Self::Keys => "keys",
            Self::Tools => "tools",
            Self::Root => "root",
            Self::Scale => "scale",
            Self::Chords => "chords",
            Self::Lock => "in key",
            Self::Follow => "follow",
        }
    }

    /// The glyph this control draws, or `None` when it draws its own value.
    ///
    /// The division is the whole rule for icons in this window: a **verb**
    /// gets a picture, because a picture of an action is quicker to find than
    /// its name; a **read-out** keeps its text, because the useful half of it
    /// is the value and no picture can say `1/16`.
    pub fn icon(self) -> Option<crate::icon::Icon> {
        use crate::icon::Icon;
        Some(match self {
            Self::Tool(Tool::Draw) => Icon::Pencil,
            Self::Tool(Tool::Paint) => Icon::Brush,
            Self::Tool(Tool::Select) => Icon::Marquee,
            Self::Tool(Tool::Delete) => Icon::Eraser,
            // The cut tool: the scissors, which is the one picture nobody
            // has to be taught.
            Self::Tool(Tool::Slice) => Icon::Cut,
            Self::ZoomOutX => Icon::Minus,
            Self::ZoomInX => Icon::Plus,
            Self::ZoomOutY => Icon::ArrowDown,
            Self::ZoomInY => Icon::ArrowUp,
            Self::Velocity => Icon::Sliders,
            // A switch with a picture: the playhead and where it goes.
            Self::Follow => Icon::Follow,
            // A slide is a *bend*: the glyph is the line that leaves one pitch
            // and arrives at another, which is what the note does.
            // Snap says its division, the lane chip says its property, and the
            // onion skin says which channel — all three are values.
            // Snap says its division, the lane chip says its property, the
            // onion skin says which channel, and the strip chip says which
            // view — all four are values.
            // The tools chip carries its own caret, for the reason the lane
            // chip does.
            // The key's two chips say the root and the scale.
            Self::Snap
            | Self::Lane
            | Self::Ghost
            | Self::Keys
            | Self::Tools
            | Self::Root
            | Self::Scale
            | Self::Chords
            | Self::Lock => return None,
        })
    }

    /// The keyboard shortcut worth writing in a tooltip, if there is one.
    /// What a hover tip says (see [`crate::tooltip`]).
    ///
    /// The shortcut is not repeated here — the renderer appends
    /// [`shortcut`](Self::shortcut) to what it draws, so the two cannot drift.
    pub fn tip(self) -> Option<&'static str> {
        Some(match self {
            Self::Tool(tool) => tool.tip(),
            Self::Snap => "What notes snap to \u{2014} click to choose, S to step",
            Self::ZoomOutX => "Zoom out in time",
            Self::ZoomInX => "Zoom in in time",
            Self::ZoomOutY => "Shorter keys \u{2014} more of the keyboard",
            Self::ZoomInY => "Taller keys \u{2014} easier to aim at",
            Self::Velocity => "Show or hide the property lane",
            Self::Lane => "Which property the lane draws",
            Self::Ghost => "Show other instruments' notes behind these",
            Self::Keys => "The strip down the side: a keyboard, or a list of names",
            Self::Tools => {
                "Quantize, strum, chop, arpeggiate and more \u{2014} and MIDI files in and out"
            }
            Self::Root => "The key's root note",
            Self::Scale => {
                "The key's scale: dims the rows outside it and fits the notes to it \u{2014} Alt draws off it"
            }
            Self::Chords => {
                "Offer chords on each note you place \u{2014} hover to hear, click to write"
            }
            Self::Lock => "Keep notes in the key, or let them go out of it",
            Self::Follow => "Scroll with the playhead while the song plays",
        })
    }

    pub fn action(self) -> Option<super::keymap::Action> {
        use super::keymap::Action;
        Some(match self {
            Self::Tool(Tool::Draw) => Action::DrawTool,
            Self::Tool(Tool::Paint) => Action::PaintTool,
            Self::Tool(Tool::Select) => Action::SelectTool,
            Self::Tool(Tool::Delete) => Action::DeleteTool,
            Self::Tool(Tool::Slice) => Action::SliceTool,
            Self::Snap => Action::RollSnap,
            Self::Lane => Action::LaneProperty,
            Self::Ghost => Action::Ghosts,
            Self::Tools => Action::ToolsPanel,
            Self::Chords => Action::SmartChords,
            Self::Lock => Action::ScaleLock,
            Self::Follow => Action::FollowPlayhead,
            Self::ZoomInX | Self::ZoomInY => Action::ZoomIn,
            Self::ZoomOutX | Self::ZoomOutY => Action::ZoomOut,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolbarLayout {
    pub items: Vec<(RollControl, Rect)>,
}

/// The controls, left to right, in the order they are used: what the mouse
/// does, then what the grid is, then how close you are looking.
/// The controls, and how wide each is.
///
/// The ones that draw an **icon** ([`RollControl::icon`]) are square: a glyph
/// in a wide button is a glyph with a gap either side of it. The ones that are
/// a *read-out* keep their text and keep the room to say it — which division
/// is which is the same one the icons themselves are chosen by.
/// No FL slide chip: a note slides by its own path now (S while drawing,
/// `docs/note-paths-plan.md`), and `A` still marks an old-style slide.
const TOOLBAR: [(RollControl, f32); 20] = [
    (RollControl::Tool(Tool::Draw), 26.0),
    (RollControl::Tool(Tool::Paint), 26.0),
    (RollControl::Tool(Tool::Select), 26.0),
    (RollControl::Tool(Tool::Delete), 26.0),
    (RollControl::Tool(Tool::Slice), 26.0),
    (RollControl::Snap, 62.0),
    (RollControl::ZoomOutX, 26.0),
    (RollControl::ZoomInX, 26.0),
    (RollControl::ZoomOutY, 26.0),
    (RollControl::ZoomInY, 26.0),
    // With the other ways of looking: where the view goes while playing.
    (RollControl::Follow, 26.0),
    (RollControl::Velocity, 26.0),
    (RollControl::Lane, 62.0),
    (RollControl::Ghost, 92.0),
    (RollControl::Keys, 40.0),
    (RollControl::Tools, 46.0),
    (RollControl::Root, 40.0),
    (RollControl::Scale, 116.0),
    (RollControl::Chords, 58.0),
    (RollControl::Lock, 56.0),
];

/// What the lane chip says: the property, and a caret because it opens a menu.
///
/// Built rather than matched so the caret cannot end up on the chip and not in
/// the shaped-label set, which would draw the chip empty.
pub fn lane_caption(property: LaneProperty) -> String {
    format!("{} \u{25be}", property.label())
}

/// What the snap chip says: the division, and a caret because it drops a list.
///
/// Built rather than matched, for the reason [`lane_caption`] is — and it
/// carries a caret for the reason the lane chip does: a control that opens
/// something has to look like one, or the list is a thing you find by
/// accident. See [`SNAP_DIVISIONS`].
pub fn snap_caption(snap: SnapDivision) -> String {
    format!("{} \u{25be}", snap.label())
}

/// What the tools chip says: the word, and a caret because it opens a panel.
///
/// Built rather than matched, for the reason [`lane_caption`] is: the caret
/// cannot end up on the chip and not in the shaped-label set, which would draw
/// the chip empty.
pub fn tools_caption() -> String {
    format!("{} \u{25be}", RollControl::Tools.label())
}

/// A little air at each end and between groups.
const TOOLBAR_PAD: f32 = 4.0;

pub fn toolbar_layout(toolbar: Rect, metrics: &Metrics) -> ToolbarLayout {
    let height = (toolbar.height - 2.0).max(0.0).min(metrics.row_height);
    let y = toolbar.y + (toolbar.height - height).max(0.0) / 2.0;

    let mut x = toolbar.x + TOOLBAR_PAD;
    let mut items = Vec::with_capacity(TOOLBAR.len());
    for (control, width) in TOOLBAR {
        // Clipped rather than dropped: a control that has run off the end of a
        // narrow panel is an empty rectangle, which hit-tests as absent and
        // draws as nothing, and the list stays the same length either way.
        items.push((
            control,
            Rect::new(x, y, width, height).intersection(&toolbar),
        ));
        x += width + TOOLBAR_PAD;
    }
    ToolbarLayout { items }
}

pub fn toolbar_hit(bar: &ToolbarLayout, x: f32, y: f32) -> Option<RollControl> {
    bar.items
        .iter()
        .find(|(_, rect)| rect.contains(x, y))
        .map(|(control, _)| *control)
}

/// The lane chip's drop-down, laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneMenu {
    /// The whole panel, for the background and for "did the click miss".
    pub frame: Rect,
    pub items: Vec<(LaneProperty, Rect)>,
}

/// A little air around the rows.
const MENU_PAD: f32 = 3.0;

/// Narrow enough to hang off a chip, wide enough for `mod x` and a tick.
const MENU_WIDTH: f32 = 84.0;

/// Drops the property menu from `chip`, kept inside `bounds`.
///
/// Pure, like every other piece of geometry here, which is what lets "it does
/// not hang out of the bottom of a short panel" be a test rather than
/// something to notice by looking at it once.
pub fn lane_menu_layout(chip: Rect, bounds: Rect, metrics: &Metrics) -> LaneMenu {
    let row = metrics.row_height.max(1.0);
    let width = MENU_WIDTH.max(chip.width).min(bounds.width);
    let height = row * LANE_PROPERTIES.len() as f32 + MENU_PAD * 2.0;
    if bounds.is_empty() || width <= 0.0 || height > bounds.height {
        // Nowhere to put it. An empty menu hit-tests as absent and draws as
        // nothing, which is better than a sliver listing two of six things.
        return LaneMenu {
            frame: Rect::ZERO,
            items: Vec::new(),
        };
    }

    // Below the chip by preference — a menu over the control it belongs to
    // hides what it is doing — and above it when there is no room below.
    let below = chip.bottom();
    let y = if below + height <= bounds.bottom() {
        below
    } else {
        (chip.y - height).max(bounds.y)
    };
    let x = chip
        .x
        .clamp(bounds.x, (bounds.right() - width).max(bounds.x));
    let frame = Rect::new(x, y, width, height).intersection(&bounds);

    let mut items = Vec::with_capacity(LANE_PROPERTIES.len());
    for (index, property) in LANE_PROPERTIES.iter().enumerate() {
        items.push((
            *property,
            Rect::new(
                frame.x + MENU_PAD,
                frame.y + MENU_PAD + row * index as f32,
                (frame.width - MENU_PAD * 2.0).max(0.0),
                row,
            ),
        ));
    }
    LaneMenu { frame, items }
}

/// Which row is under the pointer, if any.
pub fn lane_menu_hit(menu: &LaneMenu, x: f32, y: f32) -> Option<LaneProperty> {
    menu.items
        .iter()
        .find(|(_, rect)| rect.contains(x, y))
        .map(|(property, _)| *property)
}

// ------------------------------------------------------------- gestures ---

/// What the pointer is in the middle of doing.
#[derive(Debug, Clone, PartialEq)]
enum Gesture {
    None,
    /// A note has been asked for and its id is not known yet. The next
    /// [`PianoRoll::note_added`] turns this into a resize of it.
    PendingAdd {
        /// Where the note was put, which is what a *move* is measured from.
        start: Tick,
        /// Where its right edge is, which is what a *resize* measures from.
        end: Tick,
        key: u8,
        /// How long it was asked for, which is the resize's floor.
        length: Tick,
    },
    /// Dragging the selection around. `applied` is how far the drag has been
    /// committed so far, so each step can emit only the difference.
    Moving {
        applied_tick: Tick,
        applied_key: i16,
        /// Where the grabbed note started. A drag carries it from line to
        /// line keeping its offset off the grid, or onto a line when pulled
        /// there (`snapped_delta`); every other note keeps its distance.
        anchor: Tick,
        /// The limits, **measured once when the gesture started**.
        ///
        /// This is the whole of the flicker fix. These used to be recomputed
        /// from the live document on every step — and the drag is what is
        /// changing the live document, so the moment a note reached bar 1 the
        /// clamp became "cannot move at all", `wanted` snapped to zero against
        /// an `applied` of minus three bars, and the note was asked to jump
        /// three bars *forward*. Then back. At mouse-move rate.
        limits: MoveLimits,
    },
    /// Dragging a note's right edge.
    Resizing {
        applied_tick: Tick,
        /// Where the grabbed note ended: what lands on the grid.
        anchor: Tick,
        /// The shortest note in the selection **when the gesture started**.
        /// Same reason as [`Gesture::Moving`]'s limits: measured live, it
        /// shrinks as the drag shortens the note, and the clamp chases it.
        shortest: Tick,
    },
    /// Dragging a selection box.
    ///
    /// The first corner is **on the music**, in ticks and keys, not on the
    /// screen. Reported: *"selection box moves with the auto scroll when
    /// cursor goes off screen instead of the box staying where it started and
    /// going offscreen so you can actually just be expanding your selection
    /// offscreen"*. As a pixel, the corner rode along with every edge scroll
    /// and a box could never hold more than a screenful. The other corner is
    /// the pointer, a pixel held inside the grid, and `grid` is the one both
    /// were last measured against, so the box can be drawn without being
    /// handed it.
    Marquee {
        anchor: (f64, f32),
        to: (f32, f32),
        grid: Rect,
    },
    /// Painting notes across cells as the pointer crosses them.
    Painting {
        last: (Tick, u8),
        /// The row the press was on, which the stroke **stays on**: *"when
        /// dragging out the brush left and right it should be locked to the
        /// lane youre clicking in this makes it easier to draw things like
        /// hi hat patterns."* Shift, read live, lets it follow the pointer
        /// across rows as it used to.
        row: u8,
    },
    /// Drawing in the property lane.
    Lane {
        /// The notes the press caught, when it caught one that was already
        /// **selected**: the flatten gesture, which stays on them however far
        /// the pointer travels. `None` is the stroke, which takes whatever it
        /// crosses — see [`notes_in_lane_span`].
        locked: Option<Vec<NoteId>>,
        /// Where the last step was, so a stroke paints the bars it jumped
        /// over — at the height the pointer was **over each of them**, which
        /// is what makes a ramp drawn quickly come out as a ramp.
        last: (f32, f32),
        /// What was last written, so a pointer standing still asks for
        /// nothing new — the same rule the arrangement's fade drag keeps.
        applied: Vec<(NoteId, i32)>,
        /// The one note a press took, and the x it was pressed at: a drag
        /// straight up and down stays on it, and becomes a stroke only once
        /// the hand moves off sideways (board report #52).
        /// The notes are those whose bars stood level under the press — one,
        /// or a chord's bars standing on each other.
        single: Option<(Vec<NoteId>, f32)>,
        /// Shift held at the press on a selection: every note's value then,
        /// and the value the press itself was at. The drag moves them all by
        /// how far the pointer has come since, instead of flattening them (a
        /// user's report, 2026-12-07: *"make a chord hit harder without
        /// losing the balance between its notes"*).
        relative: Option<(Vec<(NoteId, i32)>, i32)>,
    },
    /// Dragging the seam between the grid and the lane. The lane's height is
    /// the window's to apply — the roll only says a drag is in progress, so a
    /// pointer that wanders over a note mid-drag does not start editing it.
    LaneResize,
    /// Rubbing notes out: the right button held down, or the Delete tool.
    ///
    /// It carries no state at all, and that is the point. Every other gesture
    /// here has to remember where it started, because it emits deltas from
    /// that origin; an erase asks the *current* document what is under the
    /// pointer and removes it, so a note already gone is simply not found
    /// again. That is what makes "held still, asks for nothing" true by
    /// construction rather than by a `last` field somebody has to maintain.
    Erasing,
    /// Drawing a note's **path** — S was pressed while the note was being
    /// drawn (`docs/note-paths-plan.md` §3). `fixed` is every point placed
    /// so far; `live` is where the pointer is, which is where the note
    /// ends.
    Pathing {
        id: NoteId,
        /// The note's start and key, measured when the path began: the
        /// gesture does not move the note, and reading them back from the
        /// document it is changing is the oscillation `Moving` warns of.
        start: Tick,
        key: u8,
        fixed: Vec<fontelle_model::PathPoint>,
        live: fontelle_model::PathPoint,
        /// What was last asked for, so a pointer standing still asks for
        /// nothing new.
        applied: (Tick, Vec<fontelle_model::PathPoint>),
    },
    /// Dragging one point of a path. `base` is the note as it was when the
    /// drag began.
    MovingPoint {
        id: NoteId,
        index: usize,
        base: Note,
        applied: (Tick, Vec<fontelle_model::PathPoint>),
    },
    /// Drawing the cut tool's line.
    ///
    /// Kept in **screen** points rather than in ticks and keys: it is a
    /// straight line across the canvas, and which notes it crosses is a
    /// question about pixels — see [`slice_cuts`]. It emits its edit on
    /// **release**, because a cut half-drawn is not a cut.
    Slicing {
        from: (f32, f32),
        to: (f32, f32),
    },
}

/// How far a move may go before it would take a note somewhere the document
/// would refuse, measured when the gesture started.
///
/// Deltas, not absolutes: a move is expressed as a delta from where the drag
/// began, so its limits have to be in the same units or the two cannot be
/// compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MoveLimits {
    /// The furthest back in time the selection may go — the negative of the
    /// earliest selected note's start, so nothing lands before the clip.
    min_tick: Tick,
    /// And the furthest down and up the keyboard, from the lowest and highest
    /// selected notes. Clamping rather than letting the document refuse
    /// matters for a *chord*: `MoveNotes` is all-or-nothing, so one note that
    /// would pass 127 stops the whole shape from moving at all.
    min_key: i16,
    max_key: i16,
}

impl MoveLimits {
    /// The limits for `selection` as the document has it now.
    fn of(selection: &[NoteId], notes: &Arena<NoteId, Note>) -> Self {
        let mut earliest = Tick::MAX;
        let mut lowest = i16::MAX;
        let mut highest = i16::MIN;
        for note in selection.iter().filter_map(|id| notes.get(*id)) {
            earliest = earliest.min(note.start);
            lowest = lowest.min(i16::from(note.key));
            highest = highest.max(i16::from(note.key));
        }
        if earliest == Tick::MAX {
            return Self::default();
        }
        Self {
            min_tick: -earliest,
            min_key: -lowest,
            max_key: (KEY_COUNT as i16 - 1) - highest,
        }
    }
}

/// The roll's own state: where it is looking, what is selected, what the mouse
/// is doing.
pub struct PianoRoll {
    pub view: RollView,
    pub tool: Tool,
    /// How tall the property lane is, in pixels. **Zero hides it**, and the
    /// grid takes the room back. Dragged by the seam above it — see
    /// [`lane_height_at`].
    pub lane_height: f32,
    /// Which property the lane is showing and editing.
    pub lane_property: LaneProperty,
    /// What the drag after drawing a note does.
    pub draw_drag: DrawDrag,
    /// Which other instruments show through behind the notes.
    pub ghosts: crate::document::GhostFilter,
    /// The song's key, when there is one and this instrument is a keyboard
    /// (a kit's rows are drums, not pitches). A note drawn, painted or
    /// dragged up and down lands on a row in it unless Alt is held.
    pub scale: Option<super::RollScale>,
    /// Where the key changes inside the clip, in its own ticks, ascending:
    /// from each tick on that key holds, and `scale` before the first (#59,
    /// a clip across a key change). Empty for a clip in one key.
    pub scale_spans: Vec<(Tick, Option<super::RollScale>)>,
    /// Whether notes keep to `scale` (`RollControl::Lock`, K). Off, they go
    /// where they are put, as with Alt held — the rows stay shaded.
    pub scale_lock: bool,
    /// The smart-chord strip on each placed note (`RollControl::Chords`, H),
    /// and how its chips are shaped — kept from strip to strip.
    pub smart_chords: bool,
    pub chord_suggest: fontelle_types::chord::Suggest,
    pub chord_extension: fontelle_types::chord::Extension,
    pub chord_voicing: fontelle_types::chord::Voicing,
    pub chord_inversion: fontelle_types::chord::Inversion,
    /// A press on empty grid with notes selected only lets go of them, even
    /// with the Draw or Paint tool — the next press draws. A preference, off
    /// by default (a user's report, 2026-12-07: *"a click on empty
    /// piano-roll space to clear the selection without also placing a
    /// note"*). Set by the window from the settings.
    pub deselect_first: bool,
    /// The note every newly drawn note is a copy of — see
    /// [`template`](Self::template).
    template: Note,
    selection: Vec<NoteId>,
    gesture: Gesture,
    /// Where the pointer was when the gesture started, in document units.
    origin: (Tick, u8),
    modifiers: Modifiers,
    /// A key the roll wants sounded, waiting to be collected.
    ///
    /// Handed over rather than played, because making a sound is the
    /// *document's* business — it owns the live path to the audio thread — and
    /// this canvas may not touch it (INVARIANT 2). Same shape as
    /// [`Timeline::take_open`](crate::canvas::Timeline::take_open).
    audition: Option<Audition>,
    /// The audition a press has *offered*, which only a release with no drag
    /// in between will take — see [`CLICK_SLOP`] and the note on
    /// [`take_audition`](PianoRoll::take_audition).
    ///
    /// At press time nobody knows yet whether this is a click or the first
    /// pixel of a drag, so the press cannot decide. This is where it waits.
    click: Option<Audition>,
    /// Where the button went down, in screen points. What the slop is measured
    /// from.
    pressed_at: (f32, f32),
    /// The phrase Ctrl+C put there, normalised so its earliest note starts at
    /// tick zero — which is what lets a paste land anywhere.
    /// The window's clipboard of notes — see [`super::NoteClipboard`].
    clipboard: super::NoteClipboard,
    /// The note this press drew, while its drag lasts: the one note the
    /// path-point key may give a path to mid-move (see
    /// [`takes_path_points`](Self::takes_path_points)).
    drawn: Option<NoteId>,
    /// Where the pointer last was over the grid, unsnapped — where S puts a
    /// point, since a key press carries no position of its own.
    pointer: (Tick, u8),
    /// The song's meter as this clip sees it: what every snap, step and
    /// copy here is measured in — a bar as long as the signature it is in,
    /// a beat that signature's beat. Set by the window whenever the clip or
    /// the meter changes ([`set_meter`](Self::set_meter)).
    meter: super::MeterView,
}

/// How far the pointer may wander between press and release and still have
/// been a click, in screen points.
///
/// A press is never perfectly still. Nought would mean clicking a note to hear
/// it worked about half the time, which is worse than it never working; a
/// large number would mean a short drag was silently a click. Three points is
/// about a hand's worth of jitter and well under one grid row.
pub const CLICK_SLOP: f32 = 3.0;

/// How close, in screen points, a dragged note's own start has to come to a
/// grid line to be pulled onto it — see `snapped_delta`.
pub const PULL_IN_PX: f32 = 6.0;

impl PianoRoll {
    pub fn new(view: RollView) -> Self {
        Self {
            view,
            tool: Tool::Draw,
            lane_height: DEFAULT_LANE_HEIGHT,
            lane_property: LaneProperty::Velocity,
            draw_drag: DrawDrag::default(),
            ghosts: crate::document::GhostFilter::Off,
            scale: None,
            scale_spans: Vec::new(),
            scale_lock: true,
            smart_chords: false,
            chord_suggest: Default::default(),
            chord_extension: Default::default(),
            chord_voicing: Default::default(),
            chord_inversion: Default::default(),
            deselect_first: false,
            template: BLANK_TEMPLATE,
            selection: Vec::new(),
            gesture: Gesture::None,
            origin: (0, 0),
            modifiers: Modifiers::default(),
            audition: None,
            click: None,
            pressed_at: (0.0, 0.0),
            clipboard: super::NoteClipboard::new(),
            drawn: None,
            pointer: (0, 0),
            meter: super::MeterView::default(),
        }
    }

    /// Tells the roll the song's meter as its clip sees it.
    pub fn set_meter(&mut self, meter: super::MeterView) {
        self.meter = meter;
    }

    pub fn meter(&self) -> &super::MeterView {
        &self.meter
    }

    pub fn selection(&self) -> &[NoteId] {
        &self.selection
    }

    /// `key` fitted to the scale, unless there is none or Alt is held —
    /// Alt frees the pitch the way it frees the time (§16.5).
    /// Whether a note keeps to the scale now: the lock on, and Alt not held.
    pub fn keeps_to_scale(&self) -> bool {
        self.scale_lock && !self.modifiers.alt
    }

    /// The key at `tick` in the clip: the last change at or before it, else
    /// `scale`.
    pub fn scale_at(&self, tick: Tick) -> Option<super::RollScale> {
        self.scale_spans
            .iter()
            .rev()
            .find(|(at, _)| *at <= tick)
            .map_or(self.scale, |(_, scale)| *scale)
    }

    /// `key` fitted to the key at `tick`, while notes keep to it.
    fn scaled_key(&self, key: u8, tick: Tick) -> u8 {
        match self.scale_at(tick) {
            Some(scale) if self.keeps_to_scale() => fontelle_types::fit_to_scale(key, scale.mask),
            _ => key,
        }
    }

    /// A key the roll wants sounded, once.
    ///
    /// **A bare click on an existing note, and nothing else.** Reported from
    /// using the window: *"i dont like that every time i edit a note whatsoever
    /// it plays... only if i click it in place with no drag or anything like
    /// that to make it clear im just trying to click it to hear it thats when
    /// it should play. not even on placing the note down either."*
    ///
    /// So drawing a note is silent, painting a run of them is silent, moving
    /// one is silent, and resizing one is silent — because all four of those
    /// are *editing*, and editing over a rolling transport used to mean
    /// hearing a wrong note every time your hand moved. Only the click that
    /// asks a note what it is gets an answer, and it gets it on the way **up**:
    /// see [`CLICK_SLOP`].
    pub fn take_audition(&mut self) -> Option<Audition> {
        self.audition.take()
    }

    /// The note the next drawn note is a copy of.
    ///
    /// **This is FL Studio's "the new note is the last note".** Draw a long
    /// quiet note and the next one you draw is long and quiet; click a short
    /// loud one and the next one is short and loud. It carries every property
    /// `Note` has — pan and the two free modulation values included — because
    /// the alternative is setting them again on every note of a phrase.
    ///
    /// `start` and `key` are ignored: those come from where you pressed.
    pub fn template(&self) -> Note {
        self.template.clone()
    }

    /// Replaces the template outright. For a host restoring a session, and for
    /// the tests.
    pub fn set_template(&mut self, note: Note) {
        self.template = Note {
            slide: false,
            ..note
        };
    }

    /// Takes `id`'s properties as the template, if it is still there.
    ///
    /// Called wherever a note becomes "the note you last touched": clicking
    /// one, and letting go of a drag that drew or resized one.
    fn adopt(&mut self, notes: &Arena<NoteId, Note>, id: NoteId) {
        if let Some(note) = notes.get(id) {
            // Everything but an FL slide flag: a note drawn after clicking
            // an old triangle is an ordinary note. *"triangle notes should
            // not exist"* — the ones a song already has keep playing, and
            // nothing in the roll makes another.
            self.template = Note {
                slide: false,
                ..note.clone()
            };
        }
    }

    /// [`adopt`](Self::adopt) for whatever the selection starts with.
    fn adopt_selected(&mut self, notes: &Arena<NoteId, Note>) {
        if let Some(id) = self.selection.first().copied() {
            self.adopt(notes, id);
        }
    }

    /// How long a newly drawn note is: the template's length — or, when
    /// the template slides, its **first hold**. A sliding note's length is
    /// the whole of its slides, and a note drawn after one that copied it
    /// would hold for the last one's whole melody before its own slide
    /// could begin.
    fn template_length(&self) -> Tick {
        self.template
            .path
            .first()
            .map_or(self.template.length, |point| point.at)
            .max(1)
    }

    /// The note a press on empty grid asks for.
    fn drawn_note(&self, start: Tick, key: u8, length: Tick) -> Note {
        Note {
            start,
            length: length.max(1),
            key,
            // The template is the last note clicked, and its shape is not a
            // property to copy: a note drawn after selecting a slide starts
            // plain, and the S-gesture gives it its own.
            path: Vec::new(),
            ..self.template.clone()
        }
    }

    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// The selection box being dragged, for drawing. `None` when there is not
    /// one.
    pub fn marquee(&self) -> Option<Rect> {
        match self.gesture {
            Gesture::Marquee { anchor, to, grid } => {
                Some(box_between(roll_pixel(&self.view, grid, anchor), to))
            }
            _ => None,
        }
    }

    pub fn select_all(&mut self, notes: &Arena<NoteId, Note>) {
        self.selection = notes.keys().collect();
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    pub fn select(&mut self, ids: Vec<NoteId>) {
        self.selection = ids;
    }

    /// The snap in force *right now* — `None` while Alt is held (§16.5).
    fn live_snap(&self) -> SnapDivision {
        if self.modifiers.alt {
            SnapDivision::None
        } else {
            self.view.snap
        }
    }

    /// `Ctrl+A`'s counterpart: what `Delete` should do.
    /// One step of an erase: whatever `hit` found, gone.
    ///
    /// Shared by the press and the drag so that "what the right button
    /// deletes" is written once. Empty when there is nothing under the
    /// pointer, which is also what makes a stationary erase over a note it
    /// has already removed ask for nothing.
    fn erase_at(&mut self, hit: RollHit) -> Vec<RollEdit> {
        match hit {
            RollHit::Note(id, _) => {
                self.selection.retain(|s| *s != id);
                vec![RollEdit::Remove(vec![id])]
            }
            _ => Vec::new(),
        }
    }

    pub fn delete_selection(&mut self) -> Vec<RollEdit> {
        if self.selection.is_empty() {
            // Not an empty removal — that would still be a history entry, and
            // an undo that puts nothing back is worse than a key that did
            // nothing.
            return Vec::new();
        }
        vec![RollEdit::Remove(std::mem::take(&mut self.selection))]
    }

    /// Tells the roll the id of the note its last [`press`](Self::press) asked
    /// for, turning the press into a draw-and-size gesture.
    ///
    /// Called by the host right after it applies a [`RollEdit::Add`]. A press
    /// that produced no note leaves no pending add, so a stale one cannot
    /// capture the next note drawn somewhere else.
    pub fn note_added(&mut self, id: NoteId) {
        let Gesture::PendingAdd {
            start,
            end,
            key,
            length,
        } = self.gesture
        else {
            return;
        };
        self.selection = vec![id];
        self.drawn = Some(id);
        // Everything either gesture needs comes out of the pending add rather
        // than out of the document. The host has applied the edit by now, so
        // it *could* be looked up — but reading a gesture's limits back out of
        // the thing the gesture is changing is the "measure it live" mistake
        // that made the drag oscillate, and it is no less a mistake for being
        // only the first read.
        match self.draw_drag {
            DrawDrag::Move => {
                self.gesture = Gesture::Moving {
                    applied_tick: 0,
                    applied_key: 0,
                    anchor: start,
                    limits: MoveLimits {
                        min_tick: -start,
                        min_key: -i16::from(key),
                        max_key: (KEY_COUNT as i16 - 1) - i16::from(key),
                    },
                };
            }
            DrawDrag::Resize => {
                self.origin = (end, key);
                self.gesture = Gesture::Resizing {
                    applied_tick: 0,
                    anchor: end,
                    shortest: length,
                };
            }
        }
    }

    /// Whether a press of the path-point key would do something now: a note
    /// is being drawn (or a lone note's end dragged), or a path is being
    /// drawn.
    ///
    /// Not while an existing note is being *moved*: a point there would be
    /// a surprise, and its end is where a path is drawn on.
    pub fn takes_path_points(&self) -> bool {
        match &self.gesture {
            Gesture::Pathing { .. } => true,
            // The end of a path is its last point, so grabbing a drawn
            // note's end back out is a point drag: S carries on from it.
            Gesture::MovingPoint { index, base, .. } => {
                index + 1 == base.path.len() && base.path[*index].at >= base.length
            }
            Gesture::Resizing { .. } => self.selection.len() == 1,
            Gesture::Moving { .. } => {
                self.drawn.is_some() && self.selection.as_slice() == [self.drawn.unwrap()]
            }
            _ => false,
        }
    }

    /// **S** while drawing a note: fixes a point of its path where the
    /// pointer is (`docs/note-paths-plan.md` §3).
    ///
    /// The first press holds the note flat to its end — or to the pointer,
    /// when that is further on — and from there the pointer leads: moved
    /// along the row it holds, moved to another row it slides. Each press
    /// after fixes the point the pointer is at.
    pub fn path_point(&mut self, notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
        if !self.takes_path_points() {
            return Vec::new();
        }
        if let Gesture::Pathing {
            id,
            start,
            key,
            mut fixed,
            live,
            applied,
        } = self.gesture.clone()
        {
            if fixed.last() != Some(&live) {
                fixed.push(live);
            }
            self.gesture = Gesture::Pathing {
                id,
                start,
                key,
                fixed,
                live,
                applied,
            };
            return Vec::new();
        }
        // The end point of a path, dragged: it is fixed where the drag has
        // taken it, and the pointer leads on from there.
        if let Gesture::MovingPoint {
            id, base, applied, ..
        } = self.gesture.clone()
        {
            let fixed = applied.1.clone();
            let live = fixed.last().copied().unwrap_or(fontelle_model::PathPoint {
                at: applied.0,
                offset: 0,
            });
            return self.path_step(id, base.start, base.key, fixed, live, applied);
        }
        let Some(&id) = self.selection.first() else {
            return Vec::new();
        };
        let Some(note) = notes.get(id) else {
            return Vec::new();
        };
        let snapped = self.meter.snap(self.pointer.0, self.live_snap()) - note.start;
        let end = snapped.max(note.length);
        // A note that already has a path is drawn *on*: its points up to its
        // end stay, and the end becomes the next one.
        let mut fixed: Vec<fontelle_model::PathPoint> = note
            .path
            .iter()
            .copied()
            .filter(|point| point.at < note.length)
            .collect();
        let held = note.pitch_at(note.length).round() as i8;
        let live = fontelle_model::PathPoint {
            at: end,
            offset: held,
        };
        fixed.push(live);
        let applied = (note.length, note.path.clone());
        self.path_step(id, note.start, note.key, fixed, live, applied)
    }

    /// **Backspace** while drawing a path: takes the last point back, and
    /// the line runs from the one before it to the pointer again.
    pub fn path_point_back(&mut self, notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
        let _ = notes;
        let Gesture::Pathing {
            id,
            start,
            key,
            mut fixed,
            live,
            applied,
        } = self.gesture.clone()
        else {
            return Vec::new();
        };
        if fixed.pop().is_none() {
            return Vec::new();
        }
        self.path_step(id, start, key, fixed, live, applied)
    }

    /// The second press of a double-click on the grid: on a point of a
    /// path, takes it out; on a note anywhere else, puts a point there — a
    /// flat one, on the line, which a drag then makes a slide.
    pub fn double_press(
        &mut self,
        x: f32,
        y: f32,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        // The first press of the pair began a gesture; a double-click is its
        // own thing, and a drag after it must not carry on with that one.
        self.gesture = Gesture::None;
        self.click = None;
        let RollHit::Note(id, part) = hit_test(&self.view, grid, notes, x, y) else {
            return Vec::new();
        };
        let Some(note) = notes.get(id) else {
            return Vec::new();
        };
        self.selection = vec![id];
        let mut path = note.path.clone();
        match part {
            NotePart::Point(index) => {
                path.remove(index);
            }
            _ => {
                let tick = x_to_tick(&self.view, grid, x);
                let at = self.meter.snap(tick, self.live_snap()) - note.start;
                if at <= 0 || at >= note.length || path.iter().any(|p| p.at == at) {
                    return Vec::new();
                }
                let offset = note.pitch_at(at).round() as i8;
                let index = path.partition_point(|p| p.at < at);
                path.insert(index, fontelle_model::PathPoint { at, offset });
            }
        }
        vec![RollEdit::Shape {
            id,
            length: note.length,
            path,
        }]
    }

    /// Where the pointer puts the live end of a path: snapped in time, never
    /// before the last point placed, and on the row it is over (fitted to
    /// the scale like any drawn note).
    fn live_point(
        &self,
        start: Tick,
        key: u8,
        fixed: &[fontelle_model::PathPoint],
    ) -> fontelle_model::PathPoint {
        let earliest = fixed.last().map_or(1, |point| point.at);
        let at = (self.meter.snap(self.pointer.0, self.live_snap()) - start).max(earliest);
        fontelle_model::PathPoint {
            at,
            offset: self.offset_of(self.pointer.1, key, start),
        }
    }

    /// How far the row `row` is from `key`, fitted to the scale.
    fn offset_of(&self, row: u8, key: u8, start: Tick) -> i8 {
        (i16::from(self.scaled_key(row, start)) - i16::from(key)).clamp(-128, 127) as i8
    }

    /// One step of [`Gesture::Pathing`]: the shape `fixed` and `live` make,
    /// asked for if it is not what was last asked for.
    fn path_step(
        &mut self,
        id: NoteId,
        start: Tick,
        key: u8,
        fixed: Vec<fontelle_model::PathPoint>,
        live: fontelle_model::PathPoint,
        applied: (Tick, Vec<fontelle_model::PathPoint>),
    ) -> Vec<RollEdit> {
        let shape = drawn_shape(&fixed, live);
        let edits = if shape == applied {
            Vec::new()
        } else {
            vec![RollEdit::Shape {
                id,
                length: shape.0,
                path: shape.1.clone(),
            }]
        };
        self.gesture = Gesture::Pathing {
            id,
            start,
            key,
            fixed,
            live,
            applied: shape,
        };
        edits
    }

    /// The ids of notes the host created for a [`RollEdit::Insert`], so a
    /// pasted phrase arrives selected and can be dragged straight away.
    pub fn notes_inserted(&mut self, ids: Vec<NoteId>) {
        if !ids.is_empty() {
            self.selection = ids;
        }
    }

    pub fn press(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        let hit = hit_test(&self.view, grid, notes, x, y);

        // Right-click deletes in any tool (§16.5), and **keeps deleting for as
        // long as the button is down** — see [`Gesture::Erasing`]. Starting
        // the gesture on empty grid matters as much as starting it on a note:
        // a sweep across a sparse bar begins wherever the pointer happened to
        // be, and leaving `self.gesture` at whatever the *previous* gesture
        // left behind is how a right press used to carry on marqueeing.
        // Every press starts with no click offered and a fresh origin for the
        // slop to be measured from. Only the one branch below that lands on an
        // existing note offers one.
        self.click = None;
        self.pressed_at = (x, y);
        self.drawn = None;
        self.pointer = (
            x_to_tick(&self.view, grid, x),
            y_to_key(&self.view, grid, y),
        );

        if button == MouseButton::Right || self.tool == Tool::Delete {
            self.gesture = Gesture::Erasing;
            return self.erase_at(hit);
        }

        // The cut tool draws a line, and it draws it over **anything** — notes
        // included, which is the point. It is the one tool whose press does
        // not care what is under it.
        if self.tool == Tool::Slice {
            self.gesture = Gesture::Slicing {
                from: (x, y),
                to: (x, y),
            };
            return Vec::new();
        }

        match hit {
            RollHit::Note(id, part) => {
                // Pressing a note that is already part of the selection keeps
                // it — otherwise dragging a chord would collapse it to
                // whichever note you happened to grab.
                if !self.selection.contains(&id) {
                    self.selection = vec![id];
                }
                // The note you just clicked is the one the next one copies —
                // and, *if this turns out to be a click rather than a drag*,
                // the one you hear, so clicking a note tells you what it is
                // without having to play the song to find out. The release
                // decides which of the two it was.
                self.adopt(notes, id);
                self.click = notes.get(id).map(|note| Audition {
                    key: note.key,
                    ticks: note.length,
                });
                self.origin = (
                    x_to_tick(&self.view, grid, x),
                    y_to_key(&self.view, grid, y),
                );
                self.gesture = match part {
                    NotePart::Point(index) => match notes.get(id) {
                        Some(note) => Gesture::MovingPoint {
                            id,
                            index,
                            base: note.clone(),
                            applied: (note.length, note.path.clone()),
                        },
                        None => Gesture::None,
                    },
                    NotePart::RightEdge => Gesture::Resizing {
                        applied_tick: 0,
                        anchor: notes.get(id).map_or(self.origin.0, |n| n.start + n.length),
                        shortest: self.shortest_selected(notes),
                    },
                    _ => Gesture::Moving {
                        applied_tick: 0,
                        applied_key: 0,
                        anchor: notes.get(id).map_or(self.origin.0, |n| n.start),
                        limits: MoveLimits::of(&self.selection, notes),
                    },
                };
                Vec::new()
            }
            RollHit::Empty { tick, key } => {
                let had_selection = !self.selection.is_empty();
                self.selection.clear();
                // Ctrl on empty grid is a marquee whatever the tool, which is
                // the FL habit; the Select tool does it without one.
                if self.tool == Tool::Select || self.modifiers.ctrl {
                    self.gesture = Gesture::Marquee {
                        anchor: roll_point(&self.view, grid, x, y),
                        to: (x, y),
                        grid,
                    };
                    return Vec::new();
                }
                if !matches!(self.tool, Tool::Draw | Tool::Paint)
                    || (self.deselect_first && had_selection)
                {
                    self.gesture = Gesture::None;
                    return Vec::new();
                }
                let snap = self.live_snap();
                let start = self.meter.snap(tick, snap);
                let key = self.scaled_key(key, start);
                let note = self.drawn_note(start, key, self.template_length());
                // Where the pointer *pressed*, not where the note landed: a
                // move is a delta from the press, and measuring it from the
                // snapped start would jump the note by up to half a step the
                // moment the drag began. (The key is the note's: with a scale
                // on the drag is fitted from the row the note is on.)
                self.origin = (tick, key);
                self.gesture = if self.tool == Tool::Paint {
                    Gesture::Painting {
                        last: (start, key),
                        row: key,
                    }
                } else {
                    Gesture::PendingAdd {
                        start,
                        end: start + note.length,
                        key,
                        length: note.length,
                    }
                };
                // Silent: *"not even on placing the note down either should
                // it play the sound."*
                vec![RollEdit::Add { note }]
            }
            RollHit::Outside => {
                self.gesture = Gesture::None;
                Vec::new()
            }
        }
    }

    pub fn drag(
        &mut self,
        x: f32,
        y: f32,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        // **Before anything else.** A drag that has wandered off the grid —
        // onto the keyboard reaching for bar 1, onto the ruler reaching for a
        // higher note — means the nearest cell inside it, not a negative tick
        // flattened to zero and a row count that runs the key up to 127. See
        // [`clamp_to_grid`], and [`edge_scroll`] for the other half.
        // The **unclamped** pointer, kept for the erase alone. Clamping is
        // right for a move — a drag that strays onto the keyboard still means
        // the nearest cell — and wrong for a rub-out, where it would delete
        // whatever happens to sit at the edge you slid past on your way off
        // the canvas. An erase off the grid must find nothing.
        let (raw_x, raw_y) = (x, y);
        // A press that has travelled is a drag, and a drag is editing: the
        // click it offered is off. Measured from where the button went down and
        // in screen points, because that is what "i didn't move the mouse"
        // means — a tick-or-row test would call a whole cell's worth of travel
        // stationary on a zoomed-out grid.
        if self.click.is_some()
            && ((raw_x - self.pressed_at.0).abs() > CLICK_SLOP
                || (raw_y - self.pressed_at.1).abs() > CLICK_SLOP)
        {
            self.click = None;
        }
        let (x, y) = clamp_to_grid(grid, x, y);
        let tick = x_to_tick(&self.view, grid, x);
        let key = y_to_key(&self.view, grid, y);
        self.pointer = (tick, key);

        match self.gesture.clone() {
            Gesture::Pathing {
                id,
                start,
                key: note_key,
                fixed,
                applied,
                ..
            } => {
                let live = self.live_point(start, note_key, &fixed);
                self.path_step(id, start, note_key, fixed, live, applied)
            }

            Gesture::MovingPoint {
                id,
                index,
                base,
                applied,
            } => {
                let Some(point) = base.path.get(index) else {
                    return Vec::new();
                };
                // Between its neighbours in time, never past them: the
                // points are in time order and a drag must not reorder them.
                let earliest = index
                    .checked_sub(1)
                    .and_then(|i| base.path.get(i))
                    .map_or(0, |p| p.at);
                let latest = base.path.get(index + 1).map_or(Tick::MAX, |p| p.at);
                let snapped = self.meter.snap(tick, self.live_snap()) - base.start;
                let at = snapped.clamp(earliest, latest);
                let offset = self.offset_of(key, base.key, base.start);
                let mut path = base.path.clone();
                path[index] = fontelle_model::PathPoint { at, offset };
                // A point on the note's end is the end: dragging it on
                // carries the note's length with it.
                let length = if point.at >= base.length {
                    at.max(1)
                } else {
                    base.length
                };
                if (length, &path) == (applied.0, &applied.1) {
                    return Vec::new();
                }
                self.gesture = Gesture::MovingPoint {
                    id,
                    index,
                    base,
                    applied: (length, path.clone()),
                };
                vec![RollEdit::Shape { id, length, path }]
            }

            Gesture::None
            | Gesture::PendingAdd { .. }
            | Gesture::Lane { .. }
            | Gesture::LaneResize => Vec::new(),

            Gesture::Erasing => self.erase_at(hit_test(&self.view, grid, notes, raw_x, raw_y)),

            // The clamped pointer: held off the edge, the box ends at the
            // edge while the view scrolls the music in under it.
            Gesture::Marquee { anchor, .. } => {
                self.gesture = Gesture::Marquee {
                    anchor,
                    to: (x, y),
                    grid,
                };
                Vec::new()
            }

            // The **unclamped** pointer, like the erase: a stroke that runs
            // off the top of the grid on its way past a chord should still
            // have crossed it, and clamping would bend the line.
            Gesture::Slicing { from, .. } => {
                self.gesture = Gesture::Slicing {
                    from,
                    to: (raw_x, raw_y),
                };
                Vec::new()
            }

            Gesture::Painting { last, row } => {
                let snap = self.live_snap();
                let start = self.meter.snap(tick, snap);
                // On the press's row unless Shift is held **now** — live, so
                // a stroke can step off the row for a fill and come back.
                let key = if self.modifiers.shift {
                    self.scaled_key(key, start)
                } else {
                    row
                };
                if (start, key) == last {
                    return Vec::new();
                }
                // One note per cell crossed, and never on top of one that is
                // already there — painting over an existing note in FL leaves
                // one note, not a stack of them.
                self.gesture = Gesture::Painting {
                    last: (start, key),
                    row,
                };
                if note_covers(notes, start, key) {
                    return Vec::new();
                }
                vec![RollEdit::Add {
                    note: self.drawn_note(start, key, self.template_length()),
                }]
            }

            Gesture::Moving {
                applied_tick,
                applied_key,
                anchor,
                limits,
            } => {
                if self.selection.is_empty() {
                    return Vec::new();
                }
                // Snap the distance, keeping the note's feel; pulled close to
                // a line it lands on it — see `snapped_delta`.
                let mut wanted_tick = self.snapped_delta(tick, anchor, limits);
                let mut wanted_key = (i16::from(self.scaled_key(key, tick))
                    - i16::from(self.origin.1))
                .clamp(limits.min_key, limits.max_key);

                // §16.5: Shift constrains to whichever axis the drag is mostly
                // along, measured in pixels so it is the axis it *looks* like.
                if self.modifiers.shift {
                    let dx = (wanted_tick as f32 * self.view.pixels_per_tick).abs();
                    let dy = (f32::from(wanted_key) * self.view.key_height).abs();
                    if dx >= dy {
                        wanted_key = 0;
                    } else {
                        wanted_tick = 0;
                    }
                }

                let d_tick = wanted_tick - applied_tick;
                let d_key = wanted_key - applied_key;
                if d_tick == 0 && d_key == 0 {
                    // No zero-delta edits: a sub-step mouse move is not a
                    // history entry, and it is not a timeline recompile either.
                    return Vec::new();
                }
                self.gesture = Gesture::Moving {
                    applied_tick: wanted_tick,
                    applied_key: wanted_key,
                    anchor,
                    limits,
                };
                vec![RollEdit::Move {
                    ids: self.selection.clone(),
                    tick_delta: d_tick,
                    key_delta: d_key,
                }]
            }

            Gesture::Resizing {
                applied_tick,
                anchor,
                shortest,
            } => {
                if self.selection.is_empty() {
                    return Vec::new();
                }
                // The grabbed note's end lands on a line of the grid — of the
                // bar it is in, however long that bar is.
                let snap = self.live_snap();
                let raw = tick - self.origin.0;
                let wanted = if super::grid_step(snap).is_some() {
                    self.meter.snap(anchor + raw, snap) - anchor
                } else {
                    raw
                };
                let from = self.meter.line_at_or_before(anchor, snap);
                let unit = if super::grid_step(snap).is_some() {
                    self.meter.next(from, snap) - from
                } else {
                    0
                };
                // Never past nothing: the shortest a note may become is one
                // snap unit, or one tick with snap off. Measured against the
                // length the note had **when the drag started** — see
                // `Gesture::Resizing`.
                let wanted = wanted.max(-(shortest - unit.max(1)).max(0));
                let delta = wanted - applied_tick;
                if delta == 0 {
                    return Vec::new();
                }
                self.gesture = Gesture::Resizing {
                    applied_tick: wanted,
                    anchor,
                    shortest,
                };
                vec![RollEdit::Resize {
                    ids: self.selection.clone(),
                    tick_delta: delta,
                }]
            }
        }
    }

    /// Ends the gesture. The caller breaks the history gesture on the same
    /// event, which is what makes one drag one undo entry.
    pub fn release(&mut self) {
        self.gesture = Gesture::None;
        self.drawn = None;
        // No `release_over`, so nothing can vouch for where the button came
        // up. An unclaimed offer is dropped rather than sounded.
        self.click = None;
    }

    /// [`release`](Self::release), knowing where the button came up — which a
    /// marquee needs, because that is the moment it decides what it caught.
    /// Ends the gesture, and hands back whatever it produced on the way out.
    ///
    /// Most gestures emit as they go and return nothing here. The **cut tool**
    /// is the exception and the reason this returns anything at all: a line
    /// half-drawn is not a cut, so the whole edit lands on release.
    pub fn release_over(
        &mut self,
        x: f32,
        y: f32,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        let mut edits = Vec::new();
        match self.gesture {
            Gesture::Marquee { anchor, .. } => {
                // What was drawn is what is caught: the corner where the music
                // has scrolled it to, which may be far off the screen, and the
                // pointer clamped to the grid as every drag of it was.
                let from = roll_pixel(&self.view, grid, anchor);
                let box_ = box_between(from, clamp_to_grid(grid, x, y));
                self.selection = notes_in(&self.view, grid, notes, box_);
            }
            Gesture::Slicing { from, to } => {
                let cuts = slice_cuts_snapped(
                    &self.view,
                    grid,
                    notes,
                    from,
                    to,
                    self.view.snap,
                    self.meter(),
                );
                if !cuts.is_empty() {
                    edits.push(RollEdit::Slice { cuts });
                }
            }
            _ => {}
        }
        self.gesture = Gesture::None;
        self.drawn = None;
        // The click, if it survived the drag: this is the *only* place the
        // roll ever asks for a sound. See [`take_audition`](Self::take_audition).
        if let Some(click) = self.click.take() {
            self.audition = Some(click);
        }
        // Whatever the gesture just left selected is the note the next one is
        // a copy of — which is what makes drawing a note to length change the
        // length of the *next* note too, the way FL Studio does.
        self.adopt_selected(notes);
        edits
    }

    /// The cut tool's line while it is being drawn, in screen points.
    ///
    /// The renderer draws it: a tool whose gesture leaves no mark is one you
    /// have to aim blind, which on a grid where rows are fourteen pixels apart
    /// is a guess.
    pub fn slice_stroke(&self) -> Option<((f32, f32), (f32, f32))> {
        match self.gesture {
            Gesture::Slicing { from, to } => Some((from, to)),
            _ => None,
        }
    }

    /// Whether the gesture in progress paints something the document does not
    /// know about — so the window has to ask for a frame on its own account.
    ///
    /// Reported from using the window: *"the cut tool's visuals are often
    /// totally invisible for me? still works though."* Both halves of that
    /// were one bug. A drag dirties the panel when it produces an edit, and a
    /// marquee was special-cased on top of that; a **slice** does neither
    /// until the button comes up, so nothing repainted and the line was drawn
    /// into a frame nobody asked for. The "often" is the tell — with the
    /// transport rolling the playhead repaints anyway and the line appears.
    ///
    /// One predicate rather than a list of gestures at each call site,
    /// because a list is exactly what went stale when the cut tool arrived.
    pub fn draws_overlay(&self) -> bool {
        matches!(
            self.gesture,
            Gesture::Marquee { .. } | Gesture::Slicing { .. }
        )
    }

    /// Whether a drag in progress is the lane's seam being moved.
    pub fn is_resizing_lane(&self) -> bool {
        matches!(self.gesture, Gesture::LaneResize)
    }

    /// Starts a drag of the seam above the lane.
    pub fn press_lane_grip(&mut self) {
        self.gesture = Gesture::LaneResize;
    }

    // ------------------------------------------------------ property lane ---

    /// Pressing in the property lane — the first point of a **stroke**.
    ///
    /// > *"make the piano rolls velocity controls less like a slider you drag
    /// > up and down and more like fls where youre kind of drawing it and the
    /// > notes at the same part your mouse is at horizontally just match where
    /// > youre clicking while youre clicking."*
    ///
    /// So the lane is a canvas rather than a column of little faders, and
    /// there are exactly two things a press can mean:
    ///
    /// - On a bar that is **already selected**, it is the old gesture: the
    ///   whole selection takes the value and keeps taking it, which is what
    ///   flattens a chord in one movement and is the only way to aim a stroke
    ///   at chosen notes rather than at everything the brush passes.
    /// - Anywhere else it is a **stroke**: this column now, and whatever the
    ///   drag crosses after it.
    ///
    /// A press on empty lane starts a stroke too rather than nothing — a rest
    /// in the middle of a phrase is a gap in the stroke, not the end of one.
    pub fn press_lane(
        &mut self,
        x: f32,
        y: f32,
        lane: Rect,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        let under = notes_in_lane_span(&self.view, grid, notes, x, x);
        let selected = under.iter().any(|id| self.selection.contains(id));
        let locked = selected.then(|| self.selection.clone());
        // Under the pointer with nothing selected there: the bar whose top
        // is nearest the pointer — not every bar in the column, which made
        // two overlapping notes impossible to set apart (board report #52:
        // *"will often just switch to editing that value of the other
        // overlapping note instead especially if its bigger"*). Bars standing
        // level with it come too: a chord's, drawn on top of each other, is
        // still the whole chord.
        let single = match &locked {
            Some(_) => None,
            None => {
                let near: Vec<(NoteId, f32)> = under
                    .iter()
                    .copied()
                    .filter_map(|id| {
                        let note = notes.get(id)?;
                        let value = self.lane_property.of(note);
                        let top = lane_y_of_value(self.lane_property, lane, value);
                        Some((id, (top - y).abs()))
                    })
                    .collect();
                let best = near.iter().map(|(_, d)| *d).fold(f32::INFINITY, f32::min);
                let ids: Vec<NoteId> = near
                    .into_iter()
                    .filter(|(_, d)| *d <= best + LEVEL_BARS_PX)
                    .map(|(id, _)| id)
                    .collect();
                (!ids.is_empty()).then_some((ids, x))
            }
        };
        let ids = match (&locked, &single) {
            (Some(selection), _) => selection.clone(),
            // What the press starts on becomes the selection, the way a press
            // on the grid does: the bar you just set is the one the next
            // Ctrl+C or nudge is about. **Only when it started on something**
            // — a stroke that begins in a rest is still a stroke.
            (None, Some((ids, _))) => {
                self.selection = ids.clone();
                ids.clone()
            }
            (None, None) => Vec::new(),
        };
        let value = lane_value_of_y(self.lane_property, lane, y);
        // Shift on a selection: nothing moves until the pointer does, and
        // then everything by the same amount.
        if self.modifiers.shift && locked.is_some() {
            let property = self.lane_property;
            let base: Vec<(NoteId, i32)> = ids
                .iter()
                .filter_map(|id| notes.get(*id).map(|n| (*id, property.of(n))))
                .collect();
            self.gesture = Gesture::Lane {
                locked,
                last: (x, y),
                applied: base.clone(),
                single: None,
                relative: Some((base, value)),
            };
            return Vec::new();
        }
        let wanted: Vec<(NoteId, i32)> = ids.into_iter().map(|id| (id, value)).collect();
        self.gesture = Gesture::Lane {
            locked,
            last: (x, y),
            // What the press wrote, so the first mouse-move — which lands on
            // the same pixel more often than not — asks for nothing again.
            applied: wanted.clone(),
            single,
            relative: None,
        };
        self.lane_edits(wanted)
    }

    /// One step of the stroke.
    ///
    /// Every bar between the last report and this one, each set to the height
    /// the pointer was **over it** rather than to where the pointer ended up:
    /// a mouse reports about a hundred times a second and a hand crosses
    /// several bars in less than that, so writing one value over the whole
    /// segment would flatten exactly the ramp somebody was drawing.
    ///
    /// Locked to the selection when the press caught one — see
    /// [`press_lane`](Self::press_lane).
    pub fn drag_lane(
        &mut self,
        x: f32,
        y: f32,
        lane: Rect,
        grid: Rect,
        notes: &Arena<NoteId, Note>,
    ) -> Vec<RollEdit> {
        let Gesture::Lane {
            locked,
            last,
            applied,
            single,
            relative,
        } = &self.gesture
        else {
            return Vec::new();
        };
        let (locked, mut last, applied) = (locked.clone(), *last, applied.clone());
        let property = self.lane_property;
        if let Some((base, from)) = relative.clone() {
            let (min, max) = property.range();
            let by = lane_value_of_y(property, lane, y) - from;
            let wanted: Vec<(NoteId, i32)> = base
                .iter()
                .map(|(id, was)| (*id, (was + by).clamp(min, max)))
                .collect();
            let repeat = wanted == applied;
            self.gesture = Gesture::Lane {
                locked,
                last: (x, y),
                applied: wanted.clone(),
                single: None,
                relative: Some((base, from)),
            };
            if repeat {
                return Vec::new();
            }
            return self.lane_edits(wanted);
        }
        // Off sideways, past the brush: the press's one note lets go and the
        // stroke starts from where it was pressed.
        let single = match single.clone() {
            Some((ids, from)) if (x - from).abs() <= LANE_BRUSH_PX * 2.0 => Some((ids, from)),
            Some((_, from)) => {
                last.0 = from;
                None
            }
            None => None,
        };
        let wanted: Vec<(NoteId, i32)> = match (&locked, &single) {
            (Some(selection), _) => {
                let value = lane_value_of_y(property, lane, y);
                selection.iter().map(|id| (*id, value)).collect()
            }
            (None, Some((ids, _))) => {
                let value = lane_value_of_y(property, lane, y);
                ids.iter().map(|id| (*id, value)).collect()
            }
            (None, None) => notes_in_lane_span(&self.view, grid, notes, last.0, x)
                .into_iter()
                .map(|id| {
                    let at = notes
                        .get(id)
                        .map_or(x, |note| tick_to_x(&self.view, grid, note.start));
                    let along = height_along(last, (x, y), at);
                    (id, lane_value_of_y(property, lane, along))
                })
                .collect(),
        };
        let repeat = wanted == applied;
        self.gesture = Gesture::Lane {
            locked,
            last: (x, y),
            applied: if wanted.is_empty() {
                applied
            } else {
                wanted.clone()
            },
            single,
            relative: None,
        };
        if repeat {
            return Vec::new();
        }
        self.lane_edits(wanted)
    }

    /// The edits a set of wanted values comes to, grouped so that notes taking
    /// the same value travel together.
    ///
    /// One [`RollEdit::SetProperty`] per distinct value rather than one per
    /// note: a flat stroke — which is most of them — stays the single edit it
    /// always was, and a ramp is as few as it can be.
    ///
    /// The template takes the value the pointer is at, so a phrase written
    /// after flattening a chord to pan-left comes out panned left rather than
    /// back at centre.
    fn lane_edits(&mut self, wanted: Vec<(NoteId, i32)>) -> Vec<RollEdit> {
        let property = self.lane_property;
        let mut grouped: Vec<(i32, Vec<NoteId>)> = Vec::new();
        for (id, value) in wanted {
            property.set(&mut self.template, value);
            match grouped.iter_mut().find(|(v, _)| *v == value) {
                Some((_, ids)) => ids.push(id),
                None => grouped.push((value, vec![id])),
            }
        }
        grouped
            .into_iter()
            .map(|(value, ids)| RollEdit::SetProperty {
                ids,
                property,
                value,
            })
            .collect()
    }

    /// Whether a drag in progress belongs to the property lane.
    pub fn is_editing_lane(&self) -> bool {
        matches!(self.gesture, Gesture::Lane { .. })
    }

    // ---------------------------------------------------- from the keyboard ---

    /// How far one arrow key moves the selection, signed: from the
    /// earliest selected note's start (or, `resize`, the first one's end) to
    /// the next line of the grid in force — the bar's, with `by_bar` — or the
    /// last one before it. A bar is the bar the note is in, so Ctrl+Right in
    /// a 7/8 bar moves seven eighths.
    ///
    /// Never zero. With free positioning on there is still a sensible smallest
    /// nudge, and an arrow key that does nothing because the snap chip says
    /// "none" is a keyboard that stops working when you turn a *drawing* aid
    /// off.
    pub fn arrow_delta(
        &self,
        notes: &Arena<NoteId, Note>,
        forward: bool,
        by_bar: bool,
        resize: bool,
    ) -> Tick {
        let selected = || self.selection.iter().filter_map(|id| notes.get(*id));
        let anchor = if resize {
            selected().map(|n| n.start + n.length).min()
        } else {
            selected().map(|n| n.start).min()
        }
        .unwrap_or(0);
        let snap = if by_bar {
            SnapDivision::Bar
        } else {
            self.view.snap
        };
        if super::grid_step(snap).is_none() {
            return if forward { FINE_STEP } else { -FINE_STEP };
        }
        let to = if forward {
            self.meter.next(anchor, snap)
        } else {
            self.meter.previous(anchor, snap)
        };
        match to - anchor {
            0 if forward => FINE_STEP,
            0 => -FINE_STEP,
            by => by,
        }
    }

    /// Moves the selection, the way a drag does but by a known amount.
    ///
    /// Clamped exactly as a drag is, and for the same reason: `MoveNotes` is
    /// all-or-nothing, so a chord with one note near the top of the keyboard
    /// would refuse to transpose at all rather than transposing as far as it
    /// can. Empty when there is nothing to move or nowhere to move it — an
    /// arrow key at the end of its travel is not an undo entry.
    pub fn nudge(
        &mut self,
        notes: &Arena<NoteId, Note>,
        tick_delta: Tick,
        key_delta: i16,
    ) -> Vec<RollEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        // With a key on, Up and Down step each note to its own next row in
        // the scale — a semitone for one, a tone for another — the way a drag
        // lands on the scale's rows. An octave is an octave in any scale, and
        // Alt frees the pitch here as it does everywhere.
        let keyed = self.scale.is_some() || self.scale_spans.iter().any(|(_, s)| s.is_some());
        if keyed && self.keeps_to_scale() && tick_delta == 0 && key_delta.abs() == 1 {
            let (ids, keys): (Vec<NoteId>, Vec<u8>) = self
                .selection
                .iter()
                .filter_map(|id| {
                    let note = notes.get(*id)?;
                    // Each note by the key where it is: a clip across a key
                    // change has two (#59); a stretch with none steps by one.
                    let scale = self.scale_at(note.start);
                    let mut key = i16::from(note.key);
                    loop {
                        key += key_delta;
                        if !(0..=127).contains(&key) {
                            return None;
                        }
                        if scale.is_none_or(|scale| scale.contains(key as u8)) {
                            return Some((*id, key as u8));
                        }
                    }
                })
                .unzip();
            if ids.is_empty() {
                return Vec::new();
            }
            return vec![RollEdit::SetKeys {
                ids,
                keys,
                paths: Vec::new(),
            }];
        }
        let limits = MoveLimits::of(&self.selection, notes);
        let tick_delta = tick_delta.max(limits.min_tick);
        let key_delta = key_delta.clamp(limits.min_key, limits.max_key);
        if tick_delta == 0 && key_delta == 0 {
            return Vec::new();
        }
        // Silent, like the drag it stands in for. An arrow key held down over
        // a rolling transport is the same complaint as a drag: *"ill constantly
        // be hearing wrong notes just because i moved a note around."*
        vec![RollEdit::Move {
            ids: self.selection.clone(),
            tick_delta,
            key_delta,
        }]
    }

    /// Lengthens or shortens the selection — Shift and an arrow key.
    ///
    /// Floored at the shortest selected note, so shrinking a chord stops when
    /// its shortest note reaches one tick rather than when the *document*
    /// refuses the whole edit.
    pub fn resize_selection(
        &mut self,
        notes: &Arena<NoteId, Note>,
        tick_delta: Tick,
    ) -> Vec<RollEdit> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        let tick_delta = tick_delta.max(-(self.shortest_selected(notes) - 1).max(0));
        if tick_delta == 0 {
            return Vec::new();
        }
        vec![RollEdit::Resize {
            ids: self.selection.clone(),
            tick_delta,
        }]
    }

    /// Every selected note stretched — or pulled back — until it touches the
    /// one after it. FL Studio's Quick Legato, on `Ctrl+L`.
    ///
    /// > *"it makes all the notes lengths not have gaps like how it does in fl
    /// > studio with that same keybind. just makes all the notes cleanly
    /// > connect to eachother basically in length."*
    ///
    /// **The selection and nothing else.** A note left out is neither resized
    /// nor treated as the thing the note before it should reach: a selection
    /// is a statement about which notes this is about, and one that quietly
    /// measured against notes it was not going to touch would give a length
    /// nobody could see the reason for. With nothing selected there is no
    /// phrase to close up, so there is nothing to do — the roll's other
    /// keyboard tools all say the same.
    ///
    /// The arithmetic is `fontelle_model::legato_lengths`, which is where
    /// "what does a chord do" and "what does the last note do" are decided.
    /// Empty when nothing would change, so pressing it twice is one undo.
    /// Silent, like every other edit: *"i should only be played a preview if i
    /// bare clicked on the note not if im just editing at all."*
    pub fn legato(&mut self, notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
        legato_edits(&self.selection, notes)
    }

    /// [`legato`](Self::legato) with the last notes carried to `end`.
    pub fn legato_to(&mut self, notes: &Arena<NoteId, Note>, end: Option<Tick>) -> Vec<RollEdit> {
        legato_edits_to(&self.selection, notes, end)
    }

    /// Bumps whichever property the lane is showing, on every selected note.
    ///
    /// **One edit per note, each carrying that note's own new value.** A single
    /// `SetProperty` over the selection would flatten a phrase's dynamics to
    /// one number, which is what the lane's *drag* means and the opposite of
    /// what a bump means.
    pub fn nudge_property(&mut self, notes: &Arena<NoteId, Note>, by: i32) -> Vec<RollEdit> {
        let property = self.lane_property;
        let (min, max) = property.range();
        let mut edits = Vec::new();
        for id in &self.selection {
            let Some(note) = notes.get(*id) else { continue };
            let was = property.of(note);
            let value = (was + by).clamp(min, max);
            if value == was {
                continue;
            }
            edits.push(RollEdit::SetProperty {
                ids: vec![*id],
                property,
                value,
            });
        }
        // The template follows the first one, so the next note drawn carries
        // the value you just dialled in — the same rule the lane's drag has.
        if let Some(RollEdit::SetProperty { value, .. }) = edits.first() {
            property.set(&mut self.template, *value);
        }
        edits
    }

    // --------------------------------------------------------- clipboard ---

    /// Copies the selection, normalised so its earliest note starts at zero.
    /// Returns how many notes were taken; **zero leaves the clipboard alone**,
    /// so a stray Ctrl+C with nothing selected does not throw away what you had.
    pub fn copy(&mut self, notes: &Arena<NoteId, Note>) -> usize {
        let phrase = self.selected_phrase(notes);
        if phrase.is_empty() {
            return 0;
        }
        let earliest = self
            .selection
            .iter()
            .filter_map(|id| notes.get(*id))
            .map(|n| n.start)
            .min()
            .unwrap_or(0);
        self.clipboard.put(phrase, None);
        // From the *nearest* line, signed: a phrase pushed ahead of beat 1 is
        // early for beat 1, not late for the sixteenth before it.
        let lead = earliest - self.meter.snap(earliest, self.live_snap());
        self.clipboard.set_lead(lead);
        self.clipboard.len()
    }

    pub fn cut(&mut self, notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
        if self.copy(notes) == 0 {
            return Vec::new();
        }
        vec![RollEdit::Remove(std::mem::take(&mut self.selection))]
    }

    /// Puts the clipboard down with its earliest note **on the grid** at or
    /// nearest `at`.
    ///
    /// Reported from using the window: *"when I paste notes in the piano roll
    /// they're off time instead of snapped."* The window works `at` out from
    /// the playhead, or from the raw pointer when the playhead is elsewhere in
    /// the song, and a pointer is never on a line — so a pasted phrase never
    /// was either.
    ///
    /// The snap happens here rather than at the call site because the roll is
    /// what owns the division, `Alt` included (see `live_snap`): a rule
    /// enforced by the caller is a rule the next caller forgets.
    pub fn paste(&mut self, at: Tick) -> Vec<RollEdit> {
        if self.clipboard.is_empty() {
            return Vec::new();
        }
        // The grid places the phrase and its lead keeps the feel; never
        // before the clip, so an early phrase at the very start moves on.
        let lead = self.clipboard.lead();
        let at = (self.meter.snap(at.max(0), self.live_snap()) + lead).max(0);
        let notes: Vec<Note> = self
            .clipboard
            .notes()
            .iter()
            .map(|note| Note {
                start: note.start + at,
                ..note.clone()
            })
            .collect();
        vec![RollEdit::Insert(notes)]
    }

    /// `Ctrl+D`: the selection again, starting where it ends.
    ///
    /// Rounded up to the next bar, which is what makes duplicating a phrase
    /// produce a phrase twice as long rather than an overlap nobody asked for.
    pub fn duplicate(&mut self, notes: &Arena<NoteId, Note>) -> Vec<RollEdit> {
        let phrase = self.selected_phrase(notes);
        if phrase.is_empty() {
            return Vec::new();
        }
        let earliest = self
            .selection
            .iter()
            .filter_map(|id| notes.get(*id))
            .map(|n| n.start)
            .min()
            .unwrap_or(0);
        let end = self
            .selection
            .iter()
            .filter_map(|id| notes.get(*id))
            .map(|n| n.start + n.length)
            .max()
            .unwrap_or(earliest);

        // As many whole bars on as the phrase spans, on the same beat of its
        // bar — bars of whatever signature they are in.
        let offset = self.meter.copy_starts(earliest, end, 1)[0] - earliest;
        let copies: Vec<Note> = phrase
            .into_iter()
            .map(|note| Note {
                start: note.start + offset,
                ..note
            })
            .collect();
        vec![RollEdit::Insert(copies)]
    }

    pub fn clipboard_len(&self) -> usize {
        self.clipboard.len()
    }

    /// The window's clipboard of notes, which the roll holds because it is
    /// where notes are pasted; Analyze Musically fills it through
    /// [`clipboard_mut`](Self::clipboard_mut).
    pub fn clipboard(&self) -> &super::NoteClipboard {
        &self.clipboard
    }

    pub fn clipboard_mut(&mut self) -> &mut super::NoteClipboard {
        &mut self.clipboard
    }

    /// *Paste at original position*: the clipboard's phrase where it was
    /// heard in the song — its origin, counted from `clip_start` (the open
    /// clip's start, in song ticks) — **not** snapped, because lining up
    /// under the audio it came from is the point. Nothing for a phrase with
    /// no origin; a note that would land before the clip starts is left out.
    pub fn paste_at_origin(&mut self, clip_start: Tick) -> Vec<RollEdit> {
        let Some(origin) = self.clipboard.origin() else {
            return Vec::new();
        };
        let at = origin - clip_start;
        let notes: Vec<Note> = self
            .clipboard
            .notes()
            .iter()
            .filter(|note| note.start + at >= 0)
            .map(|note| Note {
                start: note.start + at,
                ..note.clone()
            })
            .collect();
        if notes.is_empty() {
            return Vec::new();
        }
        vec![RollEdit::Insert(notes)]
    }

    /// The selection as notes, sorted and moved so the earliest starts at zero.
    fn selected_phrase(&self, notes: &Arena<NoteId, Note>) -> Vec<Note> {
        let mut phrase: Vec<Note> = self
            .selection
            .iter()
            .filter_map(|id| notes.get(*id).cloned())
            .collect();
        if phrase.is_empty() {
            return phrase;
        }
        // Sorted so a paste is deterministic — the arena's own order is
        // whatever the ids happen to be, and a phrase that comes back in a
        // different order every time is one nobody can reason about.
        phrase.sort_by_key(|n| (n.start, n.key));
        let earliest = phrase.iter().map(|n| n.start).min().unwrap_or(0);
        for note in &mut phrase {
            note.start -= earliest;
        }
        phrase
    }

    /// The tick delta a move wants, snapped and clamped so the earliest
    /// selected note cannot be dragged before the start of the clip.
    ///
    /// `limits` is the gesture's, captured at the press — never the live
    /// document's. See [`MoveLimits`].
    ///
    /// The grabbed note's start, `anchor`, moved as far as the pointer has
    /// and snapped onto the grid there: a bar is a bar of the signature it
    /// lands in, and a note placed off the grid is dragged onto it.
    fn snapped_delta(&self, pointer_tick: Tick, anchor: Tick, limits: MoveLimits) -> Tick {
        let snap = self.live_snap();
        let raw = pointer_tick - self.origin.0;
        let wanted = if super::grid_step(snap).is_some() {
            // Snap how far the note moves, not where it lands (a user's
            // report, 2026-12-07: *"drag a note to another triplet position
            // and have it stay exactly as early or late as it was"*). The
            // note's home line is carried line to line and its offset from
            // that line rides along, however many lines it crosses.
            let home = self.meter.snap(anchor, snap);
            let offset = anchor - home;
            let carried = self.meter.snap(home + raw, snap) - home;
            // The pull-in: brought deliberately to within a few pixels of a
            // line, the note's own start lands on it. Capped at half the
            // offset, so a plain drag — whose unsnapped start sits a whole
            // offset off every line — never wanders into it.
            let free = anchor + raw;
            let nearest = self.meter.snap(free, snap);
            let reach =
                ((PULL_IN_PX / self.view.pixels_per_tick.max(1e-6)) as Tick).min(offset.abs() / 2);
            if offset != 0 && (free - nearest).abs() <= reach {
                nearest - anchor
            } else {
                carried
            }
        } else {
            raw
        };
        wanted.max(limits.min_tick)
    }

    fn shortest_selected(&self, notes: &Arena<NoteId, Note>) -> Tick {
        self.selection
            .iter()
            .filter_map(|id| notes.get(*id))
            .map(|n| n.length)
            .min()
            .unwrap_or(1)
    }
}

/// What the roll draws with before anybody has drawn or clicked anything.
///
/// A sixteenth at velocity 100, dead centre — the note a person expects when
/// they press on an empty grid for the first time.
const BLANK_TEMPLATE: Note = Note {
    start: 0,
    length: PPQN / 4,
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
    lyric: String::new(),
    voice: None,
    muted: false,
};

/// A pixel as a place in the music: a fractional tick and a fractional key,
/// so turning it back with [`roll_pixel`] lands on the same pixel at the same
/// view, and on the same music at any other.
fn roll_point(view: &RollView, grid: Rect, x: f32, y: f32) -> (f64, f32) {
    let tick = if view.pixels_per_tick > 0.0 {
        view.scroll_tick as f64 + f64::from(x - grid.x) / f64::from(view.pixels_per_tick)
    } else {
        view.scroll_tick as f64
    };
    let key = if view.key_height > 0.0 {
        f32::from(view.top_key) + view.key_offset - (y - grid.y) / view.key_height
    } else {
        f32::from(view.top_key)
    };
    (tick, key)
}

/// Where [`roll_point`]'s place in the music is on screen at `view`, off the
/// grid or not. The inverse of [`tick_to_x`] and [`key_to_y`], fractionally.
fn roll_pixel(view: &RollView, grid: Rect, (tick, key): (f64, f32)) -> (f32, f32) {
    (
        grid.x + ((tick - view.scroll_tick as f64) * f64::from(view.pixels_per_tick)) as f32,
        grid.y + (f32::from(view.top_key) + view.key_offset - key) * view.key_height,
    )
}

/// The rectangle two corners describe, whichever way round they came.
fn box_between(a: (f32, f32), b: (f32, f32)) -> Rect {
    let x = a.0.min(b.0);
    let y = a.1.min(b.1);
    Rect::new(x, y, (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

/// Every note whose block overlaps `box_`, in pixels.
///
/// In pixels rather than in ticks and keys, because that is what the box is
/// drawn in: what it visibly covers is what it selects, at any zoom, dragged in
/// any direction.
fn notes_in(view: &RollView, grid: Rect, notes: &Arena<NoteId, Note>, box_: Rect) -> Vec<NoteId> {
    // Never empty: a box dragged along one axis is a line, and a line through a
    // row of notes is a perfectly ordinary way to select them.
    let box_ = Rect::new(box_.x, box_.y, box_.width.max(1.0), box_.height.max(1.0));
    notes
        .iter()
        .filter(|(_, note)| {
            // A path is caught by any stretch of its ribbon the box touches:
            // each segment's bounds, a row thick.
            if note.has_path() {
                let half = view.key_height / 2.0;
                return path_line(view, grid, note).windows(2).any(|pair| {
                    let (a, b) = (pair[0], pair[1]);
                    let top = a.1.min(b.1) - half;
                    let bottom = a.1.max(b.1) + half;
                    Rect::new(a.0, top, (b.0 - a.0).max(1.0), bottom - top).intersects(&box_)
                });
            }
            let left = tick_to_x(view, grid, note.start);
            let right = tick_to_x(view, grid, note.start + note.length);
            let top = key_to_y(view, grid, note.key);
            let block = Rect::new(left, top, (right - left).max(1.0), view.key_height);
            block.intersects(&box_)
        })
        .map(|(id, _)| id)
        .collect()
}

/// Whether any note already covers this cell — what stops the Paint tool
/// stacking notes on top of each other.
fn note_covers(notes: &Arena<NoteId, Note>, tick: Tick, key: u8) -> bool {
    notes
        .values()
        .any(|n| n.key == key && tick >= n.start && tick < n.start + n.length)
}

// ------------------------------------------------------------ the cut tool ---

/// Where a line drawn from `from` to `to` cuts the notes it crosses.
///
/// **A note is cut where the line crosses the middle of its own row**, and
/// only if that lands strictly inside the note. Three things follow from that
/// one rule, and each is the reason for it:
///
/// - A **diagonal** stroke cuts a chord's notes at *different* times, because
///   it crosses each row at a different x. That is the gesture, not an
///   artefact — it is what a line is for, as against a click.
/// - A line drawn **along** a row never crosses its middle, so a horizontal
///   wiggle inside a long note cuts nothing rather than cutting it somewhere
///   nobody aimed at.
/// - A cut landing on a note's own **edge** is not offered. A zero-length note
///   is a note-on and a note-off at the same sample: silence you can neither
///   see nor select. (`SliceNotes` refuses one too — both is right, because
///   this is what stops the gesture *looking* like it did something.)
///
/// Each note appears at most once, so a stroke that wanders back over a row
/// does not offer two cuts for one note — the second would be measured against
/// a length the first has already changed.
pub fn slice_cuts(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    from: (f32, f32),
    to: (f32, f32),
) -> Vec<(NoteId, Tick)> {
    slice_cuts_snapped(
        view,
        grid,
        notes,
        from,
        to,
        SnapDivision::None,
        &super::MeterView::default(),
    )
}

/// [`slice_cuts`], each cut moved to the nearest line of `snap` in `meter`
/// — what the roll's cut tool does, as the arrangement's does
/// (`timeline::clip_cuts`). Ty: *"the cut tool does snap to the grid in the
/// arrangement but not in the piano roll."* A cut snapped onto a note's own
/// edge is no cut.
pub fn slice_cuts_snapped(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    from: (f32, f32),
    to: (f32, f32),
    snap: SnapDivision,
    meter: &super::MeterView,
) -> Vec<(NoteId, Tick)> {
    let mut cuts = Vec::new();
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    // A press with no drag is somebody putting the pointer down, not a cut.
    if dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON {
        return cuts;
    }

    for (id, note) in notes.iter() {
        // A note with a path is cut where the stroke crosses its line — on
        // the slide, or on the row it landed on — not on the row it left.
        if note.has_path() {
            let line = path_line(view, grid, note);
            let crossing = line.windows(2).find_map(|pair| {
                let (a, b) = (pair[0], pair[1]);
                segment_crossing(from, to, a, b)
            });
            if let Some(x) = crossing {
                let at = meter.snap(x_to_tick(view, grid, x), snap);
                if at > note.start && at < note.start + note.length {
                    cuts.push((id, at));
                }
            }
            continue;
        }
        let row = key_to_y(view, grid, note.key) + view.key_height / 2.0;
        // Where the segment crosses this row, as a fraction along it. A line
        // that does not cross the row at all — including one lying exactly on
        // it — has no answer, and that is the horizontal case above.
        if dy.abs() < f32::EPSILON {
            continue;
        }
        let along = (row - from.1) / dy;
        if !(0.0..=1.0).contains(&along) {
            continue; // the row is beyond one end of the stroke
        }
        let x = from.0 + dx * along;
        let at = meter.snap(x_to_tick(view, grid, x), snap);
        if at <= note.start || at >= note.start + note.length {
            continue;
        }
        cuts.push((id, at));
    }
    cuts
}

/// Where the segment `p0`–`p1` crosses `q0`–`q1`, as an x — or `None` when
/// they do not meet (parallel ones included).
fn segment_crossing(p0: (f32, f32), p1: (f32, f32), q0: (f32, f32), q1: (f32, f32)) -> Option<f32> {
    let r = (p1.0 - p0.0, p1.1 - p0.1);
    let s = (q1.0 - q0.0, q1.1 - q0.1);
    let denominator = r.0 * s.1 - r.1 * s.0;
    if denominator.abs() < f32::EPSILON {
        return None;
    }
    let w = (q0.0 - p0.0, q0.1 - p0.1);
    let t = (w.0 * s.1 - w.1 * s.0) / denominator;
    let u = (w.0 * r.1 - w.1 * r.0) / denominator;
    ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u)).then_some(p0.0 + r.0 * t)
}

/// **Where the blade will actually cut**, as a mark per note.
///
/// > *"it would be nice when im cutting in the piano roll it drew the line
/// > that cut the notes i was cutting with the cut tool to visualize it
/// > cleanly."*
///
/// The roll's half of the arrangement's `slice_marks`, and the same shape: a
/// rectangle across each note's own row at the tick that note is cut on. The
/// stroke says where the hand went; these say which notes it will divide and
/// where — which on a diagonal is a different place per row, and on a stroke
/// that misses is nothing at all. Worked out with the same call the release
/// will make, so the two cannot drift apart.
pub fn note_marks(
    view: &RollView,
    grid: Rect,
    notes: &Arena<NoteId, Note>,
    from: (f32, f32),
    to: (f32, f32),
) -> Vec<Rect> {
    /// Two pixels: thick enough to see against a note's own fill, thin enough
    /// that it reads as a *place* rather than as a region — a cut has no width.
    const WIDTH: f32 = 2.0;
    slice_cuts(view, grid, notes, from, to)
        .into_iter()
        .filter_map(|(id, at)| {
            let note = notes.get(id)?;
            let x = tick_to_x(view, grid, at);
            let y = pitch_y(view, grid, note.key, note.pitch_at(at - note.start))
                - view.key_height / 2.0;
            Some(Rect::new(x - WIDTH / 2.0, y, WIDTH, view.key_height).intersection(&grid))
        })
        .collect()
}
