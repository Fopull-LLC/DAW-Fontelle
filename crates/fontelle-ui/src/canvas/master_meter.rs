//! A Master's window (Ty, 2026-11-13: *"the master plugin needs a better
//! visual design make it have a better layout some more interesting and
//! immersive buttons and maybe some indicators and monitors and just useful
//! info they might want"*).
//!
//! Top to bottom:
//!
//! - **the monitor deck**: the loudness over the last half minute against the
//!   target line — the picture a mastering engineer watches — beside six
//!   read-outs, each a number over a meter: short-term loudness, the song's,
//!   the leveler's gain, what the ceiling is holding, the peak against the
//!   ceiling, and the stereo correlation (what survives in mono);
//! - **the status line**: in words, how the gain is being set — measured,
//!   listening, off — and the button that measures the song;
//! - **the knobs**, in a card per stage of the chain, laid as the signal
//!   meets them: clean, tone, glue, then space, speakers, loudness.
//!
//! The knobs are an [`InstrumentLayout`] like every other effect's, so the
//! dragging, the automation and the hover are the ones they already have;
//! only where they sit is this window's own.

use std::collections::VecDeque;

use crate::canvas::{InstrumentLayout, InstrumentView};
use crate::layout::Rect;
use crate::theme::Metrics;

/// Below this the song is silent and a loudness is a dash, not a number.
const SILENT_LUFS: f32 = -60.0;

/// The loudness graph's and meters' floor, in LUFS; the top is 0.
pub const MASTER_GRAPH_FLOOR_LUFS: f32 = -42.0;

/// The peak meter's floor, in dBFS.
const PEAK_FLOOR_DB: f32 = -36.0;

/// How far either way the leveler's meter reaches, in dB.
const LEVEL_SPAN_DB: f32 = 12.0;

/// How much ceiling reduction fills its meter, in dB.
const REDUCTION_SPAN_DB: f32 = 6.0;

/// How much the graph remembers: half a minute at ten readings a second.
pub const MASTER_HISTORY_LEN: usize = 300;

const GAP: f32 = 8.0;
const DECK_HEIGHT: f32 = 176.0;
const TILE_WIDTH: f32 = 156.0;
const STATUS_HEIGHT: f32 = 36.0;
const MEASURE_WIDTH: f32 = 148.0;
const CARD_PAD: f32 = 10.0;
/// Between two knobs in a card: the knob grid's own gap.
const CELL_GAP: f32 = 6.0;

/// What a Master's window is told each frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterMeterView {
    pub momentary_lufs: f32,
    pub short_term_lufs: f32,
    /// The song's loudness as it comes out — what a streaming service
    /// would measure.
    pub integrated_lufs: f32,
    /// `None` when leveling is off: there is nothing it aims at.
    pub target_lufs: Option<f32>,
    pub level_db: f32,
    /// The most the ceiling held it down lately, in positive dB.
    pub reduction_db: f32,
    /// The loudest sample lately, in dBFS.
    pub peak_db: f32,
    /// The ceiling it is set to, in dBFS.
    pub ceiling_db: f32,
    /// −1 ..= 1.
    pub correlation: f32,
    /// The song's measure going into the leveler, when it has one saved.
    pub song_lufs: Option<f32>,
    /// Whether the gain is set from a measure rather than from listening.
    pub measured: bool,
    /// Seconds of the song heard while playing.
    pub heard_s: f32,
    /// A measure is running now.
    pub measuring: bool,
}

impl MasterMeterView {
    /// Nothing played, nothing measured.
    pub fn silent(ceiling_db: f32) -> Self {
        Self {
            momentary_lufs: -70.0,
            short_term_lufs: -70.0,
            integrated_lufs: -70.0,
            target_lufs: Some(-14.0),
            level_db: 0.0,
            reduction_db: 0.0,
            peak_db: -90.0,
            ceiling_db,
            correlation: 0.0,
            song_lufs: None,
            measured: false,
            heard_s: 0.0,
            measuring: false,
        }
    }
}

/// A meter under a read-out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterBar {
    /// 0 ..= 1 along the bar.
    pub fill: f32,
    /// Filled from the middle out (a gain, a correlation) rather than from
    /// the left.
    pub from_middle: bool,
    /// A line across it: the target on a loudness, the ceiling on the peak.
    pub mark: Option<f32>,
}

/// One of the deck's six read-outs.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterTile {
    pub caption: &'static str,
    pub value: String,
    pub bar: MeterBar,
}

fn along(value: f32, floor: f32, top: f32) -> f32 {
    ((value - floor) / (top - floor)).clamp(0.0, 1.0)
}

