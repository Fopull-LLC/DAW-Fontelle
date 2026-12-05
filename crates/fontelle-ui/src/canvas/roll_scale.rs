//! The piano roll's scale tool: which rows a key dims, which key each note
//! fits to, and the two menus the toolbar's chips drop.
//!
//! > *"a scale tool so you can chose between any note and the mode or
//! > whatever and it will snap all of your notes to that scale and dim out
//! > all the lanes that arent in that scale."*
//!
//! The key itself is the song's (`Project::key`); this is only what the roll
//! does with it. The catalogue is `fontelle_types::SCALES`.

use fontelle_model::{Arena, Note};
use fontelle_types::{KeyScale, NoteId, PITCH_NAMES, SCALES, ScaleFamily, fit_to_scale};

use super::KeyStyle;
use super::menu::{CHOSEN_MARK, MenuEntry};

/// A key as the roll uses it: the root's pitch class and the twelve-bit mask
/// of the pitch classes in it (bit 0 is C).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollScale {
    pub root: u8,
    pub mask: u16,
}

impl RollScale {
    /// `None` for a scale this build does not know.
    pub fn of(key: &KeyScale) -> Option<Self> {
        key.mask().map(|mask| Self {
            root: key.root % 12,
            mask,
        })
    }

    pub fn contains(self, key: u8) -> bool {
        self.mask & (1 << (key % 12)) != 0
    }
}

/// How one row of the grid is shaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowShade {
    Plain,
    /// A black key's row, when there is no scale — the keyboard's own
    /// pattern, which a scale replaces.
    Accidental,
    /// Outside the scale: dimmed.
    OutOfScale,
    /// The scale's root, in every octave, so the key can be read at a glance.
    Root,
    /// A key the instrument does not play. Wins over everything: a row that
    /// makes no sound says so whatever the scale thinks of it.
    Dead,
}

/// The one decision about a row's shade, shared by the grid and the tests.
pub fn row_shade(key: u8, plays: bool, style: KeyStyle, scale: Option<RollScale>) -> RowShade {
    if !plays {
        return RowShade::Dead;
    }
    match scale {
        Some(scale) if key % 12 == scale.root => RowShade::Root,
        Some(scale) if !scale.contains(key) => RowShade::OutOfScale,
        Some(_) => RowShade::Plain,
        None if style == KeyStyle::Piano && matches!(key % 12, 1 | 3 | 6 | 8 | 10) => {
            RowShade::Accidental
        }
        None => RowShade::Plain,
    }
}

/// The notes that are out of the scale and the key each fits to — `only`
/// when it names any, every note otherwise. Notes already in are left out, so
/// fitting twice is nothing the second time.
pub fn scale_fit(notes: &Arena<NoteId, Note>, only: &[NoteId], mask: u16) -> Vec<(NoteId, u8)> {
    notes
        .iter()
        .filter(|(id, _)| only.is_empty() || only.contains(id))
        .filter_map(|(id, note)| {
            let key = fit_to_scale(note.key, mask);
            (key != note.key).then_some((id, key))
        })
        .collect()
}

/// [`scale_fit`] and [`scale_fit_paths`] for a clip whose key changes inside
/// it (#59): each note fitted to the key where it starts — `base` before the
/// first of `spans` (clip ticks, ascending), each span's from its tick on. A
/// note in a stretch with no key is left alone.
#[allow(clippy::type_complexity)]
pub fn scale_fit_spans(
    notes: &Arena<NoteId, Note>,
    only: &[NoteId],
    base: Option<RollScale>,
    spans: &[(fontelle_types::Tick, Option<RollScale>)],
) -> (
    Vec<(NoteId, u8)>,
    Vec<(NoteId, Vec<fontelle_model::PathPoint>)>,
) {
    let key_at = |tick: fontelle_types::Tick| {
        spans
            .iter()
            .rev()
            .find(|(at, _)| *at <= tick)
            .map_or(base, |(_, scale)| *scale)
    };
    let mut fitted = Vec::new();
    let mut paths = Vec::new();
    // Grouped by mask so each note goes through the one-key fit it would get
    // in a clip of that key alone.
    let mut by_mask: Vec<(u16, Vec<NoteId>)> = Vec::new();
    for (id, note) in notes.iter() {
        if !only.is_empty() && !only.contains(&id) {
            continue;
        }
        let Some(scale) = key_at(note.start) else {
            continue;
        };
        match by_mask.iter_mut().find(|(mask, _)| *mask == scale.mask) {
            Some((_, ids)) => ids.push(id),
            None => by_mask.push((scale.mask, vec![id])),
        }
    }
    for (mask, ids) in by_mask {
        fitted.extend(scale_fit(notes, &ids, mask));
        paths.extend(scale_fit_paths(notes, &ids, mask));
    }
    (fitted, paths)
}

