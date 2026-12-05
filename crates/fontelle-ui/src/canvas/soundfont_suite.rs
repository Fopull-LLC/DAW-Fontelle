//! The SoundFont suite's window (board report #64, `docs/soundfont-suite.md`
//! §6): a soundfont channel's instrument shown as what it is — a stack of
//! layers, each a font's preset — rather than as a wall of knobs.
//!
//! > W, relaying the board: *"an instrument holds a stack of SoundFont
//! > layers … a layer overview: one waveform of all the layer's samples
//! > averaged and start-aligned, with a draggable start point … labelled
//! > 'Click to edit samples' … a sample detail view … a real instrument
//! > window with visuals instead of a wall of knobs."*
//!
//! Three pages under two tabs. **Layers**: the instrument's card (the
//! channel's level and place), then a card per layer — its header (grip,
//! name, mute, solo, remove), its eight knobs, and its picture with the
//! start line — then *+ Add layer*. **Samples**, reached from a layer's
//! *Click to edit samples*: a row per sample, its name and ranges, its
//! waveform with its own start, and its knobs; *‹ Back to layers* over
//! them. **All controls**: the panel every soundfont channel had, so
//! nothing it could reach is out of reach.
//!
//! The knobs are an ordinary [`InstrumentLayout`] over a view made here
//! from the suite ([`suite_controls`]) — so a drag, a fine drag, a typed
//! value, a reset and *Automate* are the instrument window's own, and only
//! where the cells sit is this module's. Geometry and hit-testing only, and
//! both pure, for the reason §2.5 gives.

use crate::document::SoundfontSuiteView;
use crate::layout::Rect;
use crate::theme::Metrics;

use super::{
    CELL_HEIGHT, CELL_WIDTH, InstrumentGroup, InstrumentLayout, InstrumentView, MIXER_GAIN,
    instrument_layout,
};

/// Around the page and between its cards.
pub const SUITE_PAD: f32 = 14.0;
/// The tab row across the top.
pub const SUITE_TABS: f32 = 30.0;
/// A card's header: the grip, the name, mute, solo, remove.
pub const SUITE_HEADER: f32 = 34.0;
/// A layer's picture.
pub const SUITE_PICTURE: f32 = 78.0;
/// The *Click to edit samples* strip under it.
pub const SUITE_EDIT: f32 = 24.0;
/// A sample's row on the Samples page: its knobs' height and some.
pub const SUITE_ZONE_ROW: f32 = CELL_HEIGHT + 16.0;
/// Inside a card, either side of its cells.
const CARD_PAD: f32 = 12.0;
const CELL_GAP: f32 = 6.0;
/// A header's square buttons.
const HEADER_BUTTON: f32 = 26.0;
const GRIP: f32 = 22.0;
/// The column of words in front of a sample's waveform.
const ZONE_INFO: f32 = 168.0;
/// The fewest knobs a sample's row makes room for. As many as the layer's
/// busiest sample has, past that, so every waveform in it is as wide as the
/// next and none gives room to knobs nobody in the layer has.
const ZONE_KNOBS: usize = 3;
/// The instrument card's name, in front of its knobs on the one row.
const INSTRUMENT_NAME: f32 = 150.0;
const BUTTON_H: f32 = 30.0;
const ADD_W: f32 = 150.0;
const BACK_W: f32 = 150.0;
const TAB_W: f32 = 112.0;
/// The width the window opens at: eight knobs across a card.
pub const SUITE_WIDTH: u32 = 980;
/// The most it grows to before it scrolls.
pub const SUITE_MAX_HEIGHT: u32 = 900;

/// The two tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuiteTab {
    Layers,
    Controls,
}

impl SuiteTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Layers => "Layers",
            Self::Controls => "All controls",
        }
    }
}

/// Which page the window is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SuitePage {
    #[default]
    Layers,
    /// The samples of the layer with this id.
    Samples(u32),
    Controls,
}

impl SuitePage {
    pub fn tab(self) -> SuiteTab {
        match self {
            Self::Controls => SuiteTab::Controls,
            _ => SuiteTab::Layers,
        }
    }
}