fn lufs_value(lufs: f32) -> String {
    if lufs <= SILENT_LUFS {
        "\u{2014}".to_string()
    } else {
        format!("{lufs:.1} LUFS")
    }
}

fn lufs_bar(lufs: f32, target: Option<f32>) -> MeterBar {
    MeterBar {
        fill: if lufs <= SILENT_LUFS {
            0.0
        } else {
            along(lufs, MASTER_GRAPH_FLOOR_LUFS, 0.0)
        },
        from_middle: false,
        mark: target.map(|t| along(t, MASTER_GRAPH_FLOOR_LUFS, 0.0)),
    }
}

/// The six read-outs, in the order the deck lays them (two across, three
/// down). The same function the window shapes from and draws from.
pub fn master_tiles(view: &MasterMeterView) -> [MasterTile; 6] {
    let silent_peak = view.peak_db <= SILENT_LUFS;
    [
        MasterTile {
            caption: "Short-term",
            value: lufs_value(view.short_term_lufs),
            bar: lufs_bar(view.short_term_lufs, view.target_lufs),
        },
        MasterTile {
            caption: "Song",
            value: lufs_value(view.integrated_lufs),
            bar: lufs_bar(view.integrated_lufs, view.target_lufs),
        },
        MasterTile {
            caption: "Leveler",
            value: format!("{:+.1} dB", view.level_db),
            bar: MeterBar {
                fill: along(view.level_db, -LEVEL_SPAN_DB, LEVEL_SPAN_DB),
                from_middle: true,
                mark: None,
            },
        },
        MasterTile {
            caption: "Ceiling",
            // A ceiling holding nothing is no cut at all, not a "-0.0".
            value: if view.reduction_db < 0.05 {
                "0.0 dB".to_string()
            } else {
                format!("{:.1} dB", -view.reduction_db)
            },
            bar: MeterBar {
                fill: along(view.reduction_db, 0.0, REDUCTION_SPAN_DB),
                from_middle: false,
                mark: None,
            },
        },
        MasterTile {
            caption: "Peak",
            value: if silent_peak {
                "\u{2014}".to_string()
            } else {
                format!("{:.1} dBFS", view.peak_db)
            },
            bar: MeterBar {
                fill: if silent_peak {
                    0.0
                } else {
                    along(view.peak_db, PEAK_FLOOR_DB, 0.0)
                },
                from_middle: false,
                mark: Some(along(view.ceiling_db, PEAK_FLOOR_DB, 0.0)),
            },
        },
        MasterTile {
            caption: "Stereo",
            value: format!("{:+.2}", view.correlation),
            bar: MeterBar {
                fill: along(view.correlation, -1.0, 1.0),
                from_middle: true,
                mark: None,
            },
        },
    ]
}

/// The status line: how the gain is being set, in words.
pub fn master_status(view: &MasterMeterView) -> String {
    if view.measuring {
        return "Measuring the song\u{2026}".to_string();
    }
    let Some(target) = view.target_lufs else {
        return "Leveling is off \u{2014} the song goes out as loud as it was mixed.".to_string();
    };
    match view.song_lufs {
        Some(song) if view.measured => format!(
            "One gain for the whole song \u{2014} it measured {song:.1} LUFS, so it is set \
             {:+.1} dB to land on {target:.0} LUFS.",
            view.level_db
        ),
        _ if view.heard_s >= 1.0 => format!(
            "Listening \u{2014} {:.0} s heard so far. Measure the song for one steady gain \
             from the first bar.",
            view.heard_s.floor()
        ),
        _ => "Not measured yet. Measure the song, or play it through, and the leveler sets \
              one gain for all of it."
            .to_string(),
    }
}

/// Where the deck's parts and the cards are.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MasterDeckLayout {
    pub graph: Rect,
    /// Two across, three down, in [`master_tiles`]' order.
    pub tiles: [Rect; 6],
    pub status: Rect,
    pub measure: Rect,
    /// One card per stage, by the group it holds.
    pub cards: Vec<(usize, Rect)>,
}

/// A card's width for `cells` knobs in one row.
fn card_width(cells: usize) -> f32 {
    use crate::canvas::CELL_WIDTH;
    2.0 * CARD_PAD + cells as f32 * CELL_WIDTH + cells.saturating_sub(1) as f32 * CELL_GAP
}

/// The stages packed into rows across `width`, each as wide as its knobs
/// in one row; a row's spare width is shared out after.
fn card_rows(view: &InstrumentView, width: f32) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0;
    for (index, group) in view.groups.iter().enumerate() {
        let w = card_width(group.params.len().max(1));
        match rows.last_mut() {
            Some(row) if used + GAP + w <= width + 0.5 => {
                row.push(index);
                used += GAP + w;
            }
            _ => {
                rows.push(vec![index]);
                used = w;
            }
        }
    }
    rows
}

