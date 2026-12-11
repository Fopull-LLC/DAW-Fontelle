//! A right-click menu: a list of things you can do to whatever was clicked.
//!
//! The window had three menus already — the roll's lane property chip, the
//! rack's route chip, the mixer's effect list — and each was written against
//! the one enum it lists. That was fine while a menu belonged to a chip you
//! could see; it stops being fine the moment the *right button* has to open one
//! anywhere, which is what these were asked for:
//!
//! - *"theres no way to actually edit arrangement rows right now like i made
//!   one i dont want but i cant right click and delete it."*
//! - *"stuff like being able to right click and duplicate too, for instruments
//!   in the channel rack for example."*
//! - *"right click on a knob and select create automation clip with value."*
//!
//! So this one lists **strings**, and what each entry does is the caller's to
//! remember. It is geometry and hit-testing and nothing else — pure, like every
//! other piece of layout in this crate, which is what lets "it does not hang off
//! the bottom of the window" be a test rather than something to notice by
//! looking at it once.

use crate::layout::Rect;
use crate::theme::Metrics;

/// One line of a menu.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuEntry {
    pub label: String,
    /// A greyed row: it says what would be there, and does nothing. *"Delete
    /// lane"* on the last lane left is the case this is for — a menu that
    /// hides the entry teaches nothing about why it is not there.
    pub enabled: bool,
    /// Draw a rule above this entry. What keeps *"Delete"* from sitting flush
    /// against the thing you meant to click.
    pub separator: bool,
    /// A star at the row's right end, and whether it is lit.
    ///
    /// `None` for a row that is an action (*Delete*, *Rename*): there is
    /// nothing to star. `Some(false)` for a thing that could be a favourite
    /// and is not; `Some(true)` for one that is, which is also what draws the
    /// row lit — see [`MenuEntry::is_favorite`]. A press on the star is not a
    /// press on the row: [`context_menu_star_hit`] and [`context_menu_hit`]
    /// divide the row between them.
    pub star: Option<bool>,
    /// A picture of what the row names, drawn beside it — one cycle of a
    /// wavetable's frame, an LFO's wave — as samples in −1..=1 across the
    /// thumbnail's width (`docs/flopsynth-next.md` §3.3: nobody knows what
    /// "Bitwave" is from the word). A menu with any keeps a column for them.
    pub thumbnail: Option<Vec<f32>>,
    /// A colour the row names, drawn as a swatch in the picture column — the
    /// mixer track's Colour menu (`docs/ux-routing-and-learning-plan.md` §4).
    pub swatch: Option<[u8; 4]>,
}

impl MenuEntry {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            enabled: true,
            separator: false,
            star: None,
            thumbnail: None,
            swatch: None,
        }
    }

    /// With a picture beside the name.
    /// With a colour swatch beside the name.
    pub fn with_swatch(mut self, color: [u8; 4]) -> Self {
        self.swatch = Some(color);
        self
    }

    pub fn with_thumbnail(mut self, shape: Vec<f32>) -> Self {
        self.thumbnail = Some(shape);
        self
    }

    pub fn disabled(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            enabled: false,
            separator: false,
            thumbnail: None,
            star: None,
            swatch: None,
        }
    }

    /// Gives this row a star, lit when `favorite`.
    pub fn starred(mut self, favorite: bool) -> Self {
        self.star = Some(favorite);
        self
    }

    /// Whether this row is a favourite — a lit star, and a highlighted row.
    pub fn is_favorite(&self) -> bool {
        self.star == Some(true)
    }

    /// Puts a rule above this entry.
    pub fn after_rule(mut self) -> Self {
        self.separator = true;
        self
    }
}

/// A laid-out menu, waiting for the click that dismisses or chooses.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextMenu {
    /// The whole panel — for the background, and for "did the click miss".
    pub frame: Rect,
    /// One rectangle per entry, in the order they were given.
    ///
    /// An entry scrolled out of sight has an **empty** rectangle. That is the
    /// one rule for which rows are showing, and both the renderer (which skips
    /// an empty row) and [`context_menu_hit`] (which cannot land on one) read
    /// it — so what is drawn and what can be clicked cannot disagree.
    pub rows: Vec<Rect>,
    pub entries: Vec<MenuEntry>,
    /// How far down the list has been scrolled, in pixels.
    scroll: f32,
    /// How far past an end it is giving under the wheel or a touchpad, in
    /// pixels — the rows sit at `scroll + give` (Ty, 2026-11-13: *"doesnt
    /// spring when you go over"*).
    give: f32,
    /// One row's height, and the height of all of them together. Kept so that
    /// scrolling is a function of the menu alone rather than a re-layout
    /// needing the caller to have kept the anchor and the bounds.
    row: f32,
    content: f32,
    /// How the rows are cut into columns: how many rows each column holds,
    /// and how wide one column is. One column is the ordinary menu; several
    /// is a list too long for the window laid out side by side, which is
    /// what the preset drop-down is (see [`context_menu_layout`]).
    per_column: usize,
    column_width: f32,
}

