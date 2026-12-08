//! The mixer panel: a strip per mixer track (TDD §13, §16.1).
//!
//! The last thing outstanding under item 9 of `docs/first-usable-plan.md`, and
//! the last clause of the §3 gate sentence with nothing on screen behind it —
//! *"balance parts with per-channel gain/pan/mute"*. The rack has carried mute
//! and solo since it was written; a level and a place in the stereo field had
//! nowhere at all to be set from.
//!
//! Geometry, hit-testing and the fader's own arithmetic, all pure, per §2.5 of
//! the plan. Nothing here knows what a `Project` is: a strip is a
//! [`MixerStrip`](crate::document::MixerStrip), which is a flattened view, for
//! the reason INVARIANT 2 gives.
//!
//! **Virtualised like the roll** (§16.4): a project with two hundred tracks
//! builds a screenful of rectangles, not two hundred.

use crate::cables::{CableKey, CableRole, CableSpec, Pt};
use crate::document::MixerStrip;
use crate::layout::Rect;
use crate::theme::Metrics;

/// How wide one channel strip is, until somebody zooms.
///
/// Not shared out across the panel, because a mixer is a thing you learn the
/// shape of: a strip that changes width when a track is added is one whose
/// fader is somewhere new every time you look. It changes only when asked —
/// Ctrl+wheel, like the arrangement ([`mixer_zoomed`]): *"currently youre
/// only stuck to one size."*
///
/// 84 since the scales beside the meter and fader (2026-12-08): room for a
/// number either side of them without taking any from the fader.
pub const STRIP_WIDTH: f32 = 84.0;

/// The narrowest a zoom takes a strip: the mute and solo still side by side.
pub const MIN_STRIP_WIDTH: f32 = 52.0;

/// The widest: a long track name whole, without a mixer of three strips.
pub const MAX_STRIP_WIDTH: f32 = 160.0;

/// How the mixer is being looked at: what the person chose, not what the
/// document says. Kept by the window across tab switches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixerView {
    /// See [`STRIP_WIDTH`].
    pub strip_width: f32,
    /// How tall the patch bay is asked to be — dragged by its handle
    /// ([`patch_height_at`]). The panel gives it less when it is short.
    pub patch_height: f32,
}

impl Default for MixerView {
    fn default() -> Self {
        Self {
            strip_width: STRIP_WIDTH,
            patch_height: PATCH_HEIGHT,
        }
    }
}

/// A strip width zoomed by `factor`, kept between the two ends.
pub fn mixer_zoomed(width: f32, factor: f32) -> f32 {
    (width * factor).clamp(MIN_STRIP_WIDTH, MAX_STRIP_WIDTH)
}

/// The bay height a handle dragged to `y` asks for, in a panel of `body`.
///
/// Clamped both ways for the reason every seam here is: a bay dragged to
/// nothing takes its own handle with it, and one dragged over the faders
/// takes the mixer.
pub fn patch_height_at(body: Rect, y: f32) -> f32 {
    let most = (body.height - MIN_STRIP_WITH_PATCH).max(MIN_PATCH_HEIGHT);
    (body.bottom() - y).clamp(MIN_PATCH_HEIGHT, most)
}

/// Between strips, and inside one.
const GAP: f32 = 4.0;

/// How wide the track-options column is.
///
/// Wider than a strip because what it carries is *words* — an effect's name, a
/// route's destination — where a strip carries controls. Three letters and a
/// switch is all a 76-pixel rack can say, and "is that the EQ or the
/// expander" is the question the column exists to answer.
pub const OPTIONS_WIDTH: f32 = 168.0;

/// How tall one row in the options column is. A row you can read and aim at —
/// which is why the *strip* stopped trying to draw the same list in nine
/// pixels: see [`MixerStripLayout::chain`].
const OPTION_ROW_HEIGHT: f32 = 20.0;

/// How much of a send row goes to naming its destination, the rest to the
/// level. Under half, because the level is what gets dragged and a groove you
/// cannot aim at is not a control.
const SEND_TARGET_SHARE: f32 = 0.38;

/// How wide the pre/post switch at the head of a send row is.
///
/// Wider than the bypass dot beside it, because this one carries a *word*.
/// At the bypass switch's sixteen pixels it read as "po", which is worse than
/// no label — a control that says half of something is one you have to guess
/// at twice.
const SEND_TAP_WIDTH: f32 = 30.0;

/// A send's travel, in decibels. The same ends as the mixer's own fader, so
/// "off" means the same thing in both places.
pub const MIN_SEND_DB: f32 = MIN_FADER_DB;
pub const MAX_SEND_DB: f32 = MAX_FADER_DB;

/// The bypass switch at the left of an options row, and the grip and the
/// delete at its right.
const OPTION_BYPASS_WIDTH: f32 = 16.0;
const OPTION_GRIP_WIDTH: f32 = 12.0;
/// The side of the square a strip is carried by.
const STRIP_GRIP_WIDTH: f32 = 12.0;
const OPTION_REMOVE_WIDTH: f32 = 16.0;

/// How much fader a strip keeps whatever else it is asked to show.
///
/// A fader with no travel is not a control, and a rack that grew into one
/// would take away the mixer's one essential gesture the moment somebody used
/// its newest feature. The rack is gone and the read-out that replaced it
/// cannot grow — but the floor stays, because it is what decides that a short
/// panel spends its last pixels on the fader rather than on the read-out.
const MIN_FADER_HEIGHT: f32 = 44.0;

/// How tall a strip's chain read-out is — see [`MixerStripLayout::chain`].
///
/// One row, and the same row whatever the track carries: that is the whole
/// difference between this and the rack it replaced.
const CHAIN_HEIGHT: f32 = 9.0;

/// How wide one dot in that row is, and the gap after it.
pub const CHAIN_DOT: f32 = 5.0;
pub const CHAIN_DOT_GAP: f32 = 3.0;

/// How tall the "fed by" caption under a strip's name is: one line of the
/// small text.
const FED_HEIGHT: f32 = 14.0;

/// How much of a strip must be left under its name for the caption to be
/// given room. Below it the caption goes first — the fader is the strip.
const MIN_STRIP_FOR_FED: f32 = 150.0;

/// How tall the pan control is.
const PAN_HEIGHT: f32 = 12.0;

/// How wide the meter beside the fader is, at most — two bars, each wide
/// enough to read from across the room.
///
/// > *"please also make the faders thinner and the volume monitor thicker,
/// > its hard to select tracks right now because i keep clicking the fader
/// > section instead of the other part which actually selects it."*
///
/// It was fourteen pixels beside a fader of fifty-two, so the strip was
/// mostly fader: a press meant to choose the track moved its level instead.
/// The meter is not a control, so every pixel given to it is a pixel that
/// selects (see [`mixer_hit`]).
///
/// 18 since the scales: one either side of the group, the meter's numbers
/// beside it, and the two bars still easy to tell apart.
const METER_WIDTH: f32 = 18.0;

/// The narrowest a scale beside the fader or meter is worth drawing: room
/// for its ticks. The numbers are drawn only where they fit too.
const MIN_SCALE_WIDTH: f32 = 8.0;

/// The size the scales' numbers are written at: smaller than the strip's
/// small text, which wants a row to itself.
pub fn mixer_scale_style() -> crate::text::TextStyle {
    crate::text::TextStyle::new(9.0, crate::text::Weight::NORMAL)
}

/// The levels the fader's marks are drawn at, top to bottom: both ends,
/// unity, and the steps between at the fader's own taper — never two
/// within a few pixels of each other on a strip of ordinary height.
pub const FADER_SCALE_MARKS: &[f32] = &[MAX_FADER_DB, 0.0, -6.0, -12.0, -24.0, -36.0, MIN_FADER_DB];

/// How wide the fader's rail is, and so its handle: enough to grab, and no
/// more — see [`METER_WIDTH`].
const FADER_WIDTH: f32 = 16.0;

/// The quietest the fader goes. Not negative infinity: a fader that reaches
/// silence has a whole region of travel where every position sounds the same,
/// which is worse to use than one whose bottom is inaudible anyway.
pub const MIN_FADER_DB: f32 = -60.0;

/// And the loudest. Six decibels of headroom above unity is the console
/// convention and is as much as a mix bus can usually take.
pub const MAX_FADER_DB: f32 = 6.0;

/// How close to unity a press has to land before it snaps there, in pixels.
///
/// Getting exactly 0.0 dB back by hand on a curved fader is otherwise
/// impossible, and "nearly unity" is a mix that drifts every time it is
/// touched.
pub const FADER_DETENT_PX: f32 = 4.0;