/// The widest row a Master's stages want: three to a row, as the signal
/// meets them.
fn natural_width(view: &InstrumentView) -> f32 {
    view.groups
        .chunks(3)
        .map(|row| {
            row.iter()
                .map(|g| card_width(g.params.len().max(1)))
                .sum::<f32>()
                + GAP * row.len().saturating_sub(1) as f32
        })
        .fold(0.0, f32::max)
}

/// The window's size: wide enough for three stages to a row, tall enough
/// for the deck and every card with no scrolling.
pub fn master_window_size(metrics: &Metrics, view: &InstrumentView) -> (u32, u32) {
    let width = natural_width(view).max(2.0 * TILE_WIDTH + GAP + 360.0);
    let body = Rect::new(0.0, 0.0, width, 10_000.0);
    let (layout, _) = master_layout(body, metrics, view);
    // The header, the preset bar and the margins round the body, as the
    // editor window lays them — asked of it rather than guessed.
    let probe = crate::layout::editor_window_layout(1_000.0, 1_000.0, metrics).body;
    let (chrome_w, chrome_h) = (1_000.0 - probe.width, 1_000.0 - probe.height);
    (
        (width + chrome_w).ceil() as u32,
        (layout.content_height + chrome_h + 2.0).ceil() as u32,
    )
}

/// Lays a Master's window out over `body`: its knobs as an
/// [`InstrumentLayout`], and the deck and cards around them.
pub fn master_layout(
    body: Rect,
    metrics: &Metrics,
    view: &InstrumentView,
) -> (InstrumentLayout, MasterDeckLayout) {
    use crate::canvas::{CELL_HEIGHT, CELL_WIDTH};
    let mut y = body.y;
    let name = Rect::new(body.x, y, body.width, metrics.row_height).clamped();
    y += metrics.row_height + GAP;

    // The deck: the graph takes what the tiles leave.
    let tiles_width = 2.0 * TILE_WIDTH + GAP;
    let graph = Rect::new(
        body.x,
        y,
        (body.width - tiles_width - GAP).max(0.0),
        DECK_HEIGHT,
    );
    let tile_height = (DECK_HEIGHT - 2.0 * GAP) / 3.0;
    let tiles = std::array::from_fn(|i| {
        Rect::new(
            graph.right() + GAP + (i % 2) as f32 * (TILE_WIDTH + GAP),
            y + (i / 2) as f32 * (tile_height + GAP),
            TILE_WIDTH,
            tile_height,
        )
    });
    y += DECK_HEIGHT + GAP;
    let status = Rect::new(body.x, y, body.width, STATUS_HEIGHT);
    let measure = Rect::new(
        status.right() - MEASURE_WIDTH - 5.0,
        status.y + 5.0,
        MEASURE_WIDTH,
        STATUS_HEIGHT - 10.0,
    );
    y += STATUS_HEIGHT + GAP + 4.0;

    // The cards, a row at a time, each row stretched across the body.
    let mut headings = Vec::new();
    let mut cells = Vec::new();
    let mut cards = Vec::new();
    for row in card_rows(view, body.width) {
        let natural: f32 = row
            .iter()
            .map(|&g| card_width(view.groups[g].params.len().max(1)))
            .sum::<f32>()
            + GAP * row.len().saturating_sub(1) as f32;
        let spare = ((body.width - natural) / row.len() as f32).max(0.0);
        let mut x = body.x;
        let mut row_bottom = y;
        for &g in &row {
            let count = view.groups[g].params.len();
            let width = (card_width(count.max(1)) + spare).min(body.right() - x);
            // Knobs that do not fit one row wrap inside their card.
            let across = (((width - 2.0 * CARD_PAD + CELL_GAP) / (CELL_WIDTH + CELL_GAP)).floor()
                as usize)
                .max(1);
            let rows = count.div_ceil(across).max(1);
            let heading = Rect::new(
                x + CARD_PAD,
                y + 4.0,
                (width - 2.0 * CARD_PAD).max(0.0),
                metrics.row_height,
            );
            headings.push((g, heading));
            let top = heading.bottom() + 2.0;
            for n in 0..count {
                cells.push((
                    g,
                    n,
                    Rect::new(
                        x + CARD_PAD + (n % across) as f32 * (CELL_WIDTH + CELL_GAP),
                        top + (n / across) as f32 * (CELL_HEIGHT + CELL_GAP),
                        CELL_WIDTH,
                        CELL_HEIGHT,
                    ),
                ));
            }
            let height = top - y
                + rows as f32 * CELL_HEIGHT
                + rows.saturating_sub(1) as f32 * CELL_GAP
                + CARD_PAD;
            cards.push((g, Rect::new(x, y, width, height)));
            row_bottom = row_bottom.max(y + height);
            x += width + GAP;
        }
        y = row_bottom + GAP;
    }

    (
        InstrumentLayout {
            body,
            name,
            keys: Vec::new(),
            headings,
            cells,
            content_height: (y - GAP - body.y).max(0.0),
        },
        MasterDeckLayout {
            graph,
            tiles,
            status,
            measure,
            cards,
        },
    )
}