impl Default for ContextMenu {
    fn default() -> Self {
        Self {
            frame: Rect::ZERO,
            rows: Vec::new(),
            entries: Vec::new(),
            scroll: 0.0,
            give: 0.0,
            row: 0.0,
            content: 0.0,
            per_column: 1,
            column_width: 0.0,
        }
    }
}

impl ContextMenu {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// How tall the rows are allowed to be, inside the frame.
    fn visible(&self) -> f32 {
        (self.frame.height - MENU_PAD * 2.0).max(0.0)
    }

    /// Whether there is more list than there is room for it.
    pub fn scrolls(&self) -> bool {
        self.max_scroll() > 0.0
    }

    /// How many columns the rows are laid out in. One for nearly every menu.
    pub fn columns(&self) -> usize {
        if self.entries.is_empty() {
            return 0;
        }
        self.entries.len().div_ceil(self.per_column.max(1))
    }

    /// Where the divide between column `index` and the one after it is — the
    /// rule the renderer draws. Empty for the last column and for a one-column
    /// menu.
    pub fn column_rule(&self, index: usize) -> Rect {
        if index + 1 >= self.columns() {
            return Rect::ZERO;
        }
        let x = self.frame.x + MENU_PAD + (index as f32 + 1.0) * (self.column_width + COLUMN_GAP)
            - COLUMN_GAP / 2.0;
        Rect::new(x - 0.5, self.frame.y + MENU_PAD, 1.0, self.visible()).intersection(&self.frame)
    }

    /// The scrollbar's thumb: where in the list the visible page is, drawn at
    /// the frame's right-hand edge. Empty for a menu that fits, because a
    /// thumb the length of its track says nothing.
    pub fn scrollbar(&self) -> Rect {
        let track = self.scrollbar_track();
        if track.is_empty() {
            return Rect::ZERO;
        }
        let height = self.thumb_height(&track);
        let travel = (track.height - height).max(0.0);
        let y = track.y + travel * (self.scroll / self.max_scroll()).clamp(0.0, 1.0);
        Rect::new(track.x, y, track.width, height).intersection(&self.frame)
    }

    /// The whole bar the thumb slides in — the thumb's travel, and what a
    /// press has to land in for a drag to start.
    ///
    /// Empty for a menu that fits, like the thumb.
    pub fn scrollbar_track(&self) -> Rect {
        if self.max_scroll() <= 0.0 || self.content <= 0.0 {
            return Rect::ZERO;
        }
        Rect::new(
            self.frame.right() - MENU_PAD - SCROLLBAR_WIDTH,
            self.frame.y + MENU_PAD,
            SCROLLBAR_WIDTH,
            self.visible(),
        )
    }

    /// How tall the thumb is: its share of the list, floored so that a very
    /// long list still leaves something to take hold of.
    fn thumb_height(&self, track: &Rect) -> f32 {
        let share = (track.height / self.content).clamp(0.0, 1.0);
        (track.height * share).max(THUMB_MIN).min(track.height)
    }

    /// Takes hold of the thumb at `(x, y)`, answering **how far down the
    /// thumb** the pointer took it — what [`drag_thumb`](Self::drag_thumb)
    /// needs to keep that point under the pointer for the rest of the drag.
    ///
    /// A press anywhere on the bar starts a drag, not only one on the thumb:
    /// the bar is four pixels wide and a control you have to aim at is a
    /// control that reads as broken. Off the bar — or on a menu that does not
    /// scroll — the answer is `None`, and the press means whatever it would
    /// have meant.
    pub fn thumb_grab(&self, x: f32, y: f32) -> Option<f32> {
        let track = self.scrollbar_track();
        if track.is_empty() || !track.contains(x, y) {
            return None;
        }
        let thumb = self.scrollbar();
        if thumb.contains(x, y) {
            Some(y - thumb.y)
        } else {
            // Beside the thumb: it comes to the pointer, taken by its middle,
            // and the drag carries on from there.
            Some(thumb.height / 2.0)
        }
    }

    /// Drags the thumb so that the point `grab` pixels down it sits at `y` —
    /// the number [`thumb_grab`](Self::thumb_grab) gave when the drag started.
    ///
    /// Clamped at both ends by [`scroll_by`](Self::scroll_by), so a pointer
    /// dragged past the frame parks the thumb against the end it is heading
    /// for rather than losing it.
    pub fn drag_thumb(&mut self, y: f32, grab: f32) {
        let track = self.scrollbar_track();
        if track.is_empty() {
            return;
        }
        let travel = (track.height - self.thumb_height(&track)).max(0.0);
        if travel <= 0.0 {
            return;
        }
        let wanted = ((y - grab) - track.y) / travel;
        let scroll = (wanted.clamp(0.0, 1.0) * self.max_scroll()) - self.scroll;
        self.scroll_by(scroll);
    }

    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    /// The furthest down it goes: the last entry resting on the bottom.
    ///
    /// Never past that, and never above the first: a menu scrolled past its
    /// end shows a page of nothing and reads as broken.
    pub fn max_scroll(&self) -> f32 {
        (self.content - self.visible()).max(0.0)
    }