/// The same, for the pan's centre.
pub const PAN_DETENT_PX: f32 = 6.0;

/// The fader's taper, as `(fraction of the travel from the bottom, decibels)`.
///
/// A fader linear in decibels spends most of itself on levels nobody mixes at:
/// half its throw would be -60 to -30 dB. This gives the top four-tenths to
/// -10..+6 dB, which is the range an actual balance decision lives in, and
/// compresses the quiet end where the only question is "is it off".
///
/// Piecewise linear rather than a curve so that it is exactly invertible —
/// [`fader_y_of_db`] draws the handle where [`fader_db_at`] will read it back,
/// and a fader that jumps the moment it is grabbed is unusable.
const FADER_SCALE: [(f32, f32); 4] = [
    (0.0, MIN_FADER_DB),
    (0.25, -30.0),
    (0.60, -10.0),
    (1.0, MAX_FADER_DB),
];

/// One track's strip, and every control on it.
#[derive(Debug, Clone, PartialEq)]
pub struct MixerStripLayout {
    /// Which track this is, counted from the top of the panel's own list — not
    /// from the left of the panel, which is what makes scrolling work.
    pub index: usize,
    pub frame: Rect,
    /// The track's name, and the part you click to select it.
    pub name: Rect,
    /// What the strip is carried along the row by, at the left of the name
    /// row. Empty on the master, which is pinned.
    pub grip: Rect,
    /// The pan control: a horizontal strip with a centre detent.
    pub pan: Rect,
    /// The fader's whole travel — the groove the handle slides in, and the
    /// rectangle [`fader_db_at`] measures against.
    pub fader: Rect,
    /// Where the handle is right now, inside `fader`.
    pub handle: Rect,
    /// The level meter beside the fader.
    pub meter: Rect,
    /// The meter's dB scale, right of it and as tall: where
    /// [`crate::transport::METER_SCALE_MARKS`] are written. Empty on a strip
    /// too narrow to spare it — given up before the fader is.
    pub meter_scale: Rect,
    /// The fader's marks, left of it and as tall, at
    /// [`FADER_SCALE_MARKS`]. Empty likewise.
    pub fader_scale: Rect,
    pub mute: Rect,
    pub solo: Rect,
    /// The gain read-out, in decibels. A label, not a control.
    pub value: Rect,
    /// What feeds the track, as a caption under its name — `Piano +2`
    /// ([`fed_by_caption`]). *"'Fed by' list on the strip"*, chosen so the
    /// question "what arrives here" is answered without clicking anything
    /// (`docs/ux-routing-and-learning-plan.md` §3). Empty on a panel too
    /// short to spare it, before the fader gives anything up.
    pub fed: Rect,
    /// **How much processing is on this track**, as one fixed row: a dot per
    /// insert, dimmed where one is switched out.
    ///
    /// > *"the effects trail is showing both on each track and in the section
    /// > where you have it selected ... this makes showing it on the track
    /// > redundant and is making it so that the volume bar is squished the
    /// > more effects you add."*
    ///
    /// It used to be a row *per* insert, and both halves of that were wrong.
    /// The names were already drawn, in full and legibly, by the track-options
    /// column — and the rack took the height for them off the **fader**, so
    /// the one control a mixer exists for shrank every time somebody used the
    /// newest feature.
    ///
    /// What is left is the part the options column genuinely cannot show:
    /// that column only ever points at *one* track, and "which of these
    /// sixteen strips has anything on it" is a question about all of them.
    /// Reserved whether or not there are any, for the reason [`STRIP_WIDTH`]
    /// gives about width — a fader that moves when the first effect lands is a
    /// fader somewhere new every time you look — and given up entirely before
    /// the fader is, when the panel is too short for both.
    pub chain: Rect,
}

/// One insert, as the options column draws it: a switch, a name you can press
/// to open it, something to drag it by, and something to throw it away with.
#[derive(Debug, Clone, PartialEq)]
pub struct InsertRowLayout {
    /// Its place in the chain, which is also the order the sound goes through
    /// it.
    pub slot: usize,
    pub frame: Rect,
    pub bypass: Rect,
    /// Press to open the effect's editor.
    pub name: Rect,
    /// Drag to reorder. Its own target rather than "drag the row", because the
    /// row's main job is a press that opens the editor, and one rectangle
    /// cannot mean both without a timeout nobody can see.
    pub grip: Rect,
    pub remove: Rect,
    /// Wet/dry: how much of this insert's output is the effect and how much is
    /// the signal that went into it. A short groove dragged like the send's
    /// level, and on the row for the same reason — it is set by ear against
    /// the rest of the chain, and a control behind a window is one nobody
    /// touches twice.
    pub mix: Rect,
}

/// One send, as the options column draws it: where it goes, how much of the
/// track goes there, whether it is taken before the fader, and a way to throw
/// it away.
#[derive(Debug, Clone, PartialEq)]
pub struct SendRowLayout {
    /// Its place in the track's send list.
    pub index: usize,
    pub frame: Rect,
    /// Pre-fader or post. A switch, not a menu: there are two answers.
    pub tap: Rect,
    /// Where it goes. Press to send it somewhere else.
    pub target: Rect,
    /// How much goes. A horizontal groove, dragged like a fader on its side —
    /// the widest thing in the row, because it is the one you actually move.
    pub level: Rect,
    pub remove: Rect,
}

/// The track-options column (TDD §13.2, §13.4): everything about the selected
/// track that a 76-pixel strip has no room for.
///
/// Anchored between the last strip and the master. It belongs with the mixer
/// rather than in the editor column because what it edits is whichever strip
/// you just clicked — see `fontelle-ui/tests/track_options.rs`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackOptionsLayout {
    /// Which strip this is about, by its index in the caller's list.
    pub track: usize,
    pub frame: Rect,
    /// The track's name, and where a rename starts.
    pub title: Rect,
    /// Which audio input this track records from (TDD §15.4). Press to choose
    /// another.
    ///
    /// *"i click a input button that lets my select my mic input to feed to
    /// that mixer track."* Beside the output row, because they are the same
    /// question pointed two ways — where the sound comes from and where it
    /// goes — and a column that reads top to bottom as a signal path is one you
    /// do not have to hunt in.
    pub input: Rect,
    /// Monitor, at the end of the input row: what comes in is heard through
    /// the track, or only recorded.
    pub monitor: Rect,
    /// Where the track's output goes. Press to choose another (§13.2).
    pub output: Rect,
    /// The heading over the chain.
    pub inserts_title: Rect,
    /// A row per insert, in chain order. Fewer than the track has when the
    /// column is too short — the *front* of the chain is kept, because that is
    /// where the signal arrives.
    pub inserts: Vec<InsertRowLayout>,
    /// Puts another on the end. Empty when there is no room for it.
    pub add_insert: Rect,
    /// The heading over the sends.
    pub sends_title: Rect,
    /// A row per send (§13.2).
    ///
    /// Dropped before the insert chain is when the column is short: the chain
    /// is what changes the sound of *this* track, and a send is what it gives
    /// to something else.
    pub sends: Vec<SendRowLayout>,
    pub add_send: Rect,
}

/// Where every strip is.
#[derive(Debug, Clone, PartialEq)]
pub struct MixerLayout {
    pub body: Rect,
    /// Where the scrolling strips go. Its own rectangle because hit-testing
    /// asks "is the pointer in the list" before it asks "which strip", and
    /// because the renderer clips to it.
    pub list: Rect,
    pub strips: Vec<MixerStripLayout>,
    /// The master strip, pinned to the left-hand end and never scrolled.
    ///
    /// It is where everything arrives, not one of the things arriving. A
    /// master fader you have to scroll to find is one you cannot use to set
    /// the level of the thing you are listening to.
    pub master: Option<MixerStripLayout>,
    /// The column past the last strip that adds another track.
    ///
    /// *"in the mixer track next to the end of the empty track columns, there
    /// will be a plus where you can add a new track there, then the plus
    /// button moves to the next empty space"* — so its place is a consequence
    /// of how many tracks there are, and adding one leaves the pointer over it
    /// again. Empty when the strips have filled the panel: a button drawn over
    /// a fader is worse than one that is not there.
    pub add_track: Rect,
    /// The selected track's options, between the last strip and the master.
    /// `None` on a panel too narrow to carry it — the strips are what a mixer
    /// is, and they are what a narrow window keeps.
    pub options: Option<TrackOptionsLayout>,
    /// How many tracks there are in total, master included, so a scrollbar can
    /// be drawn and a scroll offset clamped.
    pub total: usize,
    pub scroll: usize,
    /// The patch bay: a band along the bottom of the panel, under the master
    /// and the strips, where every track's cables hang between its jacks
    /// ([`MixerLayout::jacks`]). Empty on a panel too short to spare it.
    ///
    /// Under the strips rather than over them, because a cable hanging across
    /// a fader is a cable in the way of the one gesture a mixer is for. Not
    /// under the options column: that is about one track, and it keeps its
    /// height.
    pub patch: Rect,
    /// The handle along the bay's top edge, dragged to give it more or less
    /// of the panel. Empty without a bay.
    ///
    /// > *"i also cant control how big the wiring section is at the bottom
    /// > its just auto sized so that it dissappears if the mixer doesnt have
    /// > enough space ... give it a handle where it can be dragged up or
    /// > down"*
    pub seam: Rect,
    /// How wide each strip is here — [`MixerView::strip_width`].
    pub strip_width: f32,
}