/// What a press on the page's own chrome landed on. A press on a knob is
/// not one of these: it is [`super::instrument_hit`]'s, on
/// [`SuiteLayout::controls`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuiteHit {
    Tab(SuiteTab),
    /// *+ Add layer*.
    Add,
    /// *‹ Back to layers*.
    Back,
    /// A layer's grip, by its id: dragged to reorder.
    Grip(u32),
    /// Its name: the picker, to put another preset in its place.
    Name(u32),
    Mute(u32),
    Solo(u32),
    Remove(u32),
    /// Its picture: a press or a drag puts the layer's start there.
    Overview(u32),
    /// *Click to edit samples*.
    Edit(u32),
    /// A sample's waveform, by its place in the patch's layers: a press or
    /// a drag puts the sample's own start there.
    Zone(usize),
}

/// One layer's card.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SuiteCard {
    pub id: u32,
    pub frame: Rect,
    pub header: Rect,
    pub grip: Rect,
    pub name: Rect,
    pub mute: Rect,
    pub solo: Rect,
    /// [`Rect::ZERO`] on the only layer: an instrument keeps one.
    pub remove: Rect,
    pub picture: Rect,
    pub edit: Rect,
}

/// One sample's row on the Samples page.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SuiteZoneRow {
    /// Its place in the patch's layers.
    pub layer: usize,
    pub frame: Rect,
    /// The name and the ranges.
    pub info: Rect,
    pub picture: Rect,
}

/// Where everything on the window is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SuiteLayout {
    pub body: Rect,
    pub tabs: Vec<(SuiteTab, Rect)>,
    /// The part under the tabs, which scrolls.
    pub view: Rect,
    /// The instrument's card on the Layers page.
    pub instrument: Rect,
    pub cards: Vec<SuiteCard>,
    pub zones: Vec<SuiteZoneRow>,
    /// *+ Add layer*, when another fits.
    pub add: Rect,
    /// *‹ Back to layers* and the trail beside it, on the Samples page.
    pub back: Rect,
    pub trail: Rect,
    /// The knobs, in their cards: the window's gestures read this exactly
    /// as they read the knob grid's.
    pub controls: InstrumentLayout,
    /// How tall the page under the tabs is, unscrolled.
    pub content_height: f32,
    /// The scroll it was laid out at, after clamping.
    pub scroll: f32,
}

impl SuiteLayout {
    /// Where `hit` is, when it is wholly in view.
    pub fn rect_of(&self, hit: SuiteHit) -> Option<Rect> {
        let r = match hit {
            SuiteHit::Tab(tab) => self.tabs.iter().find(|(t, _)| *t == tab)?.1,
            SuiteHit::Add => self.add,
            SuiteHit::Back => self.back,
            SuiteHit::Zone(layer) => self.zones.iter().find(|z| z.layer == layer)?.picture,
            SuiteHit::Grip(id)
            | SuiteHit::Name(id)
            | SuiteHit::Mute(id)
            | SuiteHit::Solo(id)
            | SuiteHit::Remove(id)
            | SuiteHit::Overview(id)
            | SuiteHit::Edit(id) => {
                let card = self.cards.iter().find(|c| c.id == id)?;
                match hit {
                    SuiteHit::Grip(_) => card.grip,
                    SuiteHit::Name(_) => card.name,
                    SuiteHit::Mute(_) => card.mute,
                    SuiteHit::Solo(_) => card.solo,
                    SuiteHit::Remove(_) => card.remove,
                    SuiteHit::Overview(_) => card.picture,
                    _ => card.edit,
                }
            }
        };
        let tab = matches!(hit, SuiteHit::Tab(_));
        (!r.is_empty() && (tab || within(self.view, r))).then_some(r)
    }

    /// Every piece of chrome on the page, for the hit test and the hover.
    fn pieces(&self) -> Vec<(SuiteHit, Rect)> {
        let mut out: Vec<(SuiteHit, Rect)> = self
            .tabs
            .iter()
            .map(|(t, r)| (SuiteHit::Tab(*t), *r))
            .collect();
        out.push((SuiteHit::Add, self.add));
        out.push((SuiteHit::Back, self.back));
        for c in &self.cards {
            out.extend([
                (SuiteHit::Grip(c.id), c.grip),
                (SuiteHit::Mute(c.id), c.mute),
                (SuiteHit::Solo(c.id), c.solo),
                (SuiteHit::Remove(c.id), c.remove),
                (SuiteHit::Name(c.id), c.name),
                (SuiteHit::Overview(c.id), c.picture),
                (SuiteHit::Edit(c.id), c.edit),
            ]);
        }
        for z in &self.zones {
            out.push((SuiteHit::Zone(z.layer), z.picture));
        }
        out
    }
}