    /// Where entry `index`'s star is: the right end of its row.
    ///
    /// Empty for a row with no star, for one scrolled out of sight (its row
    /// is empty too), and for an index that is not a row.
    /// Whether any row carries a picture — what keeps the column for them.
    fn has_thumbnails(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.thumbnail.is_some() || entry.swatch.is_some())
    }

    /// Where row `index`'s picture goes: at the row's left, in the column
    /// every row keeps once any has one. Empty for a row without one, and
    /// in a menu without any.
    pub fn thumbnail_rect(&self, index: usize) -> Rect {
        let (Some(row), Some(entry)) = (self.rows.get(index), self.entries.get(index)) else {
            return Rect::ZERO;
        };
        if (entry.thumbnail.is_none() && entry.swatch.is_none()) || row.is_empty() {
            return Rect::ZERO;
        }
        Rect::new(
            row.x + MENU_TEXT_INSET,
            row.y + (row.height - THUMB_H) / 2.0,
            THUMB_W,
            THUMB_H,
        )
        .intersection(row)
    }

    /// Where row `index`'s caption starts: past the picture column when
    /// the menu has one.
    pub fn label_x(&self, index: usize) -> f32 {
        let row = self.rows.get(index).copied().unwrap_or(Rect::ZERO);
        row.x
            + MENU_TEXT_INSET
            + if self.has_thumbnails() {
                THUMB_W + THUMB_GAP
            } else {
                0.0
            }
    }

    pub fn star_rect(&self, index: usize) -> Rect {
        let (Some(row), Some(entry)) = (self.rows.get(index), self.entries.get(index)) else {
            return Rect::ZERO;
        };
        if entry.star.is_none() || row.is_empty() {
            return Rect::ZERO;
        }
        let width = STAR_WIDTH.min(row.width);
        Rect::new(row.right() - width, row.y, width, row.height)
    }

    /// Brings entry `index` into sight, two rows below the top so what is
    /// above it shows too — what a preset drop-down opens on, the preset
    /// playing, which in a plugin's bank of programs may be far down. A row
    /// already in sight, and an index that is not a row, leave it where it
    /// is.
    pub fn scroll_to(&mut self, index: usize) {
        if !self.rows.get(index).is_some_and(Rect::is_empty) {
            return;
        }
        let top = (index % self.per_column.max(1)) as f32 * self.row;
        self.scroll_by(top - 2.0 * self.row - self.scroll);
    }

    /// Scrolls by `pixels`, positive downward, and puts the rows where that
    /// leaves them. A menu that fits does not move.
    pub fn scroll_by(&mut self, pixels: f32) {
        let wanted = if pixels.is_finite() {
            self.scroll + pixels
        } else {
            self.scroll
        };
        let scroll = wanted.clamp(0.0, self.max_scroll());
        if scroll == self.scroll {
            return;
        }
        self.scroll = scroll;
        self.place();
    }

    /// The give past an end, `give` pixels (negative past the top): the
    /// rows move by it and the scroll does not.
    pub fn set_give(&mut self, give: f32) {
        let give = if give.is_finite() { give } else { 0.0 };
        if give == self.give {
            return;
        }
        self.give = give;
        self.place();
    }

    /// Where the rows can be seen: the frame inside its padding. A row
    /// partly outside is drawn clipped to it, and only clicked inside it.
    pub fn room(&self) -> Rect {
        Rect::new(
            self.frame.x,
            self.frame.y + MENU_PAD,
            self.frame.width,
            self.visible(),
        )
    }

    fn place(&mut self) {
        self.rows = place_rows(
            self.frame,
            self.row,
            self.scroll + self.give,
            self.entries.len(),
            self.per_column,
            self.column_width,
            self.scrolls(),
        );
    }
}

/// Which place each entry takes in a menu of `columns` columns of
/// `per_column`, when no heading — a greyed row followed by a live one — may
/// be the last of its column. `None` when that does not fit.
fn heading_slots(entries: &[MenuEntry], per_column: usize, columns: usize) -> Option<Vec<usize>> {
    let per_column = per_column.max(1);
    let mut slots = Vec::with_capacity(entries.len());
    let mut slot = 0;
    for (index, entry) in entries.iter().enumerate() {
        let heads = !entry.enabled && entries.get(index + 1).is_some_and(|next| next.enabled);
        if heads && slot % per_column == per_column - 1 {
            slot += 1;
        }
        slots.push(slot);
        slot += 1;
    }
    (slot <= per_column * columns).then_some(slots)
}