/// How tall the patch bay is until somebody drags its handle: a jack, a
/// couple of sends under it, and room for a cable to hang.
pub const PATCH_HEIGHT: f32 = 72.0;

/// The shortest a bay is dragged to, or squeezed to by a short panel: one
/// row of jacks and a little sag.
pub const MIN_PATCH_HEIGHT: f32 = 24.0;

/// How tall the strips stay however the bay is dragged. Below this the bay
/// shrinks, and then goes, before the faders give anything up —
/// [`MIN_FADER_HEIGHT`]'s rule, one step earlier.
const MIN_STRIP_WITH_PATCH: f32 = 120.0;

/// How tall the bay's handle is to aim at, centred on its top edge.
const SEAM_HEIGHT: f32 = 6.0;

/// How far apart a strip's send jacks sit, down the column under its
/// output: a knob and a little air.
const SEND_JACK_STEP: f32 = 2.0 * crate::cables::KNOB_RADIUS + 3.0;

/// How far down the bay the jacks sit.
const JACK_INSET: f32 = 9.0;

/// Where across its strip each jack sits, as a fraction of the width: in on
/// the left and out on the right, the way the strips read.
const JACK_IN_AT: f32 = 0.3;
const JACK_OUT_AT: f32 = 0.7;

/// A strip's two jacks in the patch bay: where cables from other tracks
/// arrive, and where its own leave.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Jacks {
    pub input: Pt,
    pub output: Pt,
}

/// Where one strip's output goes, as the panel is told it: which track it is
/// (so a cable keeps its identity when strips move), where its output goes as
/// an index into the strips — `None` is the master, the spelling every route
/// control reads — and whether that output is switched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripRoute<T> {
    pub id: T,
    pub output: Option<usize>,
    pub output_on: bool,
}

/// The cables the routing makes: an output from every track that is not the
/// master, and one per send, each from the track's output jack to its
/// target's input.
///
/// `routes` is in the same order as `strips`. A cable is **lit** when it
/// leaves the selected strip or arrives at it: the rest stay drawn, dimmer,
/// so the whole routing reads at a glance and the one being worked on reads
/// first.
pub fn mixer_cables<T: Copy>(
    layout: &MixerLayout,
    strips: &[MixerStrip],
    routes: &[StripRoute<T>],
    selected: usize,
) -> Vec<CableSpec<T>> {
    let mut out = Vec::new();
    if layout.patch.is_empty() {
        return out;
    }
    let master = strips.iter().position(|s| s.is_master);
    let plug = |target: usize| Some((layout.jacks(target)?.input, routes.get(target)?.id));
    for (index, (strip, route)) in strips.iter().zip(routes).enumerate() {
        if strip.is_master {
            continue;
        }
        let Some(jacks) = layout.jacks(index) else {
            continue;
        };
        let target = route.output.or(master);
        let to = if route.output_on {
            match target.and_then(plug) {
                Some(to) => Some(to),
                // Routed somewhere that is not there — a document without a
                // master. No cable rather than a loose one that lies about why.
                None => continue,
            }
        } else {
            None
        };
        out.push(CableSpec {
            key: CableKey {
                track: route.id,
                role: CableRole::Output,
            },
            from: jacks.output,
            to,
            color: strip.color,
            lit: index == selected || (route.output_on && target == Some(selected)),
            level_db: None,
        });
        for (n, send) in strip.sends.iter().enumerate() {
            let Some(to) = plug(send.target) else {
                continue;
            };
            let Some(from) = layout.send_jack(index, n) else {
                continue;
            };
            out.push(CableSpec {
                key: CableKey {
                    track: route.id,
                    role: CableRole::Send(n),
                },
                from,
                to: Some(to),
                color: strip.color,
                lit: index == selected || send.target == selected,
                level_db: Some(send.level_db),
            });
        }
    }
    out
}

impl MixerLayout {
    /// Strip `index`'s jacks, or `None` without a bay or past the last strip.
    ///
    /// A strip scrolled out of the list still has them — off the end of the
    /// list, where its column would be — so a cable to it runs off towards
    /// it rather than vanishing. Where it goes is the point.
    pub fn jacks(&self, index: usize) -> Option<Jacks> {
        if self.patch.is_empty() || index >= self.total {
            return None;
        }
        let master = self.master.as_ref();
        let column = match master {
            Some(m) if m.index == index => m.frame.x,
            _ => {
                // Its place among the ordinary strips, which is its index
                // with the master taken out.
                let slot = match master {
                    Some(m) if index > m.index => index - 1,
                    _ => index,
                };
                self.list.x + (slot as f32 - self.scroll as f32) * (self.strip_width + GAP)
            }
        };
        let y = self.patch.y + JACK_INSET;
        Some(Jacks {
            input: [column + self.strip_width * JACK_IN_AT, y],
            output: [column + self.strip_width * JACK_OUT_AT, y],
        })
    }

    /// Where strip `index`'s send number `send` leaves from, with its level
    /// knob on it: down the column under the output jack, one knob apart, so
    /// every send is its own knob rather than all of them on one plug. A
    /// list longer than the bay is deep stacks its last ones on the bottom
    /// row rather than under the floor.
    pub fn send_jack(&self, index: usize, send: usize) -> Option<Pt> {
        let out = self.jacks(index)?.output;
        let lowest = (self.patch.bottom() - crate::cables::KNOB_RADIUS - 3.0).max(out[1]);
        Some([
            out[0],
            (out[1] + (send + 1) as f32 * SEND_JACK_STEP).min(lowest),
        ])
    }

    /// The options column's rectangle, or an empty one. For callers — chiefly
    /// tests and the renderer's overlap checks — that want to reason about
    /// where it is without unwrapping it first.
    pub fn options_frame(&self) -> Rect {
        self.options.as_ref().map_or(Rect::ZERO, |o| o.frame)
    }
}

/// Lays `strips` out in `body`, starting the scrolling half from `scroll`.
///
/// The master is recognised by [`MixerStrip::is_master`] rather than by its
/// position, and a set with no master simply gets no master column — a
/// document without one is damaged (see `RealiseError::NoMaster`), and a panel
/// is not the place to discover that.
pub fn mixer_layout(
    body: Rect,
    metrics: &Metrics,
    strips: &[MixerStrip],
    scroll: usize,
) -> MixerLayout {
    mixer_layout_for(body, metrics, strips, scroll, None)
}

/// The same, told which strip the options column is about.
///
/// `selected` is an index into `strips`. Out of range — and `None`, which is
/// what every caller predating the column passes — falls back to the first
/// track: a blank column that reserves the width and shows nothing is the
/// worst of both.
pub fn mixer_layout_for(
    body: Rect,
    metrics: &Metrics,
    strips: &[MixerStrip],
    scroll: usize,
    selected: Option<usize>,
) -> MixerLayout {
    mixer_layout_view(
        body,
        metrics,
        strips,
        scroll,
        selected,
        MixerView::default(),
    )
}