/// The roll's grid in columns, each shaded by its own key: `base` until the
/// first of `spans` (clip ticks, ascending), then each span's. Only the
/// columns in view, as `(left, right, key)` in screen points.
pub fn roll_scale_columns(
    view: &super::RollView,
    grid: crate::layout::Rect,
    base: Option<RollScale>,
    spans: &[(fontelle_types::Tick, Option<RollScale>)],
) -> Vec<(f32, f32, Option<RollScale>)> {
    let mut columns: Vec<(f32, f32, Option<RollScale>)> = vec![(grid.x, grid.right(), base)];
    for (tick, scale) in spans {
        let x = super::tick_to_x(view, grid, *tick);
        if x >= grid.right() {
            break;
        }
        let last = columns.last_mut().expect("one column at least");
        if x <= grid.x {
            // Scrolled past: the view starts in this key.
            last.2 = *scale;
            continue;
        }
        last.1 = x;
        columns.push((x, grid.right(), *scale));
    }
    columns
}

/// The sliding notes whose paths land outside the scale, and the path each
/// fits to — measured from the key [`scale_fit`] gives the note, so the two
/// together put every point it reaches in the scale.
pub fn scale_fit_paths(
    notes: &Arena<NoteId, Note>,
    only: &[NoteId],
    mask: u16,
) -> Vec<(NoteId, Vec<fontelle_model::PathPoint>)> {
    notes
        .iter()
        .filter(|(id, note)| note.has_path() && (only.is_empty() || only.contains(id)))
        .filter_map(|(id, note)| {
            let key = i16::from(fit_to_scale(note.key, mask));
            let path: Vec<fontelle_model::PathPoint> = note
                .path
                .iter()
                .map(|point| {
                    let reached = (i16::from(note.key) + i16::from(point.offset)).clamp(0, 127);
                    let fitted = i16::from(fit_to_scale(reached as u8, mask));
                    fontelle_model::PathPoint {
                        at: point.at,
                        offset: (fitted - key).clamp(-128, 127) as i8,
                    }
                })
                .collect();
            (path != note.path).then_some((id, path))
        })
        .collect()
}

/// How many characters the scale chip shows before it cuts a name short.
const CHIP_CHARS: usize = 14;

/// What the scale chip says: the scale's name, or *scale* when there is
/// none, with the caret every chip that drops a list carries.
pub fn scale_caption(key: Option<&KeyScale>) -> String {
    let name = key
        .and_then(|key| fontelle_types::scale(&key.scale))
        .map_or_else(|| "scale".to_string(), |s| s.name.to_lowercase());
    let name = if name.chars().count() > CHIP_CHARS {
        let cut: String = name.chars().take(CHIP_CHARS - 1).collect();
        format!("{}\u{2026}", cut.trim_end())
    } else {
        name
    };
    format!("{name} \u{25be}")
}

/// What the root chip says.
pub fn root_caption(root: u8) -> String {
    format!("{} \u{25be}", PITCH_NAMES[usize::from(root % 12)])
}

/// The twelve roots, the current one ticked.
pub fn root_menu(current: u8) -> Vec<MenuEntry> {
    PITCH_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            MenuEntry::new(if i == usize::from(current % 12) {
                format!("{CHOSEN_MARK}{name}")
            } else {
                format!("   {name}")
            })
        })
        .collect()
}

/// What a row of the scale menu means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleMenuRow {
    Heading,
    /// *Find my scale…*: the scales the notes could be in, best first
    /// ([`find_scale_menu`]).
    FindScale,
    /// Turn the scale off. The notes stay where they are.
    NoScale,
    /// Fit the notes to the scale that is on — for notes drawn with Alt, or
    /// brought in from elsewhere since.
    FitNotes,
    /// Put the key that is on on the clipboard, in plain words
    /// (`fontelle_types::scale_text`).
    CopyScale,
    /// Make the key on the clipboard the song's — only listed when there is
    /// one, and named.
    PasteScale,
    /// The notes of the key that is on, from its root. Pressed, they are
    /// copied — the row is there to be read, and a greyed row in this menu
    /// is a heading too faint to read across a room.
    CopyNotes,
    /// A key change at this bar (board report #59), starting as the key
    /// that is there; the key boxes then set it.
    AddKeyChange(u32),
    /// The key change at this bar, taken away.
    RemoveKeyChange(u32),
    Scale(&'static str),
}

/// The scale chooser's rows for what has been typed, and what each means.
///
/// Every scale under its family's heading; typing keeps the scales any of
/// whose names match (`fontelle_types::scale_matches`) and the headings of
/// the families they are in.
pub fn scale_menu(query: &str, current: Option<&KeyScale>) -> (Vec<MenuEntry>, Vec<ScaleMenuRow>) {
    scale_menu_with(query, current, None)
}