/// Where each row sits at a given scroll, and which are showing at all.
///
/// A row is placed only when it fits **whole**: half a caption sliding under
/// the frame's edge is a row you cannot read and should not be able to click.
///
/// Row `index` is in column `index / per_column`, `index % per_column` down
/// it. A menu that scrolls keeps its right-hand edge for the thumb, so a
/// star at the end of a row is not under it.
fn place_rows(
    frame: Rect,
    row: f32,
    scroll: f32,
    count: usize,
    per_column: usize,
    column_width: f32,
    scrolls: bool,
) -> Vec<Rect> {
    let top = frame.y + MENU_PAD;
    let room = (frame.height - MENU_PAD * 2.0).max(0.0);
    let per_column = per_column.max(1);
    let reserved = if scrolls { SCROLLBAR_WIDTH + 2.0 } else { 0.0 };
    let width = (column_width - reserved).max(0.0);
    (0..count)
        .map(|index| {
            let (column, slot) = (index / per_column, index % per_column);
            let x = frame.x + MENU_PAD + column as f32 * (column_width + COLUMN_GAP);
            let y = top + slot as f32 * row - scroll;
            // A row partly in sight is kept, whole: the renderer clips it to
            // the menu's room and a click outside that room misses, so a
            // scroll slides rows in and out rather than popping them.
            if y + row <= top + 0.01 || y >= top + room - 0.01 {
                Rect::ZERO
            } else {
                Rect::new(x, y, width, row).clamped()
            }
        })
        .collect()
}

/// Whether a menu entry survives what has been typed into the picker.
///
/// > *"its still not seeing my plugins"* — with three hundred and fifty-seven
/// > effects installed, a menu you can only scroll is sixteen screens deep.
///
/// A plain case-insensitive substring, not a fuzzy match: at this many
/// entries, a hit nobody can explain is worse than a miss they can fix by
/// typing something else. An empty query matches everything, which is what an
/// unfiltered menu is.
pub fn menu_matches(label: &str, query: &str) -> bool {
    // Letters and digits only, on both sides: "obx" finds "OB-Xf" and
    // "test gain" finds "Test Gain" — punctuation and spacing are how a
    // name is written, not what somebody types to find it.
    let letters = |s: &str| -> String {
        s.chars()
            // A sharp and a flat are part of a note's name.
            .filter(|c| c.is_alphanumeric() || matches!(c, '#' | '\u{266f}' | '\u{266d}'))
            .flat_map(char::to_lowercase)
            .collect()
    };
    let query = letters(query);
    if query.is_empty() {
        return true;
    }
    letters(label).contains(&query)
}

/// A row's picture: 32×16, as §3.3 sizes it, and its gap from the caption.
pub const THUMB_W: f32 = 32.0;
pub const THUMB_H: f32 = 16.0;
const THUMB_GAP: f32 = 6.0;

/// The points of a thumbnail's picture inside `rect`: the samples spread
/// across its width, +1 at the top.
pub fn thumbnail_points(rect: Rect, shape: &[f32]) -> Vec<(f32, f32)> {
    let last = shape.len().saturating_sub(1).max(1) as f32;
    shape
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                rect.x + rect.width * i as f32 / last,
                rect.y + rect.height * (1.0 - (s.clamp(-1.0, 1.0) + 1.0) / 2.0),
            )
        })
        .collect()
}

/// A little air around the rows, and how far the caption is indented.
const MENU_PAD: f32 = 3.0;
pub const MENU_TEXT_INSET: f32 = 8.0;

/// Between two columns of a menu laid out in several — room for the rule.
const COLUMN_GAP: f32 = 8.0;

// The scrollbar's thumb, and the least it shrinks to: the list bar's, so the
// two are one bar.
use super::scrollbar::{SCROLLBAR_WIDTH, THUMB_MIN};

/// How much of a row's right end is its star, when it has one.
///
/// A little wider than the glyph, because it is a target: a star the width
/// of its own strokes is a star you miss and a row you chose by accident.
pub const STAR_WIDTH: f32 = 20.0;

/// How wide a character is taken to be, as a fraction of the font size.
///
/// The canvas may not shape text — that needs a `TextContext`, which lives on
/// the window — so a menu wide enough for its longest caption has to be
/// *estimated*. Six tenths is a little wider than a proportional sans at this
/// size, which errs the right way: a menu with room to spare looks like a menu,
/// and one two pixels short of its longest entry looks broken.
const CHAR_WIDTH: f32 = 0.6;

/// The narrowest a menu may be, whatever is in it.
const MIN_WIDTH: f32 = 120.0;

/// How far a menu opened beside a control stands off it.
const BESIDE_GAP: f32 = 4.0;