/// The same, as `view` asks: the strips at its width, the bay at its height.
pub fn mixer_layout_view(
    body: Rect,
    metrics: &Metrics,
    strips: &[MixerStrip],
    scroll: usize,
    selected: Option<usize>,
    view: MixerView,
) -> MixerLayout {
    let strip_width = view.strip_width.clamp(MIN_STRIP_WIDTH, MAX_STRIP_WIDTH);
    let master_index = strips.iter().position(|s| s.is_master);

    if body.is_empty() {
        return MixerLayout {
            body,
            list: body,
            strips: Vec::new(),
            master: None,
            add_track: Rect::ZERO,
            options: None,
            total: strips.len(),
            scroll,
            patch: Rect::ZERO,
            seam: Rect::ZERO,
            strip_width,
        };
    }

    // The patch bay comes off the bottom, under the master and the strips, at
    // the height it was given — less on a short panel, so the strips stay
    // worth using, and none at all only when even its least will not fit.
    let room = body.height - MIN_STRIP_WITH_PATCH;
    let patch_height = if room >= MIN_PATCH_HEIGHT {
        view.patch_height.clamp(MIN_PATCH_HEIGHT, room)
    } else {
        0.0
    };
    let strip_height = body.height - patch_height;

    // The master's column comes off the **left** first, and everything else
    // shares what is left of the panel.
    //
    // The left-hand end because that is where a panel starts: the rack and the
    // browser both begin at their own left edge, and a master pinned to the
    // right made the mixer the one panel in the window read from the other
    // side. It is still the thing that never scrolls — where everything
    // arrives, rather than one of the things arriving — which is the property
    // that matters and is independent of which edge it is pinned to.
    let (mut rest, master) = match master_index {
        Some(index) => {
            let width = strip_width.min(body.width.max(0.0));
            let frame = Rect::new(body.x, body.y, width, strip_height).clamped();
            let rest = Rect::new(
                frame.right() + GAP * 2.0,
                body.y,
                (body.right() - frame.right() - GAP * 2.0).max(0.0),
                body.height,
            )
            .clamped();
            (
                rest,
                Some(strip_layout(index, frame, metrics, &strips[index])),
            )
        }
        None => (body, None),
    };

    // Then the options column, off the right of what is left — but only when
    // the strips can still spare it. A mixer is its faders; a window dragged
    // narrow loses the column, not them.
    let wants_options = !strips.is_empty();
    let room_for_options = rest.width >= OPTIONS_WIDTH + GAP * 2.0 + strip_width * 2.0;
    let options_frame = if wants_options && room_for_options {
        let x = (rest.right() - OPTIONS_WIDTH).max(rest.x);
        let frame = Rect::new(x, rest.y, (rest.right() - x).max(0.0), rest.height).clamped();
        rest = Rect::new(
            rest.x,
            rest.y,
            (frame.x - GAP * 2.0 - rest.x).max(0.0),
            rest.height,
        )
        .clamped();
        Some(frame)
    } else {
        None
    };
    // The options column keeps the panel's whole height; the strips give the
    // bay theirs.
    let list = Rect::new(rest.x, rest.y, rest.width, strip_height).clamped();

    // Whole strips only, for the reason `rack_layout` gives about rows: a
    // strip clipped to a few pixels still draws its fader inside those pixels,
    // on top of the strip beside it.
    let mut out = Vec::new();
    let mut add_track = Rect::ZERO;
    if !list.is_empty() {
        let columns = ((list.width + GAP) / (strip_width + GAP)).floor() as usize;
        let ordinary: Vec<usize> = (0..strips.len())
            .filter(|index| Some(*index) != master_index)
            .collect();
        let scroll = scroll.min(ordinary.len().saturating_sub(1));
        let shown = ordinary.len().saturating_sub(scroll).min(columns);
        let column = |slot: usize| {
            Rect::new(
                list.x + slot as f32 * (strip_width + GAP),
                list.y,
                strip_width,
                list.height,
            )
        };
        for (slot, index) in ordinary.into_iter().skip(scroll).take(shown).enumerate() {
            out.push(strip_layout(index, column(slot), metrics, &strips[index]));
        }
        // The `+` takes the next column along, if there is one. It is the last
        // thing to be given room: a panel full of strips shows the strips.
        if shown < columns {
            add_track = column(shown).clamped();
        }
    }

    let options = options_frame.map(|frame| {
        // Out of range, and `None`, fall back to a track that is there.
        let track = selected
            .filter(|index| *index < strips.len())
            .unwrap_or(0)
            .min(strips.len().saturating_sub(1));
        options_layout(track, frame, metrics, &strips[track])
    });

    let patch = if patch_height > 0.0 {
        let x = master.as_ref().map_or(list.x, |m| m.frame.x);
        Rect::new(
            x,
            body.bottom() - patch_height,
            list.right() - x,
            patch_height,
        )
        .clamped()
    } else {
        Rect::ZERO
    };

    MixerLayout {
        body,
        list,
        strips: out,
        master,
        add_track,
        options,
        total: strips.len(),
        scroll,
        seam: if patch.is_empty() {
            Rect::ZERO
        } else {
            Rect::new(
                patch.x,
                patch.y - SEAM_HEIGHT / 2.0,
                patch.width,
                SEAM_HEIGHT,
            )
        },
        patch,
        strip_width,
    }
}

/// The options column's insides, top to bottom: which track, where it goes,
/// and what is on it.
fn options_layout(
    track: usize,
    frame: Rect,
    metrics: &Metrics,
    strip: &MixerStrip,
) -> TrackOptionsLayout {
    let inner = frame.inset(GAP);
    let row = metrics.row_height.min(inner.height.max(0.0));

    // Each row comes off what is left, never measured from a shared edge —
    // the arithmetic that put two of the browser's footer rows in the same
    // pixels. See `browser_layout_for`.
    //
    // A function taking `&mut top` rather than a closure capturing it, so the
    // remaining height is still readable between the calls: how many insert
    // rows fit is a question about what is left.
    fn take(top: &mut f32, inner: Rect, wanted: f32) -> Rect {
        let height = wanted.min((inner.bottom() - *top).max(0.0));
        let taken = Rect::new(inner.x, *top, inner.width, height).clamped();
        *top = taken.bottom();
        taken
    }

    let mut top = inner.y;
    let title = take(&mut top, inner, row);
    take(&mut top, inner, GAP);
    let input_row = take(&mut top, inner, row);
    let monitor_w = 64.0_f32.min(input_row.width * 0.4).max(0.0);
    let input = Rect::new(
        input_row.x,
        input_row.y,
        (input_row.width - monitor_w - 4.0).max(0.0),
        input_row.height,
    );
    let monitor = Rect::new(
        input_row.right() - monitor_w,
        input_row.y,
        monitor_w,
        input_row.height,
    )
    .clamped();
    let output = take(&mut top, inner, row);
    take(&mut top, inner, GAP);
    let inserts_title = take(&mut top, inner, row);

    // As many rows as fit, then the add row. The **front** of the chain is
    // what a short column keeps: that is where the signal arrives, and a rack
    // that dropped its first effect to show its last would be describing a
    // signal path that does not exist.
    let mut inserts = Vec::new();
    for slot in 0..strip.inserts.len() {
        // One row's worth has to be left for the add button as well, or a full
        // chain has no way to grow.
        if inner.bottom() - top < OPTION_ROW_HEIGHT * 2.0 {
            break;
        }
        let frame = take(&mut top, inner, OPTION_ROW_HEIGHT);
        if frame.is_empty() {
            break;
        }
        inserts.push(insert_row(slot, frame));
    }
    let add_insert = if inner.bottom() - top >= OPTION_ROW_HEIGHT {
        take(&mut top, inner, OPTION_ROW_HEIGHT)
    } else {
        Rect::ZERO
    };

    // Then the sends, under the chain rather than among it: they are two
    // different things about a track, and a column that interleaved them would
    // read as one list.
    let mut sends_title = Rect::ZERO;
    let mut sends = Vec::new();
    let mut add_send = Rect::ZERO;
    if inner.bottom() - top >= row + OPTION_ROW_HEIGHT {
        take(&mut top, inner, GAP);
        sends_title = take(&mut top, inner, row);
        for index in 0..strip.sends.len() {
            // A row's worth left for the add button as well, or a track with
            // sends has no way to make another.
            if inner.bottom() - top < OPTION_ROW_HEIGHT * 2.0 {
                break;
            }
            let frame = take(&mut top, inner, OPTION_ROW_HEIGHT);
            if frame.is_empty() {
                break;
            }
            sends.push(send_row(index, frame));
        }
        if inner.bottom() - top >= OPTION_ROW_HEIGHT {
            add_send = take(&mut top, inner, OPTION_ROW_HEIGHT);
        }
    }

    TrackOptionsLayout {
        track,
        frame,
        title,
        input,
        monitor,
        output,
        inserts_title,
        inserts,
        add_insert,
        sends_title,
        sends,
        add_send,
    }
}