/// [`scale_menu`], with the key the clipboard holds (`pasted`), if it holds
/// one.
///
/// Ty: a "Copy scale" / "Paste scale" between this chooser and the pitch
/// corrector's, *"when the clipboard holds a scale, show 'Paste <scale>'"*,
/// and the notes of the scale that is on, in the menu. Those rows are with
/// the menu's other actions, so only while nothing has been typed: a filter
/// is a search for a scale.
pub fn scale_menu_with(
    query: &str,
    current: Option<&KeyScale>,
    pasted: Option<&KeyScale>,
) -> (Vec<MenuEntry>, Vec<ScaleMenuRow>) {
    let query = query.trim();
    let mut entries = vec![MenuEntry::disabled(if query.is_empty() {
        "Scales \u{2014} type to filter".to_string()
    } else {
        format!("Scales \u{2014} {query}")
    })];
    let mut rows = vec![ScaleMenuRow::Heading];

    if query.is_empty() {
        entries.push(MenuEntry::new("   Find my scale\u{2026}"));
        rows.push(ScaleMenuRow::FindScale);
        entries.push(MenuEntry::new(match current {
            None => format!("{CHOSEN_MARK}No scale"),
            Some(_) => "   No scale".to_string(),
        }));
        rows.push(ScaleMenuRow::NoScale);
        let fit = format!(
            "   Fit notes to {}",
            current.map_or("the scale".into(), KeyScale::label)
        );
        entries.push(if current.is_some() {
            MenuEntry::new(fit)
        } else {
            MenuEntry::disabled(fit)
        });
        rows.push(ScaleMenuRow::FitNotes);
        entries.push(match current {
            Some(key) => MenuEntry::new(format!("   Copy {}", fontelle_types::scale_text(key))),
            None => MenuEntry::disabled("   Copy scale"),
        });
        rows.push(ScaleMenuRow::CopyScale);
        if let Some(key) = pasted {
            entries.push(MenuEntry::new(format!(
                "   Paste {}",
                fontelle_types::scale_text(key)
            )));
            rows.push(ScaleMenuRow::PasteScale);
        }
        // The notes of the key that is on, from its root: what "A minor"
        // *is*, for whoever has to play it.
        if let Some(key) = current {
            let notes = fontelle_types::scale_notes(key);
            if !notes.is_empty() {
                entries.push(MenuEntry::new(format!("   Notes: {}", notes.join("  "))));
                rows.push(ScaleMenuRow::CopyNotes);
            }
        }
    }

    let chosen = current.map(|key| key.scale.as_str());
    let mut found = false;
    for family in ScaleFamily::ALL {
        let mut heading = false;
        for scale in SCALES
            .iter()
            .filter(|s| s.family == family && fontelle_types::scale_matches(s, query))
        {
            if !heading {
                entries.push(MenuEntry::disabled(family.label()).after_rule());
                rows.push(ScaleMenuRow::Heading);
                heading = true;
            }
            entries.push(MenuEntry::new(if chosen == Some(scale.id) {
                format!("{CHOSEN_MARK}{}", scale.name)
            } else {
                format!("   {}", scale.name)
            }));
            rows.push(ScaleMenuRow::Scale(scale.id));
            found = true;
        }
    }
    if !found {
        entries.push(MenuEntry::disabled("nothing matches"));
        rows.push(ScaleMenuRow::Heading);
    }
    (entries, rows)
}

/// *Find my scale…*'s list: a heading, then a row a candidate — its key and
/// the other keys of the same notes, how well the notes fit, and the notes
/// outside it. Hovering a row previews it; choosing one sets the key and
/// moves nothing.
pub fn find_scale_menu(finding: &fontelle_types::ScaleFinding) -> Vec<MenuEntry> {
    let heading = if finding.rows.is_empty() {
        "No notes to go by yet".to_string()
    } else if finding.few_notes {
        "Only a few notes \u{2014} many scales fit them".to_string()
    } else {
        "Your notes fit \u{2014} hover to see, click to set the key".to_string()
    };
    let mut entries = vec![MenuEntry::disabled(heading)];
    for row in &finding.rows {
        let mut label = row.key.label();
        if let Some(other) = row.also.first() {
            label.push_str(&format!(" \u{2014} or {}", other.label()));
        }
        label.push_str(&format!(" \u{b7} {:.0}%", row.fit * 100.0));
        if !row.out.is_empty() {
            let names: Vec<&str> = row
                .out
                .iter()
                .map(|pc| PITCH_NAMES[usize::from(*pc % 12)])
                .collect();
            let count = row.out.len();
            label.push_str(&format!(
                " \u{b7} {count} note{} out ({})",
                if count == 1 { "" } else { "s" },
                names.join(", ")
            ));
        }
        entries.push(MenuEntry::new(label));
    }
    entries
}