/// Drops a menu **beside** `cell`, kept inside `bounds` — a knob's menu.
///
/// To the right of the cell when that fits, level with its top; to the
/// left when it does not; folded up at the foot of the window. Never over
/// the cell: a menu opened at the pointer opens on the knob, and covered
/// the knob's own read-out and the controls beside it
/// (`docs/flopsynth-next.md` §1.4(6)). Where there is no room either side
/// the menu is clamped inside `bounds` and may cover it after all, which is
/// a window narrower than a menu.
pub fn context_menu_layout_beside(
    cell: Rect,
    bounds: Rect,
    metrics: &Metrics,
    font_size: f32,
    entries: Vec<MenuEntry>,
) -> ContextMenu {
    let right = context_menu_layout(
        (cell.right() + BESIDE_GAP, cell.y),
        bounds,
        metrics,
        font_size,
        entries.clone(),
    );
    if right.frame.is_empty() || right.frame.x >= cell.right() + BESIDE_GAP - 0.01 {
        return right;
    }
    // It folded back over the cell: the layout knows its width now, so ask
    // for the same menu with its right edge a gap short of the cell.
    let width = right.frame.width;
    context_menu_layout(
        (cell.x - BESIDE_GAP - width, cell.y),
        bounds,
        metrics,
        font_size,
        entries,
    )
}

/// Drops a menu from `at`, kept inside `bounds`.
///
/// Down and to the right of the pointer by preference — that is where every
/// desktop puts one, and it keeps the thing you right-clicked visible. Against
/// the other edge when there is no room, and never outside `bounds`: a menu
/// half off the window is a menu with entries nobody can reach.
pub fn context_menu_layout(
    at: (f32, f32),
    bounds: Rect,
    metrics: &Metrics,
    font_size: f32,
    entries: Vec<MenuEntry>,
) -> ContextMenu {
    let row = metrics.row_height.max(1.0);
    let longest = entries
        .iter()
        .map(|entry| entry.label.chars().count())
        .max()
        .unwrap_or(0) as f32;
    // Room for the star after the longest caption, when any row has one —
    // or a long name runs under its own star.
    let stars = if entries.iter().any(|entry| entry.star.is_some()) {
        STAR_WIDTH
    } else {
        0.0
    };
    // And for the pictures, when any row has one.
    let thumbs = if entries
        .iter()
        .any(|entry| entry.thumbnail.is_some() || entry.swatch.is_some())
    {
        THUMB_W + THUMB_GAP
    } else {
        0.0
    };
    let width = (longest * font_size * CHAR_WIDTH + MENU_TEXT_INSET * 2.0 + stars + thumbs)
        .max(MIN_WIDTH)
        .min(bounds.width);
    // As tall as its rows, or as tall as there is room for — whichever is
    // less. **A menu longer than the window scrolls; it does not vanish.**
    // It used to vanish, and with 357 plugin effects installed that made
    // *"Plugin…"* a row that did nothing at all, which is indistinguishable
    // from a program that cannot see the plugins. Ty's report.
    //
    // And between fitting and scrolling there is a third shape: **columns**.
    // A hundred and twenty-eight presets under fourteen headings is a column
    // three thousand pixels tall, of which a window showed the first thirty
    // and hinted at nothing. When the rows will not fit in one column and
    // will in several side by side, they go side by side — the way every big
    // menu in every DAW is drawn — and only a list too long even for that
    // scrolls.
    let count = entries.len();
    if count == 0 || bounds.is_empty() || width <= 0.0 {
        return ContextMenu::default();
    }
    let column_width = (width - MENU_PAD * 2.0).max(0.0);
    let fit_rows = (((bounds.height - MENU_PAD * 2.0) / row).floor() as usize).max(1);
    let (per_column, columns) = if count <= fit_rows {
        (count, 1)
    } else {
        let wanted = count.div_ceil(fit_rows);
        let total =
            wanted as f32 * column_width + (wanted - 1) as f32 * COLUMN_GAP + MENU_PAD * 2.0;
        if total <= bounds.width {
            // Balanced, so the last column is not three rows under a column
            // of thirty.
            (count.div_ceil(wanted), wanted)
        } else {
            (count, 1)
        }
    };
    // A heading never ends a column with what it heads at the top of the
    // next (seen on `:99`: the tools menu's "Generate" at the foot of one
    // column, Arpeggiate at the head of the next). Each such heading takes
    // the next column's first place instead, and a column grows by a row
    // when that is what it takes to fit.
    let mut slots = None;
    let mut per_column = per_column;
    if columns > 1 {
        while per_column <= fit_rows {
            if let Some(found) = heading_slots(&entries, per_column, columns) {
                slots = Some(found);
                break;
            }
            per_column += 1;
        }
        per_column = per_column.min(fit_rows);
    }
    let content = row * per_column as f32;
    let height = (content + MENU_PAD * 2.0).min(bounds.height);
    let width = if columns > 1 {
        columns as f32 * column_width + (columns - 1) as f32 * COLUMN_GAP + MENU_PAD * 2.0
    } else {
        width
    };
    if height < row + MENU_PAD * 2.0 {
        // Nowhere to put even one row. An empty menu hit-tests as absent and
        // draws as nothing, which is better than a sliver with no whole
        // caption in it.
        return ContextMenu::default();
    }

    let x = if at.0 + width <= bounds.right() {
        at.0
    } else {
        (at.0 - width).max(bounds.x)
    };
    let y = if at.1 + height <= bounds.bottom() {
        at.1
    } else {
        (at.1 - height).max(bounds.y)
    };
    let x = x.clamp(bounds.x, (bounds.right() - width).max(bounds.x));
    let y = y.clamp(bounds.y, (bounds.bottom() - height).max(bounds.y));
    let frame = Rect::new(x, y, width, height).intersection(&bounds);

    let scrolls = content > (frame.height - MENU_PAD * 2.0) + 0.01;
    let rows = match &slots {
        Some(slots) if !scrolls => {
            let places = place_rows(
                frame,
                row,
                0.0,
                per_column * columns,
                per_column,
                column_width,
                false,
            );
            slots.iter().map(|slot| places[*slot]).collect()
        }
        _ => place_rows(frame, row, 0.0, count, per_column, column_width, scrolls),
    };

    ContextMenu {
        frame,
        rows,
        entries,
        scroll: 0.0,
        give: 0.0,
        row,
        content,
        per_column,
        column_width,
    }
}