/// One send row: the tap switch, where it goes, how much, and a delete.
fn send_row(index: usize, frame: Rect) -> SendRowLayout {
    let tap = Rect::new(
        frame.x,
        frame.y,
        SEND_TAP_WIDTH.min(frame.width),
        frame.height,
    )
    .clamped();
    let remove = Rect::new(
        (frame.right() - OPTION_REMOVE_WIDTH).max(tap.right()),
        frame.y,
        OPTION_REMOVE_WIDTH.min((frame.right() - tap.right()).max(0.0)),
        frame.height,
    )
    .clamped();
    // The destination gets a name's worth, and the level takes the rest —
    // it is the thing you actually drag.
    let middle = (remove.x - tap.right()).max(0.0);
    let target = Rect::new(
        tap.right(),
        frame.y,
        (middle * SEND_TARGET_SHARE).max(0.0),
        frame.height,
    )
    .clamped();
    let level = Rect::new(
        target.right(),
        frame.y,
        (remove.x - target.right()).max(0.0),
        frame.height,
    )
    .clamped();
    SendRowLayout {
        index,
        frame,
        tap,
        target,
        level,
        remove,
    }
}

/// One insert row: switch, name, grip, delete.
/// How wide the wet/dry groove on an insert row is.
///
/// Wide enough for the dial and the number beside it, and no wider: the row is
/// 168 pixels and already carries a bypass, a name, a grip and a delete. An
/// effect's name is three or four letters, so the room comes out of the name.
const OPTION_MIX_WIDTH: f32 = 52.0;

fn insert_row(slot: usize, frame: Rect) -> InsertRowLayout {
    let bypass = Rect::new(
        frame.x,
        frame.y,
        OPTION_BYPASS_WIDTH.min(frame.width),
        frame.height,
    )
    .clamped();
    let remove = Rect::new(
        (frame.right() - OPTION_REMOVE_WIDTH).max(bypass.right()),
        frame.y,
        OPTION_REMOVE_WIDTH.min((frame.right() - bypass.right()).max(0.0)),
        frame.height,
    )
    .clamped();
    let grip = Rect::new(
        (remove.x - OPTION_GRIP_WIDTH).max(bypass.right()),
        frame.y,
        OPTION_GRIP_WIDTH.min((remove.x - bypass.right()).max(0.0)),
        frame.height,
    )
    .clamped();
    // Between the name and the grip. Full row height, because the dial wants
    // to be as round as the row is tall.
    let mix = Rect::new(
        (grip.x - OPTION_MIX_WIDTH).max(bypass.right()),
        frame.y + 1.0,
        OPTION_MIX_WIDTH.min((grip.x - bypass.right()).max(0.0)),
        (frame.height - 2.0).max(0.0),
    )
    .clamped();
    let name = Rect::new(
        bypass.right(),
        frame.y,
        (mix.x - bypass.right()).max(0.0),
        frame.height,
    )
    .clamped();
    InsertRowLayout {
        slot,
        frame,
        bypass,
        name,
        grip,
        remove,
        mix,
    }
}

/// What a wet/dry read-out says.
///
/// `dry` and `wet` at the ends rather than 0% and 100%, because those are the
/// two settings that mean something on their own: one is the effect switched
/// out of the sound, the other is the effect.
pub fn format_mix(mix: f32) -> String {
    let percent = (mix.clamp(0.0, 1.0) * 100.0).round() as i32;
    match percent {
        0 => "dry".to_string(),
        100 => "wet".to_string(),
        other => format!("{other}%"),
    }
}

/// Where the dial is drawn inside an insert row's wet/dry box.
///
/// A square at the leading end, with the number beside it. Its own function so
/// the renderer and the hit-test cannot disagree about where the knob is — the
/// same rule every other geometry decision in this crate follows.
///
/// The **box** is what you grab, not the circle: an 18-pixel dial is a small
/// target, and the number next to it is part of the same control.
pub fn insert_mix_dial(mix: Rect) -> Rect {
    let side = mix.height.min(mix.width);
    Rect::new(mix.x, mix.y, side, side).clamped()
}

/// One strip's insides, top to bottom: the name, the pan, the fader and its
/// meter, the two switches, and the level read-out.
///
/// The switches and the read-out are pinned to the **bottom** rather than
/// placed after the fader, so that they line up across every strip whatever
/// the panel's height is — a row of mute buttons at different heights is a row
/// you have to aim at.
fn strip_layout(
    index: usize,
    frame: Rect,
    metrics: &Metrics,
    strip: &MixerStrip,
) -> MixerStripLayout {
    let inner = frame.inset(GAP * 0.75);
    let row = metrics.row_height.min(inner.height.max(0.0));

    let (name, rest) = inner.split_top(row);
    // The grip, a square at the name row's left end: inside the name rather
    // than taken off it, because a strip is 76 wide and the name is the
    // rename target. Asked before the name in `mixer_hit`. The master is
    // pinned and has none.
    let grip = if strip.is_master {
        Rect::ZERO
    } else {
        let side = STRIP_GRIP_WIDTH.min(name.height).min(name.width / 3.0);
        Rect::new(name.x, name.y + (name.height - side) / 2.0, side, side).clamped()
    };
    // The "fed by" caption, off the top of what is left — only while the
    // strip is tall enough that the fader keeps its travel.
    let fed_height = if rest.height >= FED_HEIGHT + MIN_STRIP_FOR_FED {
        FED_HEIGHT
    } else {
        0.0
    };
    let (fed, rest) = rest.split_top(fed_height);

    let value_y = (inner.bottom() - row).max(rest.y);
    let value = Rect::new(
        inner.x,
        value_y,
        inner.width,
        (inner.bottom() - value_y).max(0.0),
    )
    .clamped();

    let switches_y = (value.y - row).max(rest.y);
    let switch_width = ((inner.width - GAP) / 2.0).max(0.0);
    let switch_height = (value.y - switches_y).max(0.0);
    let mute = Rect::new(inner.x, switches_y, switch_width, switch_height).clamped();
    let solo = Rect::new(
        inner.x + switch_width + GAP,
        switches_y,
        switch_width,
        switch_height,
    )
    .clamped();

    let pan_height = PAN_HEIGHT.min((switches_y - rest.y).max(0.0));
    let pan = Rect::new(inner.x, rest.y, inner.width, pan_height).clamped();

    let middle_y = pan.bottom() + GAP;
    let middle = Rect::new(
        inner.x,
        middle_y.min(switches_y),
        inner.width,
        (switches_y - GAP - middle_y).max(0.0),
    )
    .clamped();
    // The chain read-out comes off the top of the fader's space — one row,
    // always the same row, and only when what is left is still a fader worth
    // dragging. Unlike the rack it replaced, it cannot grow: a track with
    // sixteen effects costs the fader exactly what a track with one does.
    let chain_height = if middle.height - CHAIN_HEIGHT >= MIN_FADER_HEIGHT {
        CHAIN_HEIGHT
    } else {
        0.0
    };
    let chain = Rect::new(middle.x, middle.y, middle.width, chain_height).clamped();
    let middle = Rect::new(
        middle.x,
        middle.y + chain_height,
        middle.width,
        (middle.height - chain_height).max(0.0),
    )
    .clamped();

    // The fader and its meter as one group, centred, with the strip's body
    // either side of them — somewhere to press that selects the track and
    // moves nothing. A slim rail rather than a slab, whatever the zoom.
    let fader_width = FADER_WIDTH.min(((middle.width - GAP) / 2.0).max(0.0));
    let meter_width = METER_WIDTH.min((middle.width - GAP - fader_width).max(0.0));
    let group = fader_width + GAP + meter_width;
    let left = middle.x + ((middle.width - group) / 2.0).max(0.0);
    let fader = Rect::new(left, middle.y, fader_width, middle.height).clamped();
    let meter = Rect::new(
        (fader.right() + GAP).min(middle.right()),
        middle.y,
        meter_width,
        middle.height,
    )
    .clamped();

    // The two scales take the strip's body either side of the group (a
    // user's report, 2026-12-07: *"labeled dB scales beside the mixer meters
    // and markings beside the faders"*). Nothing is moved for them: on a
    // strip too narrow for a mark they are simply not there.
    let side = |from: f32, to: f32, of: Rect| {
        let width = (to - from).max(0.0);
        if width >= MIN_SCALE_WIDTH {
            Rect::new(from, of.y, width, of.height).clamped()
        } else {
            Rect::new(from, of.y, 0.0, 0.0)
        }
    };
    let fader_scale = side(middle.x, fader.x - 1.0, fader);
    let meter_scale = side(meter.right() + 1.0, middle.right(), meter);

    // The handle is centred on the level and then clamped into the groove, so
    // a fader at either end still draws a whole handle rather than half of one
    // outside its own strip.
    let handle_height = (row * 0.6).min(fader.height);
    let centre = fader_y_of_db(fader, strip.gain_db);
    let handle_y = (centre - handle_height / 2.0)
        .clamp(fader.y, (fader.bottom() - handle_height).max(fader.y));
    let handle = Rect::new(fader.x, handle_y, fader.width, handle_height).clamped();

    MixerStripLayout {
        index,
        frame,
        name,
        grip,
        pan,
        fader,
        handle,
        meter,
        meter_scale,
        fader_scale,
        mute,
        solo,
        value,
        chain,
        fed,
    }
}