/// Whether `r` is wholly inside `view`.
fn within(view: Rect, r: Rect) -> bool {
    r.y >= view.y - 0.5 && r.bottom() <= view.bottom() + 0.5
}

/// What the page's chrome has under `(x, y)`. A tab answers anywhere; the
/// rest only inside the scrolled view, so a card scrolled under the tabs
/// cannot be pressed through them.
pub fn suite_hit(layout: &SuiteLayout, x: f32, y: f32) -> Option<SuiteHit> {
    layout
        .pieces()
        .into_iter()
        .filter(|(hit, r)| {
            !r.is_empty()
                && r.contains(x, y)
                && (matches!(hit, SuiteHit::Tab(_)) || layout.view.contains(x, y))
        })
        .map(|(hit, _)| hit)
        .next()
}

/// The controls the page draws, as the instrument window's view: what its
/// cells index.
///
/// On **Layers**, the channel's own group first (its level and place, read
/// off `full`), then a group per layer, named for it. On **Samples**, a
/// group per sample of the layer. On **All controls**, `full` itself.
pub fn suite_controls(
    suite: &SoundfontSuiteView,
    page: SuitePage,
    full: &InstrumentView,
) -> InstrumentView {
    let groups = match page {
        SuitePage::Controls => return full.clone(),
        SuitePage::Layers => {
            let channel = full
                .groups
                .iter()
                .find(|g| g.params.iter().any(|p| p.address.as_str() == MIXER_GAIN))
                .cloned()
                .map(|mut g| {
                    g.name = "Instrument".to_string();
                    g
                })
                .unwrap_or_else(|| InstrumentGroup {
                    name: "Instrument".to_string(),
                    params: Vec::new(),
                });
            std::iter::once(channel)
                .chain(suite.layers.iter().map(|l| InstrumentGroup {
                    name: l.name.clone(),
                    params: l.knobs.clone(),
                }))
                .collect()
        }
        SuitePage::Samples(id) => suite
            .layers
            .iter()
            .find(|l| l.id == id)
            .map(|l| {
                l.zones
                    .iter()
                    .map(|z| InstrumentGroup {
                        name: z.name.clone(),
                        params: z.knobs.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };
    InstrumentView {
        title: full.title.clone(),
        keys: Vec::new(),
        key: None,
        groups,
    }
}

/// The page laid out in `body` at `scroll` (clamped). `controls` is
/// [`suite_controls`]' view for the same page.
pub fn suite_layout(
    body: Rect,
    metrics: &Metrics,
    suite: &SoundfontSuiteView,
    page: SuitePage,
    controls: &InstrumentView,
    scroll: f32,
) -> SuiteLayout {
    let mut l = SuiteLayout {
        body,
        ..SuiteLayout::default()
    };
    let tabs_y = body.y + 8.0;
    l.tabs = [SuiteTab::Layers, SuiteTab::Controls]
        .iter()
        .enumerate()
        .map(|(i, t)| {
            (
                *t,
                Rect::new(
                    body.x + SUITE_PAD + i as f32 * (TAB_W + 6.0),
                    tabs_y,
                    TAB_W,
                    SUITE_TABS - 4.0,
                ),
            )
        })
        .collect();
    let top = tabs_y + SUITE_TABS + 4.0;
    l.view = Rect::new(body.x, top, body.width, (body.bottom() - top).max(0.0));
    let view = l.view;
    if page == SuitePage::Controls {
        l.controls = instrument_layout(view, metrics, controls);
        l.content_height = view.height;
        return l;
    }

    let inner_x = body.x + SUITE_PAD;
    let inner_w = (body.width - 2.0 * SUITE_PAD).max(0.0);
    // Laid out unscrolled from 0, then moved: the height has to be known
    // before the scroll can be clamped.
    let mut y = SUITE_PAD;
    let mut cells: Vec<(usize, usize, Rect)> = Vec::new();
    let mut headings: Vec<(usize, Rect)> = Vec::new();
    let cols =
        |width: f32| (((width + CELL_GAP) / (CELL_WIDTH + CELL_GAP)).floor() as usize).max(1);
    let place_cells = |cells: &mut Vec<(usize, usize, Rect)>,
                       g: usize,
                       n: usize,
                       x: f32,
                       y: f32,
                       width: f32|
     -> f32 {
        let per_row = cols(width);
        for i in 0..n {
            let (row, col) = (i / per_row, i % per_row);
            cells.push((
                g,
                i,
                Rect::new(
                    x + col as f32 * (CELL_WIDTH + CELL_GAP),
                    y + row as f32 * (CELL_HEIGHT + CELL_GAP),
                    CELL_WIDTH,
                    CELL_HEIGHT,
                ),
            ));
        }
        let rows = n.div_ceil(per_row).max(1) as f32;
        rows * CELL_HEIGHT + (rows - 1.0) * CELL_GAP
    };

    match page {
        SuitePage::Layers => {
            // The instrument's card: the channel's level and place, on one
            // row with its name — two knobs need no header of their own.
            let n = controls.groups.first().map_or(0, |g| g.params.len());
            let card_y = y;
            headings.push((0, Rect::new(inner_x, y, INSTRUMENT_NAME, SUITE_HEADER)));
            y += 8.0;
            let h = place_cells(
                &mut cells,
                0,
                n,
                inner_x + INSTRUMENT_NAME,
                y,
                inner_w - INSTRUMENT_NAME - CARD_PAD,
            );
            y += h + 8.0;
            l.instrument = Rect::new(inner_x, card_y, inner_w, y - card_y);
            y += SUITE_PAD;

            let only = suite.layers.len() <= 1;
            for (i, layer) in suite.layers.iter().enumerate() {
                let g = i + 1;
                let card_y = y;
                let header = Rect::new(inner_x, y, inner_w, SUITE_HEADER);
                let mid = header.y + (SUITE_HEADER - HEADER_BUTTON) / 2.0;
                let grip = Rect::new(header.x + 6.0, header.y, GRIP, SUITE_HEADER);
                let mut right = header.right() - CARD_PAD;
                let mut button = || {
                    right -= HEADER_BUTTON;
                    let r = Rect::new(right, mid, HEADER_BUTTON, HEADER_BUTTON);
                    right -= 6.0;
                    r
                };
                let remove = button();
                let solo = button();
                let mute = button();
                let remove = if only { Rect::ZERO } else { remove };
                let name_x = grip.right() + 6.0;
                let name = Rect::new(name_x, mid, (right - name_x).max(0.0), HEADER_BUTTON);
                headings.push((g, header));
                y += SUITE_HEADER;
                let n = controls.groups.get(g).map_or(0, |g| g.params.len());
                let h = place_cells(
                    &mut cells,
                    g,
                    n,
                    inner_x + CARD_PAD,
                    y,
                    inner_w - 2.0 * CARD_PAD,
                );
                y += h + CELL_GAP * 2.0;
                let picture = Rect::new(
                    inner_x + CARD_PAD,
                    y,
                    inner_w - 2.0 * CARD_PAD,
                    SUITE_PICTURE,
                );
                y += SUITE_PICTURE;
                let edit = Rect::new(picture.x, y, picture.width, SUITE_EDIT);
                y += SUITE_EDIT + CARD_PAD;
                l.cards.push(SuiteCard {
                    id: layer.id,
                    frame: Rect::new(inner_x, card_y, inner_w, y - card_y),
                    header,
                    grip,
                    name,
                    mute,
                    solo,
                    remove,
                    picture,
                    edit,
                });
                y += SUITE_PAD;
            }
            if suite.can_add {
                l.add = Rect::new(inner_x, y, ADD_W, BUTTON_H);
                y += BUTTON_H + SUITE_PAD;
            }
        }
        SuitePage::Samples(id) => {
            l.back = Rect::new(inner_x, y, BACK_W, BUTTON_H);
            l.trail = Rect::new(
                l.back.right() + 12.0,
                y,
                (inner_w - BACK_W - 12.0).max(0.0),
                BUTTON_H,
            );
            y += BUTTON_H + SUITE_PAD;
            let zones = suite
                .layers
                .iter()
                .find(|l| l.id == id)
                .map(|l| l.zones.as_slice())
                .unwrap_or_default();
            let slots = zones
                .iter()
                .map(|z| z.knobs.len())
                .max()
                .unwrap_or(0)
                .max(ZONE_KNOBS);
            let knobs_w = slots as f32 * (CELL_WIDTH + CELL_GAP) - CELL_GAP;
            for (g, zone) in zones.iter().enumerate() {
                let frame = Rect::new(inner_x, y, inner_w, SUITE_ZONE_ROW);
                let info = Rect::new(frame.x + CARD_PAD, frame.y + 8.0, ZONE_INFO, CELL_HEIGHT);
                let knobs_x = frame.right() - CARD_PAD - knobs_w;
                let picture_x = info.right() + CARD_PAD;
                let picture = Rect::new(
                    picture_x,
                    frame.y + 8.0,
                    (knobs_x - CARD_PAD - picture_x).max(0.0),
                    CELL_HEIGHT,
                );
                let n = controls.groups.get(g).map_or(0, |g| g.params.len());
                place_cells(&mut cells, g, n, knobs_x, frame.y + 8.0, knobs_w);
                l.zones.push(SuiteZoneRow {
                    layer: zone.layer,
                    frame,
                    info,
                    picture,
                });
                y += SUITE_ZONE_ROW + CELL_GAP;
            }
            y += SUITE_PAD;
        }
        SuitePage::Controls => unreachable!("laid out above"),
    }

    l.content_height = y;
    let scroll_max = (y - view.height).max(0.0);
    l.scroll = scroll.clamp(0.0, scroll_max);
    let dy = view.y - l.scroll;
    let shift = |r: &mut Rect| {
        if !r.is_empty() {
            r.y += dy;
        }
    };
    shift(&mut l.instrument);
    shift(&mut l.add);
    shift(&mut l.back);
    shift(&mut l.trail);
    for c in &mut l.cards {
        for r in [
            &mut c.frame,
            &mut c.header,
            &mut c.grip,
            &mut c.name,
            &mut c.mute,
            &mut c.solo,
            &mut c.remove,
            &mut c.picture,
            &mut c.edit,
        ] {
            shift(r);
        }
    }
    for z in &mut l.zones {
        for r in [&mut z.frame, &mut z.info, &mut z.picture] {
            shift(r);
        }
    }
    // A knob not wholly in view is not there to press — the rule the clip
    // window's rows follow (#63), so a half-scrolled dial is never squashed
    // or grabbed through the tabs.
    for (_, _, r) in &mut cells {
        r.y += dy;
        if !within(view, *r) {
            *r = Rect::ZERO;
        }
    }
    for (_, r) in &mut headings {
        r.y += dy;
    }
    l.controls = InstrumentLayout {
        body: view,
        name: Rect::ZERO,
        keys: Vec::new(),
        headings,
        cells,
        content_height: y,
    };
    l
}

/// The height the window wants for `suite` on `page`, given how much of a
/// window is not its body: everything shown up to [`SUITE_MAX_HEIGHT`].
pub fn suite_window_height(
    suite: &SoundfontSuiteView,
    page: SuitePage,
    controls: &InstrumentView,
    metrics: &Metrics,
    chrome: f32,
    controls_page_height: f32,
) -> u32 {
    let content = if page == SuitePage::Controls {
        controls_page_height
    } else {
        let probe = Rect::new(0.0, 0.0, SUITE_WIDTH as f32, 100_000.0);
        suite_layout(probe, metrics, suite, page, controls, 0.0).content_height
    };
    let top = 8.0 + SUITE_TABS + 4.0;
    ((chrome + top + content).ceil() as u32).clamp(480, SUITE_MAX_HEIGHT)
}

/// Where along a picture `x` is, 0..=1.
pub fn suite_fraction(picture: Rect, x: f32) -> f32 {
    if picture.width <= 0.0 {
        return 0.0;
    }
    ((x - picture.x) / picture.width).clamp(0.0, 1.0)
}

/// Where a dragged layer lands: the index its centre line crosses, by the
/// cards' headers, as the clip window's filter blocks do (#63).
pub fn suite_landing(layout: &SuiteLayout, y: f32) -> usize {
    layout
        .cards
        .iter()
        .filter(|c| y > c.frame.y + c.frame.height / 2.0)
        .count()
}

/// The line drawn where a dragged layer would land.
pub fn suite_drop_line(layout: &SuiteLayout, landing: usize) -> Option<f32> {
    match layout.cards.get(landing) {
        Some(card) => Some(card.frame.y - SUITE_PAD / 2.0),
        None => layout
            .cards
            .last()
            .map(|c| c.frame.bottom() + SUITE_PAD / 2.0),
    }
}