/// Which entry `(x, y)` is on, if it is on one that can be chosen.
///
/// A greyed row hit-tests as **nothing**, not as itself: it is there to say why
/// something is missing, and a press on it must neither act nor be mistaken for
/// a press that missed the menu — which is why the caller asks `frame.contains`
/// separately to decide whether the menu closes.
///
/// And a press on a row's **star** is not a press on the row: that is
/// [`context_menu_star_hit`]'s, and a menu that added the reverb when you
/// meant to star it would be a menu that closed on the wrong answer.
pub fn context_menu_hit(menu: &ContextMenu, x: f32, y: f32) -> Option<usize> {
    menu.rows
        .iter()
        .zip(menu.entries.iter())
        .enumerate()
        .position(|(index, (row, entry))| {
            entry.enabled
                && row.contains(x, y)
                && menu.room().contains(x, y)
                && !menu.star_rect(index).contains(x, y)
        })
}

/// Keeps the row a star was pressed on where it was, once the menu is laid
/// out again around the new favourites (`new`, from the same anchor).
///
/// > *"sometimes clicking a star just doesnt make any noticable change"*
///
/// Starring a thing adds it to the Favorites section at the top — and every
/// row below moved down under the pointer, so the row now under it was
/// another one, unstarred. The row pressed is found again (the last with its
/// caption: the full list is under the favourites) and the list scrolled to
/// put it back; what scrolling cannot do — a menu that fits has nothing to
/// scroll — is returned, and the caller lays the menu out that much higher.
/// Zero when it is in place, and for a menu in columns, which reflows.
pub fn keep_starred_row_in_place(old: &ContextMenu, index: usize, new: &mut ContextMenu) -> f32 {
    let Some(label) = old.entries.get(index).map(|entry| &entry.label) else {
        return 0.0;
    };
    let Some(now) = new.entries.iter().rposition(|entry| &entry.label == label) else {
        return 0.0;
    };
    if old.columns() > 1 || new.columns() > 1 {
        return 0.0;
    }
    let row = new.row.max(1.0);
    // Where each sits in its own list, unscrolled, from its menu's top.
    let was = old.frame.y + index as f32 * row - old.scroll;
    new.scroll_by(old.scroll - new.scroll);
    let is = new.frame.y + now as f32 * row - new.scroll;
    let before = new.scroll;
    new.scroll_by(is - was);
    let left = (is - was) - (new.scroll - before);
    if left.abs() < 0.5 { 0.0 } else { left }
}

/// Which entry's star `(x, y)` is on, if it is on one.
///
/// A greyed row's star still answers — the kind a channel already is can be
/// a favourite, and un-starring it is not choosing it.
pub fn context_menu_star_hit(menu: &ContextMenu, x: f32, y: f32) -> Option<usize> {
    (0..menu.entries.len()).find(|index| menu.star_rect(*index).contains(x, y))
}

/// What is written in front of the thing you already have.
///
/// The same mark the record button's mode menu uses, because it means the same
/// thing in both places.
pub const CHOSEN_MARK: &str = "\u{2713} ";

/// What is written after a row that asks a second question.
pub(crate) const ASKS_MORE: &str = "\u{2026}";

/// The instrument kinds, as a menu, with nothing starred and no plugins
/// installed — [`super::instrument_menu_rows`] with empty lists, and the
/// one place the rules of that menu are written down.
pub fn instrument_menu_entries(current: Option<fontelle_types::InstrumentKind>) -> Vec<MenuEntry> {
    super::instrument_menu_rows(current, &[], &[])
        .into_iter()
        .map(|(entry, _)| entry)
        .collect()
}