/// What is under the pointer in the track-options column.
///
/// Its own enum rather than seven more variants on [`MixerHit`], because every
/// one of these is about *the selected track* and none of them carries a strip
/// index: the column is only ever about one track, and threading that index
/// through each variant would be inviting the two to disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsHit {
    /// The track's name, where a rename starts.
    Rename,
    /// Which input this track records from (TDD §15.4).
    Input,
    /// Hear what comes in, or only record it.
    Monitor,
    /// Where the track's output goes (§13.2).
    Output,
    /// Open the effect in this slot.
    Insert(usize),
    /// Switch it out of the chain, or back in.
    Bypass(usize),
    Remove(usize),
    /// How much of that insert is heard against the signal that went into it.
    /// Dragged.
    InsertMix(usize),
    /// Pick the row up to reorder it.
    Grip(usize),
    AddInsert,
    /// Where a send goes — press to change it (§13.2).
    Send(usize),
    /// Take it before the fader instead of after, or back.
    SendTap(usize),
    /// How much of the track goes down it. Dragged.
    SendLevel(usize),
    SendRemove(usize),
    AddSend,
}

/// What is under the pointer in the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerHit {
    /// The track's name — select it. The rack, the roll and the options column
    /// all follow the selection.
    Name(usize),
    /// The strip's own body, away from every control. Also a select: a strip
    /// you have to aim at a 22-pixel caption to choose is a strip nobody
    /// realises they can choose at all.
    Strip(usize),
    Fader(usize),
    Pan(usize),
    Mute(usize),
    Solo(usize),
    /// The strip's grip: carried along the row to reorder.
    Grip(usize),
    /// The `+` column past the last strip.
    AddTrack,
    /// Something in the track-options column.
    Options(OptionsHit),
    /// The handle along the patch bay's top, dragged to resize it.
    BaySeam,
    Nothing,
}

/// A mixer control that can become an automation clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerControl {
    /// A strip's fader.
    Gain(usize),
    /// A strip's pan.
    Pan(usize),
    /// The wet/dry of one insert in a strip's rack.
    InsertMix { strip: usize, slot: usize },
}

/// What a right-click on the mixer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerRightClick {
    /// Opens the menu that offers an automation clip for this control.
    Automate(MixerControl),
    /// Opens the track's own menu.
    TrackMenu(usize),
    Nothing,
}

/// A row of a strip's own right-click menu, under its heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackMenuRow {
    /// A copy beside it, with the same chain — [`fontelle_model`]'s
    /// `DuplicateMixerTrack`.
    Duplicate,
    MoveLeft,
    MoveRight,
    Presets,
    SavePreset,
    Rename,
    Colour,
    Delete,
}

impl TrackMenuRow {
    pub fn label(self) -> &'static str {
        match self {
            Self::Duplicate => "Duplicate",
            Self::MoveLeft => "Move left",
            Self::MoveRight => "Move right",
            Self::Presets => "Track presets\u{2026}",
            Self::SavePreset => "Save track preset\u{2026}",
            Self::Rename => "Rename",
            Self::Colour => "Colour\u{2026}",
            Self::Delete => "Delete",
        }
    }

    /// Whether a rule is drawn above this row, between the menu's groups.
    pub fn rule_before(self) -> bool {
        matches!(self, Self::Presets | Self::Rename | Self::Delete)
    }
}

/// What a strip's menu offers, each with whether it can be pressed.
///
/// > *"please make it so you can right click and duplicate mixer tracks and
/// > easily reorder them."*
///
/// `strip` counted along the panel, `tracks` how many strips there are
/// besides the master. The master is where everything arrives and there is
/// one of it, pinned at the end: it is never copied, moved or deleted. A move
/// that would go nowhere is greyed rather than left out, so the rows stay put
/// under the pointer from strip to strip.
pub fn track_menu_rows(is_master: bool, strip: usize, tracks: usize) -> Vec<(TrackMenuRow, bool)> {
    let mut rows = Vec::new();
    if !is_master {
        rows.push((TrackMenuRow::Duplicate, true));
        rows.push((TrackMenuRow::MoveLeft, strip > 0));
        rows.push((TrackMenuRow::MoveRight, strip + 1 < tracks));
    }
    rows.push((TrackMenuRow::Presets, true));
    rows.push((TrackMenuRow::SavePreset, true));
    rows.push((TrackMenuRow::Rename, true));
    rows.push((TrackMenuRow::Colour, !is_master));
    if !is_master {
        rows.push((TrackMenuRow::Delete, true));
    }
    rows
}

/// Where a strip carried along the mixer lands if let go at `x`: the place
/// of the strip under it, the last when past the end, and `None` over the
/// master — which nothing takes the place of.
pub fn strip_drop_index(layout: &MixerLayout, x: f32) -> Option<usize> {
    if layout
        .master
        .as_ref()
        .is_some_and(|m| x >= m.frame.x && x < m.frame.right())
    {
        return None;
    }
    let first = layout.strips.first()?;
    if x < first.frame.x {
        return Some(first.index);
    }
    layout
        .strips
        .iter()
        .find(|s| x < s.frame.right())
        .or(layout.strips.last())
        .map(|s| s.index)
}

/// What a right-click on `hit` means, with `selected` the track whose rack
/// the options column is showing.
///
/// > *"in the effect rack for a mixer track it immidiately creates the
/// > automation clip if i right click on a knob instead of opening a dropdown
/// > with the option to turn it into an automation clip."*
///
/// A control **asks**: the menu is the answer, and the clip is one of its
/// rows. Never an edit straight from the press — a right-click is how you
/// find out what a control can do, and one that had already done it is a
/// clip on the arrangement you then have to go and delete.
pub fn mixer_right_click(hit: MixerHit, selected: usize) -> MixerRightClick {
    match hit {
        MixerHit::Fader(strip) => MixerRightClick::Automate(MixerControl::Gain(strip)),
        MixerHit::Pan(strip) => MixerRightClick::Automate(MixerControl::Pan(strip)),
        MixerHit::Options(OptionsHit::InsertMix(slot)) => {
            MixerRightClick::Automate(MixerControl::InsertMix {
                strip: selected,
                slot,
            })
        }
        MixerHit::Strip(strip) | MixerHit::Name(strip) => MixerRightClick::TrackMenu(strip),
        _ => MixerRightClick::Nothing,
    }
}

impl OptionsHit {
    /// What a hover tip says (see [`crate::tooltip`]).
    pub fn tip(self) -> &'static str {
        match self {
            Self::Rename => "Click to rename this track",
            Self::Input => "Which input this track records from",
            Self::Monitor => "Hear what comes in, or only record it",
            Self::Output => "Where this track's sound goes",
            Self::Insert(_) => "Open this effect's controls",
            Self::Bypass(_) => "Switch this effect out, keeping its settings",
            Self::Remove(_) => "Take this effect off the track",
            Self::Grip(_) => "Drag to reorder \u{2014} order changes the sound",
            Self::InsertMix(_) => {
                "Wet/dry: drag to blend this effect with the sound that went into it"
            }
            Self::AddInsert => "Put another effect on the end of the chain",
            Self::Send(_) => "Where this send goes",
            Self::SendTap(_) => "Take the send before the fader, or after it",
            Self::SendLevel(_) => "How much of this track goes down the send",
            Self::SendRemove(_) => "Take this send off the track",
            Self::AddSend => "Send a copy of this track to another one",
        }
    }
}

impl MixerHit {
    /// What a hover tip says (see [`crate::tooltip`]).
    ///
    /// `None` where there is nothing to explain: a fader with a decibel
    /// read-out under it already says what it is.
    pub fn tip(self) -> Option<&'static str> {
        Some(match self {
            Self::Name(_) => "Select this track \u{2014} click its name again to rename it",
            Self::Strip(_) => "Select this track",
            Self::Fader(_) => "Level \u{2014} drag; double the detent snaps to unity",
            Self::Pan(_) => "Balance \u{2014} drag; the centre has a detent",
            Self::Mute(_) => "Silence this track",
            Self::Solo(_) => "Hear only this track and what feeds it",
            Self::AddTrack => "Add a mixer track",
            Self::Grip(_) => "Drag to move this track along the mixer",
            Self::BaySeam => "Drag to give the patch cables more or less room",
            Self::Options(what) => what.tip(),
            Self::Nothing => return None,
        })
    }

    /// The keymap action that does the same to the selected track, for the
    /// tip — the key is the map's to say.
    pub fn action(self) -> Option<super::keymap::Action> {
        Some(match self {
            Self::Mute(_) => super::keymap::Action::MuteTrack,
            Self::Solo(_) => super::keymap::Action::SoloTrack,
            _ => return None,
        })
    }
}