/// Whether `(x, y)` is on the Measure button.
pub fn master_hit(deck: &MasterDeckLayout, x: f32, y: f32) -> bool {
    deck.measure.contains(x, y)
}

/// The loudness over the last half minute, for the deck's graph: a reading
/// pushed ten times a second.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MasterHistory {
    short_term: VecDeque<f32>,
    momentary: VecDeque<f32>,
}

impl MasterHistory {
    pub fn push(&mut self, short_term: f32, momentary: f32) {
        for (line, value) in [
            (&mut self.short_term, short_term),
            (&mut self.momentary, momentary),
        ] {
            if line.len() == MASTER_HISTORY_LEN {
                line.pop_front();
            }
            line.push_back(value);
        }
    }

    pub fn clear(&mut self) {
        self.short_term.clear();
        self.momentary.clear();
    }

    /// The short-term line across `graph`, oldest first, newest at the
    /// right edge.
    pub fn trace(&self, graph: Rect) -> Vec<(f32, f32)> {
        line(&self.short_term, graph)
    }

    /// The momentary line, the same way.
    pub fn momentary(&self, graph: Rect) -> Vec<(f32, f32)> {
        line(&self.momentary, graph)
    }
}

fn line(values: &VecDeque<f32>, graph: Rect) -> Vec<(f32, f32)> {
    let step = graph.width / (MASTER_HISTORY_LEN - 1) as f32;
    let n = values.len();
    values
        .iter()
        .enumerate()
        .map(|(i, lufs)| {
            (
                graph.right() - (n - 1 - i) as f32 * step,
                master_lufs_y(graph, *lufs),
            )
        })
        .collect()
}

/// How high a loudness sits on the graph: 0 LUFS at the top, the floor at
/// the bottom.
pub fn master_lufs_y(graph: Rect, lufs: f32) -> f32 {
    graph.bottom() - along(lufs, MASTER_GRAPH_FLOOR_LUFS, 0.0) * graph.height
}

/// The big number's style: the needle, read across the room.
pub const MASTER_BIG_STYLE: crate::text::TextStyle = crate::text::TextStyle::from_tenths(340, 600);

/// Where the graph's scale lines are, in LUFS.
pub const MASTER_AXIS_LUFS: [f32; 6] = [-6.0, -12.0, -18.0, -24.0, -30.0, -36.0];

pub fn master_axis_label(lufs: f32) -> String {
    format!("{lufs:.0}")
}

pub fn master_target_label(target: f32) -> String {
    format!("target {target:.0} LUFS")
}

/// The big number: the short-term loudness, or a dash in silence.
pub fn master_big(view: &MasterMeterView) -> String {
    if view.short_term_lufs <= SILENT_LUFS {
        "\u{2014}".to_string()
    } else {
        format!("{:.1}", view.short_term_lufs)
    }
}

/// What the button says.
pub fn master_measure_caption(view: &MasterMeterView) -> &'static str {
    if view.measuring {
        "Measuring\u{2026}"
    } else if view.measured {
        "Measure again"
    } else {
        "Measure song"
    }
}

/// Every string the window draws, by size: small, regular, and the one
/// big number — shaped from this so the two never disagree.
pub fn master_strings(view: &MasterMeterView) -> (Vec<String>, Vec<String>, String) {
    let tiles = master_tiles(view);
    let mut small: Vec<String> = tiles.iter().map(|t| t.caption.to_string()).collect();
    small.extend(MASTER_AXIS_LUFS.iter().map(|l| master_axis_label(*l)));
    small.push("LUFS short-term".to_string());
    if let Some(target) = view.target_lufs {
        small.push(master_target_label(target));
    }
    let mut regular: Vec<String> = tiles.into_iter().map(|t| t.value).collect();
    regular.push(master_status(view));
    regular.push(master_measure_caption(view).to_string());
    (small, regular, master_big(view))
}