/// A mixer strip's input menu (TDD §15.4): *No input*, then every input
/// the machine has, with the one the strip already records from greyed.
///
/// `inputs` is the list **as it was when the menu opened**, and
/// [`input_menu_choice`] reads the chosen row against the same list — the
/// list used to be asked for again when the row was chosen, and a
/// microphone plugged in or unplugged between the two made the row mean a
/// different device than the one written on it.
pub fn input_menu_entries(current: Option<&str>, inputs: &[String]) -> Vec<MenuEntry> {
    let mut entries = vec![if current.is_none() {
        MenuEntry::disabled("No input")
    } else {
        MenuEntry::new("No input")
    }];
    if inputs.is_empty() {
        entries.push(MenuEntry::disabled("nothing to record from").after_rule());
    }
    for name in inputs {
        entries.push(if current == Some(name.as_str()) {
            MenuEntry::disabled(name)
        } else {
            MenuEntry::new(name)
        });
    }
    entries
}

/// What row `index` of [`input_menu_entries`] means: `Some(None)` clears the
/// input, `Some(Some(name))` chooses one, and `None` is a row that chooses
/// nothing — the *nothing to record from* line, or a row past the end.
pub fn input_menu_choice(inputs: &[String], index: usize) -> Option<Option<String>> {
    match index.checked_sub(1) {
        None => Some(None),
        Some(n) => inputs.get(n).cloned().map(Some),
    }
}

/// The caret drawn after a name being typed.
///
/// A block rather than a bar, because the menu's text is laid out once per
/// keystroke and a blinking caret would want a frame clock the menu does not
/// have. It is there to say *this is listening*, which a static one says.
pub const NAME_CARET: &str = "\u{2588}";

/// The most of a long name the prompt shows.
///
/// Names are not usually long. One that is would otherwise lay a menu out
/// wider than the window, and the end is the half worth seeing — it is where
/// the next letter lands.
const NAME_SHOWN: usize = 40;

/// A menu that asks for a name: a heading carrying what has been typed, and
/// one row to press.
///
/// A menu rather than a dialog of its own, because everything a prompt needs
/// already exists here — it lays out, it draws, it hit-tests, it takes the
/// keyboard while it is open (see the plugin picker, which filters as you
/// type). A second modal shape would be a second set of all of that.
///
/// `title` is what the name is *for*; `typed` is what has been typed so far.
pub fn name_prompt_entries(title: &str, typed: &str) -> Vec<MenuEntry> {
    let shown: String = if typed.chars().count() > NAME_SHOWN {
        let skipped = typed.chars().count() - NAME_SHOWN;
        format!(
            "\u{2026}{}",
            typed.chars().skip(skipped).collect::<String>()
        )
    } else {
        typed.to_string()
    };
    let mut entries = vec![MenuEntry::disabled(if typed.is_empty() {
        format!("{title} \u{2014} type a name{NAME_CARET}")
    } else {
        format!("{title} \u{2014} {shown}{NAME_CARET}")
    })];
    // The window draws its text field over that first row, and the field's
    // placeholder is the title — gone the moment anything is in it. A prompt
    // that opens with a name already in it (yours, the song's) then said
    // nothing about what it was asking, and sharing asks two in a row.
    if !typed.is_empty() {
        entries.push(MenuEntry::disabled(title));
    }
    entries.push(MenuEntry::new(if typed.trim().is_empty() {
        "Untitled".to_string()
    } else {
        shown
    }));
    entries
}

// ------------------------------------------------------------- exporting ---

/// The export prompt's rows: a heading, then the four answers — each a
/// stretch of the song and what happens to its tail. See
/// [`export_menu_choice`] for what each row means.
///
/// > *"when i click export it prompts me with the export options so i can
/// > chose things like time selection, whole song, keep things like reverb
/// > tail or cut short, etc."*
///
/// The two rows that need a time selection are **shown greyed** without
/// one rather than left out: a menu that only ever listed "whole song"
/// would never tell you a selection could be exported at all.
pub fn export_menu_entries(has_selection: bool) -> Vec<MenuEntry> {
    let selection = |label: &str| {
        if has_selection {
            MenuEntry::new(label)
        } else {
            MenuEntry::disabled(label)
        }
    };
    vec![
        MenuEntry::disabled("Export"),
        MenuEntry::new("Whole song, keep the tail"),
        MenuEntry::new("Whole song, cut at the end"),
        selection("Time selection, keep the tail").after_rule(),
        selection("Time selection, cut at the end"),
    ]
}

/// What row `index` of [`export_menu_entries`] asks for — `None` for the
/// heading, for a row past the end, and for a selection row when there is
/// no selection to export.
pub fn export_menu_choice(
    has_selection: bool,
    index: usize,
) -> Option<crate::document::ExportOptions> {
    use crate::document::{ExportOptions, ExportRange, ExportTail};
    let (range, tail) = match index {
        1 => (ExportRange::WholeSong, ExportTail::Keep),
        2 => (ExportRange::WholeSong, ExportTail::Cut),
        3 if has_selection => (ExportRange::Selection, ExportTail::Keep),
        4 if has_selection => (ExportRange::Selection, ExportTail::Cut),
        _ => return None,
    };
    Some(ExportOptions { range, tail })
}