/// What a press on a strip's **name** does.
///
/// > *"currently i cannot rename mixer tracks i want to be able to click on
/// > their name to type in that field and just be able to rename super quickly
/// > and easily like that for my mixer tracks."*
///
/// One gesture with two jobs, so the question is asked once, here, rather than
/// decided inside an event handler where nothing could check it: the name row
/// is also how a strip is *chosen*, and a press that always started typing
/// would mean every trip round the mixer left a track half-renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePress {
    /// Point the options column at this strip.
    Select,
    /// Start typing over its name.
    Rename,
}

/// Which of the two a press on `strip`'s name is, given which strip the mixer
/// is already pointed at.
///
/// The rule is the one every file manager uses and nobody has to be taught:
/// **the first click selects, and a click on the name of what is already
/// selected renames it.** So renaming is two clicks from anywhere and one from
/// the track you are working on, and it can never happen on the way to
/// choosing a different strip.
pub fn name_press(strip: usize, selected: usize) -> NamePress {
    if strip == selected {
        NamePress::Rename
    } else {
        NamePress::Select
    }
}

/// What a bare letter means while the mixer is the editor's open tab.
///
/// > *"pressing M while having a mixer track selected toggles its mute and
/// > pressing N solos."*
///
/// The two switches on a strip are the two things you reach for over and over
/// while a mix is coming together, and both of them are a 12-pixel square you
/// have to aim at. From the keyboard they are the selected strip's — the same
/// strip the track-options column is already pointed at, so *which* track a
/// press means is a thing already on screen rather than a thing to remember.
///
/// **Bare, with no modifier.** `Ctrl+M` is the metronome and means the same in
/// every window (see `App::global_key`); these two are about a strip and so
/// belong to the panel that has one. `N` for solo rather than `S`, which is
/// the snap chip's, and it is the letter beside `M`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixerKey {
    Mute,
    Solo,
}

/// [`MixerKey`] for a typed character, or `None` for one that means nothing
/// here — already lowercased, the way the window's key handler has it.
pub fn mixer_key(key: &str) -> Option<MixerKey> {
    match key {
        "m" => Some(MixerKey::Mute),
        "n" => Some(MixerKey::Solo),
        _ => None,
    }
}

/// Which strip a wire let go at `(x, y)` lands on: whichever strip's column
/// it is over, master included, anywhere down the panel — a drop is aimed at
/// a track, and its jack is a small thing to hit with a swinging plug.
pub fn cable_drop_target(layout: &MixerLayout, x: f32, y: f32) -> Option<usize> {
    if !layout.body.contains(x, y) || layout.options_frame().contains(x, y) {
        return None;
    }
    layout
        .master
        .iter()
        .chain(layout.strips.iter())
        .find(|s| x >= s.frame.x && x < s.frame.right())
        .map(|s| s.index)
}

pub fn mixer_hit(layout: &MixerLayout, x: f32, y: f32) -> MixerHit {
    // The options column first. It is over the mixer's own body, and it is the
    // only thing here whose rows are small enough that anything else claiming
    // them would make them unreachable.
    if let Some(options) = &layout.options
        && options.frame.contains(x, y)
    {
        return options_hit(options, x, y);
    }
    if layout.add_track.contains(x, y) {
        return MixerHit::AddTrack;
    }
    // Before the strips: the handle's top half is over their bottom edge,
    // which is a read-out, not a control.
    if layout.seam.contains(x, y) {
        return MixerHit::BaySeam;
    }
    // Then the master: it is outside the list, and a list that claimed the
    // whole body would swallow it.
    for strip in layout.master.iter().chain(layout.strips.iter()) {
        if !strip.frame.contains(x, y) {
            continue;
        }
        // The chain read-out is deliberately *not* a target of its own: it
        // falls through to the strip, which selects the track and points the
        // options column — where the chain can actually be worked on — at it.
        // Splitting a nine-pixel row into six is six targets nobody can hit.
        if strip.mute.contains(x, y) {
            return MixerHit::Mute(strip.index);
        }
        if strip.solo.contains(x, y) {
            return MixerHit::Solo(strip.index);
        }
        if strip.pan.contains(x, y) {
            return MixerHit::Pan(strip.index);
        }
        if strip.fader.contains(x, y) {
            return MixerHit::Fader(strip.index);
        }
        if !strip.grip.is_empty() && strip.grip.contains(x, y) {
            return MixerHit::Grip(strip.index);
        }
        if strip.name.contains(x, y) {
            return MixerHit::Name(strip.index);
        }
        // Everything else on the strip — the read-out, the gaps between the
        // controls — selects it. Last, so it can never shadow a control.
        return MixerHit::Strip(strip.index);
    }
    MixerHit::Nothing
}

fn options_hit(options: &TrackOptionsLayout, x: f32, y: f32) -> MixerHit {
    for row in &options.inserts {
        if !row.frame.contains(x, y) {
            continue;
        }
        // Right to left: the two narrow targets at the end of the row, then
        // the name, which is everything left over.
        if row.remove.contains(x, y) {
            return MixerHit::Options(OptionsHit::Remove(row.slot));
        }
        if row.grip.contains(x, y) {
            return MixerHit::Options(OptionsHit::Grip(row.slot));
        }
        if row.bypass.contains(x, y) {
            return MixerHit::Options(OptionsHit::Bypass(row.slot));
        }
        if row.mix.contains(x, y) {
            return MixerHit::Options(OptionsHit::InsertMix(row.slot));
        }
        return MixerHit::Options(OptionsHit::Insert(row.slot));
    }
    for row in &options.sends {
        if !row.frame.contains(x, y) {
            continue;
        }
        if row.remove.contains(x, y) {
            return MixerHit::Options(OptionsHit::SendRemove(row.index));
        }
        if row.tap.contains(x, y) {
            return MixerHit::Options(OptionsHit::SendTap(row.index));
        }
        if row.target.contains(x, y) {
            return MixerHit::Options(OptionsHit::Send(row.index));
        }
        // The groove is everything left over, so a press just off the mark
        // still moves the level rather than doing nothing.
        return MixerHit::Options(OptionsHit::SendLevel(row.index));
    }
    if options.add_insert.contains(x, y) {
        return MixerHit::Options(OptionsHit::AddInsert);
    }
    if options.add_send.contains(x, y) {
        return MixerHit::Options(OptionsHit::AddSend);
    }
    if options.monitor.contains(x, y) {
        return MixerHit::Options(OptionsHit::Monitor);
    }
    if options.input.contains(x, y) {
        return MixerHit::Options(OptionsHit::Input);
    }
    if options.output.contains(x, y) {
        return MixerHit::Options(OptionsHit::Output);
    }
    if options.title.contains(x, y) {
        return MixerHit::Options(OptionsHit::Rename);
    }
    // Empty space in the column. Deliberately **not** a fall-through to the
    // strips underneath: a press that reached a fader you cannot see would
    // move a level for no visible reason.
    MixerHit::Nothing
}

/// Where unity sits on the fader, as a fraction of the travel from the bottom.
///
/// Public because it is the one number that says what the taper *is*, and a
/// test that reads it is checking the shape rather than restating the table.
pub fn unity_fraction() -> f32 {
    fraction_of_db(0.0)
}

/// The level a press at `y` on the groove `fader` is asking for.
///
/// Clamped to the fader's ends, so a drag that runs off the panel pins the
/// level rather than losing it.
pub fn fader_db_at(fader: Rect, y: f32) -> f32 {
    if fader.height <= 0.0 {
        return 0.0;
    }
    // The detent is measured in pixels against where the handle would be
    // drawn, not in decibels, so it feels the same on a short strip and a tall
    // one.
    if (y - fader_y_of_db(fader, 0.0)).abs() <= FADER_DETENT_PX {
        return 0.0;
    }
    let fraction = 1.0 - ((y - fader.y) / fader.height).clamp(0.0, 1.0);
    db_of_fraction(fraction)
}

/// The other direction: where the handle for `db` goes on the groove.
pub fn fader_y_of_db(fader: Rect, db: f32) -> f32 {
    fader.bottom() - fader.height * fraction_of_db(db)
}