/// The menu a control opens on a right-click: its own name first, greyed —
/// a menu of one entry with no heading is a menu you have to remember what
/// you right-clicked to read — then the clip.
pub fn automate_menu(name: &str) -> Vec<MenuEntry> {
    vec![
        MenuEntry::disabled(name.to_string()),
        MenuEntry::new("Create automation clip").after_rule(),
    ]
}

/// What a row of a knob's right-click menu does — see [`knob_menu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobMenuRow {
    Heading,
    Automate,
    CopyScale,
    PasteScale,
    CopyValue,
    PasteValue,
    TypeValue,
}

/// A knob's right-click menu: [`automate_menu`], the pitch corrector's scale
/// rows when `scale`, then *Copy value* and *Paste value*.
///
/// > *"add ability to right click knobs copy value and right click and paste
/// > value of that knob either on the same knob or another knob flexibly"*
/// > (2026-10-18)
///
/// Paste is greyed, not hidden, until something has been copied — the row
/// says it is there.
pub fn knob_menu(name: &str, scale: bool, can_paste: bool) -> (Vec<MenuEntry>, Vec<KnobMenuRow>) {
    let mut entries = automate_menu(name);
    let mut rows = vec![KnobMenuRow::Heading, KnobMenuRow::Automate];
    if scale {
        entries.push(MenuEntry::new("Copy scale"));
        entries.push(MenuEntry::new("Paste scale"));
        rows.extend([KnobMenuRow::CopyScale, KnobMenuRow::PasteScale]);
    }
    entries.push(MenuEntry::new("Copy value").after_rule());
    rows.push(KnobMenuRow::CopyValue);
    entries.push(if can_paste {
        MenuEntry::new("Paste value")
    } else {
        MenuEntry::disabled("Paste value")
    });
    rows.push(KnobMenuRow::PasteValue);
    // Board report #58 (Ty, 2026-12-03): *"we should have a option to type
    // in the value manually too"* — as Flopsynth's knobs already could.
    entries.push(MenuEntry::new("Type value\u{2026}"));
    rows.push(KnobMenuRow::TypeValue);
    (entries, rows)
}

/// What a row of a vocal track's own menu rows does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VocalTrackChoice {
    /// Bring a UST, USTX, VSQX, MIDI or MusicXML file into this track.
    Import,
    /// Write the track out.
    Export(crate::document::VocalFileFormat),
    Freeze,
    Unfreeze,
    /// Render the roll's selection to a clip on a row below.
    RenderSelection,
}

/// The row menu's extra entry while several rows are selected: each selected
/// row bounced onto a row of its own, as *Render to audio* does one.
///
/// Ty, 2026-12-11: *"right clicking a track while multi selecting a new
/// option [should] appear instead of just rendering one track to audio like
/// right now ... render selected tracks to audio."* "Lanes", because every
/// other entry on that menu calls them lanes.
pub const RENDER_SELECTED_ROWS: &str = "Render selected lanes to audio";
/// The choice *Render selected lanes to audio* opens: every selected lane
/// onto a lane of its own under it, or all of them played together onto one
/// (Ty, 2026-12-11: *"rendering multiple tracks to one"*). With a time
/// selection each is a greyed heading over *Time selection* and *Whole
/// tracks*; without one they are the two answers.
pub const RENDER_EACH_ROW: &str = "Each onto its own lane";
/// See [`RENDER_EACH_ROW`].
pub const RENDER_MIXED_ROWS: &str = "Mixed onto one lane";

/// A vocal track's own rows on its rack menu, after the rack's own: the
/// song files in and out (`docs/vocal-plan.md` §3, *Writing*), and freeze
/// and render (*Hearing*). A frozen track's part is not sung, so there is
/// no selection of it to render.
pub fn vocal_track_menu_entries(frozen: bool) -> Vec<MenuEntry> {
    vec![
        MenuEntry::new("Import vocal file (UST, USTX, VSQX, MIDI, MusicXML)\u{2026}").after_rule(),
        MenuEntry::new("Export MIDI with lyrics\u{2026}"),
        MenuEntry::new("Export USTX\u{2026}"),
        MenuEntry::new(if frozen {
            "Unfreeze track"
        } else {
            "Freeze track"
        }),
        if frozen {
            MenuEntry::disabled("Render selection to clip")
        } else {
            MenuEntry::new("Render selection to clip")
        },
    ]
}

/// What row `row` of [`vocal_track_menu_entries`] asks for.
pub fn vocal_track_menu_choice(row: usize, frozen: bool) -> Option<VocalTrackChoice> {
    use crate::document::VocalFileFormat;
    Some(match row {
        0 => VocalTrackChoice::Import,
        1 => VocalTrackChoice::Export(VocalFileFormat::Midi),
        2 => VocalTrackChoice::Export(VocalFileFormat::Ustx),
        3 if frozen => VocalTrackChoice::Unfreeze,
        3 => VocalTrackChoice::Freeze,
        4 if !frozen => VocalTrackChoice::RenderSelection,
        _ => return None,
    })
}