fn db_of_fraction(fraction: f32) -> f32 {
    let fraction = fraction.clamp(0.0, 1.0);
    for pair in FADER_SCALE.windows(2) {
        let (low_t, low_db) = pair[0];
        let (high_t, high_db) = pair[1];
        if fraction <= high_t {
            let span = high_t - low_t;
            let along = if span > 0.0 {
                (fraction - low_t) / span
            } else {
                0.0
            };
            return low_db + (high_db - low_db) * along;
        }
    }
    MAX_FADER_DB
}

fn fraction_of_db(db: f32) -> f32 {
    let db = db.clamp(MIN_FADER_DB, MAX_FADER_DB);
    for pair in FADER_SCALE.windows(2) {
        let (low_t, low_db) = pair[0];
        let (high_t, high_db) = pair[1];
        if db <= high_db {
            let span = high_db - low_db;
            let along = if span > 0.0 {
                (db - low_db) / span
            } else {
                0.0
            };
            return low_t + (high_t - low_t) * along;
        }
    }
    1.0
}

/// The send level a press at `x` on the groove `level` is asking for.
///
/// **Linear in decibels**, unlike the strip's fader: a send has a shorter
/// travel and is usually set by ear against the dry signal rather than read
/// off a scale, and the fader's taper on a hundred-pixel groove would spend
/// most of it below -30 dB.
///
/// Clamped to the ends, so a drag that runs off the panel pins the level
/// rather than losing it.
pub fn send_level_at(level: Rect, x: f32) -> f32 {
    if level.width <= 0.0 {
        return MIN_SEND_DB;
    }
    let along = ((x - level.x) / level.width).clamp(0.0, 1.0);
    MIN_SEND_DB + (MAX_SEND_DB - MIN_SEND_DB) * along
}

/// The other direction: where the mark for `db` goes on the groove.
pub fn send_x_of_level(level: Rect, db: f32) -> f32 {
    let db = db.clamp(MIN_SEND_DB, MAX_SEND_DB);
    let along = (db - MIN_SEND_DB) / (MAX_SEND_DB - MIN_SEND_DB);
    level.x + level.width * along
}

/// What arrives on one mixer strip: the channels routed to it and the clips
/// that play into it.
///
/// > *"it might be worth adding in a feature that highlights items that are
/// > linked to a mixer track so people can better see what is what."*
///
/// One answer, drawn three ways (`docs/ux-routing-and-learning-plan.md` §3):
/// the rack rows and arrangement blocks that glow when the strip is
/// selected, and the "fed by" caption under the strip's name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StripSources {
    /// Rack rows, in rack order.
    pub channels: Vec<usize>,
    /// Arrangement clips, in the order the host listed them.
    pub clips: Vec<fontelle_types::ClipId>,
}

/// The strip a route arrives on: `None` is the master, the spelling every
/// route control in the window uses.
pub fn route_strip(route: Option<usize>, master: Option<usize>) -> Option<usize> {
    route.or(master)
}

/// Everything arriving on `strip` directly — a channel whose route is it, a
/// clip the host says plays into it. `clip_routes` is the host's answer per
/// clip: a note clip reaches every strip its notes' channels go to, an audio
/// clip the one it is routed to.
///
/// Directly only: a track feeding this one through its output or a send is
/// the patch cables' to show, and a channel two hops away glowing would say
/// it was routed here when it is not.
pub fn strip_sources(
    strip: usize,
    master: Option<usize>,
    channels: &[crate::document::ChannelInfo],
    clip_routes: &[(fontelle_types::ClipId, Vec<usize>)],
) -> StripSources {
    StripSources {
        channels: channels
            .iter()
            .enumerate()
            .filter(|(_, channel)| route_strip(channel.route, master) == Some(strip))
            .map(|(index, _)| index)
            .collect(),
        clips: clip_routes
            .iter()
            .filter(|(_, strips)| strips.contains(&strip))
            .map(|(id, _)| *id)
            .collect(),
    }
}

/// What a strip says feeds it, in the room under its name: the first
/// channel's name and how many more — `Piano +2` — counting audio clips
/// among the more, or only the clips when no channel arrives. A note clip is
/// not counted: its channel already is. Empty when nothing arrives.
pub fn fed_by_caption(
    sources: &StripSources,
    channels: &[crate::document::ChannelInfo],
    audio_clips: usize,
) -> String {
    let named = sources
        .channels
        .first()
        .and_then(|index| channels.get(*index))
        .map(|channel| channel.name.as_str());
    match named {
        Some(name) => {
            let more = sources.channels.len() - 1 + audio_clips;
            if more == 0 {
                name.to_string()
            } else {
                format!("{name} +{more}")
            }
        }
        None => match audio_clips {
            0 => String::new(),
            1 => "1 audio clip".to_string(),
            n => format!("{n} audio clips"),
        },
    }
}

/// How far a send's knob on its cable is dragged to go from off to the top.
pub const SEND_KNOB_TRAVEL: f32 = 200.0;

/// The level a send's cable knob is asking for, `dy` pixels below where the
/// press began at `start_db`.
///
/// By vertical travel rather than by angle: the knob rides a wire that
/// swings, so the centre an angle would be measured from is moving under the
/// pointer. Linear in decibels, like the send's groove in the options column,
/// so the two read the same.
pub fn send_knob_db(start_db: f32, dy: f32) -> f32 {
    let per_pixel = (MAX_SEND_DB - MIN_SEND_DB) / SEND_KNOB_TRAVEL;
    (start_db - dy * per_pixel).clamp(MIN_SEND_DB, MAX_SEND_DB)
}

/// What a send's level read-out says. `off` at the bottom, for the reason
/// [`format_gain_db`] gives.
pub fn format_send_db(db: f32) -> String {
    if db <= MIN_SEND_DB {
        return "off".to_string();
    }
    format!("{db:+.0}")
}

/// The pan a press at `x` on the strip `pan` is asking for, -1.0 to +1.0.
pub fn pan_at(pan: Rect, x: f32) -> f32 {
    if pan.width <= 0.0 {
        return 0.0;
    }
    if (x - (pan.x + pan.width / 2.0)).abs() <= PAN_DETENT_PX {
        return 0.0;
    }
    let fraction = ((x - pan.x) / pan.width).clamp(0.0, 1.0);
    // Rounded to the hundredth the read-out shows, for the reason
    // `transport::round_tempo` gives: a value the panel cannot display exactly
    // is a number on screen that is not the number in the document.
    ((fraction * 2.0 - 1.0) * 100.0).round() / 100.0
}

/// Where the marker for `value` goes on the strip.
pub fn pan_x_of(pan: Rect, value: f32) -> f32 {
    pan.x + pan.width * (value.clamp(-1.0, 1.0) + 1.0) / 2.0
}

/// What the level read-out says.
///
/// The bottom of the travel reads as off rather than as `-60.0`: what it means
/// is "this track is not in the mix", and a number there invites arithmetic
/// nobody wants to do.
pub fn format_gain_db(db: f32) -> String {
    if db <= MIN_FADER_DB {
        return "off".to_string();
    }
    format!("{db:+.1}")
}

/// And the pan read-out. `C` for centre, then how far over it is, the way
/// every console labels it.
pub fn format_pan(pan: f32) -> String {
    let percent = (pan.clamp(-1.0, 1.0) * 100.0).round() as i32;
    match percent {
        0 => "C".to_string(),
        p if p < 0 => format!("L{}", -p),
        p => format!("R{p}"),
    }
}

/// How far a plug has to be carried before letting go of it over nothing
/// unplugs it, in points: less is a click, not a pull.
const UNPLUG_DISTANCE: f32 = 12.0;

/// Whether a plug picked up at `picked` and let go at `dropped` comes out of
/// its jack — let go over no track, having been carried. *"Still wired after
/// I disconnect"*: it used to spring back home.
pub fn cable_unplugs(picked: [f32; 2], dropped: [f32; 2], over_track: bool) -> bool {
    let (dx, dy) = (dropped[0] - picked[0], dropped[1] - picked[1]);
    !over_track && (dx * dx + dy * dy).sqrt() >= UNPLUG_DISTANCE
}

/// What a track's output row says: where it goes, or that it goes nowhere —
/// and then, when its sends still carry, that they do, since a track with
/// its output off is still heard through them.
pub fn output_row_caption(on: bool, sends: usize, name: &str) -> String {
    if on {
        return format!("Out \u{25b8} {name}");
    }
    let mut caption = format!("Out \u{25b8} {}", super::rack::NO_OUTPUT);
    if sends > 0 {
        caption.push_str(" \u{b7} sends still on");
    }
    caption
}
